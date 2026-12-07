# Drives ferro-ui.exe for verification: an isolated data dir per run, synthetic input and screenshots.
#
#   verify.ps1 launch [-Run <id>] [-Demo|-Seed]  build must already exist; starts the UI on .verify/<id>/data
#                                                -Demo: offline demo root (`ferro demo`); -Seed: real network, 1 account + 1 instance
#   verify.ps1 doctor  -Run <id>                 is this run's UI alive, ours, current and drivable?
#   verify.ps1 act     -Run <id> [-Click x,y] [-DoubleClick x,y] [-Move x,y] [-Wheel n] [-Type text] [-Key key] [-DropFiles files] [-Shot name] [-Wait ms]
#                      keys: Enter Escape Backspace Tab Shift+Tab Left Right Up Down Space F5 CtrlAltA, or Ctrl+<key> (Ctrl+F, Ctrl+1, ...)
#   verify.ps1 cli     -Run <id> -- <ferro args>  runs ferro.exe --root <run data>
#   verify.ps1 stop    -Run <id> [-Purge]        kills only this run's PID; -Purge also deletes data/ (evidence/ stays)
#
# Coordinates are logical client pixels (96 DPI, no window frame). Screenshots are saved at logical size, so a
# pixel you read off a screenshot is the coordinate you click.
param(
  [Parameter(Position = 0, Mandatory)] [ValidateSet("launch", "doctor", "act", "ui", "cli", "stop")] [string]$Command,
  [string]$Run = "",
  [switch]$Seed, [switch]$Demo,
  [object]$Click = "", [object]$DoubleClick = "", [object]$Move = "", [int]$Wheel = 0,
  [string]$Type = "", [string]$Key = "", [string[]]$DropFiles = @(),
  [string]$Shot = "", [int]$Wait = 400, [int]$Repeat = 1,
  [switch]$Purge,
  [Parameter(ValueFromRemainingArguments)] [string[]]$Rest
)
$ErrorActionPreference = "Stop"
# `-Click 120,474` arrives as an array, `-Click "120,474"` as a string; accept both.
$Click, $DoubleClick, $Move = @($Click, $DoubleClick, $Move) | ForEach-Object { ($_ -join ",") }
$repo = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$ui = Join-Path $repo "target\release\ferro-ui.exe"
$cliExe = Join-Path $repo "target\release\ferro.exe"
$runs = Join-Path $repo ".verify"

Add-Type -AssemblyName System.Drawing
if (-not ("FerroVerify.W" -as [type])) {
  Add-Type @"
using System; using System.Runtime.InteropServices;
namespace FerroVerify {
public class W {
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern IntPtr SendMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern void keybd_event(byte bVk, byte bScan, uint dwFlags, UIntPtr dwExtraInfo);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsHungAppWindow(IntPtr h);
  public struct RECT { public int L, T, R, B; }
  public struct POINT { public int X, Y; }
}}
"@
}
$W = [FerroVerify.W]

