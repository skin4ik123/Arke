# Screenshots of Arke's own desktop (arke.exe --desk) on a Windows runner, for the fork's checks:
# the shell's desktop first, then Arke's laid over it (with each way of presenting), then the
# shell's again once Arke's is closed. Also writes the desktop's window tree.
param(
    [string]$Exe = "prostor.exe",
    [string]$Out = "shots"
)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $Out | Out-Null
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class DeskTree {
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr p, EnumProc f, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern IntPtr GetParent(IntPtr h);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
    static string Cls(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
    static string Line(IntPtr h, string indent) {
        RECT r; GetWindowRect(h, out r); uint pid; GetWindowThreadProcessId(h, out pid);
        return indent + Cls(h) + " 0x" + h.ToString("x") + " pid " + pid + (IsWindowVisible(h) ? " visible " : " hidden ")
            + r.L + "," + r.T + " " + (r.R - r.L) + "x" + (r.B - r.T);
    }
    public static string Dump() {
        var sb = new StringBuilder();
        EnumWindows((h, l) => {
            var c = Cls(h);
            if (c == "Progman" || c == "WorkerW") {
                sb.AppendLine(Line(h, ""));
                EnumChildWindows(h, (k, m) => { sb.AppendLine(Line(k, GetParent(k) == h ? "  " : "    ")); return true; }, IntPtr.Zero);
            }
            return true;
        }, IntPtr.Zero);
        return sb.ToString();
    }
}
"@
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class Input {
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, UIntPtr e);
    [DllImport("shell32.dll", CharSet = CharSet.Unicode)] public static extern void SHChangeNotify(int e, uint f, string a, IntPtr b);
    public static void Down() { mouse_event(0x0002, 0, 0, 0, UIntPtr.Zero); }
    public static void Up() { mouse_event(0x0004, 0, 0, 0, UIntPtr.Zero); }
    public static void Click(int x, int y) { SetCursorPos(x, y); System.Threading.Thread.Sleep(120); Down(); Up(); }
    public static void RightClick(int x, int y) {
        SetCursorPos(x, y); System.Threading.Thread.Sleep(120);
        mouse_event(0x0008, 0, 0, 0, UIntPtr.Zero); mouse_event(0x0010, 0, 0, 0, UIntPtr.Zero);
    }
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
    // SHCNE_UPDATEDIR with a path (SHCNF_PATHW): the shell reads the folder again.
    public static void Refresh(string path) { SHChangeNotify(0x1000, 0x0005, path, IntPtr.Zero); }
}
"@
function Shot([string]$name) {
    $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
    $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $Out "$name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    [DeskTree]::Dump() | Set-Content (Join-Path $Out "$name-tree.txt")
}
# The same hand on either desktop: select the first icon and rest on the second, draw a marquee
# over the second and third, then Home and Down twice; a click on empty space ends it.
function Interact([string]$prefix) {
    [Input]::Click(39, 34); Start-Sleep -Milliseconds 400
    [Input]::SetCursorPos(39, 132) | Out-Null; Start-Sleep -Milliseconds 700
    Shot "$prefix-select-hover"
    [Input]::SetCursorPos(250, 120) | Out-Null; Start-Sleep -Milliseconds 150
    [Input]::Down()
    foreach ($step in 1..10) { [Input]::SetCursorPos(250 - 23 * $step, 120 + 21 * $step) | Out-Null; Start-Sleep -Milliseconds 40 }
    Start-Sleep -Milliseconds 300
    Shot "$prefix-marquee"
    [Input]::Up(); Start-Sleep -Milliseconds 400
    [System.Windows.Forms.SendKeys]::SendWait("{HOME}"); Start-Sleep -Milliseconds 200
    [System.Windows.Forms.SendKeys]::SendWait("{DOWN}{DOWN}"); Start-Sleep -Milliseconds 500
    Shot "$prefix-keys"
    [Input]::Click(600, 640); Start-Sleep -Milliseconds 400
    # The item's menu, then the empty space's with View open (the pointer rests on its row).
    [Input]::RightClick(39, 132); Start-Sleep -Milliseconds 1500
    Shot "$prefix-menu-item"
    [System.Windows.Forms.SendKeys]::SendWait("{ESC}"); Start-Sleep -Milliseconds 400
    [Input]::RightClick(400, 260); Start-Sleep -Milliseconds 1200
    [Input]::SetCursorPos(470, 278) | Out-Null; Start-Sleep -Milliseconds 900
    Shot "$prefix-menu-empty"
    [System.Windows.Forms.SendKeys]::SendWait("{ESC}"); Start-Sleep -Milliseconds 200
    [System.Windows.Forms.SendKeys]::SendWait("{ESC}"); Start-Sleep -Milliseconds 400
    # Rename the second item in place.
    [Input]::Click(39, 132); Start-Sleep -Milliseconds 400
    [System.Windows.Forms.SendKeys]::SendWait("{F2}"); Start-Sleep -Milliseconds 700
    Shot "$prefix-rename"
    [System.Windows.Forms.SendKeys]::SendWait("Renamed $prefix{ENTER}"); Start-Sleep -Milliseconds 1800
    Shot "$prefix-renamed"
    [Input]::Click(600, 640); Start-Sleep -Milliseconds 400
    # Drag the second item to empty space (clear of the dialog a runner may show) and let go.
    [Input]::SetCursorPos(39, 132) | Out-Null; Start-Sleep -Milliseconds 200
    [Input]::Down()
    foreach ($step in 1..12) { [Input]::SetCursorPos(39 + 18 * $step, 132 + 9 * $step) | Out-Null; Start-Sleep -Milliseconds 40 }
    Start-Sleep -Milliseconds 300
    Shot "$prefix-dragging"
    [Input]::Up(); Start-Sleep -Milliseconds 1500
    Shot "$prefix-dropped"
    # And back where it was, so the next desktop starts from the same layout.
    [Input]::SetCursorPos(255, 240) | Out-Null; Start-Sleep -Milliseconds 200
    [Input]::Down()
    foreach ($step in 1..12) { [Input]::SetCursorPos(255 - 18 * $step, 240 - 9 * $step) | Out-Null; Start-Sleep -Milliseconds 40 }
    Start-Sleep -Milliseconds 300
    [Input]::Up(); Start-Sleep -Milliseconds 1500
    Shot "$prefix-back"
}
function Run-Desk([string]$name) {
    $p = Start-Process $Exe -ArgumentList "--desk" -PassThru
    Start-Sleep -Seconds 10
    if ($p.HasExited) { "exited with $($p.ExitCode)" | Set-Content (Join-Path $Out "$name-exit.txt") }
    Shot $name
    if (-not $p.HasExited) {
        $proc = Get-Process -Id $p.Id
        "working set $([math]::Round($proc.WorkingSet64 / 1MB)) MB, private $([math]::Round($proc.PrivateMemorySize64 / 1MB)) MB, threads $($proc.Threads.Count)" |
            Set-Content (Join-Path $Out "$name-memory.txt")
    }
    Interact $name
    if (-not $p.HasExited) { Stop-Process $p -Force }
    Start-Sleep -Seconds 3
}

