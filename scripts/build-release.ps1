# Build an optimized jcode+ release and bundle the Windows Terminal ConPTY next to it.
# Without conpty.dll + OpenConsole.exe beside jcode-plus.exe, inline images and Mermaid
# diagrams do not render (the ConPTY shipped with Windows strips Kitty graphics sequences).
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1 [-Toolchain gnu|msvc] [-Out dir] [-Version x.y.z]
# -Version is baked into the binary (JCODE_PLUS_VERSION) so the auto-updater knows which release
# it is; builds without it are development builds that never update themselves.
param(
    [ValidateSet("gnu", "msvc")]
    [string]$Toolchain = "gnu",
    [string]$Out = "",
    # Cargo target dir (default target-gnu / target); use another one while jcode+ is running.
    [string]$TargetDir = "",
    [string]$Version = ""
)
$ErrorActionPreference = "Stop"
if ($Version) { $env:JCODE_PLUS_VERSION = $Version.TrimStart('v') } else { Remove-Item Env:JCODE_PLUS_VERSION -ErrorAction SilentlyContinue }
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if ($Toolchain -eq "gnu") {
        $targetDir = if ($TargetDir) { $TargetDir } else { Join-Path $root "target-gnu" }
        & cargo +1.98.1-x86_64-pc-windows-gnu build --release -p alacritty --bin jcode-plus --target-dir $targetDir
    } else {
        $targetDir = if ($TargetDir) { $TargetDir } else { Join-Path $root "target" }
        & cargo build --release -p alacritty --bin jcode-plus --target-dir $targetDir
    }
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }

    $releaseDir = Join-Path $targetDir "release"
    $dests = @($releaseDir)
    if ($Out) {
        New-Item -ItemType Directory -Force -Path $Out | Out-Null
        Copy-Item -Force (Join-Path $releaseDir "jcode-plus.exe") -Destination $Out
        $dests += $Out
    }

    & (Join-Path $PSScriptRoot "fetch-conpty.ps1") -Dest $dests
    foreach ($d in $dests) {
        foreach ($f in "jcode-plus.exe", "conpty.dll", "OpenConsole.exe") {
            if (-not (Test-Path (Join-Path $d $f))) { throw "missing $f in $d" }
        }
        Write-Host "Bundle OK: $d"
    }
} finally {
    Pop-Location
}
