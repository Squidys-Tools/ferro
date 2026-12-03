param([int]$ProcId, [string]$Out, [string]$Click = "", [string]$Type = "", [string]$Move = "", [int]$Wheel = 0)
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class W {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  public struct RECT { public int L, T, R, B; }
}
"@
$h = (Get-Process -Id $ProcId).MainWindowHandle
if ($Click -ne "") {
  $xy = $Click.Split(","); $l = [IntPtr](([int]$xy[1] -shl 16) -bor [int]$xy[0])
  [W]::SendMessageW($h, 0x200, [IntPtr]0, $l) | Out-Null
  [W]::SendMessageW($h, 0x201, [IntPtr]1, $l) | Out-Null
  [W]::SendMessageW($h, 0x202, [IntPtr]0, $l) | Out-Null
  Start-Sleep -Milliseconds 300
}
if ($Move -ne "") {
  $xy = $Move.Split(","); $l = [IntPtr](([int]$xy[1] -shl 16) -bor [int]$xy[0])
  [W]::SendMessageW($h, 0x200, [IntPtr]0, $l) | Out-Null
}
if ($Wheel -ne 0) {
  # Notches; negative scrolls down.
  [W]::SendMessageW($h, 0x20A, [IntPtr](([int](120 * $Wheel)) -shl 16), [IntPtr]0) | Out-Null
  Start-Sleep -Milliseconds 200
}
foreach ($ch in $Type.ToCharArray()) { [W]::SendMessageW($h, 0x102, [IntPtr][int]$ch, [IntPtr]0) | Out-Null }
if ($Type -ne "") { Start-Sleep -Milliseconds 200 }
if ($Out -ne "") {
  $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
  $bmp = New-Object System.Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $hdc = $g.GetHdc(); [W]::PrintWindow($h, $hdc, 2) | Out-Null; $g.ReleaseHdc($hdc)
  $bmp.Save($Out)
}
