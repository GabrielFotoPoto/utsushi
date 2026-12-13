# Micro-spike F.2 : demultiplexage Rust (MKV / MOV) vers MFT Media Foundation D3D11

Statut : **termine** (2026-12-13). Prototype isole dans `crates/utsushi-media/examples/spike_f2_mft/` (hors du binaire livre `utsushi-decode`, aucune dependance ajoutee).

## 1. Verdict : GO conditionnel

**GO technique** sur la decision **D-F2** (`docs/LOT-FORMATS.md:288`) : un demultiplexeur Rust alimentant directement une MFT Media Foundation en mode D3D11 DXVA fonctionne pour **MKV et MOV en H.264 et HEVC**, en conservant une sortie **100 % GPU NV12 sans retour CPU (D2)** (`IMFDXGIBuffer` -> `ID3D11Texture2D` -> `CopySubresourceRegion` dans le pool de textures partagees), avec un horodatage exact (B-frames incluses) et un seek rapide (5 a 21 ms en 1080p).

**Trois conditions obligatoires avant implementation de F.2 :**
1. **Confinement AppContainer (D10)** en place et teste (refus disque par chemin et reseau) avant d'exposer tout nouveau parseur MKV/MOV a des fichiers non fiables.
2. **Contournement de la fuite de poignees HEVC au seek** : le spike a mis en evidence que `MFT_MESSAGE_COMMAND_FLUSH` sur `HEVCVideoExtension` fuit environ **7,8 poignees par seek** (contre 0 en H.264). F.2 devra recreer la MFT HEVC au seek (cout mesure a chaud : ~1,8 ms) ou isoler/fermer l'instance proprement, comme `Source::open` le fait deja pour MP4 (`crates/utsushi-media/src/source.rs:3-5`).
3. **Arbitrage du canal de paquets** : si le demultiplexeur tourne dans `utsushi-analyze` (conforme #16), definir un canal de paquets borne (memoire partagee ou tube dedie) distinct du tube IPC de controle (plafonne a 256 octets hors `Probe`, `docs/IPC.md:11`).

---

## 2. Methode

- **Prototype** : `crates/utsushi-media/examples/spike_f2_mft/` (4 modules : `annexb.rs`, `ebml.rs`, `isobmff.rs`, `mft.rs`, + `main.rs`), sans aucune dependance ajoutee au workspace, compile avec `--release --locked`. Headless (aucune fenetre creee).
- **Jeu d'essai 100 % synthetique** (genere par `ffmpeg` avec `testsrc2`, 1920x1080, 30 fps, 10 s = 300 images, GOP 60 = image cle toutes les 2 s, 2 B-frames consecutives pour valider DTS/PTS, supprime apres l'essai) :
  - `ZZ-TEST-h264.mkv` (19,5 Mo) et `ZZ-TEST-h264-attach.mkv` (avec police factice embarquee en `Attachments`) ;
  - `ZZ-TEST-hevc.mkv` (5,1 Mo) ;
  - `ZZ-TEST-h264.mov` (19,5 Mo, `-movflags +faststart`) ;
  - `ZZ-TEST-hevc.mov` (5,1 Mo, `-tag:v hvc1 -movflags +faststart`).
- **Poste de mesure** : Windows, GPU `NVIDIA GeForce RTX 5070 Ti`.
- **Chaine validee** : lecture du conteneur -> extraction `avcC`/`hvcC` -> conversion des paquets en Annex B (codes de depart `00 00 00 01`, injection SPS/PPS/VPS au demarrage, sur chaque image cle et apres seek) -> enumeration MFT (`MFTEnumEx` avec `SYNCMFT | ASYNCMFT | HARDWARE | LOCALMFT | SORTANDFILTER`) -> verification `MF_SA_D3D11_AWARE == 1` -> `MFT_MESSAGE_SET_D3D_MANAGER` -> `ProcessInput` / `ProcessOutput` -> verification `IMFDXGIBuffer` + `DXGI_FORMAT_NV12` + `Gpu::copy_and_signal` -> `drain` (EOS) -> `seek` a 5 s (`COMMAND_FLUSH`) -> boucle de 10 seeks pour detecter les fuites de poignees et de memoire.

