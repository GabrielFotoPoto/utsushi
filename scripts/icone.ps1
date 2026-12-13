# Regenere assets/icone/utsushi.ico a partir de la geometrie du logo (assets/logo/utsushi.svg, viewBox 64 x 64).
# Aucune dependance : System.Drawing (GDI+) de Windows PowerShell 5.1. Tailles : 16, 20, 24, 32, 48 (DIB 32 bits
# avec masque) et 256 (PNG). Les rectangles sont dessines tels que dans le SVG : si le SVG change, changer ici.
# Usage : powershell -NoProfile -File scripts/icone.ps1 [-Out assets/icone/utsushi.ico] [-PreviewDir dossier]
param(
  [string]$Out = (Join-Path $PSScriptRoot '..\assets\icone\utsushi.ico'),
  [string]$PreviewDir = ''
)
Add-Type -AssemblyName System.Drawing
$tuile = [System.Drawing.ColorTranslator]::FromHtml('#903fa6')
$papier = [System.Drawing.ColorTranslator]::FromHtml('#f6f0e4')
# (y, largeur) des sept traits, x = 17, hauteur 4,2, rayon 1.
$traits = @(@(13.1, 6), @(18.7, 14), @(24.3, 22), @(29.9, 30), @(35.5, 22), @(41.1, 14), @(46.7, 6))

function New-Arrondi([double]$x, [double]$y, [double]$w, [double]$h, [double]$r) {
  $d = 2 * $r
  $p = New-Object System.Drawing.Drawing2D.GraphicsPath
  $p.AddArc($x, $y, $d, $d, 180, 90); $p.AddArc($x + $w - $d, $y, $d, $d, 270, 90)
  $p.AddArc($x + $w - $d, $y + $h - $d, $d, $d, 0, 90); $p.AddArc($x, $y + $h - $d, $d, $d, 90, 90)
  $p.CloseFigure(); return $p
}
function New-Logo([int]$taille) {
  $bmp = New-Object System.Drawing.Bitmap $taille, $taille, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.SmoothingMode = 'AntiAlias'; $g.PixelOffsetMode = 'HighQuality'; $g.Clear([System.Drawing.Color]::Transparent)
  $g.ScaleTransform($taille / 64.0, $taille / 64.0)
  $b = New-Object System.Drawing.SolidBrush $tuile
  $path = New-Arrondi 2 2 60 60 10; $g.FillPath($b, $path); $b.Dispose(); $path.Dispose()
  $b = New-Object System.Drawing.SolidBrush $papier
  foreach ($t in $traits) { $path = New-Arrondi 17 $t[0] $t[1] 4.2 1; $g.FillPath($b, $path); $path.Dispose() }
  $b.Dispose(); $g.Dispose(); return $bmp
}
function Get-Dib([System.Drawing.Bitmap]$bmp) {
  $w = $bmp.Width; $h = $bmp.Height
  $rect = New-Object System.Drawing.Rectangle 0, 0, $w, $h
  $data = $bmp.LockBits($rect, 'ReadOnly', [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
  $pix = New-Object byte[] ($w * $h * 4)
  [System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $pix, 0, $pix.Length); $bmp.UnlockBits($data)
  $ms = New-Object System.IO.MemoryStream; $bw = New-Object System.IO.BinaryWriter $ms
  $bw.Write([int]40); $bw.Write([int]$w); $bw.Write([int](2 * $h)); $bw.Write([int16]1); $bw.Write([int16]32)
  $bw.Write([int]0); $bw.Write([int]($w * $h * 4)); $bw.Write([int]0); $bw.Write([int]0); $bw.Write([int]0); $bw.Write([int]0)
  for ($y = $h - 1; $y -ge 0; $y--) { $bw.Write($pix, $y * $w * 4, $w * 4) }
  $masque = New-Object byte[] ([int]([math]::Ceiling($w / 32.0)) * 4 * $h)
  $bw.Write($masque); $bw.Flush(); return , $ms.ToArray()
}
$tailles = 16, 20, 24, 32, 48, 256
$images = @()
foreach ($t in $tailles) {
  $bmp = New-Logo $t
  if ($PreviewDir) { New-Item -ItemType Directory -Force $PreviewDir | Out-Null; $bmp.Save((Join-Path $PreviewDir "icone-$t.png"), [System.Drawing.Imaging.ImageFormat]::Png) }
  if ($t -ge 256) { $ms = New-Object System.IO.MemoryStream; $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png); $images += , $ms.ToArray() }
  else { $images += , (Get-Dib $bmp) }
  $bmp.Dispose()
}
$ms = New-Object System.IO.MemoryStream; $bw = New-Object System.IO.BinaryWriter $ms
$bw.Write([int16]0); $bw.Write([int16]1); $bw.Write([int16]$tailles.Count)
$offset = 6 + 16 * $tailles.Count
for ($i = 0; $i -lt $tailles.Count; $i++) {
  $t = $tailles[$i]; $octet = if ($t -ge 256) { 0 } else { $t }
  $bw.Write([byte]$octet); $bw.Write([byte]$octet); $bw.Write([byte]0); $bw.Write([byte]0)
  $bw.Write([int16]1); $bw.Write([int16]32); $bw.Write([int]$images[$i].Length); $bw.Write([int]$offset)
  $offset += $images[$i].Length
}
foreach ($img in $images) { $bw.Write($img) }
$bw.Flush()
$dossier = Split-Path -Parent $Out; New-Item -ItemType Directory -Force $dossier | Out-Null
[System.IO.File]::WriteAllBytes([System.IO.Path]::GetFullPath($Out), $ms.ToArray())
"$Out : $($ms.Length) octets, tailles $($tailles -join ', ')"
