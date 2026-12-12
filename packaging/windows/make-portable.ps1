# Builds ferrolattice-<version>-x86_64-windows-portable.zip from an existing
# release binary (cargo build --release -p ferrolattice-app).
# Usage: powershell -File packaging/windows/make-portable.ps1 <outdir>
param([Parameter(Mandatory = $true)][string]$OutDir)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root 'target' }
$version = (Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "ferrolattice-$version-x86_64-windows-portable"
$stage = Join-Path ([System.IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$dir = Join-Path $stage $name
New-Item -ItemType Directory -Force -Path $dir | Out-Null
Copy-Item (Join-Path $target 'release\ferrolattice.exe') $dir
Copy-Item (Join-Path $root 'LICENSE-MIT'), (Join-Path $root 'LICENSE-APACHE'), (Join-Path $root 'THIRD-PARTY-LICENSES.html'), (Join-Path $root 'README.md') $dir
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$zip = Join-Path (Resolve-Path $OutDir) "$name.zip"
if (Test-Path $zip) { Remove-Item $zip }
Compress-Archive -Path $dir -DestinationPath $zip
Remove-Item -Recurse -Force $stage
Write-Output $zip
