# Zynix Browser — Portable build script (Windows PowerShell)
#
# Produces a self-contained, directory-portable build of zynix.exe that writes all user data
# (profile, downloads, WebView2 data) next to the executable instead of %LOCALAPPDATA%.
#
# Usage (PowerShell):
#   $env:PATH="D:\mingw64\bin;$env:PATH"
#   .\scripts\portable.ps1

$ErrorActionPreference = "Stop"
$env:PATH = "D:\mingw64\bin;$env:PATH"

Write-Host "Building Zynix (portable)..."
cargo +stable-x86_64-pc-windows-gnu build --release -p zynix-desktop

$out = "portable"
Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $out | Out-Null
New-Item -ItemType Directory -Force (Join-Path $out "Profile") | Out-Null
New-Item -ItemType Directory -Force (Join-Path $out "Downloads") | Out-Null

# Copy binary and assets
Copy-Item "target/release/zynix.exe" (Join-Path $out "zynix.exe")
Copy-Item "target/release/WebView2Loader.dll" (Join-Path $out "WebView2Loader.dll") -ErrorAction SilentlyContinue
Copy-Item "assets/icon.ico" (Join-Path $out "icon.ico") -ErrorAction SilentlyContinue
Copy-Item "README.md" "LICENSE" "PRIVACY.md" "THIRD_PARTY.md" -Destination $out -ErrorAction SilentlyContinue

# marker so the binary knows to use local app data next to the exe
Set-Content -Path (Join-Path $out "portable") -Value "1" -NoNewline

Write-Host "Portable build ready in ./$out"
Write-Host "Run: .\$out\zynix.exe"
