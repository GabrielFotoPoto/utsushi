# Micro-spike D10.0 : confinement AppContainer, partage GPU D3D11->D3D12 et mesures de performance - rapport

Date : 2026-12-14 (mesures consolidees suite a la contre-relecture de la PR #122).
Machine : PC fixe, Windows 11 Professionnel (10.0.26200, build 26200), GPU NVIDIA GeForce RTX 5070 Ti (`LUID=0x185cd`, pilote `32.0.16.2114`), `rustc 1.100.1`.
Code : `spikes/d10-appcontainer/` (jetable, hors espace de travail principal, aucune dependance nouvelle : `windows 0.62.2` et `windows-core 0.62.2`).
Reference : `docs/LOT-D10.md` (sections 4, 5, 8, 9 et 10).

## Verdict : GO

Tous les risques bloquants (R1 a R5) sont leves et **tous les indicateurs mesures restent sous les seuils valides** de la section 5 de `docs/LOT-D10.md` avec un protocole comparable, alterne, separe froid/chaud, lecture cadencee a 60 i/s et controle de fuites sur 300 seeks integre au verdict. Les sous-lots D10.1 (`utsushi-process` + `utsushi-analyze-child.exe`) et D10.2 (`utsushi-decode.exe` + GPU) sont debloques sans revision de seuil ni ajustement de `CreateSharedHandle`.

## 1. Levee des risques techniques (R1 a R5)

| Risque | Resultat mesure | Impact pour D10.1 / D10.2 |
|---|---|---|
| **R1 - Partage GPU D3D11 -> D3D12 depuis un AppContainer sans capacite** | **Leve.** `CreateSharedHandle(None, DXGI_SHARED_RESOURCE_READ, None)` (textures NV12) et `CreateSharedHandle(None, GENERIC_ALL, None)` (fence `ID3D11Fence`) dans le fils AppContainer -> `DuplicateHandle` (`0x8000_0000`) dans le principal -> `ID3D12Device::OpenSharedHandle` + `SetEventOnCompletion` + readback GPU D3D12 du plan Y : **fonctionne du premier coup sans descripteur de securite explicite**. Empreinte FNV-1a 64 bits de la 1re image Y **strictement identique** hors et sous AppContainer sur les 5 codecs testes. | Aucune modification de `crates/utsushi-media/src/gpu.rs` ni de `crates/utsushi-render/src/d3d.rs` n'est necessaire pour D10.2. |
| **R2 - MFT materielles et extensions Microsoft Store hors MSIX** | **Leve sur ce poste.** `MF_SA_D3D11_AWARE == 1` et 100 % `IMFDXGIBuffer` NV12 (0 repli CPU) avec `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` + AppContainer sans capacite pour **H.264, HEVC, VP9 et AV1** (extensions Store `HEVCVideoExtension`, `VP9VideoExtensions`, `AV1VideoExtension` installees). | Aucun changement de pile Media Foundation. Comportement sur Intel/AMD et Windows 10 reste a noter comme non verifie. |
| **R3 - Combinaison des 5 attributs `CreateProcessW` + bloc d'environnement minimal** | **Leve avec un enseignement majeur.** Les 5 attributs simultanement (`HANDLE_LIST`, `JOB_LIST`, `CHILD_PROCESS_POLICY`, `MITIGATION_POLICY`, `SECURITY_CAPABILITIES` a 0 capacite) avec `DETACHED_PROCESS`, `hStdError = 0`, `CREATE_UNICODE_ENVIRONMENT` et dossier de travail neutre (`%SystemRoot%`) fonctionnent. **Point cle decouvert en D10.0** : si `lpEnvironment` omet `LOCALAPPDATA`, `TEMP` et `TMP`, `CreateProcessW` echoue avec `ERROR_ENVVAR_NOT_FOUND` (`0x800700CB`). Le bloc d'environnement minimal doit inclure `ComSpec`, `SystemDrive`, `SystemRoot`, `WINDIR` ainsi que `LOCALAPPDATA`, `TEMP` et `TMP` pointant vers le dossier isole du profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>\AC` et `AC\Temp`), sans jamais exposer `USERPROFILE`, `APPDATA` ni aucune variable utilisateur. | A integrer directement dans le constructeur du bloc d'environnement minimal en D10.1 (`utsushi-process`). |
| **R4 - Profil persistant idempotent et zero modification d'ACL** | **Leve.** `CreateAppContainerProfile` suivi de `DeriveAppContainerSidFromAppContainerName` sur `ERROR_ALREADY_EXISTS` fonctionne sans `DeleteAppContainerProfile` entre lancements et sans aucun appel `icacls` ni modification d'ACL. Dans le spike, le binaire est place dans le dossier `AC` nativement cree par Windows pour le profil (deja executable par ce profil) puis supprime en fin de banc. | Confirme la decision 3 de `docs/LOT-D10.md` (zero modification d'ACL en D10.1/D10.2). |
| **R5 - Cache de shaders et initialisation a froid / a chaud** | **Leve.** Avec `LOCALAPPDATA`/`TEMP`/`TMP` pointant vers le dossier isole du profil AppContainer et un temoin comparable (meme binaire, meme emplacement, meme environnement minimal), le surcout d'ouverture D3D11/MF est stable entre **+5,0 et +6,6 ms** a chaud (+2,7 a +7,9 ms a froid), largement sous le seuil de `+20 ms`. | Aucune anomalie de pilote observee sur NVIDIA RTX 5070 Ti. |

## 2. Protocole consolide et explication des ecarts negatifs initiaux

Suite a la contre-relecture, le protocole de mesure a ete corrige pour eliminer les biais de la premiere passe :

- **Temoin strictement comparable** : `ref` (4 attributs, hors AppContainer) et `ac` (5 attributs, AppContainer sans capacite) executent **le meme binaire au meme emplacement** (`%LOCALAPPDATA%\Packages\utsushi.spike.d10.hot\AC\utsushi-spike-d10.exe`), dans le meme dossier neutre (`C:\Windows`), avec le **meme bloc d'environnement minimal** (`CREATE_UNICODE_ENVIRONMENT`).
- **Ordre alterne et separation froid / chaud** : 1 paire d'echauffement hors mesure pour le spawn puis 30 paires alternees (`ref/ac` aux iterations paires, `ac/ref` aux impaires) ; pour `Open -> 1re image`, 1 paire froide mesuree separement puis 30 paires chaudes alternees (5 paires chaudes pour les codecs optionnels VP9/AV1) ; l'ordre des sessions persistantes est aussi alterne entre videos.
- **CPU en lecture cadencee a 60 i/s** : 180 images (3,0 s reelles) pilotees image par image (`STEP` + `wait_fence` D3D12 + cadencement a 60,0 fps), au lieu d'une rafale non cadencee de ~57 ms.
- **Fuites sur 300 seeks integrees au verdict** : 10 seeks d'echauffement puis 300 seeks avec releves a 0, 100 et 300 seeks ; le verdict verifie la pente en regime etabli (100 -> 300 seeks, seuils `<= +0,02 poignee/seek` et `<= +0,02 Mo/seek` par rapport au temoin).

**Origine des ecarts negatifs de la premiere passe (desormais disparus)** :
1. **Open -> 1re image (-48 a -61 ms en passe 1 -> +5,7 a +6,2 ms en passe 2)** : en passe 1, `ref` etait lance depuis `target\release\` avec tout l'environnement utilisateur herite (`PATH`, profil utilisateur, hooks/variables), alors que `ac` tournait depuis `AC\` avec l'environnement minimal. Une fois le binaire, l'emplacement et l'environnement alignes et l'ordre alterne, l'ecart negatif disparait totalement sur les 5 codecs et laisse apparaitre le vrai surcout AppContainer de **+5,0 a +6,6 ms** (bien sous `+20 ms`).
2. **CPU lecture (-2,6 pt en passe 1 -> -0,13 a +0,16 pt en passe 2)** : en passe 1, `PLAY 120` decodait 120 images en ~57 ms (~2100 fps), soit moins de 4 ticks de l'horloge `GetProcessTimes` (15,6 ms), ce qui bruitait fortement le calcul de pourcentage CPU. En lecture cadencee a 60,0 fps sur 3,0 s reelles, l'ecart disparait (`-0,13` a `+0,16 pt`, bien sous `+1 pt`).

## 3. Mesures de performance consolidees face aux seuils D10

Videos synthetiques generees par `ffmpeg` (`testsrc2`, `yuv420p`, `faststart`, 5 s a 60 i/s).

### Demarrage du processus fils (`spawn` -> `Hello`)

| Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|
| **Spawn chaud (mediane, 30 paires alt.)** | 11,72 ms | 11,36 ms | **-0,36 ms** | `<= +15 ms` | **OK** |
| **Spawn chaud (P95, 30 paires alt.)** | 12,64 ms | 13,55 ms | **+0,91 ms** | `<= +30 ms` | **OK** |
| **Spawn froid (creation profil + 1er lancement)** | 11,72 ms (med ref) | 22,02 ms (dont spawn->Hello 12,85 ms) | **+10,31 ms** | `<= +100 ms` | **OK** |

### Chaine GPU complete (`Open` -> `PoolInit` -> `DuplicateHandle` -> D3D12 `OpenSharedHandle` -> `wait_fence`), lecture 60 i/s et 300 seeks

| Video | Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|---|
| **H.264 1080p60** (1920x1088) | Open froid (1re paire) | 191,57 ms | 194,69 ms | **+3,11 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 192,09 / 261,81 ms | 197,81 / 254,73 ms | **+5,71 ms** | `<= +20 ms` | **OK** |
| | Seek 300x (med / P95) | 7,77 / 11,32 ms | 7,38 / 11,31 ms | **-0,38 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 60,0 fps | D3D11=1, 60,0 fps | 0 repli CPU, 0 sautee | 0 repli, 60 fps | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,13 % | 0,29 % | **+0,16 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 142,48 / 94,81 Mo | 138,09 / 93,58 Mo | **-4,39 Mo** | `<= +10 Mo` | **OK** |
| | Fuites seeks 0->100 (RAM / handles) | -0,10 Mo / +8 | +12,66 Mo / +5 | +12,76 Mo / -3 | regime transitoire | - |
| | Fuites seeks 100->300 (RAM / handles) | +8,57 Mo (+0,0428/s) / +0 (+0,0000/s) | +0,36 Mo (+0,0018/s) / +3 (+0,0150/s) | -0,0410 Mo/s / +0,0150 h/s | `<= +0,02` /seek | **OK** |
| | Empreinte 1re image Y (D3D12) | `0xf818ed5d03dfd179` | `0xf818ed5d03dfd179` | identique | identique | **OK** |
| **HEVC 1080p60** (1920x1088) | Open froid (1re paire) | 159,91 ms | 164,91 ms | **+5,00 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 155,54 / 162,97 ms | 161,71 / 174,33 ms | **+6,17 ms** | `<= +20 ms` | **OK** |
| | Seek 300x (med / P95) | 5,19 / 6,42 ms | 5,20 / 6,23 ms | **+0,01 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 60,0 fps | D3D11=1, 60,0 fps | 0 repli CPU, 0 sautee | 0 repli, 60 fps | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,28 % | 0,15 % | **-0,13 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 129,95 / 71,19 Mo | 130,97 / 76,28 Mo | **+1,02 Mo** | `<= +10 Mo` | **OK** |
| | Fuites seeks 0->100 (RAM / handles) | +1,31 Mo / +100 | +0,48 Mo / +100 | -0,83 Mo / 0 | regime transitoire | - |
| | Fuites seeks 100->300 (RAM / handles) | +1,04 Mo (+0,0052/s) / +201 (+1,0050/s) | +1,42 Mo (+0,0071/s) / +200 (+1,0000/s) | +0,0019 Mo/s / -0,0050 h/s | `<= +0,02` /seek | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x9c715ebb40c145a0` | `0x9c715ebb40c145a0` | identique | identique | **OK** |
| **HEVC 4K60** (3840x2160) | Open froid (1re paire) | 161,32 ms | 169,24 ms | **+7,92 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 161,33 / 169,16 ms | 167,50 / 180,97 ms | **+6,17 ms** | `<= +20 ms` | **OK** |
| | Seek 300x (med / P95) | 10,51 / 13,05 ms | 10,77 / 13,66 ms | **+0,26 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 60,0 fps | D3D11=1, 60,0 fps | 0 repli CPU, 0 sautee | 0 repli, 60 fps | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,07 % | 0,11 % | **+0,05 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 270,25 / 114,05 Mo | 259,08 / 104,04 Mo | **-11,17 Mo** | `<= +10 Mo` | **OK** |
| | Fuites seeks 0->100 (RAM / handles) | +0,79 Mo / +102 | +0,63 Mo / +105 | -0,16 Mo / +3 | regime transitoire | - |
| | Fuites seeks 100->300 (RAM / handles) | +249,03 Mo (+1,2452/s) / +200 (+1,0000/s) | +64,33 Mo (+0,3217/s) / +200 (+1,0000/s) | -0,9235 Mo/s / 0,0000 h/s | `<= +0,02` /seek | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x38415b014d990006` | `0x38415b014d990006` | identique | identique | **OK** |

### Codecs Microsoft Store additionnels (VP9 et AV1, hors matrice obligatoire)

| Video | Open froid (ref / ac) | Open chaud 5x alt. (med ref / ac) | Seek 300x (med ref / ac) | CPU 60 i/s (ref / ac) | Fuites 100->300 | GPU / Empreinte Y |
|---|---|---|---|---|---|---|
| **VP9 1080p** (1920x1088) | 154,48 / 157,18 ms (+2,69 ms) | 152,81 / 157,85 ms (+5,03 ms) | 6,35 / 5,60 ms (-0,75 ms) | 0,13 / 0,11 % (-0,02 pt) | OK (+12 vs +5 h, -2,76 Mo) | D3D11=1, 0 repli CPU, `0xc4590df6de5e92cf` identique |
| **AV1 1080p** (1920x1088) | 157,17 / 163,02 ms (+5,86 ms) | 157,60 / 164,22 ms (+6,62 ms) | 19,52 / 13,47 ms (-6,05 ms) | 0,24 / 0,05 % (-0,20 pt) | OK (+5 vs +0 h, +3,65 vs +3,23 Mo) | D3D11=1, 0 repli CPU, `0x209502e656125abd` identique |

**Analyse des fuites sur 300 seeks et de la variance RAM 4K** :
- En **H.264**, la croissance de poignees entre 100 et 300 seeks est du bruit ponctuel (+0 en `ref`, +3 en `ac`, soit +0,015 poignee/seek) et les sauts memoire de ~9 a 12 Mo correspondent a un palier ponctuel de recyclage du pool de surfaces MF qui survient indistinctement sur `ref` ou `ac` (somme 0->300 : +8,47 Mo en `ref`, +13,02 Mo en `ac` sur ce tir ; +13,70 Mo vs +18,63 Mo sur un tir de controle).
- En **HEVC** (1080p et 4K), `ref` et `ac` presentent exactement la meme derive de **+1,00 poignee/seek** (100 sur 100 seeks, 200 sur 200 seeks), qui est la fuite connue de `HEVCVideoExtension` hors confinement deja documentee dans `spikes/s12a-poignee/RAPPORT.md:42-45`. AppContainer n'ajoute **aucune** nouvelle fuite.
- En **HEVC 4K**, on observe une variance inter-sessions de +/- 15 a 20 Mo sur `PagefileUsage` et sur les paliers memoire des 300 seeks (tir de controle anterieur pendant un scan systeme : `ref` 247,86 Mo vs `ac` 269,94 Mo ; tir stable ci-dessus : `ref` 270,25 Mo vs `ac` 259,08 Mo), liee a la liberation asynchrone des tampons 4K du pilote GPU/MF et non au confinement.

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
- `cargo test --locked` : OK (5/5 tests unitaires : bloc d'environnement minimal, statistiques/seuils et detection de fuites 100->300 seeks)
- `cargo deny --all-features check` : OK (`advisories ok, bans ok, licenses ok, sources ok`)
- `cargo build --release --locked` : OK
- `.\target\release\utsushi-spike-d10.exe --bench %TEMP%\ZZ-TEST-d10-videos` : OK, `Sonde securite OK=true`, `VERDICT D10.0 : GO` (videos temporaires supprimees apres mesure)

## 6. Ce qui n'est PAS verifie

- **Windows 10** et autres pilotes GPU (**Intel**, **AMD**) : toutes les mesures proviennent d'un seul poste Windows 11 26200 avec GPU NVIDIA RTX 5070 Ti.
- **Rendu a l'ecran (`wgpu` / swapchain / fenetre)** : D3D12 a ete teste en mode headless avec `OpenSharedHandle` + `wait_fence` + readback GPU du plan Y (aucune fenetre ouverte pendant le spike). Le branchement complet sur `utsushi-render` et `utsushi.exe` fait partie de D10.2.
- **Videos reelles** (conteneurs complexes, B-frames, MP4 fragmentes, fichiers > 4 Go) : seules des videos synthetiques `ffmpeg` ont ete mesurees.
- **Isolation laterale entre deux profils AppContainer distincts** (CD13), **mode portable sans droit `(RX)`** (CD11/CD15) et **refus de `--diag`** (CD12) : prevus et testes en D10.1 et D10.2.
- **CI GitHub Actions (sans GPU)** : le runner Windows n'a pas de GPU ; les mesures GPU et la verification DNS ponctuelle sont valides sur le poste local uniquement.
