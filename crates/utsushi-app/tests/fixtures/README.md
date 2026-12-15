# Fixtures du lot son S.3a (`tests/moteur_son.rs`)

Vidéos de synthèse 100 % fictives (mire `testsrc` 320x180 à 10 i/s, 3 s, H.264 baseline 4:2:0 8 bits ; sinus 440 Hz à
-40 dB, 48 kHz stéréo pour ne pas déranger pendant les tests), sans donnée réelle ni métadonnée.

- `ZZ-TEST-s3-h264-aac.mp4` : MP4, H.264 + AAC stéréo.
- `ZZ-TEST-s3-h264-ac3.mkv` : MKV, H.264 + AC-3 (son refusé en S.2 : avis « son non pris en charge », vidéo lue).

Régénération (ffmpeg dans le PATH, testé avec ffmpeg 9.1) : `powershell -NoProfile -File generate.ps1`.
