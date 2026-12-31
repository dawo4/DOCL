# DOCL release build.
# Remaps compile-time paths so the shipped exe does not contain
# C:\Users\<username>\.cargo\... strings from dependency panic locations.
# Usage: powershell -ExecutionPolicy Bypass -File scripts/build-release.ps1
# NOTE: keep this file ASCII-only. Windows PowerShell 5.1 reads BOM-less files
# as the ANSI code page, and non-ASCII comments can swallow the following line.

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
$userProfilePath = $env:USERPROFILE
if (-not $userProfilePath) {
    throw "USERPROFILE is not set, cannot build path remapping flags"
}

$remapTarget = "C:\build"
$env:RUSTFLAGS = "--remap-path-prefix=$userProfilePath=$remapTarget"

# C/C++ dependencies (aws-lc-sys) bake __FILE__ paths into the binary at compile
# time; --remap-path-prefix only covers Rust sources. MSVC trims the same prefix
# via /d1trimfile. CMake/cc read CFLAGS and CXXFLAGS from the environment.
$cTrim = "/d1trimfile:$userProfilePath\"
$env:CFLAGS = (@($env:CFLAGS, $cTrim) | Where-Object { $_ }) -join ' '
$env:CXXFLAGS = (@($env:CXXFLAGS, $cTrim) | Where-Object { $_ }) -join ' '

Write-Host "RUSTFLAGS=$env:RUSTFLAGS" -ForegroundColor Cyan
Write-Host "CFLAGS=$env:CFLAGS" -ForegroundColor Cyan

Push-Location $repoRoot
try {
    pnpm tauri build
    if ($LASTEXITCODE -ne 0) {
        throw "Build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

# Self check: the user profile path must be gone from the binary.
# Only look for the full prefix: a short user name (digits) hits random bytes
# in a 38 MB binary often enough to make a leaf-name check useless.
$exe = Join-Path $repoRoot "src-tauri\target\release\mc-launcher.exe"
if (Test-Path $exe) {
    $bytes = [System.IO.File]::ReadAllBytes($exe)
    $ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
    $unicode = [System.Text.Encoding]::Unicode.GetString($bytes)
    $prefixes = @($userProfilePath, $userProfilePath.Replace('\', '/'))
    $hits = 0
    foreach ($prefix in $prefixes) {
        $hits += ([regex]::Matches($ascii, [regex]::Escape($prefix))).Count
        $hits += ([regex]::Matches($unicode, [regex]::Escape($prefix))).Count
    }
    if ($hits -gt 0) {
        Write-Warning "Binary still contains $hits occurrence(s) of $userProfilePath"
    } else {
        Write-Host "Self check passed: user profile path not found in exe" -ForegroundColor Green
    }
}

# Print installer SHA256 for update.json (manifest sha256 field).
$conf = Get-Content (Join-Path $repoRoot "src-tauri\tauri.conf.json") -Raw | ConvertFrom-Json
$installer = Join-Path $repoRoot ("src-tauri\target\release\bundle\nsis\DOCL_{0}_x64-setup.exe" -f $conf.version)
if (Test-Path $installer) {
    $hash = (Get-FileHash $installer -Algorithm SHA256).Hash.ToLower()
    Write-Host ("installer sha256: {0}" -f $hash)
}
