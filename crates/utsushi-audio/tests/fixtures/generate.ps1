# Génère les fixtures audio synthétiques (signaux fictifs, sans donnée réelle)
# utilisées par crates/utsushi-audio/tests/son_s2.rs (CS4 et CS5).
#
# Prérequis : ffmpeg dans le PATH (testé avec ffmpeg 9.1-full_build-www.gyan.dev).
# Usage : powershell -NoProfile -ExecutionPolicy Bypass -File crates/utsushi-audio/tests/fixtures/generate.ps1

$ErrorActionPreference = "Stop"

$Dir = $PSScriptRoot
$TempWav = Join-Path $Dir "ZZ-TEST-s2-tmp.wav"

function Invoke-Ffmpeg {
    param([string[]]$Arguments)
    & ffmpeg -hide_banner -loglevel error -y @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "ffmpeg a echoue avec le code $LASTEXITCODE : $($Arguments -join ' ')"
    }
}

try {
    # AVI H.264 + AAC (tests/avi_aac.rs) : salves à 0,5 s, 3 s et 5,5 s.
    $AviLc = Join-Path $Dir "ZZ-TEST-aac-avi-lc.avi"
    $Adts = Join-Path ([System.IO.Path]::GetTempPath()) "ZZ-TEST-aac-avi.aac"
    Invoke-Ffmpeg @(
        "-f", "lavfi", "-i", "testsrc=s=64x64:r=10:d=6",
        "-f", "lavfi", "-i", "aevalsrc=0.8*sin(2*PI*1000*t)*(between(t\,0.5\,0.55)+between(t\,3\,3.05)+between(t\,5.5\,5.55)):s=48000:d=6:c=mono",
        "-map", "0:v", "-map", "1:a", "-c:v", "libx264", "-preset", "veryslow", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", "96k", "-ac", "2", "-map_metadata", "-1", "-fflags", "+bitexact", $AviLc
    )
    Invoke-Ffmpeg @("-i", $AviLc, "-map", "0:a", "-c", "copy", "-f", "adts", $Adts)
    Invoke-Ffmpeg @(
        "-i", $AviLc, "-i", $Adts, "-map", "0:v", "-map", "1:a", "-c", "copy", "-tag:a", "0x1610",
        "-map_metadata", "-1", "-fflags", "+bitexact", (Join-Path $Dir "ZZ-TEST-aac-avi-adts.avi")
    )

    # AVI AAC 44,1 kHz sans image : cadence du conteneur écrite par ffmpeg.
    Invoke-Ffmpeg @(
        "-f", "lavfi", "-i", "aevalsrc=0.5*sin(2*PI*1000*t):s=44100:d=0.5:c=stereo",
        "-c:a", "aac", "-b:a", "96k", "-map_metadata", "-1", "-fflags", "+bitexact", (Join-Path $Dir "ZZ-TEST-aac-avi-441.avi")
    )

    # Signal de référence : sinus pur 440 Hz, amplitude 0.5, stéréo 48 kHz, 0.25 s (12 000 trames, 99 périodes exactes sur 90 %).
    # Le WAV n'est pas versionné : il est généré en Rust pur dans son_s2.rs.
    Invoke-Ffmpeg @(
        "-f", "lavfi",
        "-i", "aevalsrc=0.5*sin(2*PI*440*t)|0.5*sin(2*PI*440*t):s=48000:d=0.25:c=stereo",
        "-c:a", "pcm_s16le",
        "-map_metadata", "-1",
        $TempWav
    )

    # CS4 : formats décodés (FLAC, Vorbis, MP3 sur 0.25 s ; MP4 AAC sur 0.5 s pour dépasser le priming MDCT de 1024 trames).
    Invoke-Ffmpeg @("-i", $TempWav, "-map_metadata", "-1", "-c:a", "flac", "-compression_level", "8", (Join-Path $Dir "ZZ-TEST-s2-sine.flac"))
    Invoke-Ffmpeg @("-i", $TempWav, "-map_metadata", "-1", "-c:a", "libvorbis", "-q:a", "5", (Join-Path $Dir "ZZ-TEST-s2-sine.ogg"))
    Invoke-Ffmpeg @("-i", $TempWav, "-map_metadata", "-1", "-c:a", "libmp3lame", "-b:a", "128k", (Join-Path $Dir "ZZ-TEST-s2-sine.mp3"))
    Invoke-Ffmpeg @(
        "-f", "lavfi",
        "-i", "aevalsrc=0.5*sin(2*PI*440*t)|0.5*sin(2*PI*440*t):s=48000:d=0.5:c=stereo",
        "-map_metadata", "-1",
        "-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart",
        (Join-Path $Dir "ZZ-TEST-s2-sine-aac.mp4")
    )

    # CS5 : formats refusés (courts, 0.1 s, signal synthétique 440 Hz).
    $ShortSrc = "aevalsrc=0.5*sin(2*PI*440*t)|0.5*sin(2*PI*440*t):s=48000:d=0.1:c=stereo"
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $ShortSrc, "-map_metadata", "-1", "-c:a", "ac3", "-b:a", "96k", "-movflags", "+faststart", (Join-Path $Dir "ZZ-TEST-s2-ac3.mp4"))
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $ShortSrc, "-map_metadata", "-1", "-c:a", "eac3", "-b:a", "96k", "-movflags", "+faststart", (Join-Path $Dir "ZZ-TEST-s2-eac3.mp4"))
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $ShortSrc, "-map_metadata", "-1", "-c:a", "libopus", "-b:a", "32k", (Join-Path $Dir "ZZ-TEST-s2-opus.ogg"))
    Invoke-Ffmpeg @(
        "-f", "lavfi",
        "-i", "sine=frequency=440:sample_rate=48000:duration=0.1",
        "-af", "pan=7.1|c0=c0|c1=c0|c2=c0|c3=c0|c4=c0|c5=c0|c6=c0|c7=c0",
        "-map_metadata", "-1",
        "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart",
        (Join-Path $Dir "ZZ-TEST-s2-aac71.mp4")
    )

    # Lot B (multicanal -> stereo BS.775) : un sinus par canal a amplitude 0.25 (FL=300, FR=500, FC=700, LFE=90, BL=1100, BR=1300, SL=1700, SR=1900).
    $Src51 = "aevalsrc=0.25*sin(2*PI*300*t)|0.25*sin(2*PI*500*t)|0.25*sin(2*PI*700*t)|0.25*sin(2*PI*90*t)|0.25*sin(2*PI*1100*t)|0.25*sin(2*PI*1300*t):s=48000:d=0.5:c=5.1"
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $Src51, "-map_metadata", "-1", "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart", (Join-Path $Dir "ZZ-TEST-51.m4a"))
    $Src51Short = "aevalsrc=0.25*sin(2*PI*300*t)|0.25*sin(2*PI*500*t)|0.25*sin(2*PI*700*t)|0.25*sin(2*PI*90*t)|0.25*sin(2*PI*1100*t)|0.25*sin(2*PI*1300*t):s=48000:d=0.15:c=5.1"
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $Src51Short, "-map_metadata", "-1", "-c:a", "flac", "-sample_fmt", "s16", "-compression_level", "8", (Join-Path $Dir "ZZ-TEST-51.flac"))
    $Src71Short = "aevalsrc=0.25*sin(2*PI*300*t)|0.25*sin(2*PI*500*t)|0.25*sin(2*PI*700*t)|0.25*sin(2*PI*90*t)|0.25*sin(2*PI*1100*t)|0.25*sin(2*PI*1300*t)|0.25*sin(2*PI*1700*t)|0.25*sin(2*PI*1900*t):s=48000:d=0.15:c=7.1"
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $Src71Short, "-map_metadata", "-1", "-c:a", "flac", "-sample_fmt", "s16", "-compression_level", "8", (Join-Path $Dir "ZZ-TEST-71.flac"))
    # Lot AC-3 (tests/ac3_eac3.rs) : 5.1 avec sinus 440 Hz sur FL et 880 Hz sur FC, et stereo E-AC-3.
    $SrcAc3 = "aevalsrc=0.5*sin(2*PI*440*t)|0|0.5*sin(2*PI*880*t)|0|0|0:s=48000:d=0.5:c=5.1"
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $SrcAc3, "-map_metadata", "-1", "-c:a", "ac3", "-b:a", "384k", (Join-Path $Dir "ZZ-TEST-lotac3-ac3-51.mkv"))
    Invoke-Ffmpeg @("-f", "lavfi", "-i", $SrcAc3, "-map_metadata", "-1", "-c:a", "eac3", "-b:a", "384k", (Join-Path $Dir "ZZ-TEST-lotac3-eac3-51.mkv"))
    Invoke-Ffmpeg @("-f", "lavfi", "-i", "aevalsrc=0.5*sin(2*PI*440*t)|0.25*sin(2*PI*880*t):s=48000:d=0.5:c=stereo", "-map_metadata", "-1", "-c:a", "eac3", "-b:a", "128k", (Join-Path $Dir "ZZ-TEST-lotac3-eac3-stereo.mkv"))
    # Changement de piste (tests/piste_audio.rs) : une seconde piste audio plus courte que le fichier.
    Invoke-Ffmpeg @("-f", "lavfi", "-i", "color=c=black:s=64x64:r=10:d=2", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2", "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000:duration=0.5", "-map", "0", "-map", "1", "-map", "2", "-map_metadata", "-1", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "flac", "-sample_fmt", "s16", (Join-Path $Dir "ZZ-TEST-piste-courte.mkv"))

    # Sauts MP4/MOV/M4A au-dela d'une piste plus courte (tests/saut_mp4.rs) : son de 12 s, image et sous-titre de 3 s.
    $Son = "sine=frequency=440:sample_rate=48000:duration=12"
    $Image = "color=size=64x64:rate=2:duration=3"
    $Aac = @("-map_metadata", "-1", "-c:a", "aac", "-b:a", "32k")
    foreach ($Nom in @("ZZ-TEST-saut-image-courte.mp4", "ZZ-TEST-saut-image-courte.mov")) {
        Invoke-Ffmpeg (@("-f", "lavfi", "-i", $Son, "-f", "lavfi", "-i", $Image, "-map", "1:v", "-map", "0:a") + $Aac + @("-c:v", "mpeg4", (Join-Path $Dir $Nom)))
    }
    $Srt = Join-Path ([IO.Path]::GetTempPath()) "ZZ-TEST-saut.srt"
    Set-Content -Encoding ascii -Path $Srt -Value "1", "00:00:00,000 --> 00:00:03,000", "ZZ-TEST"
    Invoke-Ffmpeg (@("-f", "lavfi", "-i", $Son, "-i", $Srt, "-map", "0:a", "-map", "1:s") + $Aac + @("-c:s", "mov_text", "-f", "mp4", (Join-Path $Dir "ZZ-TEST-saut-sous-titre-court.m4a")))
    Invoke-Ffmpeg (@("-f", "lavfi", "-i", $Son, "-f", "lavfi", "-i", "sine=frequency=880:sample_rate=48000:duration=5", "-f", "lavfi", "-i", $Image, "-map", "2:v", "-map", "0:a", "-map", "1:a") + $Aac + @("-c:v", "mpeg4", (Join-Path $Dir "ZZ-TEST-saut-deux-pistes.mp4")))
    Invoke-Ffmpeg (@("-f", "lavfi", "-i", $Son, "-f", "lavfi", "-i", $Image, "-map", "1:v", "-map", "0:a") + $Aac + @("-c:v", "mpeg4", "-movflags", "frag_keyframe+empty_moov+default_base_moof", "-g", "2", (Join-Path $Dir "ZZ-TEST-saut-fragmente.mp4")))
    Invoke-Ffmpeg @("-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=0.6", "-f", "lavfi", "-i", "color=size=16x16:rate=10:duration=0.2", "-map", "1:v", "-map", "0:a", "-map_metadata", "-1", "-c:a", "aac", "-b:a", "16k", "-c:v", "mpeg4", (Join-Path $Dir "ZZ-TEST-saut-petit.mp4"))
}
finally {
    if (Test-Path $TempWav) {
        Remove-Item -Force $TempWav
    }
}

