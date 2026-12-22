# Rapport de spike - AVI MPEG-4 ASP (Xvid / DivX) via `Mpeg4s Decoder MFT`

Date : 2026-12-21
Branche : `spike/avi-mpeg4-asp`
Verdict : **GO conditionnel** (MFT fonctionnelle en AppContainer `utsushi.decode`, mais CPU-only `NV12` sans D3D11 et piste audio MP3 en AVI non lue au 2026-12-21, depuis livree par F.6b.1, #288).

## 1. Flux de test synthetique

Genere avec `ffmpeg` 9.1 (`libxvid` + `libmp3lame`, fichier synthetique `ZZ-TEST-xvid-packed-mp3.avi` supprime apres mesure) :
- Video : AVI, FourCC `XVID`, MPEG-4 Advanced Simple Profile L5, `512x272`, `30000/1001` fps (`29.97`), B-frames avec packed bitstream (91 paquets `00dc`, dont 32 N-VOPs `<= 10` octets, keyframes aux indices `[0, 31, 61]`, `nb_read_frames = 88` selon `ffprobe -count_frames`), sans QPel ni GMC.
- Audio : MP3 (tag `0x0055`), ABR 128 kb/s, 48 kHz, stereo.

## 2. Mesures sur `Mpeg4s Decoder MFT` (`System32\mp4sdecd.dll`)

Chargement direct par `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` + `DllGetClassObject` sur le CLSID `{5686A0D9-FE39-409F-9DFF-3FDBC849F9F5}`, entree presentee comme `MFVideoFormat_MP4V` (`512x272`, `30000/1001` fps, progressif).

| Critere mesure | Hors AppContainer | Dans AppContainer `utsushi.decode` (0 capability) |
|---|---|---|
| Chargement direct `System32\mp4sdecd.dll` | OK | OK (`TokenIsAppContainer = true`) |
| `MF_SA_D3D11_AWARE` | `0` (logiciel CPU uniquement) | `0` (logiciel CPU uniquement) |
| Sous-types de sortie proposes | `["NV12", "YV12"]` | `["NV12", "YV12"]` |
| Sortie retenue | `NV12` (`208 896` octets, `provides_samples = false`) | `NV12` (`208 896` octets, `provides_samples = false`) |
| Test A : 91 paquets packed bitstream + N-VOPs + `DRAIN` | **88 images uniques**, `adjacent_dups = 0`, `non_monotonic_pts = 0`, `stream_changes = 0` | Identique bit-a-bit (memes checksums FNV-1a sur les 88 images) |
| Comparaison ordre visuel vs `ffmpeg` (`YAVG` frames 0..5) | `MFT: 124.71, 124.74, 124.81, 124.91, 125.02, 125.05` vs `ffmpeg: 124.69, 124.71, 124.79, 124.88, 125.00, 125.03` (0 inversion B/P) | Identique |
| Test B : `MFT_MESSAGE_COMMAND_FLUSH` + seek `kf@31` (60 paquets) | **60 images uniques**, `non_monotonic_pts = 0`, PTS stricts de `10343677` a `30030030` (pas `333667`), dernier checksum identique au Test A (`e5e8bbfddcc89618`) | Identique |
| Test C : filtrage des N-VOPs `<= 10` octets (temoin) | 88 images mais **29 PTS non monotones** (doublons) | Identique |

**Enseignements clefs :**
1. **Ne pas filtrer les N-VOPs** : les paquets N-VOP de 7 octets du packed bitstream doivent etre transmis tels quels a `Mpeg4s Decoder MFT` pour obtenir des PTS strictement monotones (`non_monotonic_pts = 0`).
2. **MFT purement logicielle (`MF_SA_D3D11_AWARE = 0`)** : `Mpeg4s Decoder MFT` ne supporte pas `IMFDXGIBuffer`. L'integration dans `utsushi-decode` exige un chemin dedie d'upload CPU `NV12 -> ID3D11Texture2D` (derogation ciblee a D2, uniquement pour ce decodeur).
3. **Confinement AppContainer `utsushi.decode` valide** : le chargement direct de `System32\mp4sdecd.dll` et le decodage complet fonctionnent sans aucune capacite AppContainer ni acces au systeme de fichiers (octets AVI fournis par tube).

## 3. Etat de l'audio MP3 ABR/VBR en AVI dans le depot au 2026-12-21

**Constat au 2026-12-21 : NON lu a cette date.** Preuves verifiees dans le code ; depuis, le lot F.6b.1 (#288) a livre le demultiplexeur AVI audio et le parsing `WAVEFORMATEX` `0x0055` (`crates/utsushi-audio/src/avi.rs`, `crates/utsushi-analyze/src/avi.rs:677`) :
- `crates/utsushi-audio/Cargo.toml:18-28` : Symphonia 0.6.1 active `["wav", "pcm", "flac", "ogg", "vorbis", "mkv", "isomp4", "mp3"]` ; aucun demultiplexeur AVI (`symphonia-format-riff` ne lit que WAV).
- `crates/utsushi-audio/src/decode.rs:110-135` : `AudioDecoderSession::open_track` delegue l'ouverture du conteneur uniquement a Symphonia (`open_source`).
- `crates/utsushi-analyze/src/avi.rs:265-289` : `parse_strl` ne parse `strf` que pour `TrackKind::Video` ; pour `TrackKind::Audio` (`auds`), il ignore `WAVEFORMATEX` (`wFormatTag = 0x0055`) et renvoie `TrackInfo::basic(TrackKind::Audio, None, Title::default())` (`codec = Unknown`, `channels = 0`, `sample_rate = 0`).
- `crates/utsushi-media/src/source.rs:511-576` : `is_excluded_video_subtype` exclut explicitement `DIVX`, `DX50`, `XVID`, `MP4V`, `FMP4`, `3IV2`, `MP43`, `MP42`, `MPG4`, `DIV3`, `DIV4`, `DIV5` (CF6-4).

## 4. Non verifie dans ce spike

- Comportement de `Mpeg4s Decoder MFT` sur des flux MPEG-4 ASP utilisant **QPel** ou **GMC** (prevus refuses par inspection du VOL header avant ouverture MFT).
- Mesure des fuites de poignees OS et de memoire sur >= 10 cycles de `Seek` en boucle longue dans `utsushi-decode`.
- Presence de `C:\Windows\System32\mp4sdecd.dll` sur d'autres editions de Windows (ex. Windows 10/11 N sans Media Feature Pack).
- Synchronisation audio/video reelle avec MP3 ABR/VBR (`dwScale`/`dwRate` AVI) apres demultiplexage `01wb`.
