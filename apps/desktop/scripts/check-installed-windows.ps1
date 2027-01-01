$installers = @(Get-ChildItem "$env:PAP_BUNDLE_DIR/nsis/*.exe")
if ($installers.Count -ne 1) { throw 'Expected one NSIS installer' }
$installDir = Join-Path $env:RUNNER_TEMP 'PAP Installed Check'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$runName = 'Private AI Proxy'
$runCommand = '"{0}" --autostart' -f "$installDir\private-ai-proxy-desktop.exe"
if (Test-Path $installDir) { throw 'Install check directory already exists' }
function Run-Installer($executable, $arguments) {
  $process = Start-Process -FilePath $executable -ArgumentList $arguments -PassThru
  if (!$process.WaitForExit(60000)) {
    & taskkill.exe /PID $process.Id /T /F
    throw 'Installer timed out'
  }
  if ($process.ExitCode -ne 0) { throw "Installer failed: $($process.ExitCode)" }
}
try {
  & ./scripts/check-windows-crt.ps1 -Path $installers[0].FullName
  Run-Installer $installers[0].FullName "/S /D=$installDir"
  & ./scripts/check-windows-crt.ps1 -Path $installDir
  if (![string]::IsNullOrWhiteSpace($env:WINDOWS_CERTIFICATE_THUMBPRINT)) {
    $executables = @(Get-ChildItem "$installDir/*.exe" | Where-Object { $_.Name -ne 'uninstall.exe' })
    if ($executables.Count -ne 4) { throw "Expected four installed executables, found $($executables.Count)" }
    foreach ($executable in $executables) {
      $signature = Get-AuthenticodeSignature $executable.FullName
      if ($signature.Status -ne 'Valid') { throw "$($executable.Name) has Authenticode status $($signature.Status)" }
    }
  }
  node scripts/packaged-sidecars-smoke.mjs $installDir
  if ($LASTEXITCODE -ne 0) { throw 'Installed sidecar checks failed' }
  $registration = (& "$installDir/private-ai-proxy.exe" --json cli status | ConvertFrom-Json)
  if ($LASTEXITCODE -ne 0 -or !$registration.installed) { throw 'NSIS did not register private-ai-proxy in the user PATH' }
  if ([IO.Path]::GetFullPath($registration.commandPath) -ne [IO.Path]::GetFullPath("$installDir/private-ai-proxy.exe")) {
    throw 'private-ai-proxy reported an unexpected registered command path'
  }
  # Check the updater's passive installer after the backend exits.
  # Launch the service directly: CI runner jobs forbid the CLI's detached breakaway spawn.
  function Start-Backend {
    Start-Process -FilePath "$installDir/private-ai-proxy-service.exe" -WindowStyle Hidden | Out-Null
    for ($attempt = 0; $attempt -lt 60; $attempt++) {
      $status = (& "$installDir/private-ai-proxy.exe" --json service status | ConvertFrom-Json)
      if ($status.backend) { return $status.backend }
      Start-Sleep -Milliseconds 500
    }
    throw 'The installed backend did not start'
  }
  $env:PRIVATE_AI_PROXY_HOME = Join-Path $env:RUNNER_TEMP 'pap-update-home'
  try {
    New-Item -ItemType Directory -Force $env:PRIVATE_AI_PROXY_HOME | Out-Null
    Start-Backend | Out-Null
    $flag = Join-Path $env:PRIVATE_AI_PROXY_HOME '.private-ai-proxy/windows-open-at-login-default-applied'
    $unbundledDir = Join-Path $env:RUNNER_TEMP 'PAP target/debug'
    New-Item -ItemType Directory -Path $unbundledDir | Out-Null
    $unbundledExe = Join-Path $unbundledDir 'private-ai-proxy-desktop.exe'
    Copy-Item "$installDir/private-ai-proxy-desktop.exe" $unbundledExe
    Copy-Item "$installDir/nsh" -Destination $unbundledDir -Recurse
    $app = Start-Process -FilePath $unbundledExe -PassThru
    try {
      for ($attempt = 0; $attempt -lt 40; $attempt++) {
        $app.Refresh()
        if ($app.HasExited) { throw 'Unbundled app exited before opening its window' }
        if ($app.MainWindowHandle -ne 0) { break }
        Start-Sleep -Milliseconds 250
      }
      if ($app.MainWindowHandle -eq 0) { throw 'Unbundled app did not open its window' }
      if (Test-Path $flag) { throw 'Unbundled app consumed the Open at Login default' }
      if ((Test-Path -LiteralPath $runKey) -and ($runName -in (Get-Item -LiteralPath $runKey).GetValueNames())) {
        throw 'Unbundled app registered Open at Login'
      }
    } finally {
      Stop-Process -Id $app.Id -ErrorAction SilentlyContinue
      $app.WaitForExit()
      Remove-Item -LiteralPath $unbundledDir -Recurse
    }
    $app = Start-Process -FilePath "$installDir/private-ai-proxy-desktop.exe" -ArgumentList '--autostart' -PassThru
    try {
      for ($attempt = 0; $attempt -lt 40 -and !(Test-Path $flag); $attempt++) {
        if ($app.HasExited) { throw 'App exited before setting its Open at Login default' }
        Start-Sleep -Milliseconds 250
      }
      if (!(Test-Path $flag)) { throw 'App did not record its Open at Login default' }
      if ((Get-ItemPropertyValue $runKey $runName) -ne $runCommand) { throw 'App did not register its quoted Open at Login entry' }
    } finally {
      Stop-Process -Id $app.Id -ErrorAction SilentlyContinue
      $app.WaitForExit()
    }
    # This fixture has no protection session. The native E2E upgrade
    # exercises the updater's session-preserving shutdown request.
    & "$installDir/private-ai-proxy.exe" --yes service stop | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'The backend did not stop before the update' }
    Run-Installer $installers[0].FullName "/P /UPDATE /D=$installDir"
    if ((Get-ItemPropertyValue $runKey $runName) -ne $runCommand) { throw 'Update changed the Open at Login entry' }
    $stopped = (& "$installDir/private-ai-proxy.exe" --json service status | ConvertFrom-Json)
    if ($LASTEXITCODE -ne 0 -or $stopped.status -ne 'not_running') { throw 'The update installer left the previous backend running' }
    $restarted = Start-Backend
    if (!$restarted.executable.EndsWith('PAP Installed Check\private-ai-proxy-service.exe', [StringComparison]::OrdinalIgnoreCase)) {
      throw "The updated backend restarted from $($restarted.executable)"
    }
    $registration = (& "$installDir/private-ai-proxy.exe" --json cli status | ConvertFrom-Json)
    if ($LASTEXITCODE -ne 0 -or !$registration.installed) { throw 'The update installer removed the private-ai-proxy PATH registration' }
  } finally {
    & "$installDir/private-ai-proxy.exe" --yes service stop | Out-Null
    Remove-Item Env:PRIVATE_AI_PROXY_HOME
  }
  $env:PAP_TEST_HELPER_PATH = "$installDir/private-ai-proxy-helper.exe"
  cargo test --release --locked --package private-ai-proxy-agent-bridge --lib -- --ignored hermes_windows_installed_command_round_trip
  if ($LASTEXITCODE -ne 0) { throw 'Hermes credential command failed' }
} finally {
  if (Test-Path "$installDir/uninstall.exe") {
    Run-Installer "$installDir/uninstall.exe" "/S _?=$installDir"
  }
  $binaries = @('private-ai-proxy-desktop.exe', 'nsh/bundle.nshc', 'nsh/app.json')
  $binaries += $env:PAP_BINARIES.Split(' ') | ForEach-Object { "$_.exe" }
  $binaries += $env:PAP_ALIASES.Split(' ') | ForEach-Object { "$_.cmd" }
  foreach ($binary in $binaries) {
    if (Test-Path "$installDir/$binary") { throw "Uninstall left $binary" }
  }
  $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
  if (($userPath -split ';') -contains $installDir) { throw 'Uninstall left the NSIS-owned private-ai-proxy PATH entry' }
  if ((Test-Path -LiteralPath $runKey) -and ($runName -in (Get-Item -LiteralPath $runKey).GetValueNames())) {
    throw 'Uninstall left the Open at Login entry'
  }
}
