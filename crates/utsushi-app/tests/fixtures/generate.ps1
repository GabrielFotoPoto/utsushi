# Génère les vidéos de synthèse du lot son S.3a (signaux fictifs, sans donnée réelle).
# Prérequis : ffmpeg dans le PATH. Usage : powershell -NoProfile -ExecutionPolicy Bypass -File generate.ps1
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$video = @("-f", "lavfi", "-i", "testsrc=size=320x180:rate=10:duration=3")
$audio = @("-f", "lavfi", "-i", "aevalsrc=0.01*sin(2*PI*440*t)|0.01*sin(2*PI*440*t):s=48000:d=3:c=stereo")
$encode = @("-c:v", "libx264", "-profile:v", "baseline", "-pix_fmt", "yuv420p", "-g", "10", "-map_metadata", "-1")

function Invoke-Ffmpeg([string[]]$Arguments) {
    & ffmpeg -hide_banner -loglevel error -y @Arguments
    if ($LASTEXITCODE -ne 0) { throw "ffmpeg a echoue ($LASTEXITCODE) : $($Arguments -join ' ')" }
}

Invoke-Ffmpeg ($video + $audio + $encode + @("-c:a", "aac", "-b:a", "64k", "-movflags", "+faststart", "ZZ-TEST-s3-h264-aac.mp4"))
Invoke-Ffmpeg ($video + $audio + $encode + @("-c:a", "ac3", "-b:a", "96k", "ZZ-TEST-s3-h264-ac3.mkv"))
$audio51 = @("-f", "lavfi", "-i", "aevalsrc=0.01*sin(2*PI*300*t)|0.01*sin(2*PI*500*t)|0.01*sin(2*PI*700*t)|0.01*sin(2*PI*90*t)|0.01*sin(2*PI*1100*t)|0.01*sin(2*PI*1300*t):s=48000:d=3:c=5.1")
Invoke-Ffmpeg ($video + $audio51 + $encode + @("-c:a", "aac", "-b:a", "128k", "ZZ-TEST-s3-h264-aac51.mkv"))
