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

# Lot R4 (bascule automatique de piste audio) : piste par defaut illisible (Opus) puis FLAC ; Opus seul.
$opus = @("-f", "lavfi", "-i", "aevalsrc=0.2*sin(2*PI*660*t)|0.2*sin(2*PI*660*t):s=48000:d=3:c=stereo")
$flac = @("-f", "lavfi", "-i", "aevalsrc=0.2*sin(2*PI*440*t)|0.2*sin(2*PI*440*t):s=48000:d=3:c=stereo")
Invoke-Ffmpeg ($video + $opus + $flac + @("-map", "0:v", "-map", "1:a", "-map", "2:a") + $encode + @("-c:a:0", "libopus", "-c:a:1", "flac", "-disposition:a:0", "default", "-disposition:a:1", "0", "ZZ-TEST-r4-opus-puis-flac.mkv"))
Invoke-Ffmpeg ($video + $opus + $encode + @("-c:a", "libopus", "ZZ-TEST-r4-opus-seul.mkv"))
