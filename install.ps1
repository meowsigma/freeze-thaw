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
    if ($PSVersionTable.PSVersion.Major -lt 7) { throw 'Use a current PowerShell 7 (pwsh) with HTTPS/TLS 1.2+' }
    $reg = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        $hasPath = $reg.GetValueNames() -contains 'Path'
        $kind = if ($hasPath) { $reg.GetValueKind('Path') } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
        if ($kind -notin @('String', 'ExpandString')) { throw 'Unsupported registry type for user PATH' }
        $userPath = [string]$reg.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        function PathKey([string]$entry) {
            $value = [Environment]::ExpandEnvironmentVariables($entry.Trim().Trim('"'))
            if (![IO.Path]::IsPathFullyQualified($value)) { return $value }
            try { [IO.Path]::GetFullPath($value).TrimEnd('\', '/') } catch { $value }
        }
        $dirKey = PathKey $dir
        if ($FreezeThawUninstall) {
            if (Test-Path -LiteralPath $taskMarker) {
                if (Get-ScheduledTask -TaskName $task -TaskPath '\' -ErrorAction SilentlyContinue) {
                    $existing = Get-ScheduledTask -TaskName $task -TaskPath '\'
                    if (@($existing.Actions).Count -ne 1 -or $existing.Actions[0].Execute -ne $exe -or
                        $existing.Actions[0].Arguments -ne 'autosave --quiet') {
                        throw "Refusing to remove modified task: $task"
                    }
                    Unregister-ScheduledTask -TaskName $task -TaskPath '\' -Confirm:$false
                }
                Remove-Item -LiteralPath $taskMarker
            }
            if (Test-Path -LiteralPath $pathMarker) {
                $owned = (Get-Content -LiteralPath $pathMarker -Raw).TrimEnd("`r", "`n")
                $entries = $userPath.Split(';')
                $index = [Array]::LastIndexOf($entries, $owned)
                if ($index -ge 0 -and $owned -ceq $dir) {
                    $remaining = for ($i = 0; $i -lt $entries.Length; $i++) { if ($i -ne $index) { $entries[$i] } }
                    $reg.SetValue('Path', ($remaining -join ';'), $kind)
                    $env:Path = (($env:Path -split ';' | Where-Object { (PathKey $_) -ne $dirKey }) -join ';')
                }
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
        if ($arch -notin @('AMD64', 'ARM64') -or ($arch -eq 'ARM64' -and [Environment]::OSVersion.Version.Build -lt 22000)) {
            throw 'The release requires x64 Windows or Windows 11 on ARM with x64 emulation'
        }
        if ((Test-Path -LiteralPath $exe) -and !(Test-Path -LiteralPath $marker)) { throw "Refusing to overwrite unmanaged executable: $exe" }
        if ($FreezeThawAutosave) {
            $existing = Get-ScheduledTask -TaskName $task -TaskPath '\' -ErrorAction SilentlyContinue
            if ($existing -and (!(Test-Path -LiteralPath $taskMarker) -or @($existing.Actions).Count -ne 1 -or
                $existing.Actions[0].Execute -ne $exe -or $existing.Actions[0].Arguments -ne 'autosave --quiet')) {
                throw "Refusing to overwrite unmanaged or modified scheduled task: $task"
            }
        }
        $asset = 'freeze-thaw-x86_64-pc-windows-msvc.exe'
        $repo = 'meowsigma/freeze-thaw'
        $release = if ($FreezeThawVersion -ceq 'latest') { 'latest' } else { "tags/$FreezeThawVersion" }
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $tmp = Join-Path $dir ('.download-' + [Guid]::NewGuid())
        New-Item -ItemType Directory -Path $tmp | Out-Null
        try {
            $staged = Join-Path $tmp $asset
            if ($FreezeThawAssetDir) {
                Copy-Item -LiteralPath (Join-Path $FreezeThawAssetDir $asset) -Destination $staged
                $expected = (Get-Content -LiteralPath (Join-Path $FreezeThawAssetDir "$asset.sha256") -Raw).Trim() -split '\s+' | Select-Object -First 1
            } else {
                $metadata = Invoke-RestMethod -Uri "https://api.github.com/repos/$repo/releases/$release" -Headers @{ 'User-Agent' = 'freeze-thaw-installer' }
                $tag = $metadata.tag_name
                if ($tag -cnotmatch '^v[0-9A-Za-z._-]+$' -or ($FreezeThawVersion -cne 'latest' -and $tag -cne $FreezeThawVersion)) {
                    throw 'Release metadata did not match the requested tag'
                }
                $matches = @($metadata.assets | Where-Object { $_.name -ceq $asset })
                if ($matches.Count -ne 1 -or $matches[0].digest -cnotmatch '^sha256:[0-9a-f]{64}$') {
                    throw "No unique SHA-256 in tagged release metadata for $asset"
                }
                $expected = $matches[0].digest.Substring(7)
                Invoke-WebRequest -Uri "https://github.com/$repo/releases/download/$tag/$asset" -OutFile $staged
            }
            $actual = (Get-FileHash -LiteralPath $staged -Algorithm SHA256).Hash
            if ($expected -notmatch '^[0-9a-f]{64}$' -or $expected -ne $actual) { throw 'SHA-256 mismatch; not installing' }
            if (Test-Path -LiteralPath $exe) { [IO.File]::Replace($staged, $exe, [NullString]::Value) }
            else { [IO.File]::Move($staged, $exe) }
            Set-Content -LiteralPath $marker -Value $FreezeThawVersion
        } finally {
            Remove-Item -LiteralPath $tmp -Recurse -Force
        }
        if (!($userPath.Split(';') | Where-Object { (PathKey $_) -eq $dirKey })) {
            Set-Content -LiteralPath $pathMarker -Value $dir
            $newPath = if (!$hasPath) { $dir } else { "$userPath;$dir" }
            $reg.SetValue('Path', $newPath, $kind)
        }
        if (!(($env:Path -split ';') | Where-Object { (PathKey $_) -eq $dirKey })) { $env:Path += ";$dir" }
        if ($FreezeThawAutosave) {
            $user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
            $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
            $trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(2) -RepetitionInterval (New-TimeSpan -Minutes 2)
            $action = New-ScheduledTaskAction -Execute $exe -Argument 'autosave --quiet'
            $settings = New-ScheduledTaskSettingsSet -MultipleInstances IgnoreNew -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
            Set-Content -LiteralPath $taskMarker -Value $task
            Register-ScheduledTask -TaskName $task -TaskPath '\' -Principal $principal -Trigger $trigger -Action $action -Settings $settings -Force | Out-Null
        }
        Write-Host "Installed $exe"
    } finally { $reg.Dispose() }
}