---

## 3. Resultats mesures

### 3.1 Decodage GPU, horodatage et seek (1920x1080, 300 images, B-frames)

| Cas d'essai | MFT activee (`D3D11_AWARE`) | Ouv. demux | Init MFT | 1re image GPU | Images GPU NV12 | Debit (fps) | Inversions PTS | Seek 5 s (cible atteinte) | Delta 10 seeks (poignees / RAM) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| **MKV H.264** | `Microsoft H264 Video Decoder MFT` (`true`) | 0,61 ms | 68,71 ms (froid) | 100,68 ms | 300 / 300 | 1190,1 | 0 | 7,37 ms (5 000 000 us) | **+0** / +8 Kio |
| **MKV HEVC** | `HEVCVideoExtension` (`true`) | 0,58 ms | 56,95 ms (froid) | 65,15 ms | 300 / 300 | 1482,7 | 0 | 19,50 ms (5 000 000 us) | **+78** / +10 876 Kio |
| **MOV H.264** | `Microsoft H264 Video Decoder MFT` (`true`) | 0,51 ms | 1,57 ms (chaud) | 15,31 ms | 300 / 300 | 1689,7 | 0 | 5,24 ms (5 000 000 us) | **+0** / +0 Kio |
| **MOV HEVC** | `HEVCVideoExtension` (`true`) | 0,48 ms | 1,80 ms (chaud) | 8,88 ms | 300 / 300 | 2109,3 | 0 | 20,71 ms (5 000 000 us) | **+78** / +824 Kio |
| **MKV H.264 + piece jointe** | `Microsoft H264 Video Decoder MFT` (`true`) | 0,88 ms | 163,38 ms (froid) | 204,38 ms | 300 / 300 | 838,0 | 0 | 15,78 ms (5 000 000 us) | **+0** / +8 Kio (`attachments_sautes=1`) |

Points techniques verifies par ces mesures :
- **D2 (sans retour CPU)** : les 300 images de chaque flux sortent en `IMFDXGIBuffer` (`ID3D11Texture2D`, `DXGI_FORMAT_NV12`) et sont copiees sur GPU par `CopySubresourceRegion` sans aucun `Map`.
- **Enum MFT sous Windows** : `Microsoft H264 Video Decoder MFT` et `HEVCVideoExtension` sont enregistrees en `SYNCMFT` (pas uniquement `HARDWARE`), mais exposent `MF_SA_D3D11_AWARE = 1` et passent en decodage materiel DXVA des reception de `MFT_MESSAGE_SET_D3D_MANAGER`. La liste blanche MFT (menace 6) devra filtrer explicitement ces CLSID/noms et verifier `IMFDXGIBuffer` en sortie.
- **Horodatage et B-frames** : les paquets MKV (`SimpleBlock`) et MOV (`stts` + `ctts`) arrivent en ordre de decodage (DTS) avec leurs PTS ; la MFT reordonne les images et restitue les 300 PTS strictement croissants (0 inversion). En MOV, le decalage `ctts` initial de 2 images (66 666 us) est preserve.
- **Seek** : le seek a 5 s se positionne sur l'image cle <= 5 s (4 000 000 us en MKV via `Cues`, 4 066 666 us en MOV via `stss`), purge la MFT, reinjecte SPS/PPS/VPS et livre l'image cible a 5 000 000 us en 5 a 21 ms.
- **Cout du demultiplexage Rust** : < 1 ms a l'ouverture, negligeable devant l'initialisation MFT (1,6 ms a chaud, 57 a 163 ms a froid) et devant le budget de sonde (<= 100 ms).

### 3.2 Bornes de securite verifiees dans le prototype

