# Builds everything, regenerates the offline demo data in .dev-data\demo, and opens the UI on it.
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
& (Join-Path $root "build.ps1")
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$demo = Join-Path $root ".dev-data\demo"
& (Join-Path $root "target\release\ferro.exe") demo $demo --force
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$env:FERRO_HOME = $demo
Start-Process (Join-Path $root "target\release\ferro-ui.exe") -WorkingDirectory $root -Wait
