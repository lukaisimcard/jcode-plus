# Kitty Unicode placeholder test (U=1 virtual placement + U+10EEEE cells), like jcode's Mermaid output.
param([switch]$Hold)
Add-Type -AssemblyName System.Drawing
$img = New-Object System.Drawing.Bitmap 160, 64
$g = [System.Drawing.Graphics]::FromImage($img)
$g.Clear([System.Drawing.Color]::FromArgb(20, 90, 40))
$g.FillEllipse([System.Drawing.Brushes]::Gold, 8, 8, 48, 48)
$g.Dispose()
$ms = New-Object System.IO.MemoryStream
$img.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
$b64 = [Convert]::ToBase64String($ms.ToArray())
$esc = [char]27
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$out = [Console]::OpenStandardOutput()
function Emit([string]$s) { $b = [Text.Encoding]::UTF8.GetBytes($s); $out.Write($b, 0, $b.Length) }
$id = 7
Emit "${esc}_Ga=T,U=1,i=$id,f=100,c=8,r=2,q=2;$b64${esc}\"
Emit "Placeholder test`r`n"
$ph = [char]::ConvertFromUtf32(0x10EEEE)
$dia = @([char]::ConvertFromUtf32(0x0305), [char]::ConvertFromUtf32(0x030D))
for ($r = 0; $r -lt 2; $r++) {
    Emit "${esc}[38;5;${id}m"
    for ($c = 0; $c -lt 8; $c++) { Emit "$ph$($dia[$r])" }
    Emit "${esc}[39m`r`n"
}
Emit "End`r`n"
$out.Flush()
if ($Hold) { Start-Sleep -Seconds 600 }
