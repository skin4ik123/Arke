# Screenshots of Arke's own desktop (arke.exe --desk) on a Windows runner, for the fork's checks:
# the shell's desktop first, then Arke's laid over it (with each way of presenting), then the
# shell's again once Arke's is closed. Also writes the desktop's window tree.
param(
    [string]$Exe = "arke.exe",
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
function Shot([string]$name) {
    $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
    $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $Out "$name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
    [DeskTree]::Dump() | Set-Content (Join-Path $Out "$name-tree.txt")
}
function Run-Desk([string]$name) {
    $p = Start-Process $Exe -ArgumentList "--desk" -PassThru
    Start-Sleep -Seconds 10
    if ($p.HasExited) { "exited with $($p.ExitCode)" | Set-Content (Join-Path $Out "$name-exit.txt") }
    Shot $name
    if (-not $p.HasExited) { Stop-Process $p -Force }
    Start-Sleep -Seconds 3
}

# Things on the desktop: a folder, files with long and short names, a shortcut. In the public
# desktop, which every account's desktop shows (the runner's own Desktop folder may not be the one
# its shell shows).
$desk = [Environment]::GetFolderPath("CommonDesktopDirectory")
New-Item -ItemType Directory -Force (Join-Path $desk "Projects") | Out-Null
Set-Content (Join-Path $desk "Report.txt") "report"
Set-Content (Join-Path $desk "A rather long file name that wraps onto two lines.docx") ""
$link = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path $desk "Notepad.lnk"))
$link.TargetPath = "$env:WINDIR\System32\notepad.exe"
$link.Save()
(New-Object -ComObject Shell.Application).MinimizeAll()
Start-Sleep -Seconds 4

# The shell takes a moment to show new desktop items.
Start-Sleep -Seconds 4
Shot "1-shell"
$env:ARKE_DESK_DEBUG = "1"
Run-Desk "2-arke"
Shot "3-shell-after"
