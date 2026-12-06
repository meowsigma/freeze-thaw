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
    if ($PSVersionTable.PSVersion -lt [Version]'5.1') { throw 'Windows PowerShell 5.1 or PowerShell 7+ is required' }
    # Windows PowerShell 5.1 can otherwise inherit legacy TLS defaults. PowerShell 7
    # accepts this assignment too, while using its own HTTP stack.
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    } catch {}
    $reg = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        $hasPath = $reg.GetValueNames() -contains 'Path'
        $kind = if ($hasPath) { $reg.GetValueKind('Path') } else { [Microsoft.Win32.RegistryValueKind]::ExpandString }
        if ($kind -notin @('String', 'ExpandString')) { throw 'Unsupported registry type for user PATH' }
        $userPath = [string]$reg.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        function PathKey([string]$entry) {
            $value = [Environment]::ExpandEnvironmentVariables($entry.Trim().Trim('"'))
            # IsPathFullyQualified is absent from the .NET Framework used by
            # Windows PowerShell 5.1. A drive-relative path (C:foo) must not be
            # normalized against the installer's current directory.
            $driveRelative = $value -match '^[A-Za-z]:' -and ($value.Length -eq 2 -or ($value[2] -ne [char]92 -and $value[2] -ne '/'))
            if (![IO.Path]::IsPathRooted($value) -or $driveRelative) { return $value }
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
        if ($FreezeThawVersion -cnotmatch '^(latest|v[0-9A-Za-z._-]+)\z') { throw 'Use a release tag starting with v, or latest' }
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
        function Get-LatestReleaseTag {
            # Read the GitHub redirect without following it or sending credentials.
            $handler = [Net.Http.HttpClientHandler]::new()
            $handler.AllowAutoRedirect = $false
            $client = [Net.Http.HttpClient]::new($handler)
            $client.Timeout = [TimeSpan]::FromSeconds(15)
            $request = [Net.Http.HttpRequestMessage]::new([Net.Http.HttpMethod]::Head, "https://github.com/$repo/releases/latest")
            try {
                $response = $client.SendAsync($request).GetAwaiter().GetResult()
                try {
                    $prefix = "https://github.com/$repo/releases/tag/"
                    $location = [string]$response.Headers.Location
                    if ([int]$response.StatusCode -notin @(301, 302, 303, 307, 308) -or
                        !$location.StartsWith($prefix, [StringComparison]::Ordinal)) {
                        throw 'Could not resolve the latest release without the GitHub API'
                    }
                    $location.Substring($prefix.Length)
                } finally { $response.Dispose() }
            } finally { $request.Dispose(); $client.Dispose() }
        }
        New-Item -ItemType Directory -Force -Path $dir | Out-Null
        $tmp = Join-Path $dir ('.download-' + [Guid]::NewGuid())
        New-Item -ItemType Directory -Path $tmp | Out-Null
        try {
            $staged = Join-Path $tmp $asset
            if ($FreezeThawAssetDir) {
                Copy-Item -LiteralPath (Join-Path $FreezeThawAssetDir $asset) -Destination $staged
                $expected = (Get-Content -LiteralPath (Join-Path $FreezeThawAssetDir "$asset.sha256") -Raw).Trim() -split '\s+' | Select-Object -First 1
            } else {
                $headers = @{ 'User-Agent' = 'freeze-thaw-installer' }
                $api = 'https://api.github.com'
                if ($env:FREEZE_THAW_TEST_API_UNREACHABLE -ceq '1') {
                    # Test-only host; never send credentials here.
                    $api = 'https://freeze-thaw-api.invalid'
                } else {
                    $token = if ($env:GITHUB_TOKEN) { $env:GITHUB_TOKEN } else { $env:GH_TOKEN }
                    if ($token) { $headers.Authorization = "Bearer $token" }
                }
                $apiAvailable = $false
                try {
                    $metadata = Invoke-RestMethod -UseBasicParsing -Uri "$api/repos/$repo/releases/$release" -Headers $headers `
                        -MaximumRedirection 0 -TimeoutSec 15 -Verbose:$false -Debug:$false
                    $apiAvailable = $true
                } catch {
                    # No dump of the request or headers; a public sidecar is still available.
                    $metadata = $null
                }
                $tag = if ($apiAvailable) { $metadata.tag_name }
                       elseif ($FreezeThawVersion -ceq 'latest') { Get-LatestReleaseTag }
                       else { $FreezeThawVersion }
                if ($tag -cnotmatch '^v[0-9A-Za-z._-]+\z' -or ($FreezeThawVersion -cne 'latest' -and $tag -cne $FreezeThawVersion)) {
                    throw 'Release metadata did not match the requested tag'
                }
                $matches = @($metadata.assets | Where-Object { $_.name -ceq $asset })
                if ($matches.Count -gt 1) { throw "Duplicate tagged release asset: $asset" }
                $digest = if ($matches.Count -eq 1) { $matches[0].digest }
                $url = "https://github.com/$repo/releases/download/$tag/$asset"
                if ($null -ne $digest -and $digest -cne '') {
                    if ($digest -cnotmatch '^sha256:[0-9a-f]{64}\z') { throw "Invalid release digest for $asset" }
                    $expected = $digest.Substring(7)
                } else {
                    Write-Warning "GitHub API digest unavailable for $asset; using its .sha256 sidecar (weaker integrity check)."
                    $checksum = Join-Path $tmp "$asset.sha256"
                    Invoke-WebRequest -UseBasicParsing -Uri "$url.sha256" -OutFile $checksum
                    $expected = (Get-Content -LiteralPath $checksum -Raw).Trim() -split '\s+' | Select-Object -First 1
                }
                Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $staged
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