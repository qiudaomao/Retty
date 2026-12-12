# Build libghostty-vt for Windows (x86_64 / aarch64) at the pinned native/GHOSTTY_COMMIT.
$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$Commit = (Get-Content "$Root\native\GHOSTTY_COMMIT" -Raw).Trim()
$Work = "$Root\target\libghostty-build"
$Arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x86_64" }
$OutDir = "$Root\native\windows-$Arch"

New-Item -ItemType Directory -Force -Path $Work, $OutDir | Out-Null
if (-not (Test-Path "$Work\ghostty\.git")) {
    git clone --filter=blob:none --no-checkout -q https://github.com/ghostty-org/ghostty.git "$Work\ghostty"
}
git -C "$Work\ghostty" fetch -q origin $Commit
git -C "$Work\ghostty" checkout -q $Commit

Push-Location "$Work\ghostty"
try {
    zig build -Demit-lib-vt=true -Demit-xcframework=false -Doptimize=ReleaseFast --prefix "$Work\out"
} finally {
    Pop-Location
}

Copy-Item "$Work\out\bin\ghostty-vt.dll" "$OutDir\ghostty_vt.dll" -Force
Copy-Item "$Work\out\lib\ghostty-vt.lib" "$OutDir\ghostty_vt.lib" -Force
Get-ChildItem "$OutDir"