# Lot D-a (reprise) : son plus court que l'image, et sous-titre integre qui finit a 3 s.
$gris = @("-f", "lavfi", "-i", "color=c=gray:s=64x64:r=2:d=40")
$x264 = @("-c:v", "libx264", "-pix_fmt", "yuv420p", "-g", "2", "-c:a", "aac", "-b:a", "32k", "-ac", "1")
foreach ($ext in "mp4", "mkv") {
    Invoke-Ffmpeg ($gris + @("-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=10", "-map", "0:v", "-map", "1:a") + $x264 + @((Join-Path $Dir "ZZ-TEST-son-court.$ext")))
}
$Srt = Join-Path $Dir "ZZ-TEST-s3s-tmp.srt"
Set-Content -Path $Srt -Encoding ascii -Value "1", "00:00:00,500 --> 00:00:03,000", "ZZ-TEST sous-titre fictif"
Invoke-Ffmpeg ($gris + @("-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=40", "-i", $Srt, "-map", "0:v", "-map", "1:a", "-map", "2:s") + $x264 + @("-c:s", "mov_text", (Join-Path $Dir "ZZ-TEST-sous-titre-court.mp4")))
Remove-Item -Force $Srt

Get-ChildItem -Path $Dir -Filter "ZZ-TEST-s2-*" | Select-Object Name, Length | Format-Table -AutoSize
