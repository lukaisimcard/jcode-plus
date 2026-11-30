# Regenerates the jcode+ app icon (minimal black and white).
# Outputs: alacritty/windows/jcode-plus.ico, extra/logo/jcode-plus.svg,
#          extra/logo/jcode-plus-{256,512,1024}.png
# Usage: powershell -NoProfile -ExecutionPolicy Bypass -File extra/logo/make-icon.ps1
Add-Type -AssemblyName System.Drawing
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)

# Geometry on a 1024 canvas (kept in sync with the SVG below).
$S = 1024
function Draw-Logo([int]$px) {
    $bmp = New-Object System.Drawing.Bitmap $px, $px, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'
    $g.PixelOffsetMode = 'HighQuality'
    $g.Clear([System.Drawing.Color]::Transparent)
    $k = $px / $S
    $g.ScaleTransform($k, $k)

    # Tile: black squircle with a hairline grey edge so it reads on dark taskbars.
    $inset = 40; $r = 230; $w = $S - 2 * $inset
    $tile = New-Object System.Drawing.Drawing2D.GraphicsPath
    $tile.AddArc($inset, $inset, 2 * $r, 2 * $r, 180, 90)
    $tile.AddArc($inset + $w - 2 * $r, $inset, 2 * $r, 2 * $r, 270, 90)
    $tile.AddArc($inset + $w - 2 * $r, $inset + $w - 2 * $r, 2 * $r, 2 * $r, 0, 90)
    $tile.AddArc($inset, $inset + $w - 2 * $r, 2 * $r, 2 * $r, 90, 90)
    $tile.CloseFigure()
    $g.FillPath((New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::FromArgb(255, 10, 10, 10))), $tile)
    $edgeW = [Math]::Max(12, 1.2 / $k)
    $g.DrawPath((New-Object System.Drawing.Pen ([System.Drawing.Color]::FromArgb(255, 58, 58, 58)), $edgeW), $tile)

    $white = New-Object System.Drawing.SolidBrush ([System.Drawing.Color]::White)
    # "j": dot, stem, and a quarter-turn hook.
    $g.FillEllipse($white, 346, 236, 112, 112)
    $pen = New-Object System.Drawing.Pen ([System.Drawing.Color]::White), 112
    $pen.StartCap = 'Flat'; $pen.EndCap = 'Flat'
    $j = New-Object System.Drawing.Drawing2D.GraphicsPath
    $j.AddLine(402, 410, 402, 640)
    $j.AddArc(182, 530, 220, 220, 0, 90)
    $j.AddLine(292, 750, 230, 750)
    # GDI+ arcs run clockwise from the +x axis; the path above bends down-left.
    $g.DrawPath($pen, $j)
    # "+"
    $g.FillRectangle($white, 556, 400, 248, 72)
    $g.FillRectangle($white, 644, 312, 72, 248)
    $g.Dispose()
    return $bmp
}

function Png-Bytes($bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    return , $ms.ToArray()
}

$logoDir = Join-Path $root 'extra\logo'
foreach ($n in 256, 512, 1024) {
    $b = Draw-Logo $n
    $b.Save((Join-Path $logoDir "jcode-plus-$n.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $b.Dispose()
}

# ICO with PNG-compressed entries (supported since Windows Vista).
$sizes = 16, 20, 24, 32, 40, 48, 64, 128, 256
$pngs = foreach ($n in $sizes) { $b = Draw-Logo $n; , (Png-Bytes $b); $b.Dispose() }
$ms = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter $ms
$bw.Write([UInt16]0); $bw.Write([UInt16]1); $bw.Write([UInt16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $n = $sizes[$i]; $len = $pngs[$i].Length
    $bw.Write([byte]($n % 256)); $bw.Write([byte]($n % 256)); $bw.Write([byte]0); $bw.Write([byte]0)
    $bw.Write([UInt16]1); $bw.Write([UInt16]32); $bw.Write([UInt32]$len); $bw.Write([UInt32]$offset)
    $offset += $len
}
foreach ($p in $pngs) { $bw.Write($p) }
$bw.Flush()
[IO.File]::WriteAllBytes((Join-Path $root 'alacritty\windows\jcode-plus.ico'), $ms.ToArray())
'ok'
