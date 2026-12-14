# Micro-spike D10.0 : confinement AppContainer, partage GPU D3D11->D3D12 et mesures de performance - rapport

Date : 2026-12-14 (5e passe PR #122 : separation 30 seeks obligatoire vs 300 seeks supplementaire dans le verdict, precision des bornes/resolution du banc et des ecarts HEVC 4K).
Machine : PC fixe, Windows 11 Professionnel (10.0.26200, build 26200), GPU NVIDIA GeForce RTX 5070 Ti (`LUID=0x185cd`, pilote `32.0.16.2114`), `rustc 1.100.1`.
Code : `spikes/d10-appcontainer/` (jetable, hors espace de travail principal, aucune dependance nouvelle : `windows 0.62.2` et `windows-core 0.62.2`).
Reference : `docs/LOT-D10.md` (sections 4, 5, 8, 9 et 10).

## Verdict : GO LIMITE (OK sur H.264 1080p et HEVC 1080p ; 300 seeks HEVC 4K non concluant)

- **Valide (GO)** : risques bloquants (R1 a R5), sonde securite (CD1-CD6), demarrage chaud/froid, ouverture GPU, lecture cadencee 60 i/s (`MF_SA_D3D11_AWARE == 1`, `180/180` images, **0 image sautee**, **0 echeance manquee**), CPU, plafond RAM (`<= +10 Mo`), latence de seek (30 et 300 seeks), **controle explicite des fuites sur 30 seeks** (`docs/LOT-D10.md:95`) sur les 3 profils (H.264 1080p, HEVC 1080p, HEVC 4K), et **controle d'endurance des fuites sur 300 seeks** sur **H.264 1080p** et **HEVC 1080p**.
- **Non concluant** : **fuites sur 300 seeks en HEVC 4K** (`bruit_ref = 0,8105 Mo/seek` et `0,0357 poignee/seek`, au-dela des bornes admissibles de `0,0200 Mo/seek` et `0,0200 poignee/seek`). Le banc ne permet donc pas de conclure a l'absence de fuite sur 300 seeks en HEVC 4K (`VERDICT D10.0 : GO LIMITE (OK: h264_1080p.mp4, hevc_1080p.mp4 ; 300 seeks supplementaire NON CONCLUANT: hevc_4k.mp4)`).
- **Portee reelle** : ce verdict couvre les exigences du cadrage `docs/LOT-D10.md` section 5 (dont le controle de fuites sur 30 seeks H.264 et HEVC) et l'endurance 300 seeks en 1080p, mais **ne prouve pas** l'absence de fuite longue duree (300 seeks) en HEVC 4K ni le comportement hors Windows 11 / RTX 5070 Ti (section 6).

## 1. Levee des risques techniques (R1 a R5)

| Risque | Resultat mesure | Impact pour D10.1 / D10.2 |
|---|---|---|
| **R1 - Partage GPU D3D11 -> D3D12 depuis un AppContainer sans capacite** | **Leve.** `CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ, None)` (textures NV12) et `CreateSharedHandle(None, GENERIC_ALL, None)` (fence `ID3D11Fence`) dans le fils AppContainer -> `DuplicateHandle` (`0x8000_0000`) dans le principal -> `ID3D12Device::OpenSharedHandle` + `SetEventOnCompletion` + readback GPU D3D12 du plan Y : **fonctionne du premier coup sans descripteur de securite explicite**. Empreinte FNV-1a 64 bits de la 1re image Y **strictement identique** hors et sous AppContainer sur les 5 codecs testes. | Aucune modification de `crates/utsushi-media/src/gpu.rs` ni de `crates/utsushi-render/src/d3d.rs` n'est necessaire pour D10.2. |
| **R2 - MFT materielles et extensions Microsoft Store hors MSIX** | **Leve sur ce poste.** `MF_SA_D3D11_AWARE == 1` et 100 % `IMFDXGIBuffer` NV12 (0 repli CPU) avec `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` + AppContainer sans capacite pour **H.264, HEVC, VP9 et AV1** (extensions Store `HEVCVideoExtension`, `VP9VideoExtensions`, `AV1VideoExtension` installees). | Aucun changement de pile Media Foundation. Comportement sur Intel/AMD et Windows 10 reste a noter comme non verifie. |
| **R3 - Combinaison des 5 attributs `CreateProcessW` + bloc d'environnement minimal** | **Leve avec un enseignement majeur.** Les 5 attributs simultanement (`HANDLE_LIST`, `JOB_LIST`, `CHILD_PROCESS_POLICY`, `MITIGATION_POLICY`, `SECURITY_CAPABILITIES` a 0 capacite) avec `DETACHED_PROCESS`, `hStdError = 0`, `CREATE_UNICODE_ENVIRONMENT` et dossier de travail neutre (`%SystemRoot%`) fonctionnent. **Point cle decouvert en D10.0** : si `lpEnvironment` omet `LOCALAPPDATA`, `TEMP` et `TMP`, `CreateProcessW` echoue avec `ERROR_ENVVAR_NOT_FOUND` (`0x800700CB`). Le bloc d'environnement minimal doit inclure `ComSpec`, `SystemDrive`, `SystemRoot`, `WINDIR` ainsi que `LOCALAPPDATA`, `TEMP` et `TMP` pointant vers le dossier isole du profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>\AC` et `AC\Temp`), sans jamais exposer `USERPROFILE`, `APPDATA` ni aucune variable utilisateur. | A integrer directement dans le constructeur du bloc d'environnement minimal en D10.1 (`utsushi-process`). |
| **R4 - Profil persistant idempotent et zero modification d'ACL** | **Leve.** `CreateAppContainerProfile` suivi de `DeriveAppContainerSidFromAppContainerName` sur `ERROR_ALREADY_EXISTS` fonctionne sans `DeleteAppContainerProfile` entre lancements et sans aucun appel `icacls` ni modification d'ACL. Dans le spike, le binaire est place dans le dossier `AC` nativement cree par Windows pour le profil (deja executable par ce profil) puis supprime en fin de banc. | Confirme la decision 3 de `docs/LOT-D10.md` (zero modification d'ACL en D10.1/D10.2). |
| **R5 - Cache de shaders et initialisation a froid / a chaud** | **Leve.** Avec `LOCALAPPDATA`/`TEMP`/`TMP` pointant vers le dossier isole du profil AppContainer et un temoin comparable (meme binaire, meme emplacement, meme environnement minimal), le surcout d'ouverture D3D11/MF est stable entre **+6,25 et +6,91 ms** a chaud (+5,19 a +18,46 ms a froid), largement sous le seuil de `+20 ms`. | Aucune anomalie de pilote observee sur NVIDIA RTX 5070 Ti. |

## 2. Protocole consolide, controle 30 seeks et borne de bruit admissible

- **Temoin strictement comparable** : `ref` (4 attributs, hors AppContainer) et `ac` (5 attributs, AppContainer sans capacite) executent **le meme binaire au meme emplacement** (`%LOCALAPPDATA%\Packages\utsushi.spike.d10.hot\AC\utsushi-spike-d10.exe`), dans le meme dossier neutre (`C:\Windows`), avec le **meme bloc d'environnement minimal** (`CREATE_UNICODE_ENVIRONMENT`).
- **Ordre alterne et separation froid / chaud** : 1 paire d'echauffement hors mesure pour le spawn puis 30 paires alternees (`ref/ac` aux iterations paires, `ac/ref` aux impaires) ; pour `Open -> 1re image`, 1 paire froide mesuree separement puis 30 paires chaudes alternees (5 paires chaudes pour les codecs optionnels VP9/AV1) ; l'ordre des sessions persistantes est aussi alterne entre videos.
- **CPU et echeances en lecture cadencee a 60 i/s** : 180 images (3,0 s reelles) pilotees image par image (`STEP` + `wait_fence` D3D12 + cadencement a 60,0 fps). Le verdict (`playback_within_threshold` + `MF_SA_D3D11_AWARE == 1`) exige `180/180` images decodees, `0` image sautee, `0` echeance manquee cote `ac` et `0` repli CPU.
- **Fuites sur 30 seeks (`evaluate_paired_seek_30_leaks`, `src/stats.rs`, exigence `docs/LOT-D10.md:95`)** : pour chaque video, sur les `3` tirs apparies alternes (`MIN_PAIRED_SEEK_RUNS = 3`), la RAM privee (`PagefileUsage`) et les poignees sont relevees a `0` et exactement a `30` seeks (apres `10` seeks d'echauffement). Pour chaque tir, on calcule l'ecart apparie `d30 = (ac(30) - ac(0)) - (ref(30) - ref(0))` et le bruit inter-`ref` `bruit_ref = max_{a < b} |delta_ref_a - delta_ref_b|`.
  - Planchers de resolution : `1,00 Mo` (granularite memoire / allocations MF mineures) et `2,0` poignees (jitter OS/MF de +/-1 a 2 poignees).
  - **Bornes absolues de bruit admissible sur `ref`** : **`3,00 Mo`** et **`4,0` poignees** (calibrees a posteriori sur les mesures 1080p de ce poste ou le bruit `ref` reste sous `2 Mo` et `2` poignees, et bien sous le budget RAM de `10 Mo` ; leur **calibration independante reste a faire**). Au-dela, la variance de `ref` masque une fuite potentielle et le controle est classe **`NON CONCLUANT`** (jamais `OK`).
- **Fuites sur 300 seeks (`evaluate_paired_seek_leaks`, `src/stats.rs`)** : releves tous les `25` seeks de `0` a `300` (`13` points), pente OLS de `ac - ref` sur la seconde moitie (`150..=300`, `7` points) et bruit inter-`ref` `bruit_ref = max_{a < b} |pente_OLS(ref_a - ref_b)|`.
  - Planchers de resolution : `0,0050 Mo/seek` (`0,75 Mo` sur 150 seeks) et `0,0100 poignee/seek` (`1,5` poignee sur 150 seeks).
  - **Bornes absolues de bruit admissible sur `ref`** : **`0,0200 Mo/seek`** (`3,0 Mo` sur 150 seeks, soit 4x le plancher) et **`0,0200 poignee/seek`** (`3,0` poignees sur 150 seeks, soit 2x le plancher). Ces bornes sont **calibrees sur les mesures 1080p de ce poste** (ou le bruit inter-`ref` mesure reste entre `0,0017` et `0,0058 Mo/seek` et entre `0,0000` et `0,0171 poignee/seek`) et **leur calibration independante reste a faire**. Si `bruit_ref` depasse cette borne (cas de HEVC 4K ou les paliers MF atteignent ~120 a 180 Mo sur 150 seeks), le seuil adaptatif ne peut plus discriminer une fuite ajoutee et le profil est classe **`NON CONCLUANT`** (`LeakStatus::Inconclusive`).
- **Regle de decision et verdict (`src/stats.rs`, `src/main.rs`)** : par controle (30 et 300 seeks), `ECHEC` si `< 3` tirs, series incoherentes ou majorite stricte (`>= 2/3`) depassant `max(bruit_ref, plancher)` ; sinon `NON CONCLUANT` si `bruit_ref > borne_admissible` ; sinon `OK`. Au verdict global (`classify_video_verdict` / `compute_bench_verdict`), le controle **obligatoire** a 30 seeks est separe du controle **supplementaire** a 300 seeks : un echec sur n'importe quel seuil ou controle (30 ou 300 seeks) donne **`NO-GO`** ; un controle obligatoire a 30 seeks **`NON CONCLUANT`** donne **`NON CONCLUANT`** (jamais `GO` ni `GO LIMITE`) ; seul un controle supplementaire a 300 seeks **`NON CONCLUANT`** (avec tous les controles obligatoires dont 30 seeks `OK`) produit **`GO LIMITE`**. Couvert par les tests unitaires `paired_seek_30_leak_checks_mem_handles_and_ref_noise`, `paired_seek_leak_accepts_isolated_step_and_rejects_persistent_growth`, `video_verdict_separates_required_30_from_extra_300` et `bench_verdict_only_allows_go_limited_for_extra_300_inconclusive`.

## 3. Mesures de performance consolidees face aux seuils D10

Videos synthetiques generees par `ffmpeg` (`testsrc2`, `yuv420p`, `faststart`, 5 s a 60 i/s).

### Demarrage du processus fils (`spawn` -> `Hello`)

| Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|
| **Spawn chaud (mediane, 30 paires alt.)** | 9,40 ms | 9,46 ms | **+0,07 ms** | `<= +15 ms` | **OK** |
| **Spawn chaud (P95, 30 paires alt.)** | 10,60 ms | 10,07 ms | **-0,53 ms** | `<= +30 ms` | **OK** |
| **Spawn froid (creation profil + 1er lancement)** | 9,40 ms (med ref) | 19,92 ms (dont spawn->Hello 11,89 ms) | **+10,52 ms** | `<= +100 ms` | **OK** |

### Chaine GPU complete (`Open` -> `PoolInit` -> `DuplicateHandle` -> D3D12 `OpenSharedHandle` -> `wait_fence`), lecture 60 i/s et seeks (30 et 300)

| Video | Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|---|
| **H.264 1080p60** (1920x1088) | Open froid (1re paire) | 196,36 ms | 210,11 ms | **+13,75 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 178,43 / 211,29 ms | 185,34 / 206,44 ms | **+6,91 ms** | `<= +20 ms` | **OK** |
| | Seek 30x x3 (med / P95) | 7,91 / 8,86 ms | 7,99 / 9,50 ms | **+0,08 ms** | `<= +5 ms` | **OK** |
| | Seek 300x x3 (med / P95) | 7,55 / 8,77 ms | 7,58 / 9,08 ms | **+0,03 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | 0 repli CPU, 0 sautee, 0 ech. manquee | 0 repli, 0 sautee, 0 ech. manquee | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,26 % | 0,10 % | **-0,16 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 143,51 / 89,50 Mo | 148,47 / 94,56 Mo | **+4,96 Mo** | `<= +10 Mo` | **OK** |
| | **Fuites 30 seeks (0->30, 3 tirs alt.)** | bruit_ref RAM 1,88/3,00 Mo, h 2,0/4,0 h | pos RAM 0/3, pos h 0/3 | aucune fuite ajoutee detectee > seuil (1,88 Mo / 2,0 h) | maj <= seuil et bruit_ref admissible | **OK** |
| | **Fuites 300 seeks (0..=300, 3 tirs alt.)** | bruit_ref RAM 0,0058/0,0200 Mo/s, h 0,0171/0,0200 h/s | pos RAM 0/3, pos h 0/3 | aucune fuite ajoutee detectee > seuil (0,0058 Mo/s / 0,0171 h/s) | maj <= seuil et bruit_ref admissible | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x811edf7b3618820c` | `0x811edf7b3618820c` | identique | identique | **OK** |
| **HEVC 1080p60** (1920x1080) | Open froid (1re paire) | 154,59 ms | 173,05 ms | **+18,46 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 154,86 / 163,77 ms | 161,11 / 168,28 ms | **+6,25 ms** | `<= +20 ms` | **OK** |
| | Seek 30x x3 (med / P95) | 5,52 / 6,16 ms | 5,60 / 6,56 ms | **+0,08 ms** | `<= +5 ms` | **OK** |
| | Seek 300x x3 (med / P95) | 5,33 / 6,22 ms | 5,31 / 6,11 ms | **-0,02 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | 0 repli CPU, 0 sautee, 0 ech. manquee | 0 repli, 0 sautee, 0 ech. manquee | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,24 % | 0,03 % | **-0,21 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 131,12 / 74,16 Mo | 124,74 / 70,27 Mo | **-6,38 Mo** | `<= +10 Mo` | **OK** |
| | **Fuites 30 seeks (0->30, 3 tirs alt.)** | bruit_ref RAM 0,72/3,00 Mo, h 0,0/4,0 h | pos RAM 0/3, pos h 0/3 | aucune fuite ajoutee detectee > seuil (1,00 Mo / 2,0 h) | maj <= seuil et bruit_ref admissible | **OK** |
| | **Fuites 300 seeks (0..=300, 3 tirs alt.)** | bruit_ref RAM 0,0032/0,0200 Mo/s, h 0,0000/0,0200 h/s | pos RAM 0/3, pos h 0/3 | aucune fuite ajoutee detectee > seuil (0,0050 Mo/s / 0,0100 h/s) | maj <= seuil et bruit_ref admissible | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x1c761cd5f166d9f9` | `0x1c761cd5f166d9f9` | identique | identique | **OK** |
| **HEVC 4K60** (3840x2160) | Open froid (1re paire) | 158,93 ms | 164,13 ms | **+5,19 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 159,74 / 167,96 ms | 166,06 / 172,75 ms | **+6,32 ms** | `<= +20 ms` | **OK** |
| | Seek 30x x3 (med / P95) | 12,85 / 15,40 ms | 12,56 / 15,97 ms | **-0,28 ms** | `<= +5 ms` | **OK** |
| | Seek 300x x3 (med / P95) | 11,18 / 14,23 ms | 11,29 / 14,28 ms | **+0,12 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | 0 repli CPU, 0 sautee, 0 ech. manquee | 0 repli, 0 sautee, 0 ech. manquee | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,02 % | 0,02 % | **-0,00 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 271,88 / 115,83 Mo | 272,74 / 117,86 Mo | **+0,86 Mo** | `<= +10 Mo` | **OK** |
| | **Fuites 30 seeks (0->30, 3 tirs alt.)** | bruit_ref RAM 0,67/3,00 Mo, h 3,0/4,0 h | pos RAM 0/3, pos h 0/3 | aucune fuite ajoutee detectee > seuil (1,00 Mo / 3,0 h) | maj <= seuil et bruit_ref admissible | **OK** |
| | **Fuites 300 seeks (0..=300, 3 tirs alt.)** | bruit_ref RAM **0,8105**/0,0200 Mo/s, h **0,0357**/0,0200 h/s | pos RAM 0/3, pos h 0/3 | bruit ref > borne | maj <= seuil et bruit_ref admissible | **NON CONCLUANT** |
| | Empreinte 1re image Y (D3D12) | `0x9c724ae5f1386e51` | `0x9c724ae5f1386e51` | identique | identique | **OK** |

### Detail par tir des fuites sur 30 seeks et 300 seeks

| Video | Tir (ordre) | 0->30 RAM (`ref` / `ac` / `ac-ref`) | 0->30 Poignees (`ref` / `ac` / `ac-ref`) | 0->300 RAM (`ref` / `ac` / `ac-ref`, pente) | 0->300 Poignees (`ref` / `ac` / `ac-ref`, pente) | Statut 30 / 300 |
|---|---|---|---|---|---|---|
| **H.264 1080p** | Tir 1 (`ref->ac`) | +3,16 / +1,45 / -1,71 Mo | +0 / -2 / -2 | +5,10 / +3,05 / -2,05 Mo (`-0,0012 Mo/s`) | +0 / +1 / +1 (`+0,0029 h/s`) | **OK / OK** |
| | Tir 2 (`ac->ref`) | +1,55 / +1,45 / -0,09 Mo | -2 / +0 / +2 | +2,06 / +3,25 / +1,19 Mo (`+0,0047 Mo/s`) | +0 / +2 / +2 (`+0,0114 h/s`) | **OK / OK** |
| | Tir 3 (`ref->ac`) | +1,28 / +0,44 / -0,84 Mo | +0 / +1 / +1 | +2,62 / +1,93 / -0,70 Mo (`-0,0039 Mo/s`) | +1 / +3 / +2 (`+0,0086 h/s`) | **OK / OK** |
| **HEVC 1080p** | Tir 1 (`ac->ref`) | +1,45 / +0,62 / -0,83 Mo | +30 / +30 / +0 | +1,67 / +0,61 / -1,06 Mo (`+0,0033 Mo/s`) | +300 / +300 / +0 (`+0,0000 h/s`) | **OK / OK** |
| | Tir 2 (`ref->ac`) | +0,73 / +0,08 / -0,65 Mo | +30 / +30 / +0 | +1,68 / +0,80 / -0,88 Mo (`-0,0015 Mo/s`) | +300 / +300 / +0 (`+0,0000 h/s`) | **OK / OK** |
| | Tir 3 (`ac->ref`) | +0,80 / +0,82 / +0,01 Mo | +30 / +30 / +0 | +1,10 / +1,57 / +0,47 Mo (`+0,0044 Mo/s`) | +300 / +304 / +4 (`+0,0000 h/s`) | **OK / OK** |
| **HEVC 4K** | Tir 1 (`ref->ac`) | +0,67 / +0,47 / -0,20 Mo | +33 / +30 / -3 | +250,80 / +249,95 / -0,85 Mo (`+0,0384 Mo/s`) | +308 / +305 / -3 (`-0,0429 h/s`) | **OK / NON CONCLUANT** |
| | Tir 2 (`ac->ref`) | +0,01 / +0,38 / +0,37 Mo | +30 / +31 / +1 | +93,45 / +142,34 / +48,89 Mo (`+0,0609 Mo/s`) | +306 / +306 / +0 (`+0,0171 h/s`) | **OK / NON CONCLUANT** |
| | Tir 3 (`ref->ac`) | +0,00 / +0,42 / +0,41 Mo | +30 / +32 / +2 | +274,25 / +109,78 / -164,47 Mo (`-0,3368 Mo/s`) | +306 / +307 / +1 (`-0,0171 h/s`) | **OK / NON CONCLUANT** |

### Codecs Microsoft Store additionnels (VP9 et AV1, hors matrice obligatoire, passe anterieure non rejouee)

| Video | Open froid (ref / ac) | Open chaud 5x alt. (med ref / ac) | Seek 300x (med ref / ac) | CPU 60 i/s (ref / ac) | Fuites 100->300 (passe 2) | GPU / Empreinte Y |
|---|---|---|---|---|---|---|
| **VP9 1080p** (1920x1088) | 154,48 / 157,18 ms (+2,69 ms) | 152,81 / 157,85 ms (+5,03 ms) | 6,35 / 5,60 ms (-0,75 ms) | 0,13 / 0,11 % (-0,02 pt) | OK (+12 vs +5 h, -2,76 Mo) | D3D11=1, 0 repli CPU, `0xc4590df6de5e92cf` identique |
| **AV1 1080p** (1920x1088) | 157,17 / 163,02 ms (+5,86 ms) | 157,60 / 164,22 ms (+6,62 ms) | 19,52 / 13,47 ms (-6,05 ms) | 0,24 / 0,05 % (-0,20 pt) | OK (+5 vs +0 h, +3,65 vs +3,23 Mo) | D3D11=1, 0 repli CPU, `0x209502e656125abd` identique |

**Analyse honnete des fuites (30 seeks et 300 seeks)** :
- **Sur 30 seeks** (`docs/LOT-D10.md:95`), les 3 profils (H.264 1080p, HEVC 1080p, HEVC 4K) passent **OK** avec un bruit `ref` sous les bornes (`<= 1,88 Mo` et `<= 3,0` poignees) et `0/3` tir depassant le seuil : **aucune fuite ajoutee n'est detectee au-dessus des bornes/seuils**, dans la limite de resolution du banc (`max(bruit_ref, plancher)`, avec planchers de `1,00 Mo` et `2,0` poignees ; bornes `3,00 Mo` et `4,0` poignees). En HEVC, la derive preexistante d'environ `+1 poignee/seek` (issue #124) est identique entre `ref` et `ac` en 1080p (`+30` vs `+30` sur les 3 tirs), mais en 4K les ecarts `ac - ref` sont de **`-3`, `+1` et `+2` poignees** (`+30/+31/+32` vs `+33/+30/+30`), sous le seuil de `3,0` poignees (sans demontrer une egalite stricte a 0 poignee).
- **En H.264 1080p sur 300 seeks**, `0/3` tir depasse le seuil sur la RAM comme sur les poignees et `bruit_ref` reste sous les bornes admissibles (`0,0058 Mo/s`, `0,0171 h/s`). Les cumuls `ac - ref` sur `0->300` restent proches de zero mais de signes mixtes (`-2,05`, `+1,19` et `-0,70 Mo` ; `+1`, `+2` et `+2` poignees) sans tendance persistante en seconde moitie.
- **En HEVC 1080p sur 300 seeks**, `0/3` tir depasse le seuil (`bruit_ref = 0,0032 Mo/s` et `0,0000 h/s`), avec des cumuls `ac - ref` de `-1,06`, `-0,88` et `+0,47 Mo` et la meme derive preexistante de `+300` poignees dans `ref` et `ac`.
- **En HEVC 4K sur 300 seeks**, les paliers d'allocation Media Foundation (+93 a +274 Mo sur `ref`, +110 a +250 Mo sur `ac`) generent un bruit inter-`ref` de **`0,8105 Mo/seek`** (~122 Mo sur 150 seeks, 40x la borne admissible de `0,0200 Mo/seek`) et **`0,0357 poignee/seek`** (au-dessus de `0,0200`). Meme si `0/3` tir ne depasse `bruit_ref`, ce bruit est beaucoup trop eleve pour prouver l'absence de fuite memoire ajoutee sur 300 seeks en 4K (ex. Tir 2 : `ac - ref = +48,89 Mo` masque par le bruit `ref`). Le resultat 300 seeks en HEVC 4K est donc **NON CONCLUANT**, pas OK.

## 4. Sonde de confinement et verification DNS ponctuelle (section 10)

Execution comparative entre un fils temoin non confine avec environnement herite (`ref`) et un fils AppContainer sans capacite (`ac`) avec la variable canari `UTSUSHITEST_SECRET=canari-d10` dans le processus principal et un fichier canari `ZZ-TEST-d10-canary.txt` dans `%TEMP%` :

| Controle | Temoin (`ref`) | AppContainer (`ac`) | Attendu |
|---|---|---|---|
| Jeton inspecte par le parent | `ac=0 caps=0` | `ac=1 caps=0 il=0x1000` (Low) | `ac=1`, `caps=0`, `0x1000` |
| Jeton inspecte par le fils | `ac=0 caps=0` | `ac=1 caps=0 il=0x1000` | `ac=1`, `caps=0`, `0x1000` |
| Variables `USERPROFILE` / `APPDATA` / `UTSUSHITEST_SECRET` | `true` / `true` / `true` | `false` / `false` / `false` | toutes `false` |
| Ouverture fichier canari `%TEMP%` par chemin | `OPENED` | `ERR(5)` (`ERROR_ACCESS_DENIED`) | refuse (`5`) |
| Connexion TCP locale `127.0.0.1:<port>` | `CONNECTED` (**serveur recoit `tcp=true`**) | `ERR(-1)` (**serveur recoit `tcp=false`**) | recu depuis `ref`, bloque depuis `ac` |
| Datagramme UDP local `127.0.0.1:<port>` | `SENT(4)` (**serveur recoit `udp=true`**, `"ping"`) | `SENT(4)` cote socket, **serveur recoit `udp=false`** | recu depuis `ref`, non recu depuis `ac` |
| **Resolution DNS ponctuelle (`getaddrinfo("example.com", "80")`)** | **`RESOLVED`** | **`ERR(11001)` (`WSAHOST_NOT_FOUND`)** | bloque |

**Note pour D10.1 (critere CD4)** : la sonde verifie positivement que le serveur local recoit bien la connexion TCP (`tcp=true`) et le datagramme UDP `"ping"` (`udp=true`) depuis le temoin hors confinement. Sous AppContainer, `UdpSocket::send_to` sur `127.0.0.1` renvoie `Ok(4)` cote client mais Windows filtre silencieusement le datagramme (`udp=false` cote serveur). L'attendu UDP de **CD4 en D10.1** doit donc accepter `Ok(4)` cote client des lors que le serveur local ne recoit rien (apres preuve positive que le temoin non confine est bien recu par ce meme serveur).

## 5. Commandes locales executees

Dans `spikes/d10-appcontainer/` :
- `cargo fmt --check` : OK
- `cargo clippy --all-targets --locked -- -D warnings` : OK (0 warning)
- `cargo test --locked` : OK (9/9 tests unitaires : bloc d'environnement minimal, statistiques/seuils, lecture cadencee 60 i/s, fuites 30 seeks et 300 seeks dont borne de bruit `ref` -> `NON CONCLUANT`, separation 30 seeks obligatoire vs 300 seeks supplementaire dans le verdict global)
- `cargo deny --all-features check` : OK (`advisories ok, bans ok, licenses ok, sources ok`)
- `cargo build --release --locked` : OK
- `.\target\release\utsushi-spike-d10.exe --bench %TEMP%\ZZ-TEST-d10-videos` (mesures de la passe 4 conservees car le code de mesure est inchange ; regle de verdict verifiee par tests unitaires) : `Sonde securite OK=true`, `Fuites 30 seeks` `OK` sur les 3 videos, `Fuites 300 seeks` `OK` sur H.264 1080p et HEVC 1080p, `NON CONCLUANT` sur HEVC 4K, verdict produit par la nouvelle regle : `VERDICT D10.0 : GO LIMITE (OK: h264_1080p.mp4, hevc_1080p.mp4 ; 300 seeks supplementaire NON CONCLUANT: hevc_4k.mp4)`.

## 6. Ce qui n'est PAS verifie

- **Calibration independante des bornes de bruit `ref`** : les bornes (`3,00 Mo` / `4,0` poignees sur 30 seeks ; `0,0200 Mo/seek` / `0,0200 poignee/seek` sur 300 seeks) sont calibrees sur les mesures 1080p de ce poste ; leur calibration independante sur d'autres machines/pilotes reste a faire.

- **Endurance fuites sur 300 seeks en HEVC 4K** : **non concluant** en raison de la variance propre de Media Foundation en 4K (`bruit_ref = 0,8105 Mo/seek` et `0,0357 poignee/seek`, au-dela des bornes admissibles de `0,0200`). Seul le controle a 30 seeks exige par `docs/LOT-D10.md:95` est concluant en HEVC 4K.
- **Windows 10** et autres pilotes GPU (**Intel**, **AMD**) : toutes les mesures proviennent d'un seul poste Windows 11 26200 avec GPU NVIDIA RTX 5070 Ti.
- **Rendu a l'ecran (`wgpu` / swapchain / fenetre)** : D3D12 a ete teste en mode headless avec `OpenSharedHandle` + `wait_fence` + readback GPU du plan Y (aucune fenetre ouverte pendant le spike). Le branchement complet sur `utsushi-render` et `utsushi.exe` fait partie de D10.2.
- **Videos reelles** (conteneurs complexes, B-frames, MP4 fragmentes, fichiers > 4 Go) : seules des videos synthetiques `ffmpeg` ont ete mesurees.
- **Isolation laterale entre deux profils AppContainer distincts** (CD13), **mode portable sans droit `(RX)`** (CD11/CD15) et **refus de `--diag`** (CD12) : prevus et testes en D10.1 et D10.2.
- **CI GitHub Actions (sans GPU)** : le runner Windows n'a pas de GPU ; les mesures GPU et la verification DNS ponctuelle sont valides sur le poste local uniquement.
