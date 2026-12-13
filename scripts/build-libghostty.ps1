# Build libghostty-vt for Windows (x86_64 / aarch64) at the pinned native/GHOSTTY_COMMIT.
$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$Commit = (Get-Content "$Root\native\GHOSTTY_COMMIT" -Raw).Trim()
$Work = "$Root\target\libghostty-build"
$Arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x86_64" }
$Target = if ($Arch -eq "arm64") { "aarch64-windows-msvc" } else { "x86_64-windows-msvc" }
$OutDir = "$Root\native\windows-$Arch"

New-Item -ItemType Directory -Force -Path $Work, $OutDir | Out-Null
if (-not (Test-Path "$Work\ghostty\.git")) {
    git clone --filter=blob:none --no-checkout -q https://github.com/ghostty-org/ghostty.git "$Work\ghostty"
}
git -C "$Work\ghostty" fetch -q origin $Commit
git -C "$Work\ghostty" checkout -q $Commit

Push-Location "$Work\ghostty"
try {
    zig build -Demit-lib-vt=true -Demit-xcframework=false -Doptimize=ReleaseFast "-Dtarget=$Target" --prefix "$Work\out"
} finally {
    Pop-Location
}

if (Test-Path "$Work\out\bin\ghostty-vt.dll") {
    Copy-Item "$Work\out\bin\ghostty-vt.dll" "$OutDir\ghostty-vt.dll" -Force
}
if (Test-Path "$Work\out\lib\ghostty-vt.lib") {
    Copy-Item "$Work\out\lib\ghostty-vt.lib" "$OutDir\ghostty-vt.lib" -Force
}
Get-ChildItem "$OutDir"
