# Builds release binaries and writes dist\ferro-<version>-windows-x64.zip plus dist\ferro-<version>-setup.exe.
$ErrorActionPreference = "Stop"
$root = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Set-Location $root

function Get-WorkspaceVersion {
  $cargo = Get-Content "Cargo.toml" -Raw
  if ($cargo -notmatch '(?ms)\[workspace\.package\].*?^version\s*=\s*"([^"]+)"') { throw "workspace version not found in Cargo.toml" }
  return $Matches[1]
}

function Write-Utf8NoBom([string]$path, [string]$text) {
  [System.IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding($false)))
}

function Invoke-LicenseGenerator([string]$outDir) {
  $script = Join-Path $root "scripts\generate_licenses.py"
  $python = (Get-Command python -ErrorAction SilentlyContinue).Source
  $arguments = @($script, "--out", $outDir, "--root", $root)
  if (-not $python) {
    $py = (Get-Command py -ErrorAction SilentlyContinue).Source
    if (-not $py) { throw "Python 3 is required to generate licence notices" }
    $python = $py
    $arguments = @("-3") + $arguments
  }
  & $python @arguments
  if ($LASTEXITCODE -ne 0) { throw "licence generation failed" }
}

# Only binaries built here may update themselves in place (`self_update::RELEASE_BUILD`); dev builds never do.
$env:FERRO_RELEASE_BUILD = "1"
& powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $root "build.ps1")
if ($LASTEXITCODE -ne 0) { throw "build failed" }

$version = Get-WorkspaceVersion
foreach ($exe in "target\release\ferro-ui.exe", "target\release\ferro.exe", "target\release\ferro.dll") {
  if (-not (Test-Path $exe)) { throw "missing build output: $exe" }
}

$dist = Join-Path $root "dist"
New-Item -ItemType Directory -Force $dist | Out-Null
$stage = Join-Path $dist ".stage-$([guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory -Force (Join-Path $stage "licenses") | Out-Null
try {
  Copy-Item "target\release\ferro-ui.exe", "target\release\ferro.exe", "target\release\ferro.dll" $stage
  Copy-Item "LICENSE" $stage
  Copy-Item "ui\assets\HUGEICONS-LICENSE.txt" (Join-Path $stage "licenses")
  Invoke-LicenseGenerator (Join-Path $stage "licenses")

  $readme = @"
ferro $version - portable Windows x64 build

This zip is the portable build: extract every file into the same folder and run ferro-ui.exe. ferro.dll must stay next to ferro-ui.exe. If you prefer Start menu and Windows Apps integration, use ferro-$version-setup.exe from the same release instead; it installs per-user without an administrator prompt.

ferro stores its data in %APPDATA%\ferro. Set FERRO_HOME to another folder to use a different data root. ferro.exe is the command-line interface to the same data root. Uninstalling removes program files and shortcuts but keeps this data unless you explicitly choose to delete it.

ferro itself is licensed under GPL-3.0-only; see LICENSE. Licenses for bundled components and Rust crates are in the licenses folder.
Source code: https://git.cafe/squidllee/ferro
"@
  Write-Utf8NoBom (Join-Path $stage "README.txt") ($readme.Replace("`n", "`r`n") + "`r`n")

  $zip = Join-Path $dist "ferro-$version-windows-x64.zip"
  Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -Force
  $hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLowerInvariant()
  Write-Output "wrote $zip"
  Write-Output "sha256 $hash"

  $env:FERRO_INSTALLER_PAYLOAD_DIR = $stage
  try {
    cargo build --release -p ferro-installer
    if ($LASTEXITCODE -ne 0) { throw "installer build failed" }
    $setup = Join-Path $dist "ferro-$version-setup.exe"
    Copy-Item "target\release\ferro-setup.exe" $setup -Force
    $setupHash = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLowerInvariant()
    Write-Output "wrote $setup"
    Write-Output "sha256 $setupHash"
  }
  finally {
    Remove-Item Env:\FERRO_INSTALLER_PAYLOAD_DIR -ErrorAction SilentlyContinue
  }
}
finally {
  Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
}
