param(
    [Alias('Version')][string]$FreezeThawVersion = $(if ($env:FREEZE_THAW_VERSION) { $env:FREEZE_THAW_VERSION } else { 'latest' }),
    [Alias('AssetDir')][string]$FreezeThawAssetDir = $env:FREEZE_THAW_ASSET_DIR,
    [Alias('Autosave')][switch]$FreezeThawAutosave,
    [Alias('Uninstall')][switch]$FreezeThawUninstall
)

& {
    $ErrorActionPreference = 'Stop'
    if ($env:OS -ne 'Windows_NT' -or !$env:LOCALAPPDATA) { throw 'This installer requires Windows and LOCALAPPDATA' }
    $dir = Join-Path $env:LOCALAPPDATA 'Programs\freeze-thaw'
    $exe = Join-Path $dir 'freeze-thaw.exe'
    $marker = Join-Path $dir '.freeze-thaw-installed'
    $pathMarker = Join-Path $dir '.freeze-thaw-path'
    $taskMarker = Join-Path $dir '.freeze-thaw-autosave'
    $task = 'Freeze-Thaw Autosave'
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $entries = @($userPath -split ';' | Where-Object { $_ })
    if ($FreezeThawUninstall) {
        if (Test-Path -LiteralPath $taskMarker) {
            if (Get-ScheduledTask -TaskName $task -TaskPath '\' -ErrorAction SilentlyContinue) {
                Unregister-ScheduledTask -TaskName $task -TaskPath '\' -Confirm:$false
            }
            Remove-Item -LiteralPath $taskMarker
        }
        if (Test-Path -LiteralPath $pathMarker) {
            [Environment]::SetEnvironmentVariable('Path', (($entries | Where-Object { $_ -ne $dir }) -join ';'), 'User')
            $env:Path = (($env:Path -split ';' | Where-Object { $_ -ne $dir }) -join ';')
            Remove-Item -LiteralPath $pathMarker
        }
        if (Test-Path -LiteralPath $marker) {
            if (Test-Path -LiteralPath $exe) { Remove-Item -LiteralPath $exe }
            Remove-Item -LiteralPath $marker
        }
        Write-Host 'Uninstalled managed files; snapshots were kept.'
        return
    }
    if ($FreezeThawVersion -cnotmatch '^(latest|v[0-9A-Za-z._-]+)$') { throw 'Use a release tag starting with v, or latest' }
    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    if ($arch -notin @('AMD64', 'ARM64')) { throw 'The release requires x64 Windows or Windows 11 on ARM with x64 emulation' }
    if ((Test-Path -LiteralPath $exe) -and !(Test-Path -LiteralPath $marker)) { throw "Refusing to overwrite unmanaged executable: $exe" }
    if ($FreezeThawAutosave -and !(Test-Path -LiteralPath $taskMarker) -and (Get-ScheduledTask -TaskName $task -TaskPath '\' -ErrorAction SilentlyContinue)) {
        throw "Refusing to overwrite unmanaged scheduled task: $task"
    }
    $asset = 'freeze-thaw-x86_64-pc-windows-msvc.exe'
    $releases = 'https://github.com/meowsigma/freeze-thaw/releases'
    $base = if ($FreezeThawVersion -ceq 'latest') { "$releases/latest/download" } else { "$releases/download/$FreezeThawVersion" }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $tmp = Join-Path $dir ('.download-' + [Guid]::NewGuid())
    New-Item -ItemType Directory -Path $tmp | Out-Null
    try {
        foreach ($file in @($asset, "$asset.sha256")) {
            $dest = Join-Path $tmp $file
            if ($FreezeThawAssetDir) { Copy-Item -LiteralPath (Join-Path $FreezeThawAssetDir $file) -Destination $dest }
            else { Invoke-WebRequest -UseBasicParsing -Uri "$base/$file" -OutFile $dest }
        }
        $staged = Join-Path $tmp $asset
        $expected = (Get-Content -LiteralPath "$staged.sha256" -Raw).Trim() -split '\s+' | Select-Object -First 1
        $actual = (Get-FileHash -LiteralPath $staged -Algorithm SHA256).Hash
        if ($expected -notmatch '^[0-9a-f]{64}$' -or $expected -ne $actual) { throw 'SHA-256 mismatch; not installing' }
        if (Test-Path -LiteralPath $exe) { [IO.File]::Replace($staged, $exe, [NullString]::Value) }
        else { [IO.File]::Move($staged, $exe) }
        Set-Content -LiteralPath $marker -Value $FreezeThawVersion
    } finally {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
    if ($entries -notcontains $dir) {
        [Environment]::SetEnvironmentVariable('Path', (($entries + $dir) -join ';'), 'User')
        Set-Content -LiteralPath $pathMarker -Value $dir
    }
    if (($env:Path -split ';') -notcontains $dir) { $env:Path += ";$dir" }
    if ($FreezeThawAutosave) {
        $user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
        $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
        $trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(2) -RepetitionInterval (New-TimeSpan -Minutes 2)
        $action = New-ScheduledTaskAction -Execute $exe -Argument 'autosave --quiet'
        $settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
        Register-ScheduledTask -TaskName $task -TaskPath '\' -Principal $principal -Trigger $trigger -Action $action -Settings $settings -Force | Out-Null
        Set-Content -LiteralPath $taskMarker -Value $task
    }
    Write-Host "Installed $exe"
}
