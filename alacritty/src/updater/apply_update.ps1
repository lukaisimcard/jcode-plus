# jcode+ update helper (Windows). Started detached by jcode+ when it quits with a downloaded
# update: waits for jcode+ to exit, installs the update and optionally starts jcode+ again.
# Kind "installer" runs the Inno Setup installer silently (it keeps the install folder, tasks
# and shortcuts of the previous install); kind "zip" extracts the portable zip over AppDir.
param(
    [int]$ProcId,
    [string]$Kind,
    [string]$Asset,
    [string]$AppDir,
    [string]$Exe,
    [string]$Version,
    [int]$Relaunch = 0,
    [string]$Scope = 'CURRENTUSER'
)
$ErrorActionPreference = 'Stop'
$log = Join-Path $PSScriptRoot 'update.log'
$failed = Join-Path $PSScriptRoot 'failed.txt'
function Log([string]$m) { Add-Content -Path $log -Value ("{0:yyyy-MM-dd HH:mm:ss} {1}" -f (Get-Date), $m) }

try {
    Log "updating to $Version ($Kind) in $AppDir"
    try { Wait-Process -Id $ProcId -Timeout 120 -ErrorAction SilentlyContinue } catch {}
    # The bundled ConPTY host (OpenConsole.exe) can outlive jcode+ by a moment.
    Start-Sleep -Milliseconds 700
    if ($Kind -eq 'installer') {
        $setupArgs = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CLOSEAPPLICATIONS', "/$Scope")
        $p = Start-Process -FilePath $Asset -ArgumentList $setupArgs -Wait -PassThru
        if ($p.ExitCode -ne 0) { throw "installer exit code $($p.ExitCode)" }
    } elseif ($Kind -eq 'zip') {
        $tmp = Join-Path $PSScriptRoot 'extract'
        if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
        Expand-Archive -Path $Asset -DestinationPath $tmp -Force
        for ($i = 0; ; $i++) {
            try {
                Copy-Item -Path (Join-Path $tmp '*') -Destination $AppDir -Recurse -Force
                break
            } catch {
                if ($i -ge 30) { throw }
                Start-Sleep -Milliseconds 500
            }
        }
        Remove-Item -Recurse -Force $tmp
    } else {
        throw "unknown update kind $Kind"
    }
    Remove-Item -Force $Asset -ErrorAction SilentlyContinue
    Remove-Item -Force $failed -ErrorAction SilentlyContinue
    Log "updated to $Version"
} catch {
    Log "update to $Version failed: $_"
    Set-Content -Path $failed -Value $Version
}
if ($Relaunch -eq 1) {
    try { Start-Process -FilePath $Exe -WorkingDirectory (Split-Path -Parent $Exe) } catch { Log "relaunch failed: $_" }
}
