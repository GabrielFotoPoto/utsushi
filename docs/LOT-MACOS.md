# Lot macOS : cadrage du portage sur macOS (Apple Silicon)

Statut : **sous-lots M.0 (PR #172), M.1 (PR #197) et M.2 (PR #192) fusionnés**, GO sur les deux spikes ; **M.3 accepté le 2026-12-21**, en deux PR (section 7) ; les sous-lots M.4 à M.12 sont fusionnés, vérifiés sur un Mac ; première version macOS publiée le 2026-12-23 : la pré-version `0.3.0-rc.4`. Texte de cadrage rédigé le 2026-12-16 à partir de `main` (`7e0b191`). Document vivant, mis à jour par pull request.

Ordre des systèmes : Windows d'abord, puis macOS, puis Linux (décision #14 du 2026-12-10, `docs/CADRAGE.md:68`). Méthode (`docs/METHODE.md`) : intention, hors périmètre, critères GIVEN / WHEN / THEN (au moins un cas d'erreur ou de droits par brique, chacun deviendra un test), alternatives écartées en une ligne, petits sous-lots vérifiés, précédés de spikes pour lever les inconnues bloquantes.

## 1. Ce qui existe

### 1.1 Compilation de `main` sur macOS (mesurée le 2026-12-16)

Poste : Mac Apple Silicon (`arm64`), macOS 27.2.1, Rust 1.100.1 (Homebrew), Command Line Tools (pas de Xcode complet). Clone propre, branche `main`.

**`cargo build --workspace` échoue avec 3 erreurs** (les crates téléchargées passent, pas de blocage réseau) :

| # | Erreur | Cause | Où |
|---|---|---|---|
| E1 | `windows-future 0.3.2` : 16 erreurs `E0425` (`IMarshal`, `marshaler`, `windows_threading::submit` introuvables hors Windows) | la dépendance `windows` de `utsushi-render` **n'est pas conditionnée** à `cfg(windows)` (`cargo tree -i windows-future` : seul chemin) | `crates/utsushi-render/Cargo.toml:15` |
| E2 | `E0601` : pas de `main` dans `utsushi-decode` | le binaire est entièrement `#![cfg(windows)]` | `crates/utsushi-media/src/main.rs:7` |
| E3 | `E0601` : pas de `main` dans `utsushi-audio` | idem | `crates/utsushi-audio/src/main.rs:2` |

**Crate par crate** (`cargo build -p`, puis `cargo test -p`) : « compile » ne veut pas dire « fonctionne ». Plusieurs crates compilent parce que leur contenu est retiré hors Windows.

| Crate | Compile ? | Ce qui tourne réellement sur macOS | Où |
|---|---|---|---|
| `utsushi-ipc` | oui | **tout** : contrats, codec, session, paquets ; **152 tests verts** | aucun `cfg(windows)` |
| `utsushi-analyze` | oui | bibliothèque : sonde MP4, démultiplexeurs MP4, MKV, MOV, boucle `serve` en mémoire ; **81 tests verts**. Le binaire `utsushi-analyze-child` compile mais sort avec le code 1 hors Windows ; les tests de processus et de confinement sont `#![cfg(windows)]` | `src/child_main.rs:81-85`, `tests/confinement.rs:2`, `tests/processus.rs:6` |
| `utsushi-ui` | oui | logique de l'interface (actions, ligne de commande, langues, thèmes, molette, OSD) et compilation des `.slint` ; **287 tests verts**. L'anti-veille est Windows seulement | `src/power.rs:59-66`, `src/cmdline.rs:102-111` |
| `utsushi-fuzz` | oui | harnais des cibles ; **8 tests verts** | - |
| `utsushi-store` | oui (partiel) | seuls `prefs`, `recent` et `error` existent hors Windows (0 test unitaire exécuté) ; **5 cibles de test ne compilent pas** (`crypto`, `fenetre`, `preferences`, `donnees`, `exclusions` : `Store`, `resume`, `exclusions`, `std::os::windows`, `Command::raw_arg` absents) | `src/lib.rs:19-37` |
| `utsushi-audio` | bibliothèque oui, binaire non (E3) | `decode` (Symphonia) et `pcm` ; l'AAC est refusé hors Windows | `src/lib.rs:14-33`, `src/decode.rs:197-200` |
| `utsushi-process` | oui, **vide** | rien : `#![cfg(windows)]` ; 3 exemples ne compilent pas (`fils_factice`, `principal_factice`, `sonde_appcontainer`) | `src/lib.rs:18` |
| `utsushi-media` | bibliothèque vide, binaire non (E2) | rien | `src/lib.rs:15` |
| `utsushi-render` | **non** (E1) | rien ; même sans E1, le code est D3D12 et Win32 sans garde | `src/gpu.rs:9`, `src/d3d.rs:67`, `src/window.rs:11-13` |
| `utsushi-app` | oui, **vide** | le binaire affiche « Windows seulement dans cette version » ; `build.rs` saute l'icône | `src/lib.rs:7`, `src/main.rs:74-77`, `build.rs:20-22` |

