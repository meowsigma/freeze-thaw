# GitHub-hosted runner only: tests user Path changes in an expendable account.
param([Parameter(Mandatory)][string]$AssetDir)
$ErrorActionPreference = 'Stop'
$env:FREEZE_THAW_ASSET_DIR = $AssetDir
$env:FREEZE_THAW_VERSION = 'v0.1.0'
$env:LOCALAPPDATA = Join-Path $env:RUNNER_TEMP 'freeze-thaw-ci'
$bin = Join-Path $env:LOCALAPPDATA 'Programs\freeze-thaw'
$exe = Join-Path $bin 'freeze-thaw.exe'
$oldPath = [Environment]::GetEnvironmentVariable('Path', 'User')
try {
    Get-Content -Raw ./install.ps1 | Invoke-Expression
    & ./install.ps1 -Version v0.1.0
    if ((@([Environment]::GetEnvironmentVariable('Path', 'User') -split ';' | Where-Object { $_ -eq $bin })).Count -ne 1) {
        throw 'Expected one user PATH entry'
    }
    freeze-thaw --version
    if ($LASTEXITCODE) { throw 'version failed' }
    freeze-thaw --state-dir (Join-Path $env:LOCALAPPDATA 'state') status
    if ($LASTEXITCODE) { throw 'status failed' }
    $bad = Join-Path $env:LOCALAPPDATA 'bad-assets'
    New-Item -ItemType Directory -Path $bad -Force | Out-Null
    Copy-Item -Path (Join-Path $AssetDir '*') -Destination $bad
    Get-ChildItem -LiteralPath $bad -Filter '*.sha256' | ForEach-Object { Set-Content -LiteralPath $_.FullName ('0' * 64) }
    try { & ./install.ps1 -AssetDir $bad; throw 'Accepted a corrupted artifact' }
    catch { if ($_ -notmatch 'SHA-256 mismatch') { throw } }
    & $exe --version
    if ($LASTEXITCODE) { throw 'version after rejected update failed' }
    & ./install.ps1 -Uninstall
    & ./install.ps1 -Uninstall
    if (Test-Path -LiteralPath $exe) { throw 'Uninstall left the executable' }
    if (@([Environment]::GetEnvironmentVariable('Path', 'User') -split ';') -contains $bin) { throw 'Uninstall left a PATH entry' }
} finally {
    [Environment]::SetEnvironmentVariable('Path', $oldPath, 'User')
}
