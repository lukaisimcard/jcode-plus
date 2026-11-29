# Fetch the Windows Terminal ConPTY (conpty.dll + OpenConsole.exe) from NuGet and place it next
# to jcode-plus.exe. The bundled ConPTY forwards APC sequences (Kitty graphics protocol), which the
# ConPTY shipped with Windows strips, so inline images and Mermaid diagrams only render with it.
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts\fetch-conpty.ps1 [-Dest dir1,dir2] [-Version x.y.z]
param(
    [string[]]$Dest = @(),
    [string]$Version = "1.25.261109001",
    [string]$Arch = "x64"
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

if ($Dest.Count -eq 0) {
    $Dest = @("bin", "target\release", "target\debug", "target-gnu\release", "target-gnu\debug") |
        ForEach-Object { Join-Path $root $_ } | Where-Object { Test-Path $_ }
    if ($Dest.Count -eq 0) { $Dest = @(Join-Path $root "bin") }
}

$work = Join-Path $env:TEMP "jcode-plus-conpty-$Version"
$pkg = Join-Path $work "conpty.zip"
if (-not (Test-Path (Join-Path $work "runtimes"))) {
    New-Item -ItemType Directory -Force -Path $work | Out-Null
    $url = "https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/$Version/microsoft.windows.console.conpty.$Version.nupkg"
    Write-Host "Downloading $url"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $pkg
    Expand-Archive -Force -Path $pkg -DestinationPath $work
}

$dll = Join-Path $work "runtimes\win-$Arch\native\conpty.dll"
$exe = Join-Path $work "build\native\runtimes\$Arch\OpenConsole.exe"
foreach ($d in $Dest) {
    New-Item -ItemType Directory -Force -Path $d | Out-Null
    Copy-Item -Force $dll, $exe -Destination $d
    Write-Host "Installed conpty.dll + OpenConsole.exe -> $d"
}
