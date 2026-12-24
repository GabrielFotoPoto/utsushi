# Fixtures du lot son S.3a (`tests/moteur_son.rs`)

Vidéos de synthèse 100 % fictives (mire `testsrc` 320x180 à 10 i/s, 3 s, H.264 baseline 4:2:0 8 bits ; sinus 440 Hz à
-40 dB, 48 kHz stéréo pour ne pas déranger pendant les tests), sans donnée réelle ni métadonnée.

- `ZZ-TEST-s3-h264-aac.mp4` : MP4, H.264 + AAC stéréo.
- `ZZ-TEST-s3-h264-ac3.mkv` : MKV, H.264 + AC-3 (décodé depuis le lot AC-3).
- `ZZ-TEST-r4-opus-puis-flac.mkv` : MKV, H.264 + piste Opus par défaut (illisible) + piste FLAC (bascule automatique R4).
- `ZZ-TEST-r4-opus-seul.mkv` : MKV, H.264 + Opus seul (aucune piste lisible : vidéo sans son et avis).

Régénération (ffmpeg dans le PATH, testé avec ffmpeg 9.1) : `powershell -NoProfile -File generate.ps1`.
- `ZZ-TEST-m1-trois-pistes.mkv` : MKV, H.264 + FLAC « Original » (défaut), Opus (illisible), FLAC mono 44,1 kHz « Commentary » (piste audio suivante, M.1).
- `ZZ-TEST-piste-finie-au-milieu.mkv` : image 40 s et trois pistes AAC (40 s par défaut, 10 s, 40 s) ; `ZZ-TEST-piste-defaut-courte.mkv` : piste par défaut de 10 s et seconde de 40 s (changement de piste).
