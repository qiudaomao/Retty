# Build a Windows Inno Setup installer (`dist\Retty-windows-x86_64-setup.exe`) for Retty.
# Assumes `cargo build --release` has already produced `target\release\Retty.exe` and `ghostty-vt.dll`.
param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

if (-not $SkipBuild) {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$ExePath = Join-Path $Root "target\release\Retty.exe"
if (-not (Test-Path $ExePath)) {
    throw "Missing $ExePath - run 'cargo build --release' first."
}

# Ensure ghostty-vt.dll is staged beside Retty.exe
$DllDst = Join-Path $Root "target\release\ghostty-vt.dll"
$DllSrc = Join-Path $Root "native\windows-x86_64\ghostty-vt.dll"
if (-not (Test-Path $DllDst) -and (Test-Path $DllSrc)) {
    Copy-Item -LiteralPath $DllSrc -Destination $DllDst -Force
}

# Extract package version from Cargo.toml
$CargoToml = Get-Content (Join-Path $Root "Cargo.toml") -Raw
if ($CargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
} else {
    $Version = "0.1.21"
}

# Locate Inno Setup 6 compiler (ISCC.exe)
$Iscc = $null
$Cmd = Get-Command iscc -ErrorAction SilentlyContinue
if ($Cmd) {
    $Iscc = $Cmd.Source
} else {
    foreach ($Candidate in @(
        "${env:LOCALAPPDATA}\Programs\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "${env:ProgramFiles}\Inno Setup 6\ISCC.exe"
    )) {
        if (Test-Path $Candidate) {
            $Iscc = $Candidate
            break
        }
    }
}

if (-not $Iscc) {
    throw "Inno Setup 6 (ISCC.exe) not found. Install it via: winget install JRSoftware.InnoSetup"
}

$DistDir = Join-Path $Root "dist"
New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

$IssFile = Join-Path $Root "scripts\windows-installer.iss"
Write-Host "Building Retty v$Version Windows installer with $Iscc ..."
& $Iscc `
    "/DMyAppVersion=$Version" `
    "/DMyOutputBase=Retty-windows-x86_64-setup" `
    "/DMySourceDir=$(Join-Path $Root 'target\release')" `
    "/DMyAssetsDir=$(Join-Path $Root 'assets')" `
    "/DMyOutputDir=$DistDir" `
    $IssFile

if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$InstallerPath = Join-Path $DistDir "Retty-windows-x86_64-setup.exe"
Write-Host "Built installer: $InstallerPath"
