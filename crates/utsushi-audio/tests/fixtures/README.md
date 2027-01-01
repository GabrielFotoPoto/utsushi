# Fixtures audio S.2 (`crates/utsushi-audio/tests/son_s2.rs`)

Signaux de synthèse 100 % fictifs (sinusoïde pure 440 Hz, amplitude 0.5, 48 kHz), sans donnée réelle ni métadonnée.
Ces fichiers sont versionnés pour que les tests d'intégration S.2 (`CS4`, `CS5`) s'exécutent sans `ffmpeg` ni téléchargement externe (en local comme en CI).

## Contenu

- `ZZ-TEST-s2-sine.flac` : sinus 440 Hz stéréo 48 kHz, 0.25 s, FLAC (`-c:a flac -compression_level 8`)
- `ZZ-TEST-s2-sine.ogg` : sinus 440 Hz stéréo 48 kHz, 0.25 s, Vorbis (`-c:a libvorbis -q:a 5`)
- `ZZ-TEST-s2-sine.mp3` : sinus 440 Hz stéréo 48 kHz, 0.25 s, MP3 (`-c:a libmp3lame -b:a 128k`)
- `ZZ-TEST-s2-sine-aac.mp4` : sinus 440 Hz stéréo 48 kHz, 0.5 s, MP4 AAC (`-c:a aac -b:a 128k -movflags +faststart`)
- `ZZ-TEST-s2-ac3.mp4` : sinus 440 Hz stéréo 48 kHz, 0.1 s, MP4 AC-3 (`-c:a ac3 -b:a 96k -movflags +faststart`)
- `ZZ-TEST-s2-eac3.mp4` : sinus 440 Hz stéréo 48 kHz, 0.1 s, MP4 E-AC-3 (`-c:a eac3 -b:a 96k -movflags +faststart`)
- `ZZ-TEST-s2-opus.ogg` : sinus 440 Hz stéréo 48 kHz, 0.1 s, Ogg Opus (`-c:a libopus -b:a 32k`)
- `ZZ-TEST-s2-aac71.mp4` : sinus 440 Hz 7.1 48 kHz, 0.1 s, MP4 AAC 7.1 (`-c:a aac -b:a 192k -movflags +faststart`)
- `ZZ-TEST-lotac3-ac3-51.mkv`, `ZZ-TEST-lotac3-eac3-51.mkv` : 5.1 48 kHz, 0,5 s, sinus 440 Hz sur FL et 880 Hz sur FC (autres canaux muets), MKV AC-3 (`-c:a ac3 -b:a 384k`) et E-AC-3 (`-c:a eac3 -b:a 384k`) ; `ZZ-TEST-lotac3-eac3-stereo.mkv` : stéréo 440 Hz (0,5) et 880 Hz (0,25), E-AC-3 128 kbit/s (lot AC-3, `tests/ac3_eac3.rs`).

- `ZZ-TEST-saut-*` (`tests/saut_mp4.rs`) : sinus AAC de 12 s avec une image ou un sous-titre fictif de 3 s (MP4, MOV, M4A, MP4 fragmenté), un MP4 à deux pistes son (12 s et 5 s) et un MP4 de moins de 1 s pour les essais de fichiers abîmés.
- `ZZ-TEST-issue21_frame.ac3` (`tests/ac3_eac3.rs`) : trame AC-3 issue du projet `OxideAV/oxideav-ac3` (licence MIT, issue 21, 768 octets, 32 ms). Ce fichier n'est pas généré par `generate.ps1`.

Les autres cas de `son_s2.rs` sont générés en Rust pur dans le test : WAV PCM (48 kHz et 44,1 kHz), signatures brutes DTS et TrueHD, FLAC tronqué (dérivé de `ZZ-TEST-s2-sine.flac`) et corpus malformé CS6.

## Régénération

Outil utilisé pour la génération courante : `ffmpeg version 9.1-full_build-www.gyan.dev`.

Depuis la racine du dépôt :

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File crates/utsushi-audio/tests/fixtures/generate.ps1
```

## Son AAC des AVI (`tests/avi_aac.rs`)

`ZZ-TEST-aac-avi-lc.avi` (AAC-LC brut, étiquette 0x00FF) et `ZZ-TEST-aac-avi-adts.avi` (ADTS, étiquette 0x1610) : image fictive 64x64 H.264 de 6 s et salves de 1 kHz à 0,5 s, 3 s et 5,5 s, stéréo 48 kHz. Commandes dans `generate.ps1`.

`ZZ-TEST-aac-avi-441.avi` : son seul, sinus 1 kHz de 0,5 s à 44,1 kHz, cadence de conteneur écrite par ffmpeg (256/11025).