- Profondeur EBML 35 niveaux imbriques -> rejetee (`profondeur EBML > 32`).
- Element EBML annoncant ~10 Gio dans un tampon de 16 octets -> rejete immediatement sans allocation.
- Boite MOV `moov` annoncant 20 Mio -> rejetee immediatement sans allocation.
- Piece jointe MKV (`Attachments`, police factice) -> sautee par `seek` sans lecture en memoire (`attachments_sautes=1`).

---

## 4. Comparaison crates Rust vs demultiplexeur maison

Aucune crate n'a ete ajoutee pendant le spike. Comparaison pour decision en entree de F.2 :

| Option | Conteneur | Licence | Version / Maintenance | `unsafe` / Audit | Avis pour Utsushi |
|---|---|---|---|---|---|
| **Demux maison borne** (extension de `utsushi-analyze`) | MOV / ISO BMFF | GPL-3.0-or-later | Interne (coherent avec `probe.rs`) | 0 `unsafe`, lints `deny(panic, unwrap_used, indexing_slicing)` | **Recommande pour MOV** : le prototype tient en ~350 lignes, reutilise exactement les garde-fous de `probe.rs` et evite toute dependance externe. |
| `mp4parse` (Mozilla) | MP4 / MOV | MPL-2.0 | 0.17.0, maintenu (Firefox) | Rust sur, audite par usage Firefox | Oriente sondage/metadonnees, pas un demultiplexeur complet d'echantillons ; redondant avec `probe.rs`. |
| **Demux maison borne** (EBML / Matroska) | MKV (+ WebM F.4) | GPL-3.0-or-later | Interne | 0 `unsafe`, bornes explicites par construction | **Recommande si independant du lot son** : ~600-800 lignes pour couvrir `SeekHead`, `Cues`, `SimpleBlock`, `BlockGroup`, `ContentEncodings` (header stripping). Controle total sur les budgets memoire/profondeur et l'ignorance des pieces jointes. |
| `symphonia-format-mkv` (Project Symphonia) | MKV / WebM | MPL-2.0 | 0.6.1, actif | `forbid(unsafe_code)`, deja evalue en S1 pour l'audio | **Alternative serieuse** si le lot son (F.3/D9) adopte Symphonia : mutualise le conteneur audio+video, mais l'extraction de pistes video et l'application stricte de nos bornes (profondeur 32, Cues 8 Mio, ignorance `Attachments`) restent a verifier sur le code source avant accord. |
| `matroska-demuxer` | MKV / WebM | Zlib OR MIT OR Apache-2.0 | 0.8.1, mainteneur individuel | Rust sur (pas d'`unsafe` FFI), peu audite | Plus leger que Symphonia, mais dependance supplementaire maintenue par une seule personne ; gain faible face a un parseur maison borne. |
| `webm-iterable` / `ebml-iterable` | MKV / WebM | MIT | 0.7.1, actif par intermittence | Rust sur | Oriente iteration/edition de flux EBML, moins adapte au seek par `Cues` et aux budgets stricts. |

---

## 5. Risques de securite du parseur et prealable D10

Exposer un demultiplexeur MKV et MOV a des fichiers non fiables elargit la surface d'attaque. **Le confinement AppContainer (D10) est un prealable obligatoire avant toute mise en production de F.2.**

Risques identifies et parades exigees dans F.2 :
1. **Imbrication EBML / ISO BMFF malveillante (debordement de pile)** : profondeur maximale strictement bornee a **32 niveaux** (`MAX_EBML_DEPTH`, `MAX_BOX_DEPTH`) ; parcours iteratif ou pile explicite preferee en production.
2. **Tailles falsifiees / bombes d'allocation (OOM)** : verification `checked_add` et comparaison a la fin du parent/fichier avant toute allocation ; plafonds stricts (`CodecPrivate` <= 64 Kio, `Cues` / `stbl` <= 8 Mio et <= 100 000 entrees, paquet video <= 16 Mio, nombre d'elements parcourus borne).
3. **Boucles de Clusters ou d'atomes (DoS CPU)** : rejet de tout element dont `elem_end <= pos` ; borne sur le nombre d'elements lus entre deux paquets ; garde-fou `NoFrame` du principal.
4. **Pieces jointes et polices MKV (menace 4)** : `Attachments` (`0x1941A469`) et `Tags` strictement sautes par `seek` sans jamais lire leur contenu en memoire.
5. **Compression de blocs MKV (`ContentEncodings`)** : `header stripping` (frequemment utilise pour retirer `00 00 00 01`) a borner strictement (prefixe <= 64 octets) ; compression `zlib` sur piste video a **refuser** par defaut (`UnsupportedFormat`) pour eviter les bombes de decompression et toute dependance C/zlib dans le demultiplexeur.
6. **Lacing MKV** : non standard sur la video moderne, a refuser proprement sur piste video ou borner strictement (<= 8 trames par bloc, somme des tailles <= taille du bloc).
7. **Adaptateur Annex B et MFT (menace 6)** : verification de chaque prefixe de longueur NALU (1, 2 ou 4 octets) contre la taille du paquet ; **liste blanche explicite de MFT** (refus des MFT tierces) ; verification `IMFDXGIBuffer` + `DXGI_FORMAT_NV12` + dimensions avant `CopySubresourceRegion`.
8. **Fuzzing et corpus de regression** : corpus deterministe d'au moins 50 cas mutes par conteneur (MKV et MOV) en CI + cibles `cargo-fuzz` sur les parseurs EBML/MOV et le convertisseur Annex B.

