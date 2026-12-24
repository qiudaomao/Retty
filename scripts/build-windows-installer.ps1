# Build a Windows Inno Setup installer (`dist\Retty-windows-<arch>-setup.exe`) for Retty.
# Assumes `cargo build --release` has already produced `target\release\Retty.exe` and `ghostty-vt.dll`.
param(
    [switch]$SkipBuild,
    [ValidateSet("", "x86_64", "arm64")]
    [string]$Arch = "",
    [string]$SourceDir = ""
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

if (-not $Arch) {
    $Arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x86_64" }
}
$InnoArch = if ($Arch -eq "arm64") { "arm64" } else { "x64compatible" }
$OutputBase = "Retty-windows-$Arch-setup"
if (-not $SourceDir) {
    $SourceDir = Join-Path $Root "target\release"
}

if (-not $SkipBuild) {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$ExePath = Join-Path $SourceDir "Retty.exe"
if (-not (Test-Path $ExePath)) {
    throw "Missing $ExePath - run 'cargo build --release' first."
}

# Ensure ghostty-vt.dll is staged beside Retty.exe
$DllDst = Join-Path $SourceDir "ghostty-vt.dll"
$DllSrc = Join-Path $Root "native\windows-$Arch\ghostty-vt.dll"
if (-not (Test-Path $DllDst) -and (Test-Path $DllSrc)) {
    Copy-Item -LiteralPath $DllSrc -Destination $DllDst -Force
}

# Extract package version from Cargo.toml
$CargoToml = Get-Content (Join-Path $Root "Cargo.toml") -Raw
if ($CargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
} else {
    $Version = "0.1.35"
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
Write-Host "Building Retty v$Version Windows ($Arch) installer with $Iscc ..."
& $Iscc `
    "/DMyAppVersion=$Version" `
    "/DMyAppArch=$Arch" `
    "/DMyInnoArch=$InnoArch" `
    "/DMyOutputBase=$OutputBase" `
    "/DMySourceDir=$SourceDir" `
    "/DMyAssetsDir=$(Join-Path $Root 'assets')" `
    "/DMyOutputDir=$DistDir" `
    $IssFile

if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$InstallerPath = Join-Path $DistDir "$OutputBase.exe"
Write-Host "Built installer: $InstallerPath"
