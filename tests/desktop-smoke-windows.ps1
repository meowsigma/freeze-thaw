# GitHub-hosted Windows runner only. Operates only on uniquely named Notepad
# windows it starts and a state root under RUNNER_TEMP.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Binary,
    [Parameter(Mandatory = $true)][string]$WorkRoot
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
if (!(Test-Path -LiteralPath $Binary -PathType Leaf)) { throw "Missing binary: $Binary" }
$Binary = (Resolve-Path -LiteralPath $Binary).Path
$WorkRoot = [IO.Path]::GetFullPath($WorkRoot)
$logs = Join-Path $WorkRoot 'logs'
$state = Join-Path $WorkRoot 'state with spaces Ω'
$documents = Join-Path $WorkRoot 'documents with spaces Ω'
New-Item -ItemType Directory -Force -Path $logs, $state, $documents | Out-Null
# The CLI emits JSON as UTF-8. Decode redirected output with an exception
# fallback so a malformed product byte stream fails the smoke test instead of
# silently changing a title used by a strict assertion.
$utf8 = [Text.UTF8Encoding]::new($false, $true)
$previousConsoleOutputEncoding = [Console]::OutputEncoding
$previousOutputEncoding = $OutputEncoding
[Console]::OutputEncoding = $utf8
$OutputEncoding = $utf8

Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;

public static class FreezeThawDesktopSmoke {
    [StructLayout(LayoutKind.Sequential)]
    public struct RECT {
        public int Left;
        public int Top;
        public int Right;
        public int Bottom;
    }

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern IntPtr SendMessageTimeoutW(
        IntPtr hWnd,
        uint message,
        UIntPtr wParam,
        StringBuilder lParam,
        uint flags,
        uint timeout,
        out IntPtr result);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool IsHungAppWindow(IntPtr hWnd);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool IsWindow(IntPtr hWnd);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool ShowWindow(IntPtr hWnd, int command);

    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool SetWindowPos(
        IntPtr hWnd,
        IntPtr hWndInsertAfter,
        int x,
        int y,
        int cx,
        int cy,
        uint flags);

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    public static extern bool PostMessageW(IntPtr hWnd, uint message, IntPtr wParam, IntPtr lParam);
}
'@

function Get-WindowTitle {
    param([IntPtr]$Handle)
    if ([FreezeThawDesktopSmoke]::IsHungAppWindow($Handle)) { return '' }
    $text = [Text.StringBuilder]::new(2048)
    $result = [IntPtr]::Zero
    # SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT. A runner-owned or
    # elevated window cannot make test discovery wait on its UI thread.
    $status = [FreezeThawDesktopSmoke]::SendMessageTimeoutW(
        $Handle,
        [uint32]0x000D,
        [UIntPtr]$text.Capacity,
        $text,
        [uint32]0x0023,
        [uint32]250,
        [ref]$result
    )
    if ($status -eq [IntPtr]::Zero) { return '' }
    $text.ToString()
}

function Get-WindowRect {
    param([IntPtr]$Handle)
    $rect = [FreezeThawDesktopSmoke+RECT]::new()
    if (![FreezeThawDesktopSmoke]::GetWindowRect($Handle, [ref]$rect)) {
        $errorCode = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
        throw "GetWindowRect failed for HWND $Handle (Win32 error $errorCode)"
    }
    [pscustomobject]@{
        Left = [int]$rect.Left
        Top = [int]$rect.Top
        Width = [int]($rect.Right - $rect.Left)
        Height = [int]($rect.Bottom - $rect.Top)
    }
}

function Get-WindowForProcess {
    param([Diagnostics.Process]$Process)
    $Process.Refresh()
    $handle = $Process.MainWindowHandle
    if ($handle.ToInt64() -eq 0 -or ![FreezeThawDesktopSmoke]::IsWindow($handle)) { return $null }
    $title = Get-WindowTitle $handle
    if ([string]::IsNullOrWhiteSpace($title)) { return $null }
    [pscustomobject]@{
        Handle = $handle
        ProcessId = $Process.Id
        Title = $title
        Rect = Get-WindowRect $handle
    }
}