function Get-RunDir([string]$id) {
  if ($id -eq "") { throw "pass -Run <id> (printed by 'launch')" }
  $dir = Join-Path $runs $id
  if (-not (Test-Path $dir)) { throw "no run '$id' under $runs" }
  return $dir
}
function Get-RunInfo([string]$id) { Get-Content (Join-Path (Get-RunDir $id) "run.json") -Raw | ConvertFrom-Json }
function Get-Window($info) {
  $p = Get-Process -Id $info.pid -ErrorAction SilentlyContinue
  if (-not $p -or $p.StartTime.Ticks -ne [long]$info.start_ticks) { throw "run $($info.run): PID $($info.pid) is gone (or reused); launch again" }
  if ($p.MainWindowHandle -eq 0) { throw "run $($info.run): PID $($info.pid) has no main window (game mode hides it; click the tray icon or wait for game exit)" }
  return $p.MainWindowHandle
}
function Get-Scale($h) { [double]$W::GetDpiForWindow($h) / 96 }
function Lparam($h, [string]$xy) {
  $s = Get-Scale $h
  $p = $xy.Split(","); $x = [int]([double]$p[0] * $s); $y = [int]([double]$p[1] * $s)
  return [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF))
}
function Send-Key($h, [string]$name) {
  # Modifiers go as their own key messages: SendMessage doesn't change GetKeyState, so the UI tracks them itself.
  $ctrl = $false; $shift = $false; $rest = $name
  $more = $true
  while ($more) {
    $more = $false
    if ($rest.StartsWith("Ctrl+", [System.StringComparison]::OrdinalIgnoreCase)) { $ctrl = $true; $rest = $rest.Substring(5); $more = $true }
    if ($rest.StartsWith("Shift+", [System.StringComparison]::OrdinalIgnoreCase)) { $shift = $true; $rest = $rest.Substring(6); $more = $true }
  }
  $vks = @{
    "enter" = 0x0D; "escape" = 0x1B; "backspace" = 0x08; "tab" = 0x09
    "space" = 0x20; "left" = 0x25; "up" = 0x26; "right" = 0x27; "down" = 0x28
    "f5" = 0x74
  }
  $named = $rest.ToLowerInvariant()
  if ($vks.ContainsKey($named)) {
    $vk = [int]$vks[$named]
  } elseif ($rest.Length -eq 1) {
    $code = [int][char]::ToUpperInvariant($rest[0])
    if (($code -ge 0x30 -and $code -le 0x39) -or ($code -ge 0x41 -and $code -le 0x5A)) { $vk = $code } else { throw "unknown key '$name'" }
  } else {
    throw "unknown key '$name'"
  }
  if ($ctrl) { $W::SendMessageW($h, 0x100, [IntPtr]0xA2, [IntPtr]0) | Out-Null }
  if ($shift) { $W::SendMessageW($h, 0x100, [IntPtr]0xA0, [IntPtr]0) | Out-Null }
  $W::SendMessageW($h, 0x100, [IntPtr]$vk, [IntPtr]0) | Out-Null
  # These keys also produce text input in a real keyboard stream; text fields read WM_CHAR.
  if ($named -eq "enter") { $W::SendMessageW($h, 0x102, [IntPtr]13, [IntPtr]0) | Out-Null }
  if ($named -eq "backspace") { $W::SendMessageW($h, 0x102, [IntPtr]8, [IntPtr]0) | Out-Null }
  if ($named -eq "space") { $W::SendMessageW($h, 0x102, [IntPtr]32, [IntPtr]0) | Out-Null }
  $W::SendMessageW($h, 0x101, [IntPtr]$vk, [IntPtr]0) | Out-Null
  if ($shift) { $W::SendMessageW($h, 0x101, [IntPtr]0xA0, [IntPtr]0) | Out-Null }
  if ($ctrl) { $W::SendMessageW($h, 0x101, [IntPtr]0xA2, [IntPtr]0) | Out-Null }
}
function Save-Shot($h, [string]$path) {
  $wr = New-Object FerroVerify.W+RECT; $W::GetWindowRect($h, [ref]$wr) | Out-Null
  $cr = New-Object FerroVerify.W+RECT; $W::GetClientRect($h, [ref]$cr) | Out-Null
  $o = New-Object FerroVerify.W+POINT; $W::ClientToScreen($h, [ref]$o) | Out-Null
  $full = New-Object System.Drawing.Bitmap ($wr.R - $wr.L), ($wr.B - $wr.T)
  $g = [System.Drawing.Graphics]::FromImage($full)
  $hdc = $g.GetHdc(); $W::PrintWindow($h, $hdc, 2) | Out-Null; $g.ReleaseHdc($hdc); $g.Dispose()
  # Crop the invisible resize frame away, then scale to logical pixels.
  $cw, $ch = $cr.R, $cr.B
  $client = $full.Clone((New-Object System.Drawing.Rectangle ($o.X - $wr.L), ($o.Y - $wr.T), $cw, $ch), $full.PixelFormat)
  $s = Get-Scale $h
  $lw, $lh = [int]($cw / $s), [int]($ch / $s)
  $out = New-Object System.Drawing.Bitmap $lw, $lh
  $g = [System.Drawing.Graphics]::FromImage($out)
  $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
  $g.DrawImage($client, 0, 0, $lw, $lh); $g.Dispose()
  $out.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
  $full.Dispose(); $client.Dispose(); $out.Dispose()
  Write-Output "shot: $path (${lw}x${lh} logical)"
}

