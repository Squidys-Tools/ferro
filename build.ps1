# Builds the Rust core (ferro.dll + ferro.exe CLI) and the Odin UI (ferro-ui.exe) into target\release.
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

function Get-WorkspaceVersion {
  $cargo = Get-Content "Cargo.toml" -Raw
  if ($cargo -notmatch '(?ms)\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { throw "workspace version not found in Cargo.toml" }
  return $Matches[1]
}

function Write-UiResource([string]$version) {
  New-Item -ItemType Directory -Force "target\release" | Out-Null
  $versionCore = ($version -split '[+-]')[0]
  $parts = @($versionCore.Split('.') | ForEach-Object { [int]$_ })
  while ($parts.Count -lt 4) { $parts += 0 }
  $icon = (Resolve-Path "assets\ferro.ico").Path.Replace('\', '/')
  $rc = (Get-Content "assets\app.rc.in" -Raw).
    Replace('@VERSION_COMMA@', ($parts[0..3] -join ',')).
    Replace('@VERSION@', $version).
    Replace('@DESCRIPTION@', 'ferro Minecraft launcher').
    Replace('@INTERNAL_NAME@', 'ferro-ui').
    Replace('@FILENAME@', 'ferro-ui.exe').
    Replace('@ICON_PATH@', $icon)
  $out = Join-Path (Get-Location) "target\release\ferro-ui.rc"
  [System.IO.File]::WriteAllText($out, $rc, (New-Object System.Text.UTF8Encoding($false)))
}

cargo build --release -p ferro-ffi -p ferro-cli -p ferro-shaderc
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$shaderSource = Get-Item ui\shaders.hlsl
$vsBlob = "ui\.generated\vs.bin"
$psBlob = "ui\.generated\ps.bin"
if (-not (Test-Path $vsBlob) -or -not (Test-Path $psBlob) -or (Get-Item $vsBlob).LastWriteTime -lt $shaderSource.LastWriteTime -or (Get-Item $psBlob).LastWriteTime -lt $shaderSource.LastWriteTime) {
  & target\release\ferro-shaderc.exe ui\shaders.hlsl ui\.generated
  if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

Write-UiResource (Get-WorkspaceVersion)
$odin = (Get-Command odin -ErrorAction SilentlyContinue).Source
if (-not $odin) { $odin = Join-Path $env:LOCALAPPDATA "Programs\odin\odin.exe" }
& $odin build ui -out:target/release/ferro-ui.exe -subsystem:windows -o:speed -resource:target/release/ferro-ui.rc
exit $LASTEXITCODE
