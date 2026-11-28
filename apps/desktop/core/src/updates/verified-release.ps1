$ErrorActionPreference = 'Stop'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$scratch = Join-Path ([IO.Path]::GetTempPath()) ('pap-update-' + [guid]::NewGuid())
try {
    New-Item -ItemType Directory -Path $scratch | Out-Null
    $key = Join-Path $scratch 'release-key.asc'
    $keyring = Join-Path $scratch 'release-key.gpg'
    $sums = Join-Path $scratch 'SHA256SUMS'
    $signature = Join-Path $scratch 'SHA256SUMS.asc'
    $installer = Join-Path $scratch $asset
    Invoke-WebRequest -UseBasicParsing -Uri $keyUrl -OutFile $key -TimeoutSec 120
    Invoke-WebRequest -UseBasicParsing -Uri "$release/SHA256SUMS" -OutFile $sums -TimeoutSec 120
    Invoke-WebRequest -UseBasicParsing -Uri "$release/SHA256SUMS.asc" -OutFile $signature -TimeoutSec 120
    & gpg --no-options --batch --homedir $scratch --dearmor --output $keyring $key
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read the Private AI Proxy release key' }
    $status = & gpgv --homedir $scratch --keyring $keyring --status-fd 1 $signature $sums
    if ($LASTEXITCODE -ne 0 -or !($status -cmatch "^\[GNUPG:\] VALIDSIG .+ $fingerprint$")) {
        throw 'SHA256SUMS was not signed by the Private AI Proxy release key'
    }

    Invoke-WebRequest -UseBasicParsing -Uri "$release/$asset" -OutFile $installer -TimeoutSec 120
    $entries = @(Get-Content -LiteralPath $sums | Where-Object { $_ -cmatch "^[0-9a-fA-F]{64}  $([regex]::Escape($asset))$" })
    if ($entries.Count -ne 1) { throw "Expected one checksum for $asset" }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash -ne $entries[0].Substring(0, 64)) {
        throw "Checksum mismatch for $asset"
    }
    powershell -ExecutionPolicy Bypass -File $installer -Channel $channel -Version $version -InstallDir $installDir -VerifiedChecksums $sums
    if ($LASTEXITCODE -ne 0) { throw 'Private AI Proxy update failed' }
} finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
}
