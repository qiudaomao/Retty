# Build libghostty-vt for Windows (x86_64 / arm64) at the pinned native/GHOSTTY_COMMIT.
param(
    [ValidateSet("", "x86_64", "arm64")]
    [string]$Arch = ""
)

$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
$Commit = (Get-Content "$Root\native\GHOSTTY_COMMIT" -Raw).Trim()
$Work = if ($env:WORK) { $env:WORK } else { Join-Path $env:TEMP "retty-libghostty-build" }
if (-not $Arch) {
    $Arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x86_64" }
}
$Target = if ($Arch -eq "arm64") { "aarch64-windows-msvc" } else { "x86_64-windows-msvc" }
$OutDir = "$Root\native\windows-$Arch"

New-Item -ItemType Directory -Force -Path $Work, $OutDir | Out-Null
$GhosttyDir = Join-Path $Work "ghostty"
if (Test-Path (Join-Path $GhosttyDir ".git")) {
    git -C $GhosttyDir cat-file -e "$Commit^{tree}" 2>$null
    if ($LASTEXITCODE -ne 0) {
        git -C $GhosttyDir fetch --depth=1 origin $Commit
        if ($LASTEXITCODE -ne 0) {
            Remove-Item -Recurse -Force $GhosttyDir
        }
    }
}
if (-not (Test-Path (Join-Path $GhosttyDir ".git"))) {
    if (Test-Path $GhosttyDir) { Remove-Item -Recurse -Force $GhosttyDir }
    New-Item -ItemType Directory -Force -Path $GhosttyDir | Out-Null
    git -C $GhosttyDir init -q
    git -C $GhosttyDir remote add origin https://github.com/ghostty-org/ghostty.git
    git -C $GhosttyDir fetch --depth=1 origin $Commit
}
git -C $GhosttyDir checkout -f -q $Commit

Push-Location "$Work\ghostty"
try {
    zig build -Demit-lib-vt=true -Demit-xcframework=false -Doptimize=ReleaseFast -Dcpu=baseline "-Dtarget=$Target" --prefix "$Work\out"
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
