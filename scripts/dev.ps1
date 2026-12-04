# Builds everything, then runs the UI against the repo's .dev-data folder (never your real %APPDATA%\ferro).
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
& (Join-Path $root "build.ps1")
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$env:FERRO_HOME = Join-Path $root ".dev-data"
Start-Process (Join-Path $root "target\release\ferro-ui.exe") -WorkingDirectory $root -Wait