switch ($Command) {
  "launch" {
    if (-not (Test-Path $ui) -or -not (Test-Path $cliExe)) { throw "build first: powershell -File build.ps1 (missing $ui or $cliExe)" }
    if ($Run -eq "") { $Run = Get-Date -Format "yyyyMMdd-HHmmss" }
    $dir = Join-Path $runs $Run
    if (Test-Path (Join-Path $dir "run.json")) {
      $old = Get-RunInfo $Run
      if (Get-Process -Id $old.pid -ErrorAction SilentlyContinue | Where-Object { $_.StartTime.Ticks -eq [long]$old.start_ticks }) { throw "run '$Run' is still running (PID $($old.pid)); stop it first" }
    }
    $data = Join-Path $dir "data"; $evidence = Join-Path $dir "evidence"
    New-Item -ItemType Directory -Force $evidence | Out-Null
    if ($Seed -and $Demo) { throw "-Seed and -Demo are exclusive" }
    if ($Demo) {
      # `ferro demo` only replaces a folder carrying its own marker, so this can't wipe anything else.
      $force = @(); if (Test-Path (Join-Path $data ".ferro-demo")) { $force += "--force" }
      & $cliExe demo $data @force *>&1 | Out-File -Append (Join-Path $dir "seed.log")
      if ($LASTEXITCODE -ne 0) { throw "ferro demo failed; see $dir\seed.log" }
    }
    if ($Seed) {
      # Fast, offline-capable seed: an offline account and a vanilla instance (needs network for version metadata).
      & $cliExe --root $data account offline Verifier | Out-File -Append (Join-Path $dir "seed.log")
      & $cliExe --root $data create Seeded | Out-File -Append (Join-Path $dir "seed.log")
      if ($LASTEXITCODE -ne 0) { throw "seeding failed; see $dir\seed.log" }
    }
    $old = $env:FERRO_HOME; $oldDrop = $env:FERRO_TEST_DROP_FILE
    $env:FERRO_HOME = $data; $env:FERRO_TEST_DROP_FILE = Join-Path $dir "drop-files.txt"
    try { $p = Start-Process $ui -WorkingDirectory $repo -PassThru -RedirectStandardError (Join-Path $dir "ui-stderr.log") -RedirectStandardOutput (Join-Path $dir "ui-stdout.log") }
    finally { $env:FERRO_HOME = $old; $env:FERRO_TEST_DROP_FILE = $oldDrop }
    $deadline = (Get-Date).AddSeconds(20)
    do { Start-Sleep -Milliseconds 250; $p.Refresh() } while ($p.MainWindowHandle -eq 0 -and -not $p.HasExited -and (Get-Date) -lt $deadline)
    if ($p.HasExited) { throw "ferro-ui exited with $($p.ExitCode); see $dir\ui-stderr.log" }
    if ($p.MainWindowHandle -eq 0) { throw "no window after 20 s (PID $($p.Id)); run 'stop -Run $Run'" }
    # Ready = the core (inside ferro.dll) has created the isolated root, so FERRO_HOME reached it.
    $deadline = (Get-Date).AddSeconds(20)
    while (-not (Test-Path $data) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 250 }
    if (-not (Test-Path $data)) { throw "the core never created $data; the UI is not using this root (run 'stop -Run $Run')" }
    Start-Sleep -Milliseconds 800
    [ordered]@{ run = $Run; pid = $p.Id; start_ticks = [string]$p.StartTime.Ticks; started = $p.StartTime.ToString("s"); exe = $ui; data = $data; evidence = $evidence } |
      ConvertTo-Json | Set-Content (Join-Path $dir "run.json")
    Write-Output "run: $Run  pid: $($p.Id)  scale: $(Get-Scale $p.MainWindowHandle)"
    Write-Output "data: $data"
    Write-Output "evidence: $evidence"
  }
  "doctor" {
    $info = Get-RunInfo $Run
    $ok = $true
    $p = Get-Process -Id $info.pid -ErrorAction SilentlyContinue
    if (-not $p -or $p.StartTime.Ticks -ne [long]$info.start_ticks) { Write-Output "FAIL process: PID $($info.pid) not running (or reused)"; exit 1 }
    Write-Output "ok   process: PID $($p.Id) started $($info.started)"
    if ($p.Path -ne $info.exe) { Write-Output "FAIL exe: $($p.Path) != $($info.exe)"; $ok = $false } else { Write-Output "ok   exe: $($p.Path)" }
    $built = (Get-Item $info.exe).LastWriteTime
    $src = Get-ChildItem (Join-Path $repo "ui"), (Join-Path $repo "crates") -Recurse -File -Include *.odin, *.rs, *.hlsl | Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if ($src.LastWriteTime -gt $built) { Write-Output "WARN build: $($src.Name) is newer than ferro-ui.exe; rebuild (stop, build.ps1, launch)"; $ok = $false }
    else { Write-Output "ok   build: ferro-ui.exe $built is newer than every source file" }
    if ($p.StartTime -lt $built) { Write-Output "FAIL build: exe was rebuilt after this process started; relaunch"; $ok = $false }
    $h = $p.MainWindowHandle
    if ($h -eq 0) { Write-Output "FAIL window: none (game mode? minimized to tray?)"; $ok = $false }
    else {
      if ($W::IsHungAppWindow($h)) { Write-Output "FAIL window: not responding"; $ok = $false }
      $cr = New-Object FerroVerify.W+RECT; $W::GetClientRect($h, [ref]$cr) | Out-Null
      $s = Get-Scale $h
      Write-Output "ok   window: visible=$($W::IsWindowVisible($h)) client=$([int]($cr.R / $s))x$([int]($cr.B / $s)) logical, scale=$s"
    }
    $demo = (Test-Path (Join-Path $info.data "config.toml")) -and (Select-String -Quiet -Path (Join-Path $info.data "config.toml") -Pattern "^demo = true")
    if (Test-Path $info.data) { Write-Output "ok   data: $($info.data) ($(if ($demo) { "demo: offline catalog, fake launches" } else { "real: network, real downloads" }))" } else { Write-Output "FAIL data: $($info.data) missing; the UI is not using this root"; $ok = $false }
    $list = & $cliExe --root $info.data list 2>&1
    Write-Output "ok   instances (CLI view of the same root):"; $list | ForEach-Object { Write-Output "       $_" }
    if (-not $ok) { exit 1 }
  }
  "act" {
    $info = Get-RunInfo $Run
    $h = Get-Window $info
    for ($i = 0; $i -lt $Repeat; $i++) {
      if ($Move -ne "") { $W::SendMessageW($h, 0x200, [IntPtr]0, (Lparam $h $Move)) | Out-Null; Start-Sleep -Milliseconds 100 }
      if ($Click -ne "") {
        $l = Lparam $h $Click
        $W::SendMessageW($h, 0x200, [IntPtr]0, $l) | Out-Null
        Start-Sleep -Milliseconds 60
        $W::SendMessageW($h, 0x201, [IntPtr]1, $l) | Out-Null
        Start-Sleep -Milliseconds 60
        $W::SendMessageW($h, 0x202, [IntPtr]0, $l) | Out-Null
      }
      if ($DoubleClick -ne "") {
        $l = Lparam $h $DoubleClick
        $W::SendMessageW($h, 0x200, [IntPtr]0, $l) | Out-Null
        $W::SendMessageW($h, 0x201, [IntPtr]1, $l) | Out-Null; $W::SendMessageW($h, 0x202, [IntPtr]0, $l) | Out-Null
        Start-Sleep -Milliseconds 60
        $W::SendMessageW($h, 0x203, [IntPtr]1, $l) | Out-Null; $W::SendMessageW($h, 0x202, [IntPtr]0, $l) | Out-Null
      }
      if ($Wheel -ne 0) { $W::SendMessageW($h, 0x20A, [IntPtr]((120 * $Wheel) -shl 16), [IntPtr]0) | Out-Null }
      foreach ($ch in $Type.ToCharArray()) { $W::SendMessageW($h, 0x102, [IntPtr][int]$ch, [IntPtr]0) | Out-Null }
      $DropFiles = @($DropFiles | ForEach-Object { $_ -split "," } | Where-Object { $_ -ne "" })
      if ($DropFiles.Count -gt 0) {
        # Real WM_DROPFILES can't be posted cross-process (its HGLOBAL belongs to the sender). The UI's
        # env-gated test hook reads this list and runs the same handle_drop_paths function as WM_DROPFILES.
        $paths = foreach ($f in $DropFiles) { (Resolve-Path $f).Path }
        Set-Content (Join-Path (Get-RunDir $Run) "drop-files.txt") $paths
        $W::SendMessageW($h, 0x8002, [IntPtr]0, [IntPtr]0) | Out-Null
      }
      if ($Key -eq "CtrlAltA") { $W::keybd_event(0x11, 0, 0, [UIntPtr]::Zero); $W::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); $W::SendMessageW($h, 0x100, [IntPtr]0x41, [IntPtr]0) | Out-Null; $W::keybd_event(0x12, 0, 2, [UIntPtr]::Zero); $W::keybd_event(0x11, 0, 2, [UIntPtr]::Zero) } elseif ($Key -ne "") { Send-Key $h $Key }
    }
    Start-Sleep -Milliseconds $Wait
    if ($Shot -ne "") { Save-Shot $h (Join-Path $info.evidence "$Shot.png") }
  }
  "ui" {
    # Drives this run's window by widget name through its control pipe (`ferro ui`), not by pixel coordinates.
    $info = Get-RunInfo $Run
    & $cliExe ui --pid $info.pid @Rest
    exit $LASTEXITCODE
  }
  "cli" {
    $info = Get-RunInfo $Run
    & $cliExe --root $info.data @Rest
    exit $LASTEXITCODE
  }
  "stop" {
    $dir = Get-RunDir $Run
    $info = Get-RunInfo $Run
    $p = Get-Process -Id $info.pid -ErrorAction SilentlyContinue
    if ($p -and $p.StartTime.Ticks -eq [long]$info.start_ticks) {
      # Games it started (real java, or the demo's hidden cmd + ping) are its children: kill those trees first.
      function Stop-Tree([int]$id) {
        Get-CimInstance Win32_Process -Filter "ParentProcessId = $id" | ForEach-Object { Stop-Tree $_.ProcessId; Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue; Write-Output "stopped child PID $($_.ProcessId) ($($_.Name))" }
      }
      Stop-Tree $p.Id
      $p.CloseMainWindow() | Out-Null
      if (-not $p.WaitForExit(5000)) { Stop-Process -Id $p.Id -Force }
      Write-Output "stopped PID $($info.pid)"
    } else { Write-Output "PID $($info.pid) already gone" }
    # A game started from this run's data dir is ours too: its command line names the run's data path.
    Get-CimInstance Win32_Process -Filter "Name = 'java.exe' OR Name = 'javaw.exe'" |
      Where-Object { $_.CommandLine -like "*$($info.data)*" } |
      ForEach-Object { Stop-Process -Id $_.ProcessId -Force; Write-Output "stopped game PID $($_.ProcessId)" }
    if ($Purge) {
      Start-Sleep -Milliseconds 300
      Remove-Item -Recurse -Force $info.data
      Write-Output "removed $($info.data)"
    }
    Write-Output "evidence kept: $($info.evidence)"
  }
}
