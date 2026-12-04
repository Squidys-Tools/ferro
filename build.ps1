# Builds the Rust core (ferro.dll + ferro.exe CLI) and the Odin UI (ferro-ui.exe) into target\release.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

cargo build --release -p ferro-ffi -p ferro-cli -p ferro-shaderc
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$shaderSource = Get-Item ui\shaders.hlsl
$vsBlob = "ui\.generated\vs.bin"
$psBlob = "ui\.generated\ps.bin"
if (-not (Test-Path $vsBlob) -or -not (Test-Path $psBlob) -or (Get-Item $vsBlob).LastWriteTime -lt $shaderSource.LastWriteTime -or (Get-Item $psBlob).LastWriteTime -lt $shaderSource.LastWriteTime) {
  & target\release\ferro-shaderc.exe ui\shaders.hlsl ui\.generated
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$odin = (Get-Command odin -ErrorAction SilentlyContinue).Source
if (-not $odin) { $odin = Join-Path $env:LOCALAPPDATA "Programs\odin\odin.exe" }
& $odin build ui -out:target/release/ferro-ui.exe -subsystem:windows -o:speed
exit $LASTEXITCODE