# Things on the desktop: a folder, files with long and short names, a shortcut. In the public
# desktop, which every account's desktop shows (the runner's own Desktop folder may not be the one
# its shell shows).
$desk = [Environment]::GetFolderPath("CommonDesktopDirectory")
New-Item -ItemType Directory -Force (Join-Path $desk "Projects") | Out-Null
Set-Content (Join-Path $desk "Report.txt") "report"
# A type Windows knows (WordPad's, on Server 2022): its extension hidden, its type badge shows.
Set-Content (Join-Path $desk "Notes.rtf") "{\rtf1 notes}"
Set-Content (Join-Path $desk "A rather long file name that wraps onto two lines.docx") ""
$link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $desk "Notepad.lnk"))
$link.TargetPath = "$env:WINDIR\System32\notepad.exe"
$link.Save()
[Input]::Refresh($desk)
[Input]::Refresh([Environment]::GetFolderPath("Desktop"))
(New-Object -ComObject Shell.Application).MinimizeAll()
Start-Sleep -Seconds 4

# The shell takes a moment to show new desktop items.
Start-Sleep -Seconds 4
Shot "1-shell"
Interact "1-shell"
$env:ARKE_DESK_DEBUG = "1"
# Settings of a copy already set up: the resident Prostor the launcher needs leaves the desktop
# and taskbar to the ones this script starts, and doesn't add itself to Windows' startup.
$settingsDir = Join-Path $env:APPDATA "Prostor"
New-Item -ItemType Directory -Force $settingsDir | Out-Null
Set-Content (Join-Path $settingsDir "settings.json") '{"own_desktop": false, "own_taskbar": false, "autostart": false, "onboarding_done": true, "expand_more_options": true}'
Run-Desk "2-arke"
Shot "3-shell-after"

