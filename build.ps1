# Builds the Rust core (ferro.dll + ferro.exe CLI) and the Odin UI (ferro-ui.exe) into target\release.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

cargo build --release -p ferro-ffi -p ferro-cli
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$odin = (Get-Command odin -ErrorAction SilentlyContinue).Source
if (-not $odin) { $odin = Join-Path $env:LOCALAPPDATA "Programs\odin\odin.exe" }
& $odin build ui -out:target/release/ferro-ui.exe -subsystem:windows -o:speed
exit $LASTEXITCODE
