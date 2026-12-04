# Measures ferro-ui startup time, memory use, idle CPU and binary sizes on the offline demo root.
# Output: .verify/<run>/perf-summary.json and perf-summary.md. Safe to run repeatedly; it only drives its own run.
param(
  [string]$Run = "",
  [int]$Iterations = 3,
  [int]$StartupTimeoutMs = 10000
)
$ErrorActionPreference = "Stop"
if ($Run -eq "") { $Run = "perf-" + (Get-Date -Format "yyyyMMdd-HHmmss") }
$repo = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$v = Join-Path $repo ".agents\skills\verify-ferro\verify.ps1"
$ui = Join-Path $repo "target\release\ferro-ui.exe"
$dll = Join-Path $repo "target\release\ferro.dll"
$cliExe = Join-Path $repo "target\release\ferro.exe"
foreach ($f in @($ui, $dll, $cliExe)) { if (-not (Test-Path $f)) { throw "missing $f; run build.ps1 first" } }

function Start-PerfUi([string]$id) {
  $runDir = Join-Path $repo ".verify\$id"
  $log = Join-Path $runDir "perf-events.txt"
  if (Test-Path $log) { Remove-Item $log -Force }
  $old = $env:FERRO_PERF_LOG
  $env:FERRO_PERF_LOG = $log
  try { & $v launch -Run $id -Demo | Out-Null }
  finally {
    if ($null -eq $old) { Remove-Item Env:FERRO_PERF_LOG -ErrorAction SilentlyContinue } else { $env:FERRO_PERF_LOG = $old }
  }
  $info = Get-Content (Join-Path $runDir "run.json") -Raw | ConvertFrom-Json
  return @{ Info = $info; Log = $log }
}

function Read-PerfMarks([string]$log, [int]$procId) {
  $deadline = (Get-Date).AddMilliseconds($StartupTimeoutMs)
  $marks = @{}
  do {
    if (Test-Path $log) {
      $marks = @{}
      foreach ($line in Get-Content $log) {
        $parts = $line -split "\s+"
        if ($parts.Count -ge 2) { $marks[$parts[0]] = [int64]$parts[1] }
      }
    }
    if ($marks.ContainsKey("home_drawn")) { break }
    Start-Sleep -Milliseconds 100
  } while ((Get-Date) -lt $deadline)
  if (-not $marks.ContainsKey("first_present")) { throw "no first_present mark in $log after ${StartupTimeoutMs} ms" }
  if (-not $marks.ContainsKey("home_drawn")) { throw "no home_drawn mark in $log after ${StartupTimeoutMs} ms" }
  $p = Get-Process -Id $procId -ErrorAction Stop
  $start = $p.StartTime.ToUniversalTime().ToFileTimeUtc()
  $out = [ordered]@{}
  foreach ($name in @("main", "window_created", "gfx_ready", "fonts_ready", "core_started", "first_present", "home_drawn")) {
    if ($marks.ContainsKey($name)) { $out[$name] = [math]::Round(($marks[$name] - $start) / 10000.0, 1) }
  }
  return $out
}

function Stop-PerfUi([string]$id) {
  & $v stop -Run $id | Out-Null
}

function Wait-UiIdle([int]$procId, [double]$TimeoutSeconds = 12) {
  $deadline = (Get-Date).AddSeconds($TimeoutSeconds)
  do {
    $p = Get-Process -Id $procId -ErrorAction Stop
    $cpu1 = $p.TotalProcessorTime.TotalSeconds
    Start-Sleep -Milliseconds 500
    $p.Refresh()
    $cpu2 = $p.TotalProcessorTime.TotalSeconds
    if (($cpu2 - $cpu1) -lt 0.025) { return $true }
  } while ((Get-Date) -lt $deadline)
  return $false
}