# Arke's taskbar, last (it hides Windows' own until `--restore-taskbar` gives it back): two
# Notepads and a console open, one maximized (it must stop at the bar), then the pointer resting
# on each of the first buttons (an app with two windows lists them), a button's menu, the bar's
# menu; then Windows' taskbar given back.
function Run-Taskbar([string]$name) {
    $apps = @(
        (Start-Process notepad -PassThru),
        (Start-Process notepad -PassThru),
        (Start-Process cmd -PassThru)
    )
    Start-Sleep -Seconds 3
    [Input]::ShowWindow($apps[0].MainWindowHandle, 3) | Out-Null
    $p = Start-Process $Exe -ArgumentList "--desk", "taskbar" -PassThru
    Start-Sleep -Seconds 8
    # An icon added once Arke's notification area is there: it must show on Arke's bar.
    $note = New-Object System.Windows.Forms.NotifyIcon
    $note.Icon = [System.Drawing.SystemIcons]::Information
    $note.Text = "Tray check"
    $note.Visible = $true
    Start-Sleep -Seconds 2
    if ($p.HasExited) { "exited with $($p.ExitCode)" | Set-Content (Join-Path $Out "$name-exit.txt") }
    Shot $name
    if (-not $p.HasExited) {
        $proc = Get-Process -Id $p.Id
        "working set $([math]::Round($proc.WorkingSet64 / 1MB)) MB, private $([math]::Round($proc.PrivateMemorySize64 / 1MB)) MB, threads $($proc.Threads.Count)" |
            Set-Content (Join-Path $Out "$name-memory.txt")
    }
    $screen = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
    $y = $screen.Bottom - 24
    # The first button's middle: the bar's padding, Start, search and the gaps before it.
    $first = 262
    for ($i = 0; $i -lt 5; $i++) {
        [Input]::SetCursorPos($first + 46 * $i, $y) | Out-Null
        Start-Sleep -Milliseconds 900
        Shot "$name-hover-$i"
    }
    [Input]::RightClick($first, $y); Start-Sleep -Milliseconds 700
    Shot "$name-button-menu"
    # The first button is a pinned program without windows: its menu is its name, then "Unpin"
    # (the bottom row, just over the bar). Its shortcut must be gone from the pins after.
    $pins = Join-Path $env:APPDATA "Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar"
    $before = @(Get-ChildItem $pins -Filter *.lnk).Count
    [Input]::Click($first + 60, $screen.Bottom - 71); Start-Sleep -Seconds 2
    $after = @(Get-ChildItem $pins -Filter *.lnk).Count
    "pins before $before, after unpinning the first button $after" | Set-Content (Join-Path $Out "$name-pins.txt")
    Shot "$name-unpinned"
    [Input]::Click($screen.Width / 2, $screen.Height / 2); Start-Sleep -Milliseconds 400
    # Between the buttons and "Side by side": the bar's own empty part.
    [Input]::RightClick(590, $y); Start-Sleep -Milliseconds 700
    Shot "$name-bar-menu"
    [Input]::Click($screen.Width / 2, $screen.Height / 2); Start-Sleep -Milliseconds 400
    # The launcher: the resident Arke shows it when Start is clicked; then a search typed.
    $resident = Start-Process $Exe -ArgumentList "--background" -PassThru
    Start-Sleep -Seconds 6
    [Input]::Click(30, $y); Start-Sleep -Seconds 3
    Shot "$name-launcher"
    [System.Windows.Forms.SendKeys]::SendWait("note"); Start-Sleep -Seconds 2
    Shot "$name-launcher-search"
    [System.Windows.Forms.SendKeys]::SendWait("{ESC}{ESC}"); Start-Sleep -Milliseconds 600
    [System.Windows.Forms.SendKeys]::SendWait("2+2*2"); Start-Sleep -Milliseconds 800
    [Input]::Click(30, $y); Start-Sleep -Seconds 2
    [System.Windows.Forms.SendKeys]::SendWait("12,5*4"); Start-Sleep -Seconds 1
    Shot "$name-launcher-calc"
    [System.Windows.Forms.SendKeys]::SendWait("{ESC}{ESC}"); Start-Sleep -Milliseconds 600
    if (-not $resident.HasExited) { Stop-Process $resident -Force }
    if (-not $p.HasExited) { Stop-Process $p -Force }
    Start-Sleep -Seconds 2
    Start-Process $Exe -ArgumentList "--restore-taskbar" -Wait
    Start-Sleep -Seconds 2
    Shot "$name-restored"
    $note.Visible = $false
    $note.Dispose()
    $apps | ForEach-Object { if (-not $_.HasExited) { Stop-Process $_ -Force } }
}
Run-Taskbar "4-taskbar"

