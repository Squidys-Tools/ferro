# Measures ferro-ui resize responsiveness for a verify.ps1 run by driving SetWindowPos from every edge.
# Writes per-call timings and a summary into the run's evidence directory.
param(
  [Parameter(Mandatory)] [string]$Run,
  [string]$Label = "resize",
  [int]$Steps = 24,
  [int]$Delta = 10,
  [object]$ResizeTo = ""
)
$ErrorActionPreference = "Stop"
$repo = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$runDir = Join-Path $repo ".verify\$Run"
if (-not (Test-Path $runDir)) { throw "no run '$Run' under $repo\.verify" }
$info = Get-Content (Join-Path $runDir "run.json") -Raw | ConvertFrom-Json
$p = Get-Process -Id $info.pid -ErrorAction SilentlyContinue
if (-not $p -or $p.StartTime.Ticks -ne [long]$info.start_ticks) { throw "run ${Run}: PID $($info.pid) is gone (or reused)" }
if ($p.MainWindowHandle -eq 0) { throw "run ${Run}: PID $($info.pid) has no main window" }

if (-not ("FerroResizeBench.W" -as [type])) {
  Add-Type @"
using System; using System.Runtime.InteropServices;
namespace FerroResizeBench {
public class W {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  public struct RECT { public int L, T, R, B; }
}}
"@
}
$Native = [FerroResizeBench.W]
$h = $p.MainWindowHandle
$SWP_NOZORDER = 0x0004
$SWP_NOACTIVATE = 0x0010
$flags = [uint32]($SWP_NOZORDER -bor $SWP_NOACTIVATE)

function Get-Rect {
  $r = New-Object FerroResizeBench.W+RECT
  if (-not $Native::GetWindowRect($h, [ref]$r)) { throw "GetWindowRect failed" }
  return $r
}
function Set-Rect($x, $y, $w, $hgt) {
  $t0 = [System.Diagnostics.Stopwatch]::GetTimestamp()
  if (-not $Native::SetWindowPos($h, [IntPtr]::Zero, $x, $y, $w, $hgt, $flags)) { throw "SetWindowPos failed" }
  return ([System.Diagnostics.Stopwatch]::GetTimestamp() - $t0) * 1000.0 / [System.Diagnostics.Stopwatch]::Frequency
}
function Median([double[]]$xs) {
  $s = $xs | Sort-Object
  if ($s.Count % 2) { return $s[[int]($s.Count / 2)] }
  return ($s[$s.Count / 2 - 1] + $s[$s.Count / 2]) / 2
}
function Percentile([double[]]$xs, [double]$pct) {
  $s = $xs | Sort-Object
  return $s[[Math]::Min($s.Count - 1, [Math]::Ceiling($pct * $s.Count) - 1)]
}

$ResizeTo = $ResizeTo -join ","
if ($ResizeTo -ne "") {
  $parts = $ResizeTo.Split(",")
  if ($parts.Count -ne 2) { throw "-ResizeTo width,height (logical client pixels)" }
  $outer = Get-Rect
  $client = New-Object FerroResizeBench.W+RECT
  if (-not $Native::GetClientRect($h, [ref]$client)) { throw "GetClientRect failed" }
  $scaleNow = [double]$Native::GetDpiForWindow($h) / 96
  $targetW = [int][Math]::Round([double]$parts[0] * $scaleNow) + ($outer.R - $outer.L) - $client.R
  $targetH = [int][Math]::Round([double]$parts[1] * $scaleNow) + ($outer.B - $outer.T) - $client.B
  Set-Rect $outer.L $outer.T $targetW $targetH | Out-Null
  Start-Sleep -Milliseconds 300
  $client = New-Object FerroResizeBench.W+RECT
  $Native::GetClientRect($h, [ref]$client) | Out-Null
  Write-Output "client: $([int]($client.R / $scaleNow))x$([int]($client.B / $scaleNow)) logical"
  exit 0
}

# Normalize the starting position so the left/top tests have room to expand outward. These two moves are not measured.
$base = Get-Rect
$bw = $base.R - $base.L
$bh = $base.B - $base.T
Set-Rect 100 70 $bw $bh | Out-Null
Start-Sleep -Milliseconds 300
$base = Get-Rect
$bw = $base.R - $base.L
$bh = $base.B - $base.T
$bx = $base.L
$by = $base.T
$scale = [double]$Native::GetDpiForWindow($h) / 96
$stepPx = [Math]::Max(1, [int][Math]::Round($Delta * $scale))

# Warm up the first-backbuffer allocation path so one cold resize does not dominate the right-edge series.
Set-Rect $bx $by ($bw + $stepPx) $bh | Out-Null
Set-Rect $bx $by $bw $bh | Out-Null
Start-Sleep -Milliseconds 120

$rows = New-Object System.Collections.Generic.List[object]
$summary = New-Object System.Collections.Generic.List[object]
foreach ($edge in @("right", "bottom", "left", "top")) {
  Set-Rect $bx $by $bw $bh | Out-Null
  Start-Sleep -Milliseconds 180
  $times = New-Object System.Collections.Generic.List[double]
  $call = 0
  foreach ($dir in @(1, -1)) {
    $indexes = if ($dir -eq 1) { 1..$Steps } else { ($Steps - 1)..0 }
    foreach ($i in $indexes) {
      $d = $i * $stepPx
      $x = $bx; $y = $by; $w = $bw; $hgt = $bh
      switch ($edge) {
        "right"  { $w = $bw + $d }
        "bottom" { $hgt = $bh + $d }
        "left"   { $x = $bx - $d; $w = $bw + $d }
        "top"    { $y = $by - $d; $hgt = $bh + $d }
      }
      $ms = Set-Rect $x $y $w $hgt
      $call++
      $times.Add($ms)
      $rows.Add([pscustomobject]@{ label = $Label; edge = $edge; call = $call; ms = [Math]::Round($ms, 3); x = $x; y = $y; width = $w; height = $hgt })
    }
  }
  $arr = $times.ToArray()
  $total = ($arr | Measure-Object -Sum).Sum
  $item = [ordered]@{
    label = $Label; edge = $edge; calls = $arr.Count; total_ms = [Math]::Round($total, 1)
    mean_ms = [Math]::Round(($arr | Measure-Object -Average).Average, 2)
    median_ms = [Math]::Round((Median $arr), 2)
    p95_ms = [Math]::Round((Percentile $arr 0.95), 2)
    max_ms = [Math]::Round(($arr | Measure-Object -Maximum).Maximum, 2)
  }
  $summary.Add([pscustomobject]$item)
  Write-Output ("{0,-6} mean {1,6:0.00} ms  p95 {2,6:0.00} ms  max {3,6:0.00} ms  total {4,7:0.0} ms" -f $edge, $item.mean_ms, $item.p95_ms, $item.max_ms, $item.total_ms)
}
Set-Rect $bx $by $bw $bh | Out-Null
$csv = Join-Path $info.evidence "$Label-resize-calls.csv"
$json = Join-Path $info.evidence "$Label-resize-summary.json"
$rows | Export-Csv -NoTypeInformation $csv
$summary | ConvertTo-Json | Set-Content $json
Write-Output "calls: $csv"
Write-Output "summary: $json"