function Measure-Memory([int]$procId, [string]$label) {
  $p = Get-Process -Id $procId -ErrorAction Stop
  $p.Refresh()
  return [ordered]@{
    label = $label
    working_set_mb = [math]::Round($p.WorkingSet64 / 1MB, 1)
    private_mb = [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
    threads = $p.Threads.Count
    handles = $p.HandleCount
  }
}

function Measure-IdleCpu([int]$procId, [double]$Seconds = 2.5) {
  $p = Get-Process -Id $procId -ErrorAction Stop
  $cpu1 = $p.TotalProcessorTime.TotalSeconds
  $t1 = Get-Date
  Start-Sleep -Milliseconds ([int]($Seconds * 1000))
  $p.Refresh()
  $cpu2 = $p.TotalProcessorTime.TotalSeconds
  $elapsed = ((Get-Date) - $t1).TotalSeconds
  return [math]::Round(($cpu2 - $cpu1) / $elapsed / [Environment]::ProcessorCount * 100, 2)
}

function Median([double[]]$values) {
  $sorted = @($values | Sort-Object)
  if ($sorted.Count -eq 0) { return 0 }
  $mid = [int][math]::Floor($sorted.Count / 2)
  if ($sorted.Count % 2) { return [math]::Round($sorted[$mid], 1) }
  return [math]::Round(($sorted[$mid - 1] + $sorted[$mid]) / 2, 1)
}

function Act([string]$xy, [int]$wait = 500) {
  & $v act -Run $Run -Click $xy -Wait $wait | Out-Null
}

$startupRuns = @()
for ($i = 1; $i -le $Iterations; $i++) {
  $started = $null
  try {
    $started = Start-PerfUi $Run
    $marks = Read-PerfMarks $started.Log ([int]$started.Info.pid)
    $startupRuns += [pscustomobject]$marks
  } finally {
    if ($started) { Stop-PerfUi $Run }
  }
}

$final = $null
try {
  $final = Start-PerfUi $Run
  $procId = [int]$final.Info.pid
  $null = Read-PerfMarks $final.Log $procId
  if (-not (Wait-UiIdle $procId)) { Write-Warning "UI did not become fully idle on Home before measurement" }
  $memory = [ordered]@{}
  $memory["home_idle"] = Measure-Memory $procId "Home idle"
  $idleCpu = Measure-IdleCpu $procId

  Act "547,32" 600 # Instances
  $null = Wait-UiIdle $procId
  $memory["instances"] = Measure-Memory $procId "Instances"

  & $v act -Run $Run -Click "702,159" -Type "Mod Hoarder" -Wait 800 | Out-Null
  & $v act -Run $Run -DoubleClick "155,375" -Wait 1000 | Out-Null
  Act "268,205" 1000 # Mods tab
  if (-not (Wait-UiIdle $procId 20)) { Write-Warning "UI did not become fully idle after Mod Hoarder's Mods tab" }
  $memory["mod_hoarder_mods"] = Measure-Memory $procId "Mod Hoarder Mods"

  Act "627,32" 700 # Browse
  & $v act -Run $Run -Click "995,171" -Type "a" -Key Enter -Wait 1200 | Out-Null
  if (-not (Wait-UiIdle $procId 20)) { Write-Warning "UI did not become fully idle after Browse search" }
  $memory["browse_search"] = Measure-Memory $procId "Browse search"

  Act "705,32" 600 # Settings -> General
  Act "960,181" 500 # When the game starts: Hide
  Act "469,32" 500 # Home; the selected instance is still Mod Hoarder
  & $v act -Run $Run -Click "115,507" -Wait 300 | Out-Null # Launch

  $deadline = (Get-Date).AddSeconds(10)
  $p = Get-Process -Id $procId
  do {
    Start-Sleep -Milliseconds 200
    $p.Refresh()
  } while ($p.MainWindowHandle -ne 0 -and -not $p.HasExited -and (Get-Date) -lt $deadline)
  if ($p.HasExited) { throw "ferro-ui exited while launching the demo game" }
  if ($p.MainWindowHandle -ne 0) { throw "the window did not hide after launch; the on_launch=hide measurement is invalid" }
  Start-Sleep -Milliseconds 1000
  $null = Wait-UiIdle $procId 6
  $memory["game_mode_hide"] = Measure-Memory $procId "Game running, launcher hidden"
} finally {
  if ($final) { Stop-PerfUi $Run }
}

$medianStartup = [ordered]@{}
foreach ($name in @("main", "window_created", "gfx_ready", "fonts_ready", "core_started", "first_present", "home_drawn")) {
  $medianStartup[$name] = Median @($startupRuns | ForEach-Object { [double]$_.$name })
}

$binaries = [ordered]@{}
foreach ($f in @($ui, $dll, $cliExe)) {
  $item = Get-Item $f
  $binaries[$item.Name] = [math]::Round($item.Length / 1MB, 2)
}

$result = [ordered]@{
  run = $Run
  created = (Get-Date).ToString("s")
  data = "demo"
  startup_ms = [ordered]@{
    iterations = $startupRuns
    median = $medianStartup
  }
  idle_cpu_percent_home = $idleCpu
  memory = $memory
  binaries_mb = $binaries
}

$outDir = Join-Path $repo ".verify\$Run"
$jsonPath = Join-Path $outDir "perf-summary.json"
$mdPath = Join-Path $outDir "perf-summary.md"
$result | ConvertTo-Json -Depth 10 | Set-Content $jsonPath

$lines = @(
  "# ferro performance",
  "",
  "Demo data, $($Iterations) startup iterations on this machine. Startup stages are milliseconds from process creation; memory is MB.",
  "",
  "| Metric | Value |",
  "|---|---:|",
  "| Startup: first presented frame | $($medianStartup.first_present) ms |",
  "| Startup: Home fully drawn | $($medianStartup.home_drawn) ms |",
  "| Stage: window created | $($medianStartup.window_created) ms |",
  "| Stage: D3D ready | $($medianStartup.gfx_ready) ms |",
  "| Stage: fonts baked | $($medianStartup.fonts_ready) ms |",
  "| Stage: core started | $($medianStartup.core_started) ms |",
  "| Idle CPU on Home | $idleCpu % |"
)
foreach ($key in $memory.Keys) {
  $m = $memory[$key]
  $lines += "| Memory: $($m.label) | $($m.working_set_mb) working / $($m.private_mb) private |"
}
foreach ($name in $binaries.Keys) {
  $lines += "| Binary: $name | $($binaries[$name]) MB |"
}
$lines += ""
$lines += "Machine-readable data: perf-summary.json. Threads/handles per state are in the JSON."
$lines | Set-Content $mdPath

Write-Output ""
Write-Output ($lines -join "`n")
Write-Output ""
Write-Output "wrote $jsonPath"
Write-Output "wrote $mdPath"