function Wait-WindowForProcess {
    param(
        [Diagnostics.Process]$Process,
        [string]$TitleNeedle,
        [int]$TimeoutSeconds = 20
    )
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    do {
        if ($Process.HasExited) {
            throw "Notepad process $($Process.Id) exited before it created a window for $TitleNeedle"
        }
        $window = Get-WindowForProcess $Process
        if ($null -ne $window -and $window.Title -like "*$TitleNeedle*") { return $window }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Notepad process $($Process.Id) did not create a separate visible window titled like $TitleNeedle. This runner cannot exercise the required two-window desktop path."
}

function Find-ExactWindow {
    param([string]$Title)
    $matches = @()
    foreach ($process in @(Get-Process)) {
        try {
            $window = Get-WindowForProcess $process
            if ($null -ne $window -and $window.Title -ceq $Title) { $matches += $window }
        } catch {
            # A process can exit while its properties are queried.
        }
    }
    if ($matches.Count -gt 1) { throw "Ambiguous live title after thaw: $Title" }
    if ($matches.Count -eq 1) { return $matches[0] }
    return $null
}

function Wait-ExactWindow {
    param([string]$Title, [int]$TimeoutSeconds = 20)
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    do {
        $window = Find-ExactWindow $Title
        if ($null -ne $window) { return $window }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "No visible restored window has the saved title: $Title"
}

function Test-RectNear {
    param($Expected, $Actual, [int]$Tolerance = 32)
    [Math]::Abs([int]$Expected.Left - [int]$Actual.Left) -le $Tolerance -and
        [Math]::Abs([int]$Expected.Top - [int]$Actual.Top) -le $Tolerance -and
        [Math]::Abs([int]$Expected.Width - [int]$Actual.Width) -le $Tolerance -and
        [Math]::Abs([int]$Expected.Height - [int]$Actual.Height) -le $Tolerance
}

function Get-PreviewTitle {
    param([string]$Title)
    # DesktopPlan::preview redacts/normalizes display titles and retains the
    # first 64 Unicode scalar values. These test names contain only BMP code
    # points and no URLs, so the whitespace-normalized title below is the exact
    # public JSON projection; compare it together with class and geometry, not with the private full
    # snapshot title.
    $normalized = (([regex]::Matches($Title, '\S+') | ForEach-Object Value) -join ' ')
    $normalized.Substring(0, [Math]::Min(64, $normalized.Length))
}

function Wait-RectNear {
    param($Expected, [IntPtr]$Handle, [int]$TimeoutSeconds = 10)
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    do {
        $actual = Get-WindowRect $Handle
        if (Test-RectNear $Expected $actual) { return $actual }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Window $Handle did not reach the expected rectangle: expected $($Expected | ConvertTo-Json -Compress), actual $($actual | ConvertTo-Json -Compress)"
}

function Set-WindowRect {
    param([IntPtr]$Handle, [int]$Left, [int]$Top, [int]$Width, [int]$Height)
    # SW_RESTORE converts a remembered maximized/minimized Notepad window to a
    # normal top-level window before the exact-rectangle assertion.
    [void][FreezeThawDesktopSmoke]::ShowWindow($Handle, 9)
    $flags = [uint32](0x0004 -bor 0x0010) # SWP_NOZORDER | SWP_NOACTIVATE
    if (![FreezeThawDesktopSmoke]::SetWindowPos($Handle, [IntPtr]::Zero, $Left, $Top, $Width, $Height, $flags)) {
        $errorCode = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
        throw "SetWindowPos failed for HWND $Handle (Win32 error $errorCode)"
    }
}

function Close-ExactWindow {
    param($Window)
    if ($null -eq $Window -or ![FreezeThawDesktopSmoke]::IsWindow($Window.Handle)) { return }
    if ((Get-WindowTitle $Window.Handle) -cne $Window.Title) {
        Write-Host "Refusing to close reused HWND $($Window.Handle): title changed from '$($Window.Title)'"
        return
    }
    [void][FreezeThawDesktopSmoke]::PostMessageW($Window.Handle, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero) # WM_CLOSE
}

function Write-FreezeThawTimeoutDiagnostics {
    param(
        [string]$Path,
        [int]$ProcessId,
        [DateTime]$StartedAt,
        [string[]]$Arguments,
        [int]$TimeoutSeconds
    )
    $lines = @(
        "freeze-thaw timeout after $TimeoutSeconds seconds",
        "pid: $ProcessId",
        "started_utc: $($StartedAt.ToString('o'))",
        "arguments: $($Arguments -join ' ')"
    )
    try {
        $child = Get-Process -Id $ProcessId -ErrorAction Stop
        $lines += 'exact child process:'
        $lines += ($child | Select-Object Id, ProcessName, StartTime, Responding, CPU, Path | Format-List | Out-String).TrimEnd()
        $lines += 'exact child command line:'
        $lines += (Get-CimInstance Win32_Process -Filter "ProcessId = $ProcessId" -ErrorAction Stop |
            Select-Object ProcessId, ParentProcessId, CommandLine | Format-List | Out-String).TrimEnd()
    } catch {
        $lines += "exact child process was unavailable while collecting diagnostics: $($_.Exception.Message)"
    }
    try {
        $stateFiles = Get-ChildItem -LiteralPath $state -Recurse -File -ErrorAction Stop |
            Select-Object FullName, Length, LastWriteTimeUtc | Format-Table -AutoSize | Out-String
        $lines += 'state files at timeout:'
        $lines += $stateFiles.TrimEnd()
    } catch {
        $lines += "could not list state files: $($_.Exception.Message)"
    }
    [IO.File]::WriteAllText($Path, (($lines -join [Environment]::NewLine) + [Environment]::NewLine))
}

function Invoke-FreezeThaw {
    param(
        [string]$LogName,
        [string[]]$Arguments,
        [int]$TimeoutSeconds = 120
    )
    $log = Join-Path $logs $LogName
    $diagnostics = "$log.timeout-diagnostics.txt"
    Write-Host "> $Binary $($Arguments -join ' ')"
    $startInfo = [Diagnostics.ProcessStartInfo]::new()
    $startInfo.FileName = $Binary
    $startInfo.UseShellExecute = $false
    $startInfo.CreateNoWindow = $true
    $startInfo.RedirectStandardOutput = $true
    $startInfo.RedirectStandardError = $true
    # This is independent of the runner's OEM console code page. The strict
    # decoder is also an assertion that freeze-thaw's JSON is valid UTF-8.
    $startInfo.StandardOutputEncoding = $utf8
    $startInfo.StandardErrorEncoding = $utf8
    foreach ($argument in $Arguments) {
        # ArgumentList preserves whitespace and Unicode without re-parsing a
        # hand-built command line. The smoke job runs under PowerShell 7.
        [void]$startInfo.ArgumentList.Add($argument)
    }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $startInfo
    $processId = $null
    $startedAt = $null
    $timedOut = $false
    $streamLeak = $false
    $stdout = ''
    $stderr = ''
    $exitCode = $null
    try {
        if (!$process.Start()) { throw 'Could not start freeze-thaw' }
        $processId = $process.Id
        $startedAt = $process.StartTime.ToUniversalTime()
        $stdoutTask = $process.StandardOutput.ReadToEndAsync()
        $stderrTask = $process.StandardError.ReadToEndAsync()
        if (!$process.WaitForExit($TimeoutSeconds * 1000)) {
            $timedOut = $true
            Write-FreezeThawTimeoutDiagnostics -Path $diagnostics -ProcessId $processId -StartedAt $startedAt -Arguments $Arguments -TimeoutSeconds $TimeoutSeconds
            try {
                $child = Get-Process -Id $processId -ErrorAction Stop
                if ($child.StartTime.ToUniversalTime().Ticks -eq $startedAt.Ticks) {
                    # This is the exact CLI PID started above; never terminate a
                    # process by image name or a process tree.
                    $child.Kill()
                    if (!$child.WaitForExit(10000)) {
                        Add-Content -LiteralPath $diagnostics -Value 'Exact child did not exit within 10 seconds after Kill().'
                    }
                } else {
                    Add-Content -LiteralPath $diagnostics -Value 'Refused to terminate PID: its start time no longer matches the child started by this smoke test.'
                }
            } catch {
                Add-Content -LiteralPath $diagnostics -Value "Exact child termination was unavailable: $($_.Exception.Message)"
            }
        }
        # Do not call the unbounded WaitForExit() overload here. A GUI child
        # that inherited stdout/stderr could keep those pipes open after the
        # CLI exited. Wait for both stream readers together under one bound.
        $streamsClosed = [System.Threading.Tasks.Task]::WaitAll(
            [System.Threading.Tasks.Task[]]@($stdoutTask, $stderrTask),
            10000
        )
        if ($streamsClosed) {
            $stdout = $stdoutTask.GetAwaiter().GetResult()
            $stderr = $stderrTask.GetAwaiter().GetResult()
        } else {
            $streamLeak = $true
            $stdout = if ($stdoutTask.IsCompleted) {
                $stdoutTask.GetAwaiter().GetResult()
            } else {
                '[stdout remained open for 10 seconds after the CLI exit/timeout check]'
            }
            $stderr = if ($stderrTask.IsCompleted) {
                $stderrTask.GetAwaiter().GetResult()
            } else {
                '[stderr remained open for 10 seconds after the CLI exit/timeout check]'
            }
        }
        if ($process.HasExited) {
            $exitCode = $process.ExitCode
        } else {
            $exitCode = 'timed out while still running'
        }
    } finally {
        $process.Dispose()
    }
    $record = @(
        "command: $Binary $($Arguments -join ' ')",
        "exit_code: $exitCode",
        '--- stdout ---',
        $stdout.TrimEnd(),
        '--- stderr ---',
        $stderr.TrimEnd()
    ) -join [Environment]::NewLine
    [IO.File]::WriteAllText($log, $record + [Environment]::NewLine, $utf8)
    if ($stdout) { Write-Host $stdout.TrimEnd() }
    if ($stderr) { Write-Host $stderr.TrimEnd() }
    if ($timedOut) {
        throw "freeze-thaw exceeded the $TimeoutSeconds second timeout; only child PID $processId was targeted for termination. See $log and $diagnostics"
    }
    if ($streamLeak) {
        throw "freeze-thaw exited $exitCode but stdout or stderr stayed open for 10 seconds; a launched child inherited the CLI pipe. See $log"
    }
    if ($exitCode -ne 0) { throw "freeze-thaw exited $exitCode; see $log" }
    $stdout.TrimEnd()
}

$started = @()
$initial = @()
$restored = @()
$hadRestoreTrace = Test-Path Env:FREEZE_THAW_TRACE_RESTORE
$previousRestoreTrace = $env:FREEZE_THAW_TRACE_RESTORE
$env:FREEZE_THAW_TRACE_RESTORE = '1'
try {
    $token = "freeze-thaw-desktop-smoke-$([Guid]::NewGuid().ToString('N'))"
    $positions = @(
        [pscustomobject]@{ Left = 80; Top = 80; Width = 330; Height = 240 },
        [pscustomobject]@{ Left = 470; Top = 150; Width = 360; Height = 260 }
    )
    $notepad = Join-Path $env:WINDIR 'System32\notepad.exe'
    if (!(Test-Path -LiteralPath $notepad -PathType Leaf)) { throw "Notepad was not found at $notepad" }

    for ($i = 0; $i -lt $positions.Count; $i++) {
        $label = "$token-$i"
        $document = Join-Path $documents "$label-Ω.txt"
        [IO.File]::WriteAllText($document, "Freeze & Thaw desktop smoke $label`n", [Text.UTF8Encoding]::new($false))
        $process = Start-Process -FilePath $notepad -ArgumentList ('"{0}"' -f $document) -PassThru
        try { [void]$process.WaitForInputIdle(10000) } catch {}
        $started += [pscustomobject]@{ Id = $process.Id; StartTime = $process.StartTime }
        $window = Wait-WindowForProcess $process $label
        $target = $positions[$i]
        Set-WindowRect $window.Handle $target.Left $target.Top $target.Width $target.Height
        $window.Rect = Wait-RectNear $target $window.Handle
        $initial += $window
        Write-Host "seeded '$($window.Title)' at $($window.Rect | ConvertTo-Json -Compress)"
    }

    [void](Invoke-FreezeThaw 'windows-freeze.log' @('--state-dir', $state, 'freeze', '--name', 'desktop-smoke'))
    $snapshotFiles = @(Get-ChildItem -LiteralPath (Join-Path $state 'freezes') -Filter '*.json' | Sort-Object LastWriteTimeUtc)
    if ($snapshotFiles.Count -ne 1) { throw "Expected one frozen snapshot, found $($snapshotFiles.Count)" }
    $snapshotPath = $snapshotFiles[0].FullName
    $snapshot = Get-Content -LiteralPath $snapshotPath -Raw | ConvertFrom-Json
    $comServerRows = @()
    foreach ($candidate in @($snapshot.windows)) {
        foreach ($argument in @($candidate.cmd | Select-Object -Skip 1)) {
            if ([string]$argument -match '^(?i)(?:--?|/)(?:embedding|servername|automation|comserver|regserver)(?:=.*)?$') {
                $comServerRows += "title='$($candidate.title)' command='$([string]::Join(' ', @($candidate.cmd)))'"
            }
        }
    }
    if ($comServerRows.Count -ne 0) {
        throw "Freeze captured one or more COM-server windows that must be skipped: $($comServerRows -join '; ')"
    }
    $saved = @($snapshot.windows | Where-Object { $_.title -like "*$token*" })
    if ($saved.Count -ne 2) {
        Get-Content -LiteralPath $snapshotPath -Raw | Write-Host
        throw "Expected two uniquely labelled Notepad windows in $snapshotPath, found $($saved.Count)"
    }
    $expected = @()
    foreach ($window in $saved) {
        if ([IO.Path]::GetFileName([string]$window.class) -ine 'notepad.exe') {
            throw "Saved smoke window has unexpected class '$($window.class)'"
        }
        $savedCommand = [string]::Join("`n", @($window.cmd))
        if ($savedCommand -notlike "*$token*Ω.txt*") {
            throw "Saved Notepad command did not retain the Unicode, space-containing document path: $savedCommand"
        }
        $expected += [pscustomobject]@{
            Title = [string]$window.title
            PreviewTitle = Get-PreviewTitle ([string]$window.title)
            Class = [string]$window.class
            Left = [int]$window.at[0]
            Top = [int]$window.at[1]
            Width = [int]$window.size[0]
            Height = [int]$window.size[1]
        }
    }
    Write-Host "saved expected rectangles: $($expected | ConvertTo-Json -Compress)"

    foreach ($window in $initial) { Close-ExactWindow $window }
    foreach ($window in $initial) {
        $deadline = [DateTime]::UtcNow.AddSeconds(10)
        while ([FreezeThawDesktopSmoke]::IsWindow($window.Handle) -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 100
        }
        if ([FreezeThawDesktopSmoke]::IsWindow($window.Handle)) {
            throw "Seed window '$($window.Title)' did not close before thaw"
        }
    }

    [void](Invoke-FreezeThaw 'windows-thaw.log' @('--state-dir', $state, 'thaw'))
    foreach ($want in $expected) {
        $window = Wait-ExactWindow $want.Title
        $actual = Get-WindowRect $window.Handle
        if (!(Test-RectNear $want $actual)) {
            throw "Restored '$($want.Title)' has wrong rectangle: expected $($want | ConvertTo-Json -Compress), actual $($actual | ConvertTo-Json -Compress)"
        }
        $window.Rect = $actual
        $restored += $window
        Write-Host "restored '$($window.Title)' at $($actual | ConvertTo-Json -Compress)"
    }

    $previewText = Invoke-FreezeThaw 'windows-dry-run.json' @('--state-dir', $state, 'thaw', '--dry-run', '--json')
    if ($previewText -notmatch '"action"\s*:\s*"already_open"') {
        throw 'thaw --dry-run did not print an already_open action'
    }
    $preview = $previewText | ConvertFrom-Json
    if (@($preview.windows).Count -ne $expected.Count) {
        throw "Expected $($expected.Count) dry-run rows, found $(@($preview.windows).Count)"
    }
    foreach ($want in $expected) {
        $row = @($preview.windows | Where-Object {
            $_.action -ceq 'already_open' -and
            $_.title -ceq $want.PreviewTitle -and
            $_.class -ceq $want.Class -and
            [int]$_.at[0] -eq $want.Left -and
            [int]$_.at[1] -eq $want.Top -and
            [int]$_.size[0] -eq $want.Width -and
            [int]$_.size[1] -eq $want.Height
        })
        if ($row.Count -ne 1) {
            throw "Expected one already_open dry-run row matching the preview title, class, and saved geometry for '$($want.Title)'"
        }
    }
    [IO.File]::WriteAllText((Join-Path $logs 'windows-result.txt'), "PASS: two Notepad windows froze, thawed, and reported already_open.`n")
    Write-Host 'PASS: Windows desktop smoke completed.'
} finally {
    foreach ($window in $restored) { Close-ExactWindow $window }
    foreach ($window in $initial) { Close-ExactWindow $window }
    Start-Sleep -Milliseconds 500
    foreach ($startedProcess in $started) {
        try {
            $current = Get-Process -Id $startedProcess.Id -ErrorAction Stop
            if ($current.StartTime -eq $startedProcess.StartTime -and !$current.HasExited) {
                # Only an exact PID that this script started and revalidated by start time is signalled.
                Stop-Process -Id $current.Id -Force -ErrorAction Stop
            }
        } catch {
            # The normal WM_CLOSE path has already exited the process.
        }
    }
    if ($hadRestoreTrace) {
        $env:FREEZE_THAW_TRACE_RESTORE = $previousRestoreTrace
    } else {
        Remove-Item Env:FREEZE_THAW_TRACE_RESTORE -ErrorAction SilentlyContinue
    }
    [Console]::OutputEncoding = $previousConsoleOutputEncoding
    $OutputEncoding = $previousOutputEncoding
}