---

## 6. Decoupage propose pour F.2

1. **Prealable (hors F.2)** : confinement AppContainer **D10** + **F.1** (sonde multi-conteneurs et erreurs typees `SystemExtensionMissing` / `UnsupportedProfile` / `DecoderFailed`).
2. **F.2a - Contrat de canal et adaptateur MFT D3D11** :
   - Specification du canal de paquets `utsushi-analyze` -> `utsushi-decode` (si demux dans `utsushi-analyze` selon #16) ou validation explicite du placement dans `utsushi-decode`.
   - Adaptateur `avcC`/`hvcC` -> Annex B + decodeur MFT D3D11 avec liste blanche MFT, diagnostic distingue (extension HEVC absente vs GPU incompatible vs echec MFT) et recreation MFT sur seek HEVC (0 fuite de poignees).
3. **F.2b - Demultiplexeur MOV (H.264 / HEVC)** :
   - Demultiplexeur ISO BMFF borne (gestion `moov` en fin de fichier, `ctts` v0/v1, `stss`, `co64`, `edts`/decalage initial), corpus de regression >= 50 cas mutes et cible `cargo-fuzz`.
4. **F.2c - Demultiplexeur MKV (H.264 / HEVC)** :
   - Demultiplexeur EBML/Matroska borne (arbitrage maison vs `symphonia-format-mkv` tranche en entree), `SeekHead`, `Cues`, `SimpleBlock`/`BlockGroup`, `Attachments` ignores (CF8), corpus de regression >= 50 cas mutes et cible `cargo-fuzz`.
5. **F.2d - Integration lecteur, filtres et validation bout en bout** :
   - Branchement dans la table F.1 (`dialog.rs`, `folder.rs`), verification CF5 a CF8, mesure de non-regression sur MP4.

---

## 7. Non verifie dans ce spike

- Comportement sur un poste **sans extension HEVC installee** (le poste de test dispose de `HEVCVideoExtension` ; le chemin d'erreur `count == 0` dans `MFTEnumEx` n'a pas ete observe en conditions reelles).
- Fichiers MOV/MP4 **fragmentes** (`moof`/`traf`/`trun`), listes d'edition (`edts`/`elst`), et MKV avec **`ContentEncodings`** (header stripping / zlib) ou **lacing** video.
- Execution sous confinement **AppContainer (D10)** et surcout du canal inter-processus `utsushi-analyze` -> `utsushi-decode`.
- Rendu a l'ecran, synchronisation audio/video, changement de resolution en cours de flux, et flux 4K / 10 bits P010.
- Cout de la **recreation de la MFT HEVC** sur 10 seeks repetes (a mesurer dans F.2a pour confirmer 0 fuite de poignees).
