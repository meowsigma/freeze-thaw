# GitHub-hosted runner only: tests user Path changes in an expendable account.
param(
    [Parameter(Mandatory)][string]$AssetDir,
    [Parameter(Mandatory)][ValidatePattern('^v[0-9A-Za-z._-]+$')][string]$ExpectedVersion
)
$ErrorActionPreference = 'Stop'
$env:FREEZE_THAW_ASSET_DIR = $AssetDir
$env:FREEZE_THAW_VERSION = $ExpectedVersion
$env:LOCALAPPDATA = Join-Path $env:RUNNER_TEMP 'freeze-thaw-ci'
$bin = Join-Path $env:LOCALAPPDATA 'Programs\freeze-thaw'
$exe = Join-Path $bin 'freeze-thaw.exe'
$oldPath = [Environment]::GetEnvironmentVariable('Path', 'User')
try {
    Get-Content -Raw ./install.ps1 | Invoke-Expression
    & ./install.ps1 -Version $ExpectedVersion
    if ((@([Environment]::GetEnvironmentVariable('Path', 'User') -split ';' | Where-Object { $_ -eq $bin })).Count -ne 1) {
        throw 'Expected one user PATH entry'
    }
    $command = Get-Command freeze-thaw -CommandType Application -ErrorAction Stop
    if ([IO.Path]::GetFullPath($command.Source) -ine [IO.Path]::GetFullPath($exe)) { throw "PATH resolved freeze-thaw to $($command.Source), not $exe" }
    $versionOutput = @(& freeze-thaw --version 2>&1)
    if ($LASTEXITCODE) { throw 'version failed' }
    $expectedDisplayVersion = $ExpectedVersion.Substring(1)
    if (($versionOutput | Out-String) -notmatch [regex]::Escape($expectedDisplayVersion)) { throw "Installed binary did not report ${ExpectedVersion}: $versionOutput" }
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
