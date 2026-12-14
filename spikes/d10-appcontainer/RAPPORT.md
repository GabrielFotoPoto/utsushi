# Micro-spike D10.0 : confinement AppContainer, partage GPU D3D11->D3D12 et mesures de performance - rapport

Date : 2026-12-14 (mesures rejouees apres remplacement de la pente 100->300 par la methode par tirs apparies alternes de 0 a 300, 3e passe PR #122).
Machine : PC fixe, Windows 11 Professionnel (10.0.26200, build 26200), GPU NVIDIA GeForce RTX 5070 Ti (`LUID=0x185cd`, pilote `32.0.16.2114`), `rustc 1.100.1`.
Code : `spikes/d10-appcontainer/` (jetable, hors espace de travail principal, aucune dependance nouvelle : `windows 0.62.2` et `windows-core 0.62.2`).
Reference : `docs/LOT-D10.md` (sections 4, 5, 8, 9 et 10).

## Verdict : GO

Tous les risques bloquants (R1 a R5), la sonde securite (CD1-CD6), la lecture cadencee 60 i/s (`MF_SA_D3D11_AWARE == 1`, `180/180` images, **0 image sautee**, **0 echeance manquee**), le plafond RAM (`<= +10 Mo`), la latence de seek (30 seeks et 300 seeks, `<= +5 ms`) et le controle de fuites sur 3 tirs apparies alternes de 0 a 300 seeks passent sous les seuils valides de `docs/LOT-D10.md` sur H.264 1080p, HEVC 1080p et HEVC 4K (`VERDICT D10.0 : GO`).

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
- **CPU et echeances en lecture cadencee a 60 i/s** : 180 images (3,0 s reelles) pilotees image par image (`STEP` + `wait_fence` D3D12 + cadencement a 60,0 fps), au lieu d'une rafale non cadencee de ~57 ms. Pour chaque image, le banc mesure si elle est prete apres son instant de presentation a 60 i/s (`echeances_manquees`) ainsi que les images non decodees (`sautees = 180 - decodees`). Le verdict (`playback_within_threshold` + `MF_SA_D3D11_AWARE == 1`) exige `180/180` images decodees, `0` image sautee, `0` echeance manquee cote `ac` (et aucun depassement par rapport a `ref`) et `0` repli CPU.
- **Fuites sur 300 seeks par tirs apparies alternes (`evaluate_paired_seek_leaks`, `src/stats.rs`)** : pour chaque video, `3` tirs apparies (`MIN_PAIRED_SEEK_RUNS = 3`) sont executes en ordre alterne (`ref->ac`, `ac->ref`, `ref->ac`, inverse d'une video a l'autre). Chaque session realise `10` seeks d'echauffement puis `300` seeks mesures avec releve de la RAM privee (`PagefileUsage`) et du nombre de poignees tous les `25` seeks de `0` a `300` (`13` points : `0, 25, 50, ..., 300`). La latence des `30` premiers seeks (exigence `docs/LOT-D10.md:91`) et des `300` seeks est controlee (`<= +5 ms` en mediane). Pour chaque tir `t` et chaque metrique (RAM privee en Mo, poignees), on calcule la serie normalisee a `0` au seek `0` puis la difference appariee `d_t(k) = (ac_t(k) - ac_t(0)) - (ref_t(k) - ref_t(0))` et sa pente par moindres carres ordinaires (OLS) sur la seconde moitie (`150..=300`, `7` points). Le bruit inter-`ref` est mesure sur les memes points par `bruit_ref = max_{a < b} |pente_OLS_seconde_moitie(ref_a - ref_b)|`, borne inferieurement par un plancher de resolution (`0,005 Mo/seek` soit `0,75 Mo` sur 150 seeks ; `0,01 poignee/seek` soit `1,5` poignee sur 150 seeks) lorsque les tirs `ref` sont identiques. Le controle echoue si une **majorite stricte** des tirs (`> N/2`, soit `>= 2/3`) depasse `max(bruit_ref, plancher)` sur la RAM ou sur les poignees (et par defaut si `< 3` tirs ou series incoherentes). Cette regle est couverte par le test unitaire `paired_seek_leak_accepts_isolated_step_and_rejects_persistent_growth` (palier isole = OK, paliers MF symetriques = OK, derive HEVC preexistante identique = OK, croissance persistante ajoutee RAM ou poignees = ECHEC, `< 3` tirs = ECHEC).

**Origine des ecarts negatifs de la premiere passe (desormais disparus)** :
1. **Open -> 1re image (-48 a -61 ms en passe 1 -> +5,7 a +6,2 ms en passe 2)** : en passe 1, `ref` etait lance depuis `target\release\` avec tout l'environnement utilisateur herite (`PATH`, profil utilisateur, hooks/variables), alors que `ac` tournait depuis `AC\` avec l'environnement minimal. Une fois le binaire, l'emplacement et l'environnement alignes et l'ordre alterne, l'ecart negatif disparait totalement sur les 5 codecs et laisse apparaitre le vrai surcout AppContainer de **+5,0 a +6,6 ms** (bien sous `+20 ms`).
2. **CPU lecture (-2,6 pt en passe 1 -> -0,13 a +0,16 pt en passe 2)** : en passe 1, `PLAY 120` decodait 120 images en ~57 ms (~2100 fps), soit moins de 4 ticks de l'horloge `GetProcessTimes` (15,6 ms), ce qui bruitait fortement le calcul de pourcentage CPU. En lecture cadencee a 60,0 fps sur 3,0 s reelles, l'ecart disparait (`-0,13` a `+0,16 pt`, bien sous `+1 pt`).

## 3. Mesures de performance consolidees face aux seuils D10

Videos synthetiques generees par `ffmpeg` (`testsrc2`, `yuv420p`, `faststart`, 5 s a 60 i/s).

### Demarrage du processus fils (`spawn` -> `Hello`)

| Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|
| **Spawn chaud (mediane, 30 paires alt.)** | 8,68 ms | 8,86 ms | **+0,17 ms** | `<= +15 ms` | **OK** |
| **Spawn chaud (P95, 30 paires alt.)** | 10,03 ms | 10,68 ms | **+0,65 ms** | `<= +30 ms` | **OK** |
| **Spawn froid (creation profil + 1er lancement)** | 8,68 ms (med ref) | 20,78 ms (dont spawn->Hello 12,39 ms) | **+12,10 ms** | `<= +100 ms` | **OK** |

### Chaine GPU complete (`Open` -> `PoolInit` -> `DuplicateHandle` -> D3D12 `OpenSharedHandle` -> `wait_fence`), lecture 60 i/s et 300 seeks

| Video | Indicateur | Reference (`ref`) | AppContainer (`ac`) | Surcout (`ac - ref`) | Seuil D10 | Verdict |
|---|---|---|---|---|---|---|
| **H.264 1080p60** (1920x1088) | Open froid (1re paire) | 180,78 ms | 181,03 ms | **+0,26 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 178,00 / 187,51 ms | 182,92 / 186,42 ms | **+4,92 ms** | `<= +20 ms` | **OK** |
| | Seek 30x x3 (med / P95) | 8,47 / 10,19 ms | 7,75 / 8,76 ms | **-0,72 ms** | `<= +5 ms` | **OK** |
| | Seek 300x x3 (med / P95) | 7,75 / 9,82 ms | 7,52 / 8,74 ms | **-0,22 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | 0 repli CPU, 0 sautee, 0 ech. manquee | 0 repli, 0 sautee, 0 ech. manquee | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,16 % | 0,05 % | **-0,11 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 145,13 / 89,36 Mo | 146,98 / 94,59 Mo | **+1,85 Mo** | `<= +10 Mo` | **OK** |
| | Fuites seeks (3 tirs alt., 0..=300) | bruit_ref RAM 0,0032 Mo/s, h 0,0057/s | pos RAM 0/3, pos h 0/3 | 0 nouvelle fuite | pas de majorite > seuil | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x811edf7b3618820c` | `0x811edf7b3618820c` | identique | identique | **OK** |
| **HEVC 1080p60** (1920x1080) | Open froid (1re paire) | 152,41 ms | 162,10 ms | **+9,69 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 153,72 / 159,60 ms | 160,27 / 171,64 ms | **+6,56 ms** | `<= +20 ms` | **OK** |
| | Seek 30x x3 (med / P95) | 5,56 / 6,25 ms | 5,72 / 7,36 ms | **+0,16 ms** | `<= +5 ms` | **OK** |
| | Seek 300x x3 (med / P95) | 5,33 / 6,19 ms | 5,26 / 6,56 ms | **-0,06 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | 0 repli CPU, 0 sautee, 0 ech. manquee | 0 repli, 0 sautee, 0 ech. manquee | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,00 % | 0,05 % | **+0,05 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 132,20 / 74,14 Mo | 132,30 / 76,41 Mo | **+0,11 Mo** | `<= +10 Mo` | **OK** |
| | Fuites seeks (3 tirs alt., 0..=300) | bruit_ref RAM 0,0017 Mo/s, h 0,0000/s | pos RAM 0/3, pos h 1/3 | 0 nouvelle fuite | pas de majorite > seuil | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x1c761cd5f166d9f9` | `0x1c761cd5f166d9f9` | identique | identique | **OK** |
| **HEVC 4K60** (3840x2160) | Open froid (1re paire) | 162,07 ms | 164,05 ms | **+1,99 ms** | informatif | **OK** |
| | Open chaud 30x alt. (med / P95) | 160,14 / 167,15 ms | 164,91 / 169,78 ms | **+4,78 ms** | `<= +20 ms` | **OK** |
| | Seek 30x x3 (med / P95) | 12,59 / 14,49 ms | 12,95 / 15,21 ms | **+0,36 ms** | `<= +5 ms` | **OK** |
| | Seek 300x x3 (med / P95) | 11,20 / 14,26 ms | 11,33 / 14,26 ms | **+0,13 ms** | `<= +5 ms` | **OK** |
| | Lecture cadencee 60 i/s (180 imgs) | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | D3D11=1, 180/180 (60,0 fps), 0 sautee, 0 ech. manquee | 0 repli CPU, 0 sautee, 0 ech. manquee | 0 repli, 0 sautee, 0 ech. manquee | **OK** |
| | CPU lecture 60 i/s (parent + fils) | 0,23 % | 0,07 % | **-0,16 pt** | `<= +1 pt` | **OK** |
| | RAM privee fils (`PagefileUsage` / WS) | 273,10 / 116,00 Mo | 272,48 / 118,06 Mo | **-0,61 Mo** | `<= +10 Mo` | **OK** |
| | Fuites seeks (3 tirs alt., 0..=300) | bruit_ref RAM 1,1799 Mo/s, h 0,0429/s | pos RAM 0/3, pos h 0/3 | 0 nouvelle fuite | pas de majorite > seuil | **OK** |
| | Empreinte 1re image Y (D3D12) | `0x9c724ae5f1386e51` | `0x9c724ae5f1386e51` | identique | identique | **OK** |

### Detail par tir des fuites sur 300 seeks (releves tous les 25 seeks de 0 a 300, pente OLS sur 150..=300)

| Video | Tir (ordre) | RAM 0->300 (`ref` / `ac` / `ac-ref`) | Pente RAM 2e moitie (seuil) | Poignees 0->300 (`ref` / `ac` / `ac-ref`) | Pente poignees 2e moitie (seuil) | Verdict |
|---|---|---|---|---|---|---|
| **H.264 1080p** | Tir 1 (`ref->ac`) | +2,17 / +2,23 / +0,06 Mo | -0,0008 Mo/s (`0,0050`) | +2 / -2 / -4 | -0,0057 h/s (`0,0100`) | **OK** |
| | Tir 2 (`ac->ref`) | +2,69 / +1,93 / -0,75 Mo | -0,0042 Mo/s (`0,0050`) | +0 / +2 / +2 | -0,0029 h/s (`0,0100`) | **OK** |
| | Tir 3 (`ref->ac`) | +5,73 / +2,91 / -2,82 Mo | +0,0037 Mo/s (`0,0050`) | +3 / +1 / -2 | -0,0029 h/s (`0,0100`) | **OK** |
| **HEVC 1080p** | Tir 1 (`ac->ref`) | +2,11 / +0,91 / -1,20 Mo | -0,0012 Mo/s (`0,0050`) | +300 / +304 / +4 | +0,0314 h/s (`0,0100`) | isole (1/3) |
| | Tir 2 (`ref->ac`) | +2,34 / +1,59 / -0,75 Mo | -0,0025 Mo/s (`0,0050`) | +302 / +300 / -2 | +0,0000 h/s (`0,0100`) | **OK** |
| | Tir 3 (`ac->ref`) | +1,82 / +1,57 / -0,25 Mo | +0,0005 Mo/s (`0,0050`) | +300 / +301 / +1 | +0,0000 h/s (`0,0100`) | **OK** |
| **HEVC 4K** | Tir 1 (`ref->ac`) | +250,79 / +86,07 / -164,72 Mo | -1,4411 Mo/s (`1,1799`) | +306 / +308 / +2 | +0,0000 h/s (`0,0429`) | **OK** |
| | Tir 2 (`ac->ref`) | +274,23 / +274,09 / -0,14 Mo | -0,0626 Mo/s (`1,1799`) | +309 / +306 / -3 | -0,0386 h/s (`0,0429`) | **OK** |
| | Tir 3 (`ref->ac`) | +177,90 / +157,77 / -20,12 Mo | +0,1479 Mo/s (`1,1799`) | +302 / +302 / +0 | +0,0000 h/s (`0,0429`) | **OK** |

### Codecs Microsoft Store additionnels (VP9 et AV1, hors matrice obligatoire, passe precedente non rejouee)

| Video | Open froid (ref / ac) | Open chaud 5x alt. (med ref / ac) | Seek 300x (med ref / ac) | CPU 60 i/s (ref / ac) | Fuites 100->300 | GPU / Empreinte Y |
|---|---|---|---|---|---|---|
| **VP9 1080p** (1920x1088) | 154,48 / 157,18 ms (+2,69 ms) | 152,81 / 157,85 ms (+5,03 ms) | 6,35 / 5,60 ms (-0,75 ms) | 0,13 / 0,11 % (-0,02 pt) | OK (+12 vs +5 h, -2,76 Mo) | D3D11=1, 0 repli CPU, `0xc4590df6de5e92cf` identique |
| **AV1 1080p** (1920x1088) | 157,17 / 163,02 ms (+5,86 ms) | 157,60 / 164,22 ms (+6,62 ms) | 19,52 / 13,47 ms (-6,05 ms) | 0,24 / 0,05 % (-0,20 pt) | OK (+5 vs +0 h, +3,65 vs +3,23 Mo) | D3D11=1, 0 repli CPU, `0x209502e656125abd` identique |

**Analyse des fuites sur 300 seeks et de la variance RAM 4K** :
- En **H.264**, aucun des 3 tirs ne depasse le seuil sur la RAM (`0/3`) ni sur les poignees (`0/3`), avec des totaux `0->300` inferieurs ou egaux cote `ac` (`+0,06`, `-0,75` et `-2,82 Mo`).
- En **HEVC** (1080p et 4K), `ref` et `ac` presentent exactement la meme derive preexistante de **+1,00 poignee/seek** (`~+300` poignees sur 300 seeks), deja mesuree hors confinement (`docs/DECODAGE.md:69,73`, `spikes/s12a-poignee/RAPPORT.md:42-45`, issue #124). Sur HEVC 1080p, 1 seul tir presente un saut isole de `+4` poignees (`0,0314 h/s`), non reproduit sur les deux autres (`0,0000 h/s`, soit `1/3` = pas de majorite). AppContainer n'ajoute **aucune** nouvelle fuite.
- En **HEVC 4K**, les paliers d'allocation Media Foundation sur 300 seeks (+86 a +274 Mo selon les tirs) se produisent dans `ref` comme dans `ac` (`bruit_ref = 1,1799 Mo/s`) et aucun tir ne montre de derive positive `ac - ref` au-dela du bruit `ref` (`0/3`, avec `ac - ref <= 0` sur les 3 tirs en cumul `0->300`).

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
- `cargo test --locked` : OK (6/6 tests unitaires : bloc d'environnement minimal, statistiques/seuils, lecture cadencee 60 i/s / echeances manquees et evaluation des fuites par tirs apparies alternes)
- `cargo deny --all-features check` : OK (`advisories ok, bans ok, licenses ok, sources ok`)
- `cargo build --release --locked` : OK
- `.\target\release\utsushi-spike-d10.exe --bench %TEMP%\ZZ-TEST-d10-videos` (avec `UTSUSHITEST_SECRET=canari-d10`) : `Sonde securite OK=true`, lecture 60 i/s `OK=true` (0 image sautee, 0 echeance manquee sur les 3 videos obligatoires), fuites par tirs apparies `OK=true` sur les 3 videos, `VERDICT D10.0 : GO` (videos temporaires supprimees apres mesure ; VP9/AV1 non rejoues sur ce tir).

## 6. Ce qui n'est PAS verifie

- **Windows 10** et autres pilotes GPU (**Intel**, **AMD**) : toutes les mesures proviennent d'un seul poste Windows 11 26200 avec GPU NVIDIA RTX 5070 Ti.
- **Rendu a l'ecran (`wgpu` / swapchain / fenetre)** : D3D12 a ete teste en mode headless avec `OpenSharedHandle` + `wait_fence` + readback GPU du plan Y (aucune fenetre ouverte pendant le spike). Le branchement complet sur `utsushi-render` et `utsushi.exe` fait partie de D10.2.
- **Videos reelles** (conteneurs complexes, B-frames, MP4 fragmentes, fichiers > 4 Go) : seules des videos synthetiques `ffmpeg` ont ete mesurees.
- **Isolation laterale entre deux profils AppContainer distincts** (CD13), **mode portable sans droit `(RX)`** (CD11/CD15) et **refus de `--diag`** (CD12) : prevus et testes en D10.1 et D10.2.
- **CI GitHub Actions (sans GPU)** : le runner Windows n'a pas de GPU ; les mesures GPU et la verification DNS ponctuelle sont valides sur le poste local uniquement.
