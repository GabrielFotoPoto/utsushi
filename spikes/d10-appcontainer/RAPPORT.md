# Micro-spike D10.0 : confinement AppContainer, partage GPU D3D11->D3D12 et mesures de performance - rapport

Date : 2026-12-14.
Machine : PC fixe, Windows 11 Professionnel (10.0.26200, build 26200), GPU NVIDIA GeForce RTX 5070 Ti (`LUID=0x185cd`, pilote `32.0.16.2114`), `rustc 1.100.1`.
Code : `spikes/d10-appcontainer/` (jetable, hors espace de travail principal, aucune dependance nouvelle : `windows 0.62.2` et `windows-core 0.62.2`).
Reference : `docs/LOT-D10.md` (sections 4, 5, 8, 9 et 10).

## Verdict : GO

Tous les risques bloquants (R1 a R5) sont leves et **tous les indicateurs mesures restent sous les seuils valides** de la section 5 de `docs/LOT-D10.md`. Les sous-lots D10.1 (`utsushi-process` + `utsushi-analyze-child.exe`) et D10.2 (`utsushi-decode.exe` + GPU) sont debloques sans revision de seuil ni ajustement de `CreateSharedHandle`.

## 1. Levee des risques techniques (R1 a R5)

| Risque | Resultat mesure | Impact pour D10.1 / D10.2 |
|---|---|---|
| **R1 - Partage GPU D3D11 -> D3D12 depuis un AppContainer sans capacite** | **Leve.** `CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ, None)` (textures NV12) et `CreateSharedHandle(None, GENERIC_ALL, None)` (fence `ID3D11Fence`) dans le fils AppContainer -> `DuplicateHandle` (`0x8000_0000`) dans le principal -> `ID3D12Device::OpenSharedHandle` + `SetEventOnCompletion` + readback GPU D3D12 du plan Y : **fonctionne du premier coup sans descripteur de securite explicite**. Empreinte FNV-1a 64 bits de la 1re image Y **strictement identique** hors et sous AppContainer sur les 5 codecs testes. | Aucune modification de `crates/utsushi-media/src/gpu.rs` ni de `crates/utsushi-render/src/d3d.rs` n'est necessaire pour D10.2. |
| **R2 - MFT materielles et extensions Microsoft Store hors MSIX** | **Leve sur ce poste.** `MF_SA_D3D11_AWARE == 1` et 100 % `IMFDXGIBuffer` NV12 (0 repli CPU) avec `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` + AppContainer sans capacite pour **H.264, HEVC, VP9 et AV1** (extensions Store `HEVCVideoExtension`, `VP9VideoExtensions`, `AV1VideoExtension` installees). | Aucun changement de pile Media Foundation. Comportement sur Intel/AMD et Windows 10 reste a noter comme non verifie. |
| **R3 - Combinaison des 5 attributs `CreateProcessW` + bloc d'environnement minimal** | **Leve avec un enseignement majeur.** Les 5 attributs simultanement (`HANDLE_LIST`, `JOB_LIST`, `CHILD_PROCESS_POLICY`, `MITIGATION_POLICY`, `SECURITY_CAPABILITIES` a 0 capacite) avec `DETACHED_PROCESS`, `hStdError = 0`, `CREATE_UNICODE_ENVIRONMENT` et dossier de travail neutre (`%SystemRoot%`) fonctionnent. **Point cle decouvert en D10.0** : si `lpEnvironment` omet `LOCALAPPDATA`, `TEMP` et `TMP`, `CreateProcessW` echoue avec `ERROR_ENVVAR_NOT_FOUND` (`0x800700CB`). Le bloc d'environnement minimal doit inclure `ComSpec`, `SystemDrive`, `SystemRoot`, `WINDIR` ainsi que `LOCALAPPDATA`, `TEMP` et `TMP` pointant vers le dossier isole du profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>\AC` et `AC\Temp`), sans jamais exposer `USERPROFILE`, `APPDATA` ni aucune variable utilisateur. | A integrer directement dans le constructeur du bloc d'environnement minimal en D10.1 (`utsushi-process`). |
| **R4 - Profil persistant idempotent et zero modification d'ACL** | **Leve.** `CreateAppContainerProfile` suivi de `DeriveAppContainerSidFromAppContainerName` sur `ERROR_ALREADY_EXISTS` fonctionne sans `DeleteAppContainerProfile` entre lancements et sans aucun appel `icacls` ni modification d'ACL. Dans le spike, le binaire est place dans le dossier `AC` nativement cree par Windows pour le profil (deja executable par ce profil) puis supprime en fin de banc. | Confirme la decision 3 de `docs/LOT-D10.md` (zero modification d'ACL en D10.1/D10.2). |
| **R5 - Cache de shaders et initialisation a froid / a chaud** | **Leve.** Avec `LOCALAPPDATA`/`TEMP`/`TMP` pointant vers le dossier isole du profil AppContainer, l'ouverture D3D11/MF est meme plus rapide qu'en reference sur ce poste (delta negatif de -48 a -63 ms). | Aucune anomalie de pilote observee sur NVIDIA RTX 5070 Ti. |

## 2. Mesures de performance face aux seuils D10

Reference (`ref`) : 4 attributs `CreateProcessW` (`main`), environnement herite.
Confinement (`ac`) : 5 attributs `CreateProcessW` (AppContainer sans capacite), environnement minimal isole, dossier neutre (`C:\Windows`), `SetDefaultDllDirectories(SYSTEM32)`.
Videos synthetiques generees par `ffmpeg` (`testsrc2`, `yuv420p`, `faststart`), 30 iterations pour spawn chaud, ouverture->1re image et seeks (5 iterations d'ouverture pour les codecs optionnels VP9/AV1) ; lecture continue de 120 images (119 pour VP9/AV1).

### Demarrage du processus fils (`spawn` -> `Hello`)

| Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|
| **Spawn chaud (mediane, 30 iters)** | 9,41 ms | 9,53 ms | **+0,12 ms** | `<= +15 ms` | **OK** |
| **Spawn chaud (P95, 30 iters)** | 12,17 ms | 14,60 ms | **+2,43 ms** | `<= +30 ms` | **OK** |
| **Spawn froid (creation profil + 1er lancement)** | 9,41 ms (med ref) | 22,82 ms (dont spawn->Hello 15,54 ms) | **+13,41 ms** | `<= +100 ms` | **OK** |

### Chaine GPU complete (`Open` -> `PoolInit` -> `DuplicateHandle` -> D3D12 `OpenSharedHandle` -> `wait_fence`), lecture et seeks

| Video | Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|---|
| **H.264 1080p60** (1920x1088) | Open -> 1re image (med / P95) | 236,80 / 248,24 ms | 185,32 / 192,83 ms | **-51,48 ms** | `<= +20 ms` | **OK** |
| | Seek 30x (med / P95) | 6,75 / 8,60 ms | 6,20 / 7,70 ms | **-0,55 ms** | `<= +5 ms` | **OK** |
| | Voie GPU / debit (120 imgs) | D3D11=1, 2095,9 fps | D3D11=1, 2088,7 fps | 0 repli CPU, 0 sautee | 0 repli, >= 60 fps | **OK** |
| | CPU lecture (parent + fils) | 4,26 % | 1,70 % | **-2,56 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 202,60 / 153,57 Mo | 205,64 / 159,02 Mo | **+3,04 Mo** | `<= +10 Mo` | **OK** |
| | Fuites 30 seeks (RAM / handles) | +0,29 Mo / +13 | +1,37 Mo / +16 | +1,08 Mo / +3 | 0 nouvelle fuite | **OK** |
| | Empreinte 1re image Y (D3D12) | `0xf818ed5d03dfd179` | `0xf818ed5d03dfd179` | identique | identique | **OK** |
| **HEVC 1080p60** (1920x1088) | Open -> 1re image (med / P95) | 214,17 / 221,06 ms | 166,39 / 184,13 ms | **-47,77 ms** | `<= +20 ms` | **OK** |
| | Seek 30x (med / P95) | 5,05 / 5,66 ms | 5,36 / 10,21 ms | **+0,30 ms** | `<= +5 ms` | **OK** |
| | Voie GPU / debit (120 imgs) | D3D11=1, 2151,0 fps | D3D11=1, 2148,5 fps | 0 repli CPU, 0 sautee | 0 repli, >= 60 fps | **OK** |
| | CPU lecture (parent + fils) | 4,38 % | 1,75 % | **-2,63 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 197,04 / 139,07 Mo | 199,44 / 142,98 Mo | **+2,41 Mo** | `<= +10 Mo` | **OK** |
| | Fuites 30 seeks (RAM / handles) | +0,16 Mo / +30 | +1,27 Mo / +31 | +1,11 Mo / +1 | 0 nouvelle fuite | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x9c715ebb40c145a0` | `0x9c715ebb40c145a0` | identique | identique | **OK** |
| **HEVC 4K60** (3840x2160) | Open -> 1re image (med / P95) | 235,24 / 249,22 ms | 174,58 / 201,22 ms | **-60,66 ms** | `<= +20 ms` | **OK** |
| | Seek 30x (med / P95) | 9,79 / 13,79 ms | 10,49 / 13,05 ms | **+0,70 ms** | `<= +5 ms` | **OK** |
| | Voie GPU / debit (120 imgs) | D3D11=1, 647,9 fps | D3D11=1, 644,6 fps | 0 repli CPU, 0 sautee | 0 repli, >= 60 fps | **OK** |
| | CPU lecture (parent + fils) | 3,16 % | 3,41 % | **+0,25 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 439,96 / 284,71 Mo | 439,29 / 286,27 Mo | **-0,67 Mo** | `<= +10 Mo` | **OK** |
| | Fuites 30 seeks (RAM / handles) | +167,21 Mo / +37 | +24,88 Mo / +38 | -142,33 Mo / +1 | 0 nouvelle fuite | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x38415b014d990006` | `0x38415b014d990006` | identique | identique | **OK** |

### Codecs Microsoft Store additionnels (VP9 et AV1, hors matrice obligatoire)

| Video | Open -> 1re image (med ref / ac) | Seek 30x (med ref / ac) | Debit (ref / ac) | GPU / Empreinte Y |
|---|---|---|---|---|
| **VP9 1080p** (1920x1088) | 230,92 / 167,57 ms (-63,35 ms) | 4,77 / 4,28 ms (-0,48 ms) | 1535,1 / 1527,8 fps | D3D11=1, 0 repli CPU, `0xc4590df6de5e92cf` identique |
| **AV1 1080p** (1920x1088) | 227,45 / 175,02 ms (-52,43 ms) | 8,26 / 10,29 ms (+2,04 ms) | 1816,7 / 1738,0 fps | D3D11=1, 0 repli CPU, `0x96135394281e67d0` identique |

Note sur l'ecart negatif `Open -> 1re image` (-48 a -63 ms sous AppContainer) : l'absence des variables d'environnement utilisateur (notamment `PATH`, profil utilisateur, hooks/extensions charges hors AppContainer) reduit le temps d'initialisation de COM / Media Foundation / D3D11. L'ecart sur la croissance de handles en HEVC (+30/+31 en 1080p, +37/+38 en 4K) est identique entre `ref` et `ac` et correspond a l'observation deja documentee dans `spikes/s12a-poignee/RAPPORT.md:42-45`.

## 3. Sonde de confinement et verification DNS ponctuelle (section 10)

Execution comparative entre un fils temoin non confine (`ref`) et un fils AppContainer sans capacite (`ac`) avec la variable canari `UTSUSHITEST_SECRET=canari-d10` dans le processus principal et un fichier canari `ZZ-TEST-d10-canary.txt` dans `%TEMP%` :

| Controle | Temoin (`ref`) | AppContainer (`ac`) | Attendu |
|---|---|---|---|
| Jeton inspecte par le parent | `ac=0 caps=0 il=0x2000` (Medium) | `ac=1 caps=0 il=0x1000` (Low) | `ac=1`, `caps=0`, `0x1000` |
| Jeton inspecte par le fils | `ac=0 caps=0 il=0x2000` | `ac=1 caps=0 il=0x1000` | `ac=1`, `caps=0`, `0x1000` |
| Variables `USERPROFILE` / `APPDATA` / `UTSUSHITEST_SECRET` | `true` / `true` / `true` | `false` / `false` / `false` | toutes `false` |
| Ouverture fichier canari `%TEMP%` par chemin | `OPENED` | `ERR(5)` (`ERROR_ACCESS_DENIED`) | refuse (`5`) |
| Connexion TCP locale `127.0.0.1:<port>` | `CONNECTED` | `ERR(-1)` (serveur recoit `false`) | bloque |
| Datagramme UDP local `127.0.0.1:<port>` | `SENT(4)` (recu par le serveur) | `SENT(4)` cote socket, mais **serveur recoit `false`** | non recu par le serveur |
| **Resolution DNS ponctuelle (`getaddrinfo("example.com", "80")`)** | **`RESOLVED`** | **`ERR(11001)` (`WSAHOST_NOT_FOUND`)** | bloque |

Point notable sur UDP : `UdpSocket::send_to` sur `127.0.0.1` renvoie `Ok(4)` dans le fils AppContainer, mais Windows filtre silencieusement le datagramme et le serveur local ne recoit rien (`udp=false`). Les tests automatises de D10.1 (CD4) devront donc verifier cote serveur qu'aucun datagramme n'est recu en plus du code retour eventuel.

## 4. Commandes locales executees

Dans `spikes/d10-appcontainer/` :
- `cargo fmt --check` : OK
- `cargo clippy --all-targets --locked -- -D warnings` : OK (0 warning)
- `cargo test --locked` : OK (4/4 tests unitaires : bloc d'environnement minimal et statistiques/seuils)
- `cargo deny --all-features check` : OK (`advisories ok, bans ok, licenses ok, sources ok`)
- `cargo build --release --locked` : OK
- `.\target\release\utsushi-spike-d10.exe --bench %TEMP%\ZZ-TEST-d10-videos` : OK, `VERDICT D10.0 : GO`

## 5. Ce qui n'est PAS verifie

- **Windows 10** et autres pilotes GPU (**Intel**, **AMD**) : toutes les mesures proviennent d'un seul poste Windows 11 26200 avec GPU NVIDIA RTX 5070 Ti.
- **Rendu a l'ecran (`wgpu` / swapchain / fenetre)** : D3D12 a ete teste en mode headless avec `OpenSharedHandle` + `wait_fence` + readback GPU du plan Y (aucune fenetre ouverte pendant le spike). Le branchement complet sur `utsushi-render` et `utsushi.exe` fait partie de D10.2.
- **Videos reelles** (conteneurs complexes, B-frames, MP4 fragmentes, fichiers > 4 Go) : seules des videos synthetiques `ffmpeg` ont ete mesurees.
- **Isolation laterale entre deux profils AppContainer distincts** (CD13), **mode portable sans droit `(RX)`** (CD11/CD15) et **refus de `--diag`** (CD12) : prevus et testes en D10.1 et D10.2.
- **CI GitHub Actions (sans GPU)** : le runner Windows n'a pas de GPU ; les mesures GPU et la verification DNS ponctuelle sont valides sur le poste local uniquement.
