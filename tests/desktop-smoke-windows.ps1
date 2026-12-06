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
    public static extern int GetWindowTextW(IntPtr hWnd, StringBuilder text, int maxCount);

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
    $text = [Text.StringBuilder]::new(2048)
    [void][FreezeThawDesktopSmoke]::GetWindowTextW($Handle, $text, $text.Capacity)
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

function Invoke-FreezeThaw {
    param([string]$LogName, [string[]]$Arguments)
    $log = Join-Path $logs $LogName
    Write-Host "> $Binary $($Arguments -join ' ')"
    $output = @(& $Binary @Arguments 2>&1)
    $exitCode = $LASTEXITCODE
    $text = ($output | Out-String).TrimEnd()
    [IO.File]::WriteAllText($log, $text + [Environment]::NewLine)
    if ($text) { Write-Host $text }
    if ($exitCode -ne 0) { throw "freeze-thaw exited $exitCode; see $log" }
    $text
}

$started = @()
$initial = @()
$restored = @()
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
    foreach ($want in $expected) {
        $row = @($preview.windows | Where-Object { $_.title -ceq $want.Title })
        if ($row.Count -ne 1 -or $row[0].action -cne 'already_open') {
            throw "Expected one already_open dry-run row for '$($want.Title)'"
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
}