# A file window: the folder with the desktop's things, a file's context menu (Shift+F10), with
# Windows' and other programs' items in it.
function Run-Explorer([string]$name) {
    $p = Start-Process $Exe -ArgumentList "`"$desk`"" -PassThru
    Start-Sleep -Seconds 10
    Shot $name
    [System.Windows.Forms.SendKeys]::SendWait("{HOME}"); Start-Sleep -Milliseconds 600
    [System.Windows.Forms.SendKeys]::SendWait("+{F10}"); Start-Sleep -Seconds 3
    Shot "$name-menu"
    [System.Windows.Forms.SendKeys]::SendWait("{ESC}"); Start-Sleep -Milliseconds 400
    if ($p -and -not $p.HasExited) { Stop-Process $p -Force }
    Get-Process prostor -ErrorAction SilentlyContinue | Stop-Process -Force
}
Run-Explorer "5-explorer"

# The whole shell as a set-up copy runs it: the desktop and the taskbar in one process.
function Run-Shell([string]$name) {
    $p = Start-Process $Exe -ArgumentList "--desk", "desktop", "taskbar" -PassThru
    Start-Sleep -Seconds 12
    Shot $name
    if (-not $p.HasExited) {
        $proc = Get-Process -Id $p.Id
        "working set $([math]::Round($proc.WorkingSet64 / 1MB)) MB, private $([math]::Round($proc.PrivateMemorySize64 / 1MB)) MB, threads $($proc.Threads.Count)" |
            Set-Content (Join-Path $Out "$name-memory.txt")
        Stop-Process $p -Force
    }
    Start-Sleep -Seconds 2
    Start-Process $Exe -ArgumentList "--restore-taskbar" -Wait
}
Run-Shell "6-prostor"

# Prostor ending without quitting (a crash, Task Manager): the taskbar's process, started for a
# stand-in host, must put Windows' taskbar back by itself and end. The host is killed outright.
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class NativeBar {
    delegate bool EnumProc(IntPtr hwnd, IntPtr lParam);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern IntPtr GetProp(IntPtr h, string s);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("shell32.dll")] static extern UIntPtr SHAppBarMessage(uint m, ref APPBARDATA d);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int L, T, R, B; }
    [StructLayout(LayoutKind.Sequential)] struct APPBARDATA { public uint cbSize; public IntPtr hWnd; public uint uCallbackMessage; public uint uEdge; public RECT rc; public IntPtr lParam; }
    static IntPtr Find() {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            var s = new StringBuilder(64); GetClassName(h, s, 64);
            if (s.ToString() == "Shell_TrayWnd" && GetProp(h, "ArkeTaskbarTray") == IntPtr.Zero) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static string State() {
        var h = Find();
        var d = new APPBARDATA(); d.cbSize = (uint)Marshal.SizeOf(typeof(APPBARDATA)); d.hWnd = h;
        var state = (uint)SHAppBarMessage(4, ref d);
        return "visible=" + IsWindowVisible(h) + " autohide=" + ((state & 1) != 0);
    }
}
"@
function Run-HostEnd([string]$name) {
    $report = Join-Path $Out "$name.txt"
    "at start: $([NativeBar]::State())" | Set-Content $report
    $host_ = Start-Process powershell -ArgumentList "-NoProfile", "-Command", "Start-Sleep 600" -WindowStyle Hidden -PassThru
    $desk = Start-Process $Exe -ArgumentList "--desk", "taskbar", "host=$($host_.Id)" -PassThru
    Start-Sleep -Seconds 12
    "with Prostor's taskbar: $([NativeBar]::State())" | Add-Content $report
    Stop-Process $host_ -Force
    Start-Sleep -Seconds 5
    "after the host was killed: $([NativeBar]::State()) desk-ended=$($desk.HasExited)" | Add-Content $report
    Shot $name
    if (-not $desk.HasExited) { Stop-Process $desk -Force }
    Start-Process $Exe -ArgumentList "--restore-taskbar" -Wait
}
Run-HostEnd "7-host-end"
