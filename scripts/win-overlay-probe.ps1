# Prints what Windows sees of the top-level window titled <Title> (the recorder-gpui overlays). Run it in the desktop
# session: powershell -ExecutionPolicy Bypass -File win-overlay-probe.ps1 Recording
param([Parameter(Mandatory = $true)][string]$Title)
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class P {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
  [DllImport("user32.dll")] public static extern IntPtr GetWindowLongPtr(IntPtr h, int i);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool GetWindowDisplayAffinity(IntPtr h, out uint a);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
  [DllImport("user32.dll")] public static extern IntPtr GetWindowDpiAwarenessContext(IntPtr h);
  [DllImport("user32.dll")] public static extern int GetAwarenessFromDpiAwarenessContext(IntPtr c);
}
'@
[void][P]::SetThreadDpiAwarenessContext([IntPtr](-4))  # physical pixels
$h = [P]::FindWindow($null, $Title)
if ($h -eq [IntPtr]::Zero) { Write-Output "no window titled '$Title'"; exit 1 }
$w = New-Object P+RECT; $c = New-Object P+RECT; $o = New-Object P+POINT; $a = [uint32]0
[void][P]::GetWindowRect($h, [ref]$w); [void][P]::GetClientRect($h, [ref]$c); [void][P]::ClientToScreen($h, [ref]$o)
[void][P]::GetWindowDisplayAffinity($h, [ref]$a)
'hwnd={0}' -f $h
'style=0x{0:x8} exstyle=0x{1:x8}' -f ([P]::GetWindowLongPtr($h, -16).ToInt64() -band 0xffffffffL), ([P]::GetWindowLongPtr($h, -20).ToInt64() -band 0xffffffffL)
'window={0},{1} {2}x{3} client={4},{5} {6}x{7}' -f $w.L, $w.T, ($w.R - $w.L), ($w.B - $w.T), $o.X, $o.Y, $c.R, $c.B
'affinity=0x{0:x2} visible={1} foreground={2} dpi-awareness={3}' -f $a, [P]::IsWindowVisible($h), [P]::GetForegroundWindow(), [P]::GetAwarenessFromDpiAwarenessContext([P]::GetWindowDpiAwarenessContext($h))
