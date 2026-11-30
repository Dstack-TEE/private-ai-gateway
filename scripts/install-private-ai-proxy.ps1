#Requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateSet("stable", "beta")]
    [string]$Channel = "stable",

    [string]$Version,

    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Programs\Private AI Proxy CLI"),

    [string]$VerifiedChecksums
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$Repository = "Dstack-TEE/private-ai-gateway"
$RequestTimeoutSeconds = 120
$InstallDir = [IO.Path]::GetFullPath($InstallDir)
$InstallParent = Split-Path -Parent $InstallDir
if ([string]::IsNullOrWhiteSpace($InstallParent)) {
    throw "InstallDir must have a parent directory"
}

function Assert-ReleaseVersion {
    param([string]$Value, [string]$ExpectedChannel)
    if ($ExpectedChannel -eq "stable") {
        if ($Value -notmatch '\A[0-9]+\.[0-9]+\.[0-9]+\z') {
            throw "Version $Value does not match the stable channel"
        }
    } elseif ($Value -cnotmatch '\A[0-9]+\.[0-9]+\.[0-9]+(-beta\.[1-9][0-9]*)?\z') {
        throw "Version $Value does not match the beta channel"
    }
}

function Start-InstalledBackend {
    param([string]$Executable)

    # Use a separate window so the backend cannot keep the installer's pipes
    # open. Wait only for the CLI's readiness result.
    $Process = Start-Process -FilePath $Executable -ArgumentList 'service', 'start' -WindowStyle Hidden -PassThru
    try {
        if (!$Process.WaitForExit(75000)) { throw 'Timed out restarting the Private AI Proxy service' }
        if ($Process.ExitCode -ne 0) { throw "Cannot restart the Private AI Proxy service (exit code $($Process.ExitCode))" }
    } finally {
        $Process.Dispose()
    }
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    if ($Channel -eq 'stable') {
        $Latest = Invoke-WebRequest -UseBasicParsing -Method Head -Uri "https://github.com/$Repository/releases/latest" -TimeoutSec $RequestTimeoutSeconds
        $ReleaseUri = if ($PSVersionTable.PSVersion.Major -ge 6) {
            $Latest.BaseResponse.RequestMessage.RequestUri
        } else {
            $Latest.BaseResponse.ResponseUri
        }
        $TagPrefix = "https://github.com/$Repository/releases/tag/desktop-v"
        if (!$ReleaseUri.AbsoluteUri.StartsWith($TagPrefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw 'Cannot resolve the latest stable Private AI Proxy release'
        }
        $Version = $ReleaseUri.AbsoluteUri.Substring($TagPrefix.Length)
    } else {
        $FeedUrl = "https://github.com/$Repository/releases/download/desktop-updates-beta/latest-version"
        $Feed = Invoke-WebRequest -UseBasicParsing -Uri $FeedUrl -TimeoutSec $RequestTimeoutSeconds
        $Reader = [IO.StreamReader]::new($Feed.RawContentStream)
        try { $Version = $Reader.ReadToEnd().Trim() } finally { $Reader.Dispose() }
    }
}
Assert-ReleaseVersion -Value $Version -ExpectedChannel $Channel

$Architecture = [Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
switch ($Architecture) {
    "X64" { $Arch = "x64" }
    "Arm64" { $Arch = "arm64" }
    default { throw "Supported Windows architectures are x64 and ARM64; found $Architecture" }
}

$Base = "private-ai-proxy-cli-$Version-windows-$Arch"
$Archive = "$Base.zip"
$ReleaseUrl = "https://github.com/$Repository/releases/download/desktop-v$Version"
$TempDir = Join-Path ([IO.Path]::GetTempPath()) ("private-ai-proxy-install-" + [guid]::NewGuid().ToString("N"))
$ArchivePath = Join-Path $TempDir $Archive
$StageDir = "$InstallDir.stage-" + [guid]::NewGuid().ToString("N")
$BackupDir = "$InstallDir.backup-" + [guid]::NewGuid().ToString("N")
$MovedStage = $false
$MovedExisting = $false
$OldRegistrationRemoved = $false
$RestartBackend = $false
$OldExecutable = Join-Path $InstallDir "private-ai-proxy.exe"

try {
    New-Item -ItemType Directory -Path $TempDir | Out-Null
    $StagedArchive = if (![string]::IsNullOrEmpty($VerifiedChecksums)) {
        Join-Path (Split-Path -Parent ([IO.Path]::GetFullPath($VerifiedChecksums))) $Archive
    }
    if ($StagedArchive -and (Test-Path -LiteralPath $StagedArchive -PathType Leaf)) {
        Copy-Item -LiteralPath $StagedArchive -Destination $ArchivePath
    } else {
        Invoke-WebRequest -UseBasicParsing -Uri "$ReleaseUrl/$Archive" -OutFile $ArchivePath -TimeoutSec $RequestTimeoutSeconds
    }
    if ([string]::IsNullOrEmpty($VerifiedChecksums)) {
        $VerifiedChecksums = Join-Path $TempDir 'SHA256SUMS'
        Invoke-WebRequest -UseBasicParsing -Uri "$ReleaseUrl/SHA256SUMS" -OutFile $VerifiedChecksums -TimeoutSec $RequestTimeoutSeconds
    }

    $ChecksumLines = @(Get-Content -LiteralPath $VerifiedChecksums | Where-Object { $_ -cmatch "^([0-9a-fA-F]{64})  $([regex]::Escape($Archive))$" })
    if ($ChecksumLines.Count -ne 1) {
        throw "SHA256SUMS must contain exactly one entry for $Archive"
    }
    $ExpectedSha = ($ChecksumLines[0] -split '\s+')[0].ToLowerInvariant()
    $ActualSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $ArchivePath).Hash.ToLowerInvariant()
    if ($ActualSha -ne $ExpectedSha) {
        throw "Checksum mismatch for $Archive"
    }

    New-Item -ItemType Directory -Path $InstallParent -Force | Out-Null
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $Zip = [IO.Compression.ZipFile]::OpenRead($ArchivePath)
    try {
        # This installer runs standalone. CI checks this list against packaging/distribution.json.
        $ExpectedEntries = @(
            "$Base/",
            "$Base/aci.cmd",
            "$Base/pap.cmd",
            "$Base/private-ai-proxy.exe",
            "$Base/private-ai-proxy-helper.exe",
            "$Base/private-ai-proxy-service.exe"
        )
        $ActualEntries = @($Zip.Entries | ForEach-Object { $_.FullName } | Sort-Object)
        $Difference = @(Compare-Object ($ExpectedEntries | Sort-Object) $ActualEntries)
        if ($Difference.Count -ne 0 -or $ActualEntries.Count -ne $ExpectedEntries.Count) {
            throw "Archive contains unexpected paths"
        }

        New-Item -ItemType Directory -Path $StageDir | Out-Null
        foreach ($Name in $ExpectedEntries | Where-Object { -not $_.EndsWith('/') }) {
            $Entry = $Zip.GetEntry($Name)
            if ($null -eq $Entry) { throw "Archive is missing $Name" }
            $Destination = Join-Path $StageDir ([IO.Path]::GetFileName($Name))
            [IO.Compression.ZipFileExtensions]::ExtractToFile($Entry, $Destination, $false)
        }
    } finally {
        $Zip.Dispose()
    }

    Set-Content -LiteralPath (Join-Path $StageDir ".private-ai-proxy-install") -Value "windows-script" -Encoding Ascii
    [IO.File]::WriteAllText((Join-Path $StageDir '.private-ai-proxy-receipt'), "windows-script`n$Version`n$InstallDir")
    $StagedExecutable = Join-Path $StageDir "private-ai-proxy.exe"
    $ReportedVersion = (& $StagedExecutable --version).Trim()
    if ($LASTEXITCODE -ne 0 -or $ReportedVersion -ne "private-ai-proxy $Version") {
        throw "Downloaded CLI reports an unexpected version"
    }

    if (Test-Path -LiteralPath $InstallDir) {
        if (!(Test-Path -LiteralPath $OldExecutable -PathType Leaf)) {
            throw "$InstallDir is not a Private AI Proxy CLI installation"
        }
        $OldVersion = (& $OldExecutable --version).Trim()
        if ($LASTEXITCODE -ne 0 -or $OldVersion -notmatch '^private-ai-proxy \d+\.\d+\.\d+') {
            throw "$InstallDir contains an unrecognized executable"
        }
        # Older target CLIs report this hidden command as an unknown subcommand.
        $SupportsRestart = & {
            $ErrorActionPreference = 'Continue'
            $PSNativeCommandUseErrorActionPreference = $false
            & $StagedExecutable service installer-restart --help 2>&1 | Out-Null
            $LASTEXITCODE -eq 0
        }
        if ($SupportsRestart) {
            # Windows locks the running backend's directory. Keep the session
            # for the replacement, using the same shutdown mode as NSIS /UPDATE.
            $Restart = & $StagedExecutable --json service installer-restart --install-dir $InstallDir
            if ($LASTEXITCODE -ne 0) { throw "Cannot prepare the existing Private AI Proxy service for restart" }
            $RestartBackend = ($Restart | ConvertFrom-Json).wasRunning
        } else {
            & $OldExecutable --yes service stop | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Cannot stop the existing Private AI Proxy service" }
        }
        & $OldExecutable --yes cli uninstall | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Cannot remove the existing CLI registration" }
        $OldRegistrationRemoved = $true
        Move-Item -LiteralPath $InstallDir -Destination $BackupDir
        $MovedExisting = $true
    }

    Move-Item -LiteralPath $StageDir -Destination $InstallDir
    $MovedStage = $true
    $NewExecutable = Join-Path $InstallDir "private-ai-proxy.exe"
    & $NewExecutable cli install | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Cannot register the Private AI Proxy CLI in the user PATH" }
    $InstalledVersion = (& (Join-Path $InstallDir "pap.cmd") --version).Trim()
    if ($LASTEXITCODE -ne 0 -or $InstalledVersion -ne "private-ai-proxy $Version") {
        throw "Installed pap command failed its version check"
    }

    if ($RestartBackend) {
        Start-InstalledBackend $NewExecutable
        # The new backend owns the installed executable now. A failed backup
        # cleanup cannot roll back an installation that is already running.
        $MovedStage = $false
        $MovedExisting = $false
        Remove-Item -LiteralPath $BackupDir -Recurse -Force -ErrorAction Continue
    } elseif ($MovedExisting) {
        Remove-Item -LiteralPath $BackupDir -Recurse -Force
        $MovedExisting = $false
    }
    Write-Host "Installed Private AI Proxy $Version"
    Write-Host "Commands are in $InstallDir. Open a new terminal if this directory was newly added to PATH."
} catch {
    $InstallError = $_
    if ($MovedStage -and (Test-Path -LiteralPath $InstallDir)) {
        $NewExecutable = Join-Path $InstallDir "private-ai-proxy.exe"
        if (Test-Path -LiteralPath $NewExecutable -PathType Leaf) {
            & $NewExecutable --yes cli uninstall 2>$null | Out-Null
        }
        Remove-Item -LiteralPath $InstallDir -Recurse -Force
    }
    if ($MovedExisting -and (Test-Path -LiteralPath $BackupDir)) {
        Move-Item -LiteralPath $BackupDir -Destination $InstallDir
        $RestoredExecutable = Join-Path $InstallDir "private-ai-proxy.exe"
        & $RestoredExecutable cli install 2>$null | Out-Null
    } elseif ($OldRegistrationRemoved -and (Test-Path -LiteralPath $OldExecutable -PathType Leaf)) {
        & $OldExecutable cli install 2>$null | Out-Null
    }
    if ($RestartBackend -and (Test-Path -LiteralPath $OldExecutable -PathType Leaf)) {
        try {
            Start-InstalledBackend $OldExecutable
        } catch {
            Write-Warning "Cannot restart the previous Private AI Proxy service: $($_.Exception.Message)"
        }
    }
    throw $InstallError
} finally {
    if (Test-Path -LiteralPath $StageDir) {
        Remove-Item -LiteralPath $StageDir -Recurse -Force
    }
    if (Test-Path -LiteralPath $TempDir) {
        Remove-Item -LiteralPath $TempDir -Recurse -Force
    }
}
