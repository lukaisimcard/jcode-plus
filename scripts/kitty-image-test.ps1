# Print an image with the Kitty graphics protocol (APC) to test inline images in jcode+.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\kitty-image-test.ps1 [-Path image.png|jpg] [-Hold]
param([string]$Path = "", [switch]$Hold)
Add-Type -AssemblyName System.Drawing

if ($Path -and (Test-Path $Path)) {
    $img = [System.Drawing.Image]::FromFile((Resolve-Path $Path))
} else {
    $img = New-Object System.Drawing.Bitmap 240, 160
    $g = [System.Drawing.Graphics]::FromImage($img)
    $g.Clear([System.Drawing.Color]::FromArgb(30, 30, 60))
    $g.FillEllipse([System.Drawing.Brushes]::OrangeRed, 20, 20, 120, 120)
    $g.FillRectangle([System.Drawing.Brushes]::DodgerBlue, 120, 40, 100, 90)
    $g.Dispose()
}
$ms = New-Object System.IO.MemoryStream
$img.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
$b64 = [Convert]::ToBase64String($ms.ToArray())

$esc = [char]27
$out = [Console]::OpenStandardOutput()
function Emit([string]$s) { $bytes = [Text.Encoding]::ASCII.GetBytes($s); $out.Write($bytes, 0, $bytes.Length) }

Emit "Kitty graphics test ($($img.Width)x$($img.Height) PNG, $($b64.Length) b64 bytes)`r`n"
$chunk = 4096
for ($i = 0; $i -lt $b64.Length; $i += $chunk) {
    $part = $b64.Substring($i, [Math]::Min($chunk, $b64.Length - $i))
    $more = if ($i + $chunk -lt $b64.Length) { 1 } else { 0 }
    $keys = if ($i -eq 0) { "a=T,f=100,q=2,m=$more" } else { "m=$more" }
    Emit "${esc}_G$keys;$part${esc}\"
}
Emit "`r`nEnd of image test`r`n"
$out.Flush()
if ($Hold) { Start-Sleep -Seconds 600 }
