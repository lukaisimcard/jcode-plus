# Build the jcode+ release artifacts:
#   dist\jcode-plus-<version>-windows-x64-portable.zip   unzip and run (settings stay in the folder)
#   dist\jcode-plus-<version>-setup-x64.exe              installer (per user, no admin by default)
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts\package.ps1 -Version 0.1.0 [-Toolchain gnu|msvc] [-SkipBuild]
# Needs Inno Setup 6 (winget install JRSoftware.InnoSetup) for the installer; without it only
# the zip is produced.
param(
    [Parameter(Mandatory = $true)][string]$Version,
    [ValidateSet("gnu", "msvc")][string]$Toolchain = "gnu",
    [switch]$SkipBuild,
    [string]$TargetDir = ""
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$Version = $Version.TrimStart('v')
$dist = Join-Path $root "dist"
$stage = Join-Path $dist "jcode-plus"

if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
if ($SkipBuild) {
    $target = if ($TargetDir) { $TargetDir } elseif ($Toolchain -eq "gnu") { Join-Path $root "target-gnu" } else { Join-Path $root "target" }
    $rel = Join-Path $target "release"
    Write-Warning "-SkipBuild: the auto-updater only works if that binary was built with -Version $Version (JCODE_PLUS_VERSION)"
    Copy-Item (Join-Path $rel "jcode-plus.exe") $stage
    & (Join-Path $PSScriptRoot "fetch-conpty.ps1") -Dest @($stage)
} else {
    $bargs = @{ Toolchain = $Toolchain; Out = $stage; Version = $Version }
    if ($TargetDir) { $bargs.TargetDir = $TargetDir }
    & (Join-Path $PSScriptRoot "build-release.ps1") @bargs
    if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) { throw "build failed" }
}
foreach ($f in "jcode-plus.exe", "conpty.dll", "OpenConsole.exe") {
    if (-not (Test-Path (Join-Path $stage $f))) { throw "missing $f" }
}
Copy-Item (Join-Path $root "README.md"), (Join-Path $root "LICENSE-APACHE"), (Join-Path $root "LICENSE-MIT") $stage
Copy-Item (Join-Path $root "alacritty_terminal\assets\conpty\NOTICE.txt") (Join-Path $stage "CONPTY-NOTICE.txt")

# Installer first (it must not contain the portable marker).
$iscc = @(
    (Get-Command iscc.exe -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source),
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if ($iscc) {
    & $iscc /Q "/DAppVersion=$Version" "/DSourceDir=$stage" "/DOutputDir=$dist" (Join-Path $root "installer\jcode-plus.iss")
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed ($LASTEXITCODE)" }
    Write-Host "Installer: $dist\jcode-plus-$Version-setup-x64.exe"
} else {
    Write-Warning "Inno Setup not found, skipping the installer"
}

# Portable zip: the marker keeps settings in .jcode-plus\ next to the exe.
Set-Content -Path (Join-Path $stage "portable.txt") -Encoding ASCII -Value @"
This copy of jcode+ is portable: settings, themes and the saved workspace live in the
.jcode-plus folder next to jcode-plus.exe. Delete this file to use %APPDATA%\jcode+ instead.
"@
$zip = Join-Path $dist "jcode-plus-$Version-windows-x64-portable.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
Write-Host "Portable zip: $zip"