Total : **528 tests verts sur macOS**, tous sur du code sans appel système (IPC, sonde et démultiplexeurs, logique d'interface, fuzzing). `cargo clippy -p utsushi-ipc -p utsushi-analyze -p utsushi-ui -p utsushi-fuzz --all-targets -- -D warnings` : propre. `cargo fmt --all -- --check` : propre.

### 1.2 Ce qui est propre à Windows, par brique, et l'équivalent macOS à vérifier

Toutes les lignes « macOS » sont des **pistes à vérifier**, pas des faits mesurés, sauf mention.

#### A. Lancement, confinement et supervision des fils (`utsushi-process`)

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| `CreateProcessW` avec 5 attributs (`HANDLE_LIST`, `JOB_LIST`, `CHILD_PROCESS_POLICY`, `MITIGATION_POLICY`, `SECURITY_CAPABILITIES`) | `launch.rs:437-451`, `launch.rs:480` | `posix_spawn` avec `POSIX_SPAWN_CLOEXEC_DEFAULT` (attribut propre à Apple : seuls les descripteurs listés par `posix_spawn_file_actions_adddup2` sont hérités, équivalent direct de `HANDLE_LIST`) |
| Poignée du fichier dupliquée **après** le lancement, en lecture seule ; contrôle « fichier sur disque » côté fils | `launch.rs:618`, `child_side.rs:11`, `child_side.rs:42` | descripteur ouvert `O_RDONLY` par le principal, transmis **seulement après preuve que le fils est confiné** (CM26) ; côté fils `fstat` (`S_ISREG`) et refus d'une seconde prise. Deux variantes à comparer en M.1 : héritage au lancement si le confinement est en place avant la première instruction du fils (App Sandbox appliqué avant `main`, ou lanceur minimal qui se confine puis exécute le fils), ou passage après coup par une paire de sockets `AF_UNIX` anonyme créée par le principal (`SCM_RIGHTS`), une fois le confinement constaté. Sous Windows, les attributs sont appliqués à la création (`launch.rs:430`, `launch.rs:480`) et la poignée est envoyée après la poignée de main (`engine.rs:598`) |
| Tube nommé duplex entre analyse et décodage, tubes de contrôle | `pipe.rs:393`, `engine.rs:21` | paires `pipe()` anonymes héritées au lancement |
| Job object : `KILL_ON_JOB_CLOSE`, `UILIMIT_HANDLES`, plafond mémoire (32 Mio pour l'audio) | `job.rs:9-45`, `child.rs:42`, `child.rs:97` | **pas d'équivalent direct**. La fin sur fermeture du tube (déjà le protocole, `docs/DECODAGE.md`) suppose un fils qui coopère, et `NOTE_EXIT` ne fait que signaler une sortie : il faut un **arrêt indépendant du fils** si le principal meurt (superviseur séparé qui surveille le principal, cycle de vie des services XPC géré par launchd, ou autre : à trouver en M.1, CM7) ; plafond mémoire : `RLIMIT_AS` n'est pas appliqué de façon fiable par macOS (à vérifier) ; chercher d'abord une limite appliquée par le noyau (à identifier en M.1), à défaut surveillance par le superviseur (`proc_pid_rusage`, `ri_phys_footprint`) et arrêt au dépassement, borne démontrée par CM8 ; aucun accès au serveur de fenêtres par le profil de confinement |
| AppContainer sans capacité, un profil par fils (`utsushi.analyze`, `utsushi.decode`, `utsushi.audio`), environnement minimal, refus par défaut sans repli | `appcontainer.rs:31`, `appcontainer.rs:45-49`, `appcontainer.rs:80-112`, `appcontainer.rs:231`, `engine.rs:584`, `engine.rs:884`, `audio.rs:120` | un **profil de confinement par fils** en refus par défaut : Seatbelt (`sandbox_init`, profil SBPL `(deny default)`) appliqué en première instruction, ou App Sandbox par exécutable (entitlement `com.apple.security.app-sandbox`, appliqué avant `main`) ; environnement passé explicitement à `posix_spawn` ; échec du confinement = fils jamais lancé. Choix à faire au spike M.1 (section 7) |
| `SetDefaultDllDirectories(SYSTEM32)` en première instruction | `child_side.rs:29`, `media/src/main.rs:20` | Hardened Runtime avec validation des bibliothèques (refus des bibliothèques non signées par Apple ou par l'équipe), variables `DYLD_*` absentes de l'environnement, aucun `dlopen` |
| CFG à la compilation et à la création, `IMAGE_LOAD_NO_REMOTE` | `.cargo/config.toml`, `launch.rs:446` | **pas d'équivalent** pour du code `arm64` tiers (l'authentification de pointeurs `arm64e` n'est pas ouverte aux applications tierces distribuées : à vérifier). Écart à trancher (question 2) |
| Vérification du paquet AppX de l'extension HEVC du Store | `appx.rs:1-15` | **sans objet** : HEVC est décodé par le matériel des puces Apple Silicon (à confirmer par `VTIsHardwareDecodeSupported`) |

#### B. Décodage vidéo (`utsushi-media`, binaire `utsushi-decode`)

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| Media Foundation : énumération des MFT sous liste blanche, décodeur MFT D3D11 alimenté par paquets | `mft.rs:30-34`, `mft.rs:74`, `packet_decoder.rs:21` | **VideoToolbox** : `VTDecompressionSession` alimentée par les paquets du démultiplexeur Rust (le contrat `VideoPacket` transporte déjà des NALU préfixées par leur longueur, le format attendu par VideoToolbox) ; description par `CMVideoFormatDescriptionCreateFromH264ParameterSets` et `...FromHEVCParameterSets` |
| Lecteur de fichier MF sur `IStream` construit sur la poignée (voie fichier : MP4 H.264 et AVI H.264 ; la voie par paquets ne sert qu'à MOV et MKV, `engine.rs:628`, `map.rs:114-119` sur `main`) | `source.rs:14-18`, `handle_stream.rs:1-22` | **démultiplexage à porter** : MP4 et AVI doivent passer par la voie par paquets ; vérifier si `demux_mov.rs` (`utsushi-analyze`, ISOBMFF) couvre MP4, écrire ou reporter un démultiplexeur AVI ; AVFoundation reste écarté (section 6) |
| Périphérique D3D11, pool de 5 textures NV12 partagées, copie GPU, fence | `gpu.rs:105`, `gpu.rs:172`, `gpu.rs:197`, `gpu.rs:208` | sortie `CVPixelBuffer` NV12 (`420YpCbCr8BiPlanar`) adossée à une **IOSurface** ; matériel exigé (`RequireHardwareAcceleratedVideoDecoder`), aucun repli logiciel (D2) ; le fils n'a peut-être **besoin d'aucun périphérique Metal** si l'image décodée est transmise telle quelle (à vérifier) |
| Codecs à brevets | décision #15 | H.264 et HEVC fournis par le système ; **aucun décodeur embarqué** |

#### C. Partage des images entre processus (décodage vers rendu)

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| `CreateSharedHandle` (lecture seule pour les textures), `Child::import_handle` avec accès explicite, `ID3D12Device::OpenSharedHandle`, revalidation de la description réelle | `media/src/gpu.rs:197`, `process/src/child.rs:593`, `render/src/d3d.rs:67-96`, `docs/RENDU.md` | IOSurface transmise par **port Mach** (`IOSurfaceCreateMachPort` puis `IOSurfaceLookupFromMachPort`), ce qui exige un canal Mach entre principal et fils (rendez-vous par port spécial au lancement, ou XPC avec `IOSurfaceCreateXPCObject`) ; revalidation par `IOSurfaceGetWidth`, `GetHeight`, `GetPixelFormat`, `GetPlaneCount` (équivalent de `TextureMismatch`) |
| Fence D3D12 surveillée 2 s | `docs/PROCESSUS.md` (C13) | image complète au rappel de VideoToolbox (pas de travail GPU côté fils) ; sinon `MTLSharedEvent`. À trancher au spike M.2 |

#### D. Rendu (`utsushi-render`)

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| wgpu 30.0.2 avec la seule fonctionnalité `dx12`, `Backends::DX12`, accès `as_hal::<Dx12>` | `render/Cargo.toml:13`, `gpu.rs:9`, `gpu.rs:100-102` | fonctionnalité `metal` de la même crate, `Backends::METAL` |
| LUID DXGI de l'adaptateur | `gpu.rs:62-65` | `registryID` du `MTLDevice` (un seul GPU sur Apple Silicon) |
| Fenêtre fille Win32 `STATIC`, surface `Win32WindowHandle` | `window.rs:1-13`, `renderer.rs:706-716` | `NSView` fille portant un `CAMetalLayer`, surface `AppKitWindowHandle` |
| Import NV12 en une texture à deux plans | `d3d.rs`, `shader.wgsl:1-4` | **NV12 n'est pas pris en charge par wgpu-hal Metal** (vérifié : `wgpu-hal-30.0.2/src/metal/adapter.rs:332` rend des capacités vides) : deux textures Metal par plan (`newTextureWithDescriptor:iosurface:plane:`), importées par `wgpu_hal::metal::Device::texture_from_raw` (`wgpu-hal-30.0.2/src/metal/device.rs:415`). Le shader lit **déjà** deux textures séparées R8 et Rg8 (`shader.wgsl:1-4`) |

#### E. Interface et fenêtres (`utsushi-ui`, `utsushi-app`)

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| Slint 1.19.1, `backend-winit`, `renderer-software` | `ui/Cargo.toml:14`, `app/Cargo.toml:38` | **compile déjà** sur macOS ; menu natif possible (Slint tire `muda` sur macOS : `i-slint-backend-winit-1.19.1/Cargo.toml:291`) ; coût du rendu logiciel sur écran Retina à mesurer |
| OSD et barre du plein écran en fenêtres possédées transparentes | `docs/SUPERPOSITION.md`, `spikes/c37-fenetre-possedee`, `spikes/s73-superposition-transparente` | `NSWindow` enfant (`addChildWindow:ordered:`) transparente ; ordre entre la `NSView` vidéo et la vue Slint à éprouver |
| Dialogue `IFileOpenDialog` avec `FOS_DONTADDTORECENT` | `dialog.rs:1-14` | `NSOpenPanel` ; effet sur les « Éléments récents » et la date de dernière utilisation Spotlight à vérifier |
| « Ouvrir l'emplacement » (`SHOpenFolderAndSelectItems`) | `location.rs:16` | `NSWorkspace activateFileViewerSelectingURLs:` |
| Contrôles système (SMTC) | `smtc.rs:14-15` | `MPNowPlayingInfoCenter` et `MPRemoteCommandCenter` |
| Écrans et placement (`EnumDisplayMonitors`, `GetMonitorInfoW`) | `placement.rs:15`, `placement.rs:113` | `NSScreen visibleFrame` ou les écrans de winit |
| Ratio au redimensionnement (`WM_SIZING`, `GetKeyState`) | `sizing.rs:1-14` | `NSWindow contentAspectRatio`, état de Maj par `NSEvent modifierFlags` |
| Langue du système (`GetUserDefaultUILanguage`) | `app.rs:35`, `app.rs:152` | `sys-locale` (déjà dans l'arbre, 0.3.2) ou `NSLocale preferredLanguages` |
| Sous-système fenêtré, `MessageBoxW` | `main.rs:9`, `main.rs:60` | sortie d'erreur ou `NSAlert` ; paquet `.app` avec `Info.plist` |
| Anti-veille `SetThreadExecutionState` | `ui/src/power.rs:59-66` | `IOPMAssertionCreateWithName` (`PreventUserIdleDisplaySleep`) |
| Icône par `rc.exe` | `app/build.rs:1-22` | `.icns` par `iconutil` (présent : `/usr/bin/iconutil`), dans le paquet `.app` |
| Raccourcis avec `Ctrl`, `F11`, `Alt+Entrée`, `Début`/`Fin` | `docs/INTERFACE.md` | convention macOS : `Cmd` à la place de `Ctrl`, `Ctrl+Cmd+F` pour le plein écran, `Cmd+,` pour les préférences ; touches `Début`/`Fin` absentes des claviers de portables. **Visible : maquette à valider avant de coder** |
| Instance unique : tube nommé, DACL, identité du serveur | `single/server.rs:92`, `single/client.rs:135`, `single/client.rs:171` | une application `.app` lancée par LaunchServices est **déjà** à instance unique ; les fichiers arrivent par l'événement « open documents ». **winit 0.30.13 ne le relaie pas** (vérifié : aucun `openURLs` ni `openFiles` dans `winit-0.30.13/src/platform_impl/macos/`) |

#### F. Son (`utsushi-audio`)

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| Sortie WASAPI partagée par `cpal` | `output.rs:1-13`, `output.rs:381-388`, `audio/Cargo.toml:31-32` | **même crate** `cpal` 0.18.2, hôte CoreAudio (`coreaudio-rs` 0.14.2, déjà dans `Cargo.lock`) ; retrait du `cfg(windows)` ; reprise après changement de périphérique à vérifier |
| Tampon PCM en section partagée (`CreateFileMappingW`, `MapViewOfFile`) | `ring.rs:3`, `ring.rs:22-23`, `ring.rs:154` | `shm_open` sous un nom aléatoire, `shm_unlink` immédiat, descripteur hérité au lancement (`spawn_with_section` est déjà un passage au lancement), `mmap` en lecture seule côté principal ; à vérifier sous confinement |
| AAC par la MFT système Microsoft sous liste blanche | `mft_aac.rs:4`, `mft_aac.rs:30` | AudioToolbox `AudioConverter` (`kAudioFormatMPEG4AAC`), codec système ; composants audio tiers bloqués par la validation des bibliothèques et le confinement (à vérifier) |
| Plafond mémoire du fils audio (job, 32 Mio) | `child.rs:42`, `child.rs:97` | voir brique A |

#### G. Données locales (`utsushi-store`)

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| `%LOCALAPPDATA%\Utsushi\` | `store.rs:50-52` | `~/Library/Application Support/Utsushi/` |
| Clé aléatoire et HMAC-SHA256 par CNG (`BCryptGenRandom`, `BCryptHash`), décision D5 | `cng.rs:10-30` | CommonCrypto `CCHmac` et `SecRandomCopyBytes` (ou `getentropy`), bibliothèques du système appelées par `extern "C"`, **sans crate** |
| Écriture atomique par renommage | `fsio.rs:52` | portable (`rename(2)` atomique sur APFS) |
| Exclusions sur chemin résolu (`canonicalize`, noms 8.3, jonctions, `\\?\`) | `exclusions.rs:127`, `exclusions.rs:175`, `exclusions.rs:182` | `canonicalize` existe, mais APFS est **insensible à la casse par défaut** et ne normalise pas l'Unicode de la même façon (NFC et NFD), `/tmp` et `/var` sont des liens vers `/private`, et les alias du Finder ne sont pas suivis : critères de la menace 15 à réécrire pour macOS |

#### H. Outillage et intégration continue

| Windows aujourd'hui | Où | Équivalent macOS à vérifier |
|---|---|---|
| `scripts/verify.ps1` (PowerShell) | `scripts/verify.ps1` | `scripts/verify.sh` (zsh/bash) appelant les mêmes contrôles |
| CI Windows, CodeQL sur runner Windows | `.github/workflows/ci.yml`, `codeql.yml` | job `macos-15` (arm64) : construction, tests sans GPU, clippy |
| `cargo deny` limité à `x86_64-pc-windows-msvc` | `deny.toml:6` | ajouter `aarch64-apple-darwin`, sinon les licences des crates macOS ne sont pas contrôlées |
| Recette « zéro socket » TCP et UDP (tables de sockets du poste) | `app/tests/recette.rs:155`, menace 7 | `proc_pidinfo(PROC_PIDLISTFDS)` puis type de chaque descripteur (`PROX_FDTYPE_SOCKET`), plus le refus réseau du confinement |

## 2. Intention

Faire tourner Utsushi sur **macOS Apple Silicon** avec les fonctions de la version Windows au moment du portage, et **au moins le même niveau de sécurité**. La référence Windows est fixée au commit `e8ae008` de `main` (lancement de M.3, 2026-12-21) ; sur `main` (`6e55d48`), les couples conteneur et codec lus sont MP4 H.264, MOV et MKV en H.264 et HEVC, AVI H.264 (`crates/utsushi-app/src/map.rs:114-119`). Chaque couple retenu pour macOS a son démultiplexage et ses tests (CM10) :

- un principal et trois fils (analyse, décodage vidéo, audio), chacun dans son propre confinement par le système, sans droit réseau, sans accès aux fichiers de l'utilisateur hors du descripteur reçu en lecture seule, sans processus fils, borné en temps et en mémoire, tué par le principal à la moindre faute ;
- H.264 et HEVC décodés par VideoToolbox (matériel), aucun décodeur breveté embarqué ;
- son par CoreAudio, rendu par wgpu sur Metal, interface Slint ;
- aucun socket réseau (seule une paire `AF_UNIX` anonyme de transmission si M.1 la retient, CM25), aucune télémétrie, données locales minimales et effaçables comme sous Windows ;
- un exécutable signé avant toute diffusion : signature ad hoc tant qu'il n'y a pas de compte Apple Developer, Developer ID et notarisation si un compte est ouvert (sections 9 et 12.5).

Le tableau ci-dessous dit, mesure par mesure, comment la parité est tenue ou pourquoi elle ne l'est pas encore.

| Mesure Windows (réalisée et testée) | Mesure macOS proposée | Parité |
|---|---|---|
| AppContainer sans capacité, profil par fils, appliqué à la création | profil de confinement en refus par défaut, un par fils, prouvé avant tout accès au fichier | à prouver (M.1, CM26) |
| Refus disque par chemin, refus TCP/UDP | idem par le profil | réouverture par chemin et connexion TCP locale refusées **en principe sur ce Mac** (section 10) avec `sandbox-exec`, ce qui ne valide pas le lancement retenu ; UDP à vérifier (CM5) |
| Héritage limité à une liste de poignées | `POSIX_SPAWN_CLOEXEC_DEFAULT` | équivalente (à tester) |
| Pas de processus fils | `(deny process-fork)` et `(deny process-exec*)` dans le profil | équivalente (à tester) |
| Job `KILL_ON_JOB_CLOSE` | arrêt indépendant du fils, à trouver (la fermeture du tube et `NOTE_EXIT` ne suffisent pas face à un fils compromis) | à prouver (CM7), sinon écart à valider |
| Plafond mémoire noyau (job) | limite noyau si elle existe, sinon surveillance par le superviseur | équivalente seulement par une limite noyau (CM8a) ; **plus faible** par surveillance (CM8b, autre métrique, délai), écart à valider (question 3) |
| CFG | aucune | **écart** (question 2) |
| Restriction des DLL | Hardened Runtime et validation des bibliothèques | équivalente une fois signé |
| Environnement minimal | `envp` explicite | équivalente |
| Partage GPU en lecture seule, revalidé (`d3d.rs:83`) | IOSurface par port Mach, bornée et revalidée indépendamment du fils | à prouver (M.2) |

## 3. Hors périmètre

- Macs Intel (`x86_64`) et binaire universel.
- Mac App Store (conditions de l'App Store et GPL, App Sandbox imposé au principal).
- App Sandbox sur le **processus principal** (le principal n'est pas en AppContainer sous Windows non plus).
- Linux (lot suivant, décision #14).
- Toute fonction absente de la version Windows ; AV1 et VP9 par VideoToolbox (lot formats).
- Accessibilité VoiceOver au-delà des bases (décision du 2026-12-11, priorité basse).
- Mise à jour automatique ; installateur autre qu'un `.dmg` ou une archive du paquet `.app`.
- Achat du compte Apple Developer et mise en place des secrets de signature : décision et saisie par l'utilisateur seul.

## 4. Critères d'acceptation (GIVEN / WHEN / THEN)

Numérotés `CM` ; chaque critère deviendra un test, local si un GPU ou VideoToolbox est nécessaire.

**Construction**
- **CM1** GIVEN un clone de `main` sur macOS arm64 WHEN `cargo build --workspace` puis `cargo test --workspace` THEN les deux réussissent, sans changer le résultat de `scripts/verify.ps1` sous Windows.
- **CM2** *(erreur)* GIVEN une crate de l'espace de travail qui dépend sans condition de `windows` ou de `windows-core` (dépendance normale, de construction ou de test) WHEN la CI s'exécute sur `macos-15` THEN le job échoue : `scripts/check-macos-deps.sh` refuse ces deux crates dans le graphe résolu pour `aarch64-apple-darwin`, et un échec de la recherche est un échec du contrôle (une construction seule ne suffit pas, `windows` pouvant se compiler vide). D'autres crates propres à Windows s'ajoutent à sa liste si le portage en révèle.

**Processus et confinement**
- **CM3** GIVEN un fils lancé par le superviseur WHEN il liste ses descripteurs ouverts THEN, avant le transfert du fichier, il n'a que l'entrée standard, la sortie standard, le tube vers l'autre fils (analyse et décodage) et, si la variante retenue en M.1 l'exige, une extrémité de paire `AF_UNIX` anonyme ; après le transfert, il a l'entrée et la sortie standard, le tube éventuel et le descripteur du fichier, la paire `AF_UNIX` étant fermée ; rien d'autre, à chacun des deux moments. Variante d'héritage au lancement : la liste « après » s'applique dès le départ.
- **CM4** *(droits)* GIVEN un fils confiné qui a reçu le descripteur du fichier WHEN il tente d'ouvrir ce même fichier par son chemin (obtenu par `fcntl(F_GETPATH)`), un fichier du dossier personnel, ou d'écrire dans le fichier par le descripteur THEN chaque tentative échoue (`EPERM` ou `EBADF`) et la lecture par le descripteur reste possible.
- **CM5** *(droits)* GIVEN un fils confiné WHEN il se sert d'un socket TCP, UDP ou `AF_UNIX` (`connect`, `sendto`), lance un processus (`posix_spawn`, `fork`) ou cherche un service Mach non autorisé THEN chaque appel est refusé. Amendé le 2026-12-21 : la création d'un socket peut réussir (Seatbelt ne la refuse pas, constaté en M.1), tout usage réseau est refusé.
- **CM6** *(erreur)* GIVEN un échec de mise en place du confinement (profil refusé, signature invalide) WHEN le principal lance un fils THEN le fils n'exécute aucune donnée du fichier, le principal reçoit une erreur typée sans chemin et n'essaie **jamais** de relancer le fils sans confinement.
- **CM26** *(droits)* GIVEN un fils de test qui saute la mise en place de son confinement puis annonce qu'il est prêt et confiné WHEN le principal le lance THEN le principal ne se fie pas à cette annonce : la preuve vient du système (état du confinement du processus, interrogé par le principal) ou d'un lanceur de confiance ; faute de preuve, il ne transmet ni descripteur du fichier ni octet du média, arrête le fils et remonte une erreur typée. En fonctionnement normal, la preuve précède tout accès au fichier.
- **CM7** GIVEN un principal qui s'arrête brutalement (`SIGKILL`) WHEN ses fils sont en cours, dont un fils de test qui ignore la fermeture de son tube et boucle THEN tous les fils sont terminés sous 2 s (aucun orphelin), par un mécanisme qui ne dépend pas de leur coopération.
- **CM8** *(erreur)* Fils audio, seul fils plafonné sous Windows : 32 Mio de mémoire engagée par processus et par job (`child.rs:97`, `job.rs:45-47`). Deux recettes, selon ce que M.1 trouve :
  - **CM8a, limite noyau** : GIVEN un fils audio qui tente d'engager plus de 32 Mio, y compris par des allocations rapides et concurrentes WHEN la limite s'applique THEN l'allocation est refusée par le système (ou le fils est arrêté par lui) avant tout dépassement, `Failure` remonte et le principal reste utilisable. L'équivalence avec la mémoire engagée de Windows est documentée, métrique comprise. **Écart accepté le 2026-12-21** : la limite noyau tue toujours le fils, mais après un dépassement possible quand les allocations sont concurrentes (23,5 Mio au pire sur 1 200 essais, sans borne garantie, `spikes/m1-confinement/RAPPORT.md`). La limite est obligatoire : une valeur absente ou illisible empêche le lancement. Le fils de sous-titres, plafonné à 256 Mio sous Windows depuis ST.10 (`child.rs`, `SUBTITLE_MEMORY_LIMIT_BYTES`), suit la même règle.
  - **CM8b, repli par surveillance** : GIVEN le même fils WHEN son empreinte physique (`ri_phys_footprint`, métrique différente de la mémoire engagée de Windows) dépasse 32 Mio THEN le principal le tue, `Failure` remonte et le principal reste utilisable ; le **pic** est lu par le maximum tenu par le noyau (`ri_lifetime_max_phys_footprint` de `proc_pid_rusage`, à vérifier en M.1), relevé juste avant l'arrêt, et non par des relevés successifs qui peuvent le manquer ; le **délai** est borné par l'intervalle entre le dernier relevé sous le plafond et la fin du fils, ce qui fixe son incertitude à une période de surveillance. Seuil d'acceptation proposé, à valider : pic au plus 48 Mio et arrêt sous 100 ms ; si le maximum noyau n'est pas disponible, ces deux valeurs ne sont que des résultats observés sur un scénario d'allocation défini et écrit, et l'absence de borne est soumise à validation explicite. CM8b n'établit jamais la parité : c'est un écart documenté (métrique et délai), soumis à validation même sous le seuil.
- **CM9** *(droits)* GIVEN deux fils confinés (analyse et décodage) WHEN l'un tente de signaler l'autre, de lire sa mémoire (`task_for_pid`) ou d'ouvrir le stockage du profil de l'autre THEN c'est refusé (isolation latérale, CD13).

**Décodage vidéo**
- **CM10** GIVEN un fichier de synthèse pour chaque couple conteneur et codec retenu (section 2) WHEN `utsushi-decode` les décode sous confinement THEN la première image a la même taille d'affichage et la même matrice que sous Windows et aucun décodeur logiciel n'est utilisé.
- **CM11** *(erreur)* GIVEN un flux que VideoToolbox refuse (profil non pris en charge, paramètres corrompus, 50 fichiers corrompus générés) WHEN le fils le décode THEN un seul `Error` typé sort (`UnsupportedProfile`, `CorruptMedia`...), le fils s'arrête et le principal reste vivant.

**Partage des images et rendu**
- **CM12** GIVEN un fils de décodage confiné WHEN il annonce une image THEN le principal l'affiche par Metal sans qu'aucun pixel ne passe par le processeur (hors `Renderer::capture`).
- **CM13** *(droits et erreur)* GIVEN un fils compromis WHEN il annonce une IOSurface de taille, de format ou de nombre de plans différents de l'annonce, une surface et une annonce concordantes mais hors des bornes fixées par le principal (dimensions, taille allouée, plans, pas de ligne, nombre de surfaces en vol) ou dans un format hors contrat (autre que NV12 `420YpCbCr8BiPlanar`), ou un port qui n'est pas une IOSurface THEN le principal refuse (`TextureMismatch` ou `HandleRejected`), arrête le fils et reste utilisable.
- **CM14** *(droits)* GIVEN une IOSurface créée par le fils WHEN un autre processus du même compte cherche à l'ouvrir par son identifiant THEN il n'y parvient pas (aucune IOSurface globale) ; le principal n'accède à la surface reçue qu'en lecture (comme l'import Windows à `d3d.rs:83`), et tout accès en écriture constaté est un écart soumis à validation. Le fils ne réutilise une surface qu'après le signal de libération du principal, émis seulement quand la surface n'est plus une source de redessin (image courante ou conservée pour la pause, le redimensionnement ou l'exposition, comme `redraw_source` et `take_releasable` sous Windows, `renderer.rs:198`, `renderer.rs:501`) **et** que sa dernière lecture GPU est achevée. Tests à chevauchement contrôlé : (1) un fils de test qui réannonce une surface encore en vol est rejeté (`HandleRejected`) et arrêté ; (2) un fils de test réécrit, avec un motif témoin distinct, une surface pendant que le principal retient volontairement la commande d'affichage qui la lit ; le chevauchement est prouvé par horodatage (écriture commencée avant la fin de la commande) et les pixels sont lus sur la cible réellement présentée par cette même commande, pas par une capture séparée : tout pixel du motif témoin, image mélangée ou entièrement remplacée, est un écart soumis à validation ; (3) en pause puis pendant un redimensionnement, l'image affichée n'est jamais libérée et reste identique.

**Interface**
- **CM15** GIVEN la maquette macOS validée WHEN on utilise le lecteur au clavier THEN chaque raccourci de la maquette fait l'action prévue, le menu de l'application contient au moins « À propos », « Préférences » et « Quitter ».
- **CM16** *(erreur)* GIVEN un fichier tronqué ouvert par `Cmd+O` WHEN le décodage échoue THEN le message d'erreur lisible s'affiche sans chemin, comme sous Windows, et la fenêtre répond.

**Ouverture par le Finder**
- **CM17** GIVEN Utsushi ouvert WHEN l'utilisateur ouvre un second fichier depuis le Finder THEN il est lu dans la fenêtre existante, sans second processus principal.
- **CM18** *(droits)* GIVEN un autre processus du même compte WHEN il envoie un événement « open documents » avec un chemin THEN la seule action possible est d'ouvrir ce fichier (même pouvoir que sous Windows, menace 14), sans pilotage de la lecture.

**Son**
- **CM19** GIVEN une vidéo avec piste AAC WHEN elle est lue THEN le son sort par CoreAudio, suit pause, reprise et saut, et le fils audio est confiné.
- **CM20** *(erreur)* GIVEN un périphérique audio débranché pendant la lecture WHEN CoreAudio le signale THEN la vidéo continue, le bandeau d'avis s'affiche et la sortie se rouvre sur le périphérique par défaut.

**Données locales**
- **CM21** GIVEN un premier lancement WHEN rien n'est à écrire THEN `~/Library/Application Support/Utsushi/` n'existe pas ; après une lecture, le fichier de reprise ne contient, par entrée, qu'un identifiant HMAC-SHA256, la position et la date (`resume.rs:116`), aucun chemin ni titre (vecteurs RFC 4231 rejoués sur CommonCrypto).
- **CM22** *(droits, vie privée)* GIVEN un dossier exclu `~/Films/Privé` WHEN on ouvre `~/films/privé/a.mp4` (autre casse), une forme NFD du même nom, ou un chemin par `/private/var` THEN rien n'est enregistré.

**Signature et livraison**
- **CM23** GIVEN le paquet `Utsushi.app` construit en release WHEN on lance `codesign --verify --deep --strict` (et `spctl --assess` seulement avec une signature Developer ID, qu'une signature ad hoc ne passe pas) THEN la signature est valide ; pour chacun des quatre exécutables, `codesign -d --entitlements - --verbose` montre l'option `runtime` et la liste exacte des entitlements attendus, et aucun entitlement n'autorise le JIT, la mémoire exécutable non signée ni la désactivation de la validation des bibliothèques.
- **CM24** *(erreur)* GIVEN un exécutable de fils modifié après signature WHEN le principal le lance THEN le système refuse de l'exécuter et le principal affiche une erreur lisible.
- **CM25** GIVEN la recette macOS WHEN le vrai `Utsushi.app` lit 10 s de vidéo THEN aucun socket réseau (`AF_INET`, `AF_INET6`) n'est ouvert par le principal ni par ses fils, et aucun socket `AF_UNIX` hors de la paire anonyme de transmission si M.1 l'a retenue (contrôle négatif comme sous Windows).

## 5. Ce que le portage change dans le modèle de menace

À reporter dans `docs/MODELE-MENACE.md` au fil des sous-lots, pas dans ce cadrage :

- menace 1 : confinement macOS à la place d'AppContainer ;
- menace 6 : Hardened Runtime et validation des bibliothèques à la place de `SetDefaultDllDirectories` ; composants audio et vidéo tiers ;
- menace 8 : IOSurface par port Mach ; les décodeurs matériels de VideoToolbox tournent en partie dans des services du système, hors de notre confinement ;
- menace 10 : signature ad hoc et provenance vérifiable (pas seulement des empreintes SHA-256) tant qu'il n'y a pas de compte ; Developer ID et notarisation ensuite ;
- menace 14 : LaunchServices à la place du tube nommé ;
- menace 15 : casse et normalisation Unicode d'APFS ;
- durcissement du code : pas d'équivalent à CFG sur `arm64` tiers, écart à écrire explicitement (section 12.3) ; plafond mémoire par surveillance du principal si aucune limite noyau n'est trouvée (section 12.4) ; arrêt des fils sans job object (CM7).

## 6. Alternatives écartées

- **AVFoundation pour lire et décoder** : exige un chemin ou une URL et démultiplexe en code système, à l'encontre du démultiplexeur Rust isolé (#16).
- **FFmpeg avec VideoToolbox** : bibliothèque C, déjà écartée au cadrage (`docs/CADRAGE.md:57`).
- **Décoder dans le principal** : supprime l'isolation du décodeur.
- **IOSurface globales par identifiant** (`kIOSurfaceIsGlobal`) : lisibles par tout processus du compte (menace 8), et obsolètes.
- **Copie des images par mémoire partagée** : contraire à D2 (environ 746 Mo/s en 4K à 60 images par seconde).
- **Services XPC gérés par launchd pour les fils** (piste de `docs/CADRAGE.md:135`) : **non retenus par défaut** (cycle de vie tenu par launchd et non par notre superviseur, contrat IPC à refaire sur XPC, crates Rust XPC non maintenues : `xpc-connection` 0.2.3, dernière version en 2020), mais **comparés en M.1** sur la preuve du confinement et l'arrêt indépendant des fils, où ils pourraient l'emporter ; rouverts aussi si M.2 montre qu'XPC est le seul transport des IOSurface.
- **`sandbox-exec` en ligne de commande** : outil obsolète, ajoute un processus intermédiaire au lancement.
- **Socket `AF_UNIX` et `SCM_RIGHTS` pour passer le fichier** : **non retenu par défaut** (un socket de plus alors que chaque fils reçoit un seul fichier, connu au lancement) ; admis seulement si M.1 montre que l'héritage au lancement ne permet pas de prouver le confinement avant l'accès au fichier, sous forme d'une paire anonyme créée par le principal, fermée dès le descripteur transmis, sans aucun socket réseau (CM3, CM25).
- **App Sandbox sur le principal dès le portage** : signets à portée de sécurité nécessaires pour les récents et la reprise (nouvelle donnée personnelle), dialogue par powerbox.
- **MoltenVK et Vulkan** : couche de traduction en plus, alors que wgpu parle Metal directement.
- **Crate `metal` de gfx-rs** : remplacée par `objc2-metal`, déjà dans l'arbre.
- **RustCrypto `hmac` et `sha2`** : deux dépendances nouvelles alors que le système fournit le HMAC (D5 : clé et HMAC par le système).
- **Canal maison (socket Unix) pour l'instance unique** : LaunchServices le fait déjà, sans socket.
- **Moteur de rendu Slint Skia ou femtovg** : changement sans lien avec le portage, tant que la mesure du rendu logiciel est bonne.

## 7. Découpage en sous-lots

Chaque sous-lot est une branche et une PR, avec un résultat observable et ses critères. Les spikes M.1 et M.2 lèvent les inconnues bloquantes **avant** tout code produit ; ils vivent dans `spikes/`, hors espace de travail.

| Sous-lot | Résultat observable | Critères | Dépendance nouvelle |
|---|---|---|---|
| **M.0** Construction macOS sans régression | `cargo build --workspace` et `cargo test --workspace` verts sur macOS ; job CI `macos-15` ; `deny.toml` étendu à `aarch64-apple-darwin` ; `scripts/verify.sh` | CM1, CM2 | aucune |
| **M.1** Spike confinement | rapport : Seatbelt, App Sandbox par exécutable et services XPC comparés sur un fils factice lancé comme le fera Utsushi (pas par `sandbox-exec`) : preuve du confinement avant accès au fichier, droits effectifs, descripteur, chemin, réseau, `fork`, `task_for_pid`, arrêt indépendant du fils, limite mémoire noyau ; puis avec VideoToolbox, Metal, IOSurface, `shm` et AudioToolbox ; coût de lancement mesuré ; **GO seulement si CM4, CM5, CM7, CM9 et CM26 tiennent** | CM4, CM5, CM7, CM9, CM26 (sur le spike) | aucune dans l'espace de travail |
| **M.2** Spike partage d'images | rapport : une IOSurface NV12 décodée par VideoToolbox dans un fils confiné, transmise par port Mach, affichée par wgpu Metal en deux plans, bornée et revalidée par le principal ; droits effectifs de l'import démontrés (lecture seule) et libération avant réutilisation établie, redessins compris (CM14) ; GO ou NO GO | CM12, CM13, CM14 (sur le spike) | aucune dans l'espace de travail |
| **M.3** `utsushi-process` macOS | lancement, héritage, confinement, environnement, supervision et plafond mémoire ; tests équivalents à `tests/appcontainer.rs`, dans la CI `macos`. **M.3a** (fait, `crates/utsushi-process/src/macos/`, voir `docs/PROCESSUS.md`) : lancement, un profil par fils (analyse, décodage, audio, sous-titres), preuve du confinement, envoi du fichier, limite mémoire, mort du principal (CM3 à CM9, CM26). **M.3b** (fait, même dossier) : session IPC et délais, arrêt d'un fils muet, sourd, suspendu ou qui inonde, perte du faucheur seul (réserves 2 et 3 de l'issue #198) | CM3 à CM9, CM26 | `libc` en direct (déjà dans `Cargo.lock`, 0.2.191) |
| **M.4** Fils d'analyse confiné | `utsushi-analyze-child` sert une sonde réelle sous confinement (code Rust pur : premier fils de bout en bout). **Fait** (`crates/utsushi-analyze/src/child_main.rs`, voir `docs/PROCESSUS.md`) : sonde et sous-titres ; `--demux-stream` vient avec le tube de paquets (M.5) | CM3, CM4, CM6 | aucune |
| **M.5** Décodage VideoToolbox | `utsushi-decode` macOS par paquets, IOSurface transmises ; démultiplexage MP4 et AVI vers la voie par paquets (parité ; tout report d'un format est soumis à validation avant M.5). Découpé en M.5a (démultiplexage, **fait**, détail sous le tableau), M.5b (transport des paquets et des images, **fait**, voir `docs/PROCESSUS.md`) et M.5c (décodeur, **fait**, voir `docs/DECODAGE.md`) | CM10, CM11 | `objc2-video-toolbox`, `objc2-core-media`, `objc2-core-video`, `objc2-io-surface` |
| **M.6** Rendu Metal (**fait**, voir `docs/RENDU.md`) | `utsushi-render` sur Metal, `NSView` fille, import en deux plans | CM12, CM13, CM14 | fonctionnalité `metal` de wgpu, `objc2-metal`, `objc2-quartz-core`, et `objc2-app-kit` et `objc2-foundation` pour la vue (prévus en M.8) |
| **M.7** Maquette macOS | maquette des raccourcis `Cmd`, du menu, du plein écran et de l'OSD, **validée par l'utilisateur** ; `docs/maquettes/macos/macos-fr.html`, **validée le 2026-12-21**, six choix selon les recommandations | - | aucune |
| **M.8** Intégration de l'application (**fait** : M.8a, M.8b et M.8c, voir plus bas) | `utsushi-app` macOS : fenêtre, dialogue, emplacement, anti-veille, langue, ratio, placement, paquet `.app` et icône | CM15, CM16 | `objc2-app-kit`, `objc2-foundation`, `objc2-io-kit` |
| **M.9** Données locales (**fait** : M.9a stockage, voir [DONNEES-LOCALES.md](DONNEES-LOCALES.md), et M.9b, voir plus bas) | `utsushi-store` macOS (CommonCrypto, Application Support, exclusions APFS) | CM21, CM22 | aucune |
| **M.10** Son (**fait** : M.10a fils audio, M.10b lecteur, voir plus bas ; CM20 non éprouvé avec un vrai débranchement) | `cpal` CoreAudio, tampon `shm`, AAC par AudioToolbox, fils audio confiné | CM8, CM19, CM20 | `cpal`, `rubato`, `objc2-audio-toolbox`, `objc2-core-audio-types` (toutes déjà dans `Cargo.lock`) |
| **M.11** Ouverture par le Finder et contrôles système (**fait**, voir plus bas ; `--new-window` sans effet propre) | événement « open documents », `--new-window`, `MPNowPlayingInfoCenter` | CM17, CM18 | `objc2-media-player` |
| **M.12** Recette, signature et livraison | recette macOS (zéro socket réseau, fichier tronqué, corrompus, consommation), paquet signé ad hoc, essai sur un paquet réellement téléchargé (quarantaine) sur les versions visées, contrôle de provenance qui réussit sur le paquet publié et échoue sur un paquet modifié ; puis Developer ID et notarisation **si** le compte existe | CM23, CM24, CM25 | aucune |

### M.5a : MP4 et AVI par paquets

Sous Windows, Media Foundation lit lui-même les MP4 et les AVI. Sur macOS, ces deux conteneurs passent par la même voie que MOV et MKV : le fils d'analyse lit le fichier et n'envoie au décodeur que des paquets validés.

| Conteneur | Lecture | Bornes |
|---|---|---|
| MP4 | `MovDemuxer::open_mp4` : même code que MOV | 1 000 000 d'images, index de 64 Mio (MOV : 100 000 et 8 Mio, inchangées) |
| AVI H.264 | `demux/avi.rs` | 1 000 000 d'images, 4 000 000 de blocs |

- **Index AVI** : OpenDML ou `idx1` s'il désigne bien toutes les images, sinon parcours des blocs ; segments `AVIX` et listes `rec ` compris.
- **Images B dans un AVI** : le fichier ne donne pas leur heure d'affichage. Elle est déduite du compteur d'ordre écrit dans le flux H.264 (`utsushi_ipc::h264::picture_order`).
- **Départ de la lecture d'un AVI** : la première image clé, même si le fichier commence au milieu d'un groupe. Un saut dans un groupe ouvert recule jusqu'à l'image clé qui permet de décoder la position demandée.
- **Image AVI abîmée** : sautée, ou réduite à ses unités entières ; au plus 1 000 blocs illisibles à la suite.
- **MP4** : sont admis un départ retardé (entrées vides avant l'unique entrée de la liste d'édition), une image de taille nulle (la précédente reste affichée) et une boîte `udta` terminée par des zéros. MOV les refuse toujours, comme avant.

**Limites connues** :

- un MP4 **fragmenté** (`moof`) et une liste d'édition à plusieurs segments sont refusés avec une erreur typée ;
- un gros AVI **sans index**, sur un disque lent ou un partage réseau, peut dépasser le délai de sonde (10 s) : son parcours lit l'en-tête de chaque bloc ;
- un AVI **tronqué** (taille annoncée plus grande que le fichier) est refusé, par la sonde déjà ;
- un AVI **entrelacé** dont le compteur d'ordre avance de 1 par image, et non de 2, aurait des heures d'affichage fausses (le pas se déduit des 32 premières images d'un flux progressif, l'encodeur de macOS avance de 1) ;
- un MOV est refusé si la liste d'édition d'une **autre** piste, placée avant la vidéo, a plusieurs segments (comportement d'origine ; corrigé pour MP4 seulement) ;
- un **MOV** de plus de 100 000 images (environ 70 min à 24 images par seconde) reste refusé, sous Windows aussi ;
- HEVC 10 bits (`P010`) est lu par la référence Windows mais absent de CM13, qui ne cite que NV12 : décodé depuis M.5c (surface `x420`), contrôlé par le principal comme NV12 et affiché depuis M.6.

Tests : `crates/utsushi-analyze/tests/demux_avi.rs` ; cible de fuzzing `demux_avi`.

### M.8 : l'application

Découpé en trois : **M.8a** le moteur de lecture, **M.8b** la fenêtre, les menus et les raccourcis de la maquette M.7, **M.8c** le paquet `Utsushi.app` et son icône.

`utsushi-app/src/engine.rs` et `app.rs` restent propres à Windows : ils manipulent directement AppContainer, les poignées et les fenêtres Win32. macOS a son moteur et son application dans `crates/utsushi-app/src/macos/`. Le modèle, les vues et les textes (`utsushi-ui`), le cadenceur, les calculs d'image (`utsushi-render`) et la table des erreurs (`map.rs`) sont communs.

**Moteur (M.8a)** : mêmes commandes et mêmes événements que sous Windows, avec ces différences.

| Sujet | Windows | macOS |
|---|---|---|
| Fils d'une lecture | sonde, puis nouveau fils d'analyse et décodeur | un seul fils d'analyse sonde puis lit ; le décodeur n'est lancé qu'après une sonde acceptée |
| Saut demandé avant la première image | gardé, appliqué au pool | pareil |
| Image en attente (pause) | fence surveillée | une image annoncée est déjà finie : aucun délai ne court |
| Recyclage du décodeur en pause | sur le nombre de poignées | absent : le défaut contourné est propre à Direct3D |
| Son | horloge audio maître | absent avant M.10 : horloge du système |

Tests : `crates/utsushi-app/tests/moteur_macos.rs` (vrais fils confinés, vrai GPU, film de synthèse H.264 en MOV, sans fenêtre) ; quatre essais sur cinq exigent le décodeur matériel, lancés par `scripts/verify.sh`. Non vérifié : mort d'un fils en pleine lecture vue du moteur (couverte au niveau de la supervision), vrais films.

**Fenêtre (M.8b)** : `app.rs` (branchement du modèle), `menu.rs` (barre des menus et menu contextuel), `window.rs` (fenêtres filles), `osd.rs` (retours à l'écran), `system.rs` (dialogue, Finder, presse-papiers, langue, anti-veille). Ce que les deux systèmes affichent de la même façon est dans `crates/utsushi-app/src/panels.rs`.

| Sujet | Windows | macOS |
|---|---|---|
| Commandes | menu contextuel Slint | barre des menus du système, et menu contextuel du système |
| Touches avec ⌘ | la fenêtre | la barre des menus |
| Touches sans ⌘ | la fenêtre | la fenêtre aussi : la barre les montre sans les prendre, car elles servent aux champs, à la liste et aux choix ouverts |
| Retours à l'écran | fenêtre superposée | vue posée sur la vidéo, dans la même fenêtre |
| Barre du plein écran, raccourcis, propriétés | fenêtres possédées | fenêtres filles, sur le bureau du plein écran |
| Dialogue d'ouverture | filtre par extension, puis « Tous les fichiers » | feuille de la fenêtre, tous les fichiers ; la sonde décide |
| Débit affiché | annoncé par le conteneur | mesuré sur les deux dernières secondes reçues |
| Fenêtre masquée | la lecture continue | pareil ; la dernière image attend le retour de la fenêtre |

- **Slint remplace la barre des menus** à chaque changement de focus d'une de ses fenêtres, sans réglage pour l'éviter : `App::keep_menus` remet la nôtre juste après.
- **Touches de modification** : Slint annonce Maj et ⌘ par les caractères que Windows emploie pour Ctrl+P et Ctrl+Q. `input_from_slint_on_macos` les écarte : ⌘ puis Maj ouvrait sinon la liste de lecture.
- **Sans son**, l'interface ne propose ni volume ni sous-titres (`ui/platform.slint`).

Écart : ratio non imposé quand on redimensionne la fenêtre.

Tests : `crates/utsushi-app/tests/fenetre_macos.rs` conduit la vraie fenêtre au clavier (CM15 et CM16), lancé par `scripts/verify.sh`. **Non vérifié** : barre du plein écran et transition (l'essai le dit quand l'écran est verrouillé) ; souris, pavé tactile, glisser-déposer et menu contextuel ; ⌘E, ⌘M, ⌘H, ⌥← et ⌥→ (chapitres) ; placement de la vidéo, du bandeau et des fenêtres filles à l'œil ; VoiceOver ; vrais films.

**Revue de code (M.8a à M.8c, 2026-12-21)** : 11 constats, tous corrigés. Couverts par un essai : flèches avec ⌘ dans « Aller à un temps », ⌘W devant une feuille d'ouverture, débit par-dessus les préférences, répétition d'une touche tenue (règle seule), doubles cachés `._film.mp4` et noms accentués. **Corrigés sans essai** : sortie du plein écran par le bouton vert, « Toujours au-dessus » après un plein écran, ⌃ clic, clavier rendu au bon panneau, ⌘W devant « À propos », chemin relatif du terminal.

**Paquet (M.8c)** : `sh scripts/paquet-macos.sh` construit `target/macos/Utsushi.app` en version livrée, avec l'icône du logo (`assets/macos/icone.svg`), et le signe en ad hoc avec le Hardened Runtime, sans aucun droit accordé (CM23).

- **Les fils sont dans `Contents/Helpers`**, pas à côté du lecteur : dans `Contents/MacOS`, macOS prend un fils pour l'application entière et veut lire le paquet. Le confinement le refuse, et IOSurface plante. L'emplacement règle le problème sans élargir le profil.
- **Identifiant** : `fr.utsushi.lecteur`, modifiable tant que rien n'est publié ; les données de M.9 en dépendront peut-être.
- Recette `crates/utsushi-app/tests/paquet_macos.rs`, lancée par `scripts/verify.sh` : le vrai paquet lit une vidéo sans socket réseau et ses fils ne lui survivent pas (CM25 pour `AF_INET` et `AF_INET6`) ; un fils modifié après signature est refusé avec une erreur lisible (CM24).
- **Non vérifié** : sockets `AF_UNIX` de CM25 ; paquet téléchargé donc mis en quarantaine (M.12) ; version minimale annoncée, macOS 15, jamais essayée ; construction du paquet en CI.

### M.9b : les données dans le lecteur (2026-12-21)

`crates/utsushi-app/src/macos/storage.rs` relie la fenêtre aux règles de `data.rs`, communes avec Windows : préférences, message de première utilisation, fichiers récents, reprise, dossiers exclus, mode privé, effacement.

- **Un fichier compte à sa première image** : avant, il n'entre pas dans les récents et sa position gardée ne change pas.
- **Place de la fenêtre** : en points, comptés depuis le bas de l'écran principal. Elle y revient tant que 100 points de sa barre de titre restent visibles et qu'elle tient dans un écran ; sinon elle s'ouvre au centre. Rien n'est gardé en plein écran ni depuis le Dock.
- **Effacer vaut pour le fichier ouvert** : après « Effacer la reprise », « Effacer l'historique » ou un passage par le mode privé, la position du fichier ouvert n'est pas réécrite quand on le quitte.
- **Reprise et préférences** : un fichier qui démarre pendant que les préférences sont ouvertes reprend à leur fermeture.
- **Deux lecteurs ouverts** : chacun réécrirait les fichiers en entier. Le premier les tient par un verrou (`fr.utsushi.lecteur.lock`, vide, dans le dossier temporaire de l'utilisateur) ; le second reprend les réglages, ne garde rien et affiche le message du stockage indisponible. Depuis M.11, le Finder n'ouvre jamais de second lecteur ; il en faut un lancé depuis le terminal ou par `open -n`.
- **Dialogue d'ouverture** : AppKit note le dernier dossier visité dans les réglages de l'application. Le lecteur efface cette note après chaque dialogue, au démarrage et à la fermeture (clés `NSNavLastRootDirectory`, `NSNavLastCurrentDirectory`, `NSOSPLastRootDirectory`). L'effacement n'a pas été observé avec un vrai dialogue.
- **Chemins** : les `..` sont retirés à l'ouverture, pour qu'un fichier n'ait qu'une position et qu'une ligne.
- **Fermeture par le système** (« Quitter » du Dock, extinction) : la position est gardée aussi ; macOS arrête alors l'application sans rendre la main à sa boucle d'événements.
- **Essais** : le scénario de la fenêtre couvre CM21 (rien n'est écrit au premier lancement, récents, reprise, mode privé, effacement) ; la recette du paquet couvre la fermeture par le système, avec un dossier personnel temporaire. CM22 est couvert dans `utsushi-store`.
- **Non vérifié** : le panneau et les dialogues à la souris, l'ajout d'un dossier exclu par le dialogue, l'effet du dialogue d'ouverture sur les « Éléments récents » du système, plusieurs écrans réels.

### M.10 : le son (2026-12-21)

**M.10a, le fils audio** (`crates/utsushi-audio/`) : même service et mêmes décodeurs que sous Windows, confiné par le profil Seatbelt de son rôle et plafonné à 32 Mio par le noyau.

- **Tampon PCM** (`ring/macos.rs`) : mémoire partagée au nom aléatoire retiré aussitôt, remise au fils par son canal, avant le fichier. Le principal ne l'ouvre qu'en lecture et recopie chaque bloc avant de le vérifier.
- **AAC** (`audio_toolbox_aac.rs`) : AudioToolbox, mono, stéréo et 5.1, HE-AAC stéréo. Les mêmes refus que sous Windows (7.1, HE-AAC multicanal, PCE).
- **Sortie** (`output.rs`) : `cpal` suit le périphérique par défaut. Un retard passager signalé par CoreAudio n'est pas une perte.

**M.10b, le lecteur** : `audio.rs` et `piste_audio.rs` servent aux deux systèmes ; `audio_sync.rs`, l'horloge du son, est sorti du moteur Windows sans changer ses règles ; `macos/sound.rs` relie le tout au moteur macOS.

- **L'image suit le son** à 100 % ; sans son, ou s'il se fige, l'horloge du système prend le relais.
- **Autre vitesse** (#69, lot S.8) : de 0,5x à 2x (`AUDIBLE_RATES`, commun à Windows) le son suit la vitesse sans changer de hauteur ; en dehors il est coupé et l'écran le dit une fois (`SpeedMute`, commun). La vitesse qui compte est celle appliquée, que le décodeur peut ramener (C72), aussi quand l'image suit l'heure du son. À chaque changement, le son est mis en pause, puis préparé devant l'image, en silence (400 ms, multipliés par la vitesse) ; il repart quand elle l'atteint. Le volume et le muet ne changent pas. La 0.3.0 coupait le son hors de 1x.
- **Délais du retour, mesurés sur un Mac Apple Silicon** : son prêt 5 à 40 ms après le retour (les 400 ms communs suffisent) et entendu 52 à 63 ms après la reprise de la sortie. Le départ est donc demandé 60 ms avant, au lieu de 80 ms sous Windows ; l'image et le son restent alors à moins de 30 ms l'un de l'autre. À 0,5x, 1,25x, 1,5x et 2x, avec les mêmes délais multipliés par la vitesse, le son repart au plus 25 ms trop tôt en temps réel (45 ms à la toute première lecture de son heure) : l'image le rattrape sans se figer. Une sortie Bluetooth n'a pas été mesurée.
- **Interface** : menu « Son » de la maquette M.7, ↑ et ↓, M, ⇧⌘U, deux doigts vers le haut ou le bas. Le volume est gardé, pas le muet. Pas de liste des pistes dans un menu : la maquette n'en prévoit pas.
- **Une faute du son n'arrête pas la vidéo** : un avis, et la piste suivante si la première n'a pas joué.
- **Changement de piste** : comme sous Windows, le fils audio relit le fichier pour la nouvelle piste même quand il a tout lu (près de la fin, ou piste plus courte que le film), et une piste qui n'a plus de son reprend à l'image montrée ; plus de saut sur place ni de seconde demande. Une demande faite pendant qu'une bascule attend est retenue et envoyée à sa réponse.
- **Après la dernière image, hors de 0,5x à 2x**, le son reste coupé, même de retour à 1x, jusqu'au prochain saut.
- **Essais** : `crates/utsushi-audio/tests/son_macos.rs` (vrai fils confiné : codecs, ordre des canaux, refus, sauts, pistes), `crates/utsushi-app/tests/son_macos.rs` (heure du son à volume nul), `moteur_macos.rs`, scénario de la fenêtre, recette du paquet (aucun socket réseau avec le fils audio).
- **Non vérifié** : écoute par une personne ; débranchement réel d'un casque (CM20) ; Bluetooth et sa latence ; sortie à plus de deux canaux ; dérive entre l'image et le son sur un vrai film ; gestes du pavé tactile ; compilation Windows des fichiers communs déplacés (`ring/windows.rs`, `audio.rs`, `audio_sync.rs`, `engine.rs`), laissée à la CI de la PR.

### M.11 : Finder et contrôles du système (2026-12-21)

- **Ouvrir avec** (`documents.rs`) : MP4, MOV, MKV et AVI proposés dans le Finder, jamais comme lecteur par défaut (`LSHandlerRank` = `Alternate`). Le fichier s'ouvre dans la fenêtre déjà ouverte, ramenée devant (CM17). Un message du système ne peut qu'ouvrir un fichier (CM18), le premier s'il y en a plusieurs.
- **À l'écoute et touches multimédia** (`now_playing.rs`) : lecture, pause, fichier suivant et précédent. Mêmes règles que sous Windows, dans `media_controls.rs`, commun : macOS n'apprend qu'un titre général, jamais le nom du fichier, et rien en mode privé ou pour un dossier exclu.
- **RGPD (5 questions)** : aucune donnée nouvelle ; un état de lecture et un titre général, montrés par macOS le temps de la lecture, effacés à la fermeture du fichier ou du lecteur.
- **Dépendance ajoutée** : `objc2-media-player` 0.3.2 (même projet et mêmes licences que les autres `objc2-*`, rien d'autre derrière elle).
- **Essais** : recette du paquet avec la vraie commande `open` (lancement, puis second fichier dans le même processus) ; ce que MediaPlayer tient vraiment, relu après chaque état ; scénario de la fenêtre pour les touches et leur refus en mode privé.
- **Plein écran vérifié à la main** le 2026-12-21, avec le paquet ouvert par `open`, sur un écran externe 4K : la fenêtre le couvre, la barre se montre à sa place puis disparaît sans activité.
- **Écarts** : lancé depuis le terminal, le programme ouvre toujours un nouveau lecteur, avec ou sans `--new-window`.
- **Vérifié à la main** le 2026-12-22 : touches multimédia du clavier, bloc « À l'écoute » sans nom de fichier, « Ouvrir avec » du Finder dans la fenêtre déjà ouverte. Compilation Windows de `smtc.rs` vérifiée par la CI.
- **Non vérifié** : touches d'un casque, double clic et dépôt sur l'icône du Dock à la souris.

### M.12 : diffusion (préparée le 2026-12-21, publiée le 2026-12-23)

- **Paquet** : `scripts/paquet-macos.sh` retire les chemins de la machine de construction (ils contenaient le nom de son utilisateur) et refuse un programme qui en garde.
- **Archive** : `scripts/archive-macos.sh` produit `utsushi-<version>-macos-arm64.zip` et `SHA256SUMS-macos`, puis relit l'archive : même contenu, signature intacte. Notice : `docs/PREVERSION-MACOS.md`.
- **GitHub** : `.github/workflows/release-macos.yml`, lancé à la main sur un tag, construit, atteste la provenance et ajoute l'archive au brouillon créé par `release.yml` ; jamais à une release publiée. La CI construit aussi le paquet sur macOS 15.
- **Essayé ici** : une copie marquée comme téléchargée garde sa signature et Gatekeeper la refuse, comme prévu sans compte Apple ; une copie modifiée est détectée.
- **Essai à blanc** le 2026-12-22 : `cargo-about` liste les 325 dépendances macOS, l'archive est relue et son empreinte est juste.
- **Publié** le 2026-12-23 : le workflow a tourné sur le tag `v0.3.0-rc.4` et l'archive macOS est dans la pré-version.
- **Non vérifié** : ouverture après « Ouvrir quand même » ; vraie archive téléchargée ; vérification de l'attestation ; macOS 15.
- **Décidé** le 2026-12-22 : identifiant `fr.utsushi.lecteur` ; pas de compte Apple Developer pour la pré-version, à revoir avant la version finale.

Ordre proposé : M.0 tout de suite (petit, sans risque, utile même si le portage attend), puis M.1 et M.2, puis la décision GO, puis M.3 à M.12. M.7 peut avancer en parallèle de M.3 à M.6.

**Exigences de protocole léguées aux spikes** (cinquième relecture par Codex, 2026-12-18). Le cadrage fixe ce qu'il faut prouver ; ces points fixent comment le mesurer, et chaque rapport de spike dit s'ils sont tenus :

- **M.1, pic mémoire (CM8b)** : le maximum noyau relevé avant l'arrêt peut encore croître jusqu'à la fin effective du fils. Le protocole retient une mesure qui couvre la terminaison et l'éprouve avec un pic tardif ; à défaut, le maximum lu et son instant sont consignés comme observations et l'écart est soumis à validation.
- **M.1, délai d'arrêt (CM8b)** : l'incertitude n'est pas bornée à une période de surveillance (dépassement transitoire avant le dernier relevé, relevés plus espacés que prévu). Pour un franchissement unique et durable, le protocole horodate le dernier relevé sous le seuil, le premier au-dessus et la fin effective ; les 100 ms ne sont acceptées que si la borne haute mesurée les respecte ; les dépassements transitoires sont traités à part.
- **M.2, chevauchement de lecture (CM14)** : la fin d'une commande Metal ne date pas la lecture de l'IOSurface. Le protocole synchronise le test sur la lecture de la surface elle-même, invalide l'essai si l'ordre lecture et écriture n'est pas démontré, compare la sortie de cette commande à l'image de référence et ajoute un témoin positif qui prouve que le test détecte une réécriture complète. *Protocole retenu (validé le 2026-12-18, spike M.2)* : ordre établi par causalité et non par horodatage ; le fils écrit la moitié haute de la surface, le principal redessine par la commande de rendu de l'affichage et attend sa fin, puis le fils écrit la moitié basse ; la sortie, comparée pixel par pixel à l'image composite attendue, prouve à elle seule que la lecture a eu lieu entre les deux écritures (`spikes/m2-images/RAPPORT.md`).

## 8. Dépendances nouvelles (pour accord)

Relevé le 2026-12-16 sur crates.io et dans les `Cargo.toml` téléchargés. « Dans l'arbre » veut dire déjà présente dans `Cargo.lock` par wgpu, winit, Slint ou cpal : elle deviendrait une dépendance **directe**, sans code nouveau compilé. Toutes les licences sont dans la liste autorisée de `deny.toml`.

| Crate | Version | Licence | Maintenance | Usage | Statut |
|---|---|---|---|---|---|
| `objc2-video-toolbox` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | dépôt `madsmtm/objc2`, actif (dernier envoi le 2026-12-10), version du 2025-10-04, environ 0,47 M téléchargements sur 90 j | VideoToolbox | **nouvelle** |
| `objc2-core-media` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem, environ 3,0 M | `CMSampleBuffer`, formats | **nouvelle** |
| `objc2-core-video` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem, environ 9,3 M | `CVPixelBuffer` | **nouvelle** |
| `objc2-io-kit` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem, environ 21,8 M | anti-veille (`IOPMAssertion`) | **nouvelle** |
| `objc2-media-player` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem, environ 0,17 M (peu utilisée) | contrôles système | **nouvelle** |
| `objc2-io-surface` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem | IOSurface | dans l'arbre |
| `objc2-metal` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem | textures depuis IOSurface | dans l'arbre |
| `objc2-quartz-core` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem | `CAMetalLayer` | dans l'arbre |
| `objc2-app-kit`, `objc2-core-foundation` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem | fenêtres, dialogue, Finder | dans l'arbre |
| `objc2`, `objc2-foundation`, `block2` | 0.6.5, 0.3.2, 0.6.2 | MIT | idem | liaison Objective-C, blocs (rappel VideoToolbox) | dans l'arbre |
| `objc2-audio-toolbox`, `objc2-core-audio` | 0.3.2 | Zlib OR Apache-2.0 OR MIT | idem, environ 12,6 M et 14,7 M | AAC, CoreAudio | dans l'arbre (cpal) |
| `cpal` | 0.18.2 | Apache-2.0 | `RustAudio/cpal`, actif (envoi le 2026-12-15), version du 2026-08-16 | sortie audio | déjà utilisée sous Windows, activée sur macOS |
| `coreaudio-rs` | 0.14.2 | MIT/Apache-2.0 | `RustAudio`, version du 2026-04-29 | hôte CoreAudio de cpal | dans l'arbre (cpal) |
| `wgpu` (fonctionnalité `metal`) | 30.0.2 | MIT OR Apache-2.0 | `gfx-rs/wgpu`, actif | rendu Metal | même crate, nouvelle fonctionnalité |
| `libc` | 0.2.191 | MIT OR Apache-2.0 | `rust-lang/libc` | `posix_spawn`, `kqueue`, `shm_open`, `proc_pidinfo` | dans l'arbre |

Points d'attention : les crates `objc2-*` sont générées à partir des en-têtes d'Apple et tenues surtout par **un seul mainteneur** ; la série 0.3 n'a pas eu de version depuis 14 mois alors que le dépôt reste actif. Aucune crate n'est nécessaire pour XPC, Seatbelt (`sandbox_init` est déclarée par `extern "C"`) ni CommonCrypto.

## 9. Signature et notarisation Apple

Ce qu'elles imposent :

- **Compte Apple Developer Program** au nom d'une personne ou d'une structure : 99 USD par an (prix public d'Apple, tarif en euros à vérifier). Pas d'exonération connue pour un projet open source tenu par un particulier (des exonérations existent pour certaines associations, établissements d'enseignement et administrations : à vérifier).
- **Certificat « Developer ID Application »** : le nom du titulaire est affiché par macOS à l'ouverture. C'est une donnée d'identité publique, à décider (question 4).
- **Hardened Runtime** sur chaque exécutable (principal et trois fils), horodatage sécurisé, chaque binaire imbriqué signé, entitlements minimaux (aucun `allow-jit`, `allow-unsigned-executable-memory` ni `disable-library-validation`).
- **Notarisation** : envoi du paquet au service d'Apple (`notarytool`, présent sur ce Mac dans les Command Line Tools), analyse automatique, puis agrafage du ticket (`stapler`). Les binaires sont donc transmis à Apple à chaque version.
- **Secrets** : certificat `.p12` et clé API App Store Connect, jamais dans le dépôt ; dans les secrets d'un environnement GitHub protégé, saisis par l'utilisateur lui-même.

Sans notarisation : Gatekeeper bloque l'ouverture d'une application téléchargée ; depuis macOS 15, le contournement par clic droit n'existe plus et il faut passer par les réglages de confidentialité et de sécurité (à vérifier sur la version visée). Pour le développement, rien n'est nécessaire : un exécutable construit localement n'est pas mis en quarantaine, et l'éditeur de liens signe déjà en ad hoc sur `arm64` ; une signature ad hoc (`codesign -s -`) suffit pour éprouver le Hardened Runtime et les entitlements.

Coût total estimé : 0 USD sans compte (signature ad hoc, choix retenu pour l'instant, section 12.5) ; 99 USD par an avec Developer ID et notarisation, plus le temps de mise en place (M.12) ; les runners macOS standards de GitHub sont gratuits pour un dépôt public (à vérifier au moment de M.0). La signature Windows (SignPath, issue #20) ne couvre pas macOS. Distribution par Homebrew : exigences de signature des « casks » à vérifier.

## 10. Vérifié et non vérifié

**Vérifié sur ce Mac (2026-12-16)** :

- les résultats de compilation et de tests de la section 1.1 (commandes `cargo build --workspace`, `cargo build -p` par crate, `cargo test -p` sur les crates portables, clippy, fmt) ;
- `windows-future` n'est tiré que par `utsushi-render` (`cargo tree -i windows-future --target aarch64-apple-darwin`) ;
- **Seatbelt, essai hors Utsushi** (`sandbox-exec` avec un profil refusant la lecture d'un dossier et le réseau, sur un fichier fictif) : lecture par un descripteur hérité possible, réouverture par chemin refusée (`Operation not permitted`), connexion TCP locale refusée (`Operation not permitted`, contre `Connection refused` sans confinement) ;
- wgpu-hal 30.0.2 sous Metal : NV12 sans capacité (`adapter.rs:332`), `texture_from_raw` disponible (`device.rs:415`) ; le shader d'Utsushi lit deux textures (`shader.wgsl:1-4`) ;
- winit 0.30.13 ne relaie pas l'ouverture de fichiers par le Finder sur macOS ; Slint 1.19.1 tire `muda` sur macOS ;
- versions, licences et dates des crates de la section 8 (API crates.io, `Cargo.toml` téléchargés, activité des dépôts par l'API GitHub) ;
- outils présents : `codesign`, `iconutil`, `notarytool` ; **aucune identité de signature** sur ce poste ;
- le dépôt n'a pas de fichier `AGENTS.md`.

**Non vérifié** (à lever par M.1, M.2 ou en cours de lot) :

- VideoToolbox, Metal, IOSurface, `shm` et AudioToolbox **sous confinement** ; services Mach dont ils ont besoin ;
- `sandbox_init` avec un profil personnalisé appelé depuis Rust, et App Sandbox par exécutable signé en ad hoc ;
- transmission d'une IOSurface par port Mach entre principal et fils confiné, et besoin réel d'une synchronisation GPU ;
- comportement de `RLIMIT_AS` sur macOS ; délai de la surveillance mémoire ;
- absence d'équivalent à CFG pour le code `arm64` tiers ;
- décodage HEVC matériel sur toutes les puces Apple Silicon ; profils refusés par VideoToolbox ;
- coût du rendu logiciel de Slint sur écran Retina ; superposition de la vidéo et de l'OSD ;
- effet de `NSOpenPanel` sur les éléments récents du système ; reprise de cpal après changement de périphérique ;
- GPU et VideoToolbox sur les runners macOS de GitHub (probablement absents : tests GPU locaux, comme sous Windows) ;
- prix en euros, exonérations, comportement de Gatekeeper, exigences Homebrew ;
- calendrier de fin des correctifs de sécurité d'Apple (macOS 15 comme plus ancienne version corrigée, section 12.6) ;
- moyen pour le principal de vérifier qu'un fils est bien confiné avant de lui transmettre le fichier (CM26, section 12.2) ;
- mécanisme d'arrêt des fils indépendant de leur coopération quand le principal meurt (CM7) ; limite mémoire appliquée par le noyau ;
- décodage de M.5c sur de vrais films, d'autres encodeurs, de l'entrelacé, une plage étendue et une autre puce que celle de ce Mac (essayé sur des vidéos de synthèse encodées par macOS) ;
- démultiplexage de MP4 et d'AVI réels (M.5a n'est essayé que sur des fichiers de synthèse) ;
- refus UDP par le profil de confinement (seul le TCP local a été essayé) ; preuve du confinement par le système ou par launchd (CM26) ;
- ouverture d'un `Utsushi.app` signé ad hoc et téléchargé (« Ouvrir quand même ») sur les versions de macOS visées ; Hardened Runtime et validation des bibliothèques avec une signature ad hoc.

## 11. Questions à trancher

1. **Mécanisme de confinement** : Seatbelt en refus par défaut (le plus strict, API marquée obsolète par Apple mais utilisée par Chromium et Firefox), App Sandbox par exécutable (soutenu par Apple, appliqué avant `main`, moins fin), ou services XPC comme prévu à `docs/CADRAGE.md:135`. **Tranché le 2026-12-21** sur le rapport de M.1 : Seatbelt, appliqué par le fils lui-même avant toute donnée et prouvé par le principal.
2. **Écart CFG** : accepter qu'il n'y ait pas d'équivalent sur `arm64` tiers, compensé par le Hardened Runtime, la validation des bibliothèques et le confinement ?
3. **Plafond mémoire** : **tranché le 2026-12-21**, limite noyau (CM8a) avec un dépassement possible accepté ; la surveillance par le superviseur (CM8b) n'est pas retenue.
4. **Compte Apple Developer** : pas de compte pour l'instant (choix de l'utilisateur, 2026-12-16), décision repoussée après M.12. Le moment venu : qui le détient, et à quel nom (affiché aux utilisateurs) ?
5. **Version minimale de macOS** : proposition macOS 15 (voir section 12), à confirmer selon les postes visés ; Macs Intel hors périmètre ?
6. **Raccourcis** : adopter les conventions macOS (`Cmd` à la place de `Ctrl`, `Cmd+,`, `Ctrl+Cmd+F`) dans la maquette M.7 ?
7. **Instance unique** : s'appuyer sur LaunchServices (aucun canal maison) et ajouter la réception de l'événement « open documents » à côté de winit ?
8. **Dépendances** : accord sur les 5 crates nouvelles et les dépendances directes de la section 8, sous-lot par sous-lot ?
9. **M.0 tout de suite** : ouvrir le sous-lot de construction macOS (aucune dépendance, aucun changement sous Windows) avant de décider du reste ?

## 12. Préconisations

Propositions argumentées, **à valider** : elles ne tranchent aucune des questions de la section 11 tant que l'utilisateur ne les a pas acceptées.

### 12.1 Ordre des travaux (question 9)

- **M.0 tout de suite.** Peu coûteux et réversible : aucune dépendance nouvelle, rien ne change sous Windows. Les crates partagées compilent déjà sur macOS et 528 tests y passent (section 1.1) ; un job CI macOS empêche qu'un changement fait pour Windows les casse sans qu'on le voie. Cela ne contredit pas « Windows d'abord » : on ne porte rien, on garde le chemin ouvert.
- **Puis les spikes M.2 et M.1, avant tout code de portage**, de préférence une fois la version Windows publiée pour ne pas disperser l'effort. M.2 est le point le plus risqué : s'il échoue, il ne reste que décoder dans le principal (baisse de sécurité, exclu) ou recopier chaque image par la mémoire (coût en performance). Le savoir avant d'investir évite de jeter du travail.

### 12.2 Confinement (question 1)

- **Seatbelt en refus par défaut, un profil par fils.** Plus strict qu'App Sandbox, dont le profil générique est plus permissif ; éprouvé par Chromium et Firefox pour leurs processus de rendu. L'API est marquée obsolète mais n'a jamais été retirée : risque réel mais faible, App Sandbox reste le repli.
- **Écart à compenser** : sous Windows le parent impose l'AppContainer à la création ; avec Seatbelt c'est le fils qui s'isole lui-même. Parades : `sandbox_init` en toute première instruction ; arrêt du fils si le confinement échoue ; surtout, **le principal constate le confinement avant de transmettre le fichier** (CM26) : sans preuve, pas de fichier. Si Seatbelt ne permet pas cette preuve, App Sandbox ou XPC l'emportent, même moins fins.
- **XPC non retenu par défaut** (section 6) : structure de paquet et cycle de vie imposés par launchd, sans isolement plus fin ; comparé tout de même en M.1, car launchd pourrait apporter la preuve du confinement et l'arrêt des fils. `docs/CADRAGE.md:135` serait à mettre à jour selon le choix validé.
- Décision définitive après M.1, qui compare les trois mécanismes sur la preuve du confinement, les droits effectifs et l'arrêt indépendant du fils, et confirme que VideoToolbox, Metal et le son fonctionnent dans le profil. L'essai `sandbox-exec` de la section 10 ne valide pas le lancement retenu.

### 12.3 Écart CFG (question 2) : accepter

- Utsushi est en Rust : la sûreté mémoire couvre déjà l'essentiel de ce que CFG protège dans du code C ou C++.
- Le code le plus exposé, le décodage H.264 et HEVC, est fourni par Apple et non par Utsushi.
- Protections macOS en compensation : Hardened Runtime, validation des bibliothèques, interdiction de modifier du code en mémoire sur Apple Silicon, confinement.
- L'authentification de pointeurs (`arm64e`) n'est pas ouverte aux applications tierces distribuées : il n'y a pas d'autre choix. L'écart est à écrire dans `docs/MODELE-MENACE.md` (voir section 5), pas à taire.

### 12.4 Plafond mémoire (question 3) : accepter, sous conditions

- D'abord chercher en M.1 une limite appliquée par le noyau ; la surveillance ci-dessous n'est que le repli.
- Le principal mesure la mémoire réellement occupée par chaque fils (`proc_pid_rusage`) toutes les 50 à 100 ms et le tue dès qu'il dépasse son plafond.
- Deux recettes (CM8) : une limite noyau qui refuse l'allocation (CM8a, seule à pouvoir tenir la parité, équivalence de métrique à documenter), sinon une surveillance de l'empreinte physique (CM8b, plafond 32 Mio, acceptation proposée à 48 Mio de pic et 100 ms d'arrêt, à valider). Sous Windows, la limite porte sur la mémoire engagée (`job.rs:45-47`), pas sur l'empreinte physique : CM8b reste un écart, même sous le seuil. Le pic est lu par le maximum tenu par le noyau, le délai est borné à une période de surveillance près ; sans maximum noyau, ce ne sont que des observations sur un scénario défini, et l'absence de borne est soumise à validation.
- Un sondage périodique ne borne pas à lui seul un pic d'allocation : un fils peut allouer plusieurs Gio entre deux mesures (hypothèse à mesurer). Sans limite noyau, l'écart mesuré avec Windows est écrit et soumis à validation ; le fils reste enfermé dans son confinement pendant ce délai.

### 12.5 Compte Apple Developer (question 4)

- **Sans compte pour l'instant** (choix de l'utilisateur, 2026-12-16) : le **développement** se fait sans compte, avec la signature ad hoc gratuite (`codesign -s -`, déjà posée par l'éditeur de liens). Le comportement du Hardened Runtime et de la validation des bibliothèques en signature ad hoc reste **à vérifier** (M.1, M.12), comme celui d'App Sandbox s'il est retenu. Seatbelt ne dépend d'aucune signature Apple.
- **Ce que l'absence de compte change pour la diffusion** :
  - compiler depuis les sources (`cargo build`) : aucune restriction, un exécutable construit localement n'est pas mis en quarantaine ;
  - publier un `Utsushi.app` signé ad hoc dans les versions GitHub : Gatekeeper le bloque à la première ouverture, l'utilisateur doit l'autoriser dans Réglages système, Confidentialité et sécurité, « Ouvrir quand même » (une fois par version). La documentation ne doit pas proposer de retirer l'attribut de quarantaine en ligne de commande, qui désactive la vérification ;
  - macOS ne peut pas afficher d'éditeur vérifié. Une empreinte SHA-256 publiée à côté du binaire ne prouve rien si les deux sont remplacés ensemble : il faut une **provenance vérifiable** indépendante de la page de téléchargement (attestation de provenance GitHub vérifiable par `gh attestation verify`, ou empreintes signées par une clé publiée ailleurs : à choisir) ;
  - **aucune diffusion** d'un paquet avant un essai sur un paquet réellement téléchargé (mis en quarantaine) sur les versions de macOS visées ;
  - Homebrew : un cask non notarisé risque d'être refusé (exigences à vérifier).
- **Conséquence pour les utilisateurs** : l'étape d'autorisation est dissuasive pour un lecteur qui met en avant sa sécurité. Acceptable pour une pré-version ou un public technique ; le compte reste à reconsidérer avant une diffusion large.
- **Si un compte est ouvert plus tard** : un compte individuel affiche le nom légal du titulaire à chaque utilisateur ; un compte d'organisation affiche le nom de la structure mais demande une entité juridique et un numéro D-U-N-S. Seul M.12 serait à compléter (Developer ID, notarisation, CM23 avec `spctl`).

### 12.6 Version minimale de macOS (question 5) : macOS 15

- Révision de la proposition initiale (macOS 14) : Apple ne publie en général de correctifs de sécurité que pour la version en cours et les deux précédentes, soit 27, 26 et 15 en décembre 2026. Viser une version qui n'est plus corrigée irait contre l'objectif de sécurité. Calendrier exact d'Apple à vérifier.
- **Macs Intel hors périmètre** (section 3) : d'après Apple, macOS 26 est la dernière version pour Intel, et la cible est Apple Silicon.

### 12.7 Raccourcis et instance unique (questions 6 et 7) : oui

- **Conventions macOS** (`Cmd`, `Cmd+,`, `Ctrl+Cmd+F`) : c'est ce qu'attend un utilisateur Mac ; validées dans la maquette M.7 avant tout code, selon la méthode.
- **LaunchServices** empêche déjà deux instances d'une même application : le tube nommé de Windows disparaît, soit une surface d'attaque et du code en moins. Reste à recevoir soi-même l'ouverture de fichiers par le Finder, que winit ne relaie pas.

### 12.8 Dépendances (question 8) : accepter, crate par crate

- Accord demandé au sous-lot qui en a besoin, pas en bloc.
- Pas de nouveau tiers de confiance : même famille `objc2` et même mainteneur que des crates déjà dans `Cargo.lock` par winit et wgpu. Simples déclarations des API d'Apple, sans logique propre ; licences compatibles avec la GPL (Zlib, Apache-2.0 ou MIT).
- Risque d'un mainteneur principal unique : versions fixées par `Cargo.lock`, contrôle par `cargo deny` étendu à `aarch64-apple-darwin` (`deny.toml:6`, sous-lot M.0).
- À proscrire : `xpc-connection` (sans version depuis 2020) et tout décodeur embarqué de type FFmpeg (brevets et surface d'attaque).
