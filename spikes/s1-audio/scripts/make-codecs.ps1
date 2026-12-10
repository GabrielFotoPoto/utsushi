# Genere, a partir du programme 5.1 de synthese, un fichier par codec multicanal, plus la reference
# decodee par ffmpeg (ffmpeg ne sert qu'a fabriquer les fichiers de test, ce n'est pas une dependance).
# Usage : cargo run --release -- gen out 20 ; powershell -File scripts/make-codecs.ps1 out
param([string]$Dir = "out")
$ErrorActionPreference = "Continue"
New-Item -ItemType Directory -Force (Join-Path $Dir "ref") | Out-Null
$prog = Join-Path $Dir "programme-51.wav"
$tones = Join-Path $Dir "tons-51.wav"
# Six sinus purs (un par canal) : contenu tonal, ou deux decodeurs corrects doivent s'accorder a plus de 90 dB.
& ffmpeg -y -hide_banner -loglevel error -f lavfi -i "aevalsrc=0.2*sin(2*PI*330*t)|0.2*sin(2*PI*440*t)|0.2*sin(2*PI*550*t)|0.2*sin(2*PI*50*t)|0.2*sin(2*PI*660*t)|0.2*sin(2*PI*770*t):s=48000:c=5.1:d=10" -c:a pcm_f32le $tones
$pan71 = "pan=7.1|FL=FL|FR=FR|FC=FC|LFE=LFE|BL=BL|BR=BR|SL=BL|SR=BR"
$jobs = @(
  @{ s = $prog;  n = "flac51.flac";  a = @("-c:a","flac") },
  @{ s = $prog;  n = "aac51.m4a";    a = @("-c:a","aac","-b:a","448k") },
  @{ s = $prog;  n = "vorbis51.ogg"; a = @("-c:a","libvorbis","-q:a","6") },
  @{ s = $prog;  n = "opus51.mka";   a = @("-c:a","libopus","-b:a","384k","-mapping_family","1") },
  @{ s = $prog;  n = "ac3-51.ac3";   a = @("-c:a","ac3","-b:a","448k","-f","ac3") },
  @{ s = $prog;  n = "eac3-51.eac3"; a = @("-c:a","eac3","-b:a","448k","-f","eac3") },
  @{ s = $prog;  n = "ac3-51.mkv";   a = @("-c:a","ac3","-b:a","448k") },
  @{ s = $prog;  n = "ac3-51.mp4";   a = @("-c:a","ac3","-b:a","448k") },
  @{ s = $prog;  n = "dts51.dts";    a = @("-c:a","dca","-strict","-2","-b:a","768k","-f","dts") },
  @{ s = $prog;  n = "truehd51.mka"; a = @("-c:a","truehd","-strict","-2") },
  @{ s = $prog;  n = "flac71.flac";  a = @("-af",$pan71,"-c:a","flac") },
  @{ s = $prog;  n = "aac71.m4a";    a = @("-af",$pan71,"-c:a","aac","-b:a","640k") },
  @{ s = $tones; n = "tons-ac3.ac3";   a = @("-c:a","ac3","-b:a","448k","-f","ac3") },
  @{ s = $tones; n = "tons-eac3.eac3"; a = @("-c:a","eac3","-b:a","448k","-f","eac3") },
  @{ s = $tones; n = "tons-ac3.mp4";   a = @("-c:a","ac3","-b:a","448k") }
)
foreach ($j in $jobs) {
  $out = Join-Path $Dir $j.n
  & ffmpeg -y -hide_banner -loglevel error -i $j.s @($j.a) $out
  if (Test-Path $out) {
    & ffmpeg -y -hide_banner -loglevel error -i $out -c:a pcm_f32le (Join-Path $Dir "ref/$($j.n).wav")
  } else { Write-Host "ffmpeg n'a pas produit $($j.n)" }
}
