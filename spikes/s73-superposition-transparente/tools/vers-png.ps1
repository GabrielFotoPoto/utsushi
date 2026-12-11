# Convertit les fichiers bruts .bgra du spike S73 (largeur et hauteur u32, puis octets B,G,R,A) en PNG, puis supprime
# les bruts. Usage : powershell -File tools/vers-png.ps1 captures/<dossier>
param([Parameter(Mandatory)][string]$Dossier, [int]$LargeurMax = 960)
Add-Type -AssemblyName System.Drawing
foreach ($f in Get-ChildItem -Path $Dossier -Filter *.bgra) {
    $octets = [System.IO.File]::ReadAllBytes($f.FullName)
    $w = [BitConverter]::ToUInt32($octets, 0); $h = [BitConverter]::ToUInt32($octets, 4)
    $bmp = New-Object System.Drawing.Bitmap($w, $h, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $data = $bmp.LockBits((New-Object System.Drawing.Rectangle(0, 0, $w, $h)), [System.Drawing.Imaging.ImageLockMode]::WriteOnly, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    [System.Runtime.InteropServices.Marshal]::Copy($octets, 8, $data.Scan0, [int]($w * $h * 4))
    $bmp.UnlockBits($data)
    $cible = $bmp
    if ($w -gt $LargeurMax) {
        $h2 = [int]($h * $LargeurMax / $w)
        $cible = New-Object System.Drawing.Bitmap($LargeurMax, $h2, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $g = [System.Drawing.Graphics]::FromImage($cible); $g.InterpolationMode = 'HighQualityBicubic'
        $g.DrawImage($bmp, 0, 0, $LargeurMax, $h2); $g.Dispose()
    }
    $png = [System.IO.Path]::ChangeExtension($f.FullName, '.png')
    $cible.Save($png, [System.Drawing.Imaging.ImageFormat]::Png)
    if ($cible -ne $bmp) { $cible.Dispose() }
    $bmp.Dispose()
    Remove-Item $f.FullName
    "$png ($w x $h)"
}
