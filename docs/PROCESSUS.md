# Processus fils d'Utsushi : lancement, confinement et supervision

Sous-lot 1.3 du [lot 1](LOT-1.md) (issue #42). Code : `crates/utsushi-process`. Le contrat des messages est dans [IPC.md](IPC.md) ; les menaces visées sont celles de [MODELE-MENACE.md](MODELE-MENACE.md) (menaces 2, 3 et 13 : un fils compromis ou bloqué ne doit ni arrêter le principal ni lui faire confiance).

## Ce que fait le principal à chaque lancement (`Supervisor::spawn`)

| Critère | Mécanisme | Où |
|---|---|---|
| C35 | `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` : seules les deux extrémités de tube du fils sont héritées (entrée et sortie standard). La poignée du fichier n'en fait **pas** partie : elle arrive par `DuplicateHandle` après le lancement (conclusion du spike 1.2a). Un verrou sérialise les lancements, le temps que les poignées sont héritables. | `launch.rs` |
| C34 | Un job object par principal, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, donné à la création par `PROC_THREAD_ATTRIBUTE_JOB_LIST` (le fils est dans le job dès sa première instruction, sans fenêtre entre création et affectation). La poignée du job n'est jamais héritée. `JOB_OBJECT_UILIMIT_HANDLES` : les fils n'accèdent pas aux objets d'interface (fenêtres, etc.) du principal. | `job.rs`, `launch.rs` |
| C36 | `PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY` (pas de processus fils) et `PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY` (`CONTROL_FLOW_GUARD_ALWAYS_ON`, `IMAGE_LOAD_NO_REMOTE_ALWAYS_ON`). `Policies::STRICT` par défaut ; un champ à `false` doit être justifié par écrit. Le code dynamique n'est pas interdit (pilotes graphiques). | `launch.rs` |
| C14 | `DuplicateHandle` en `FILE_READ_DATA \| FILE_READ_ATTRIBUTES \| SYNCHRONIZE`, sans héritage ; `Open` ne porte que la valeur de la poignée. Aucun chemin dans la ligne de commande ni dans l'IPC. | `launch.rs`, `child.rs` |
| C17 | Côté fils, `child_side::restrict_dll_search()` (`SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)`) est à appeler en **première** instruction de `main` de chaque fils. | `child_side.rs` |

Aussi : l'exécutable est donné par chemin absolu (jamais cherché dans `PATH`, refus d'un chemin relatif) ; le fils est créé `DETACHED_PROCESS` ; son erreur standard est fermée ; les tubes font 64 Kio.

## Supervision (`Child`)

Un `Child` tient la `Session` de `utsushi-ipc`, un chien de garde (délais) et deux fils d'exécution pour les tubes. Règle unique : **toute faute tue le fils, ferme la session et remonte une `Failure` ; le principal ne s'arrête jamais à cause d'un fils** et peut lancer un autre fils aussitôt (C8).

| Faute | `Failure` | Critère |
|---|---|---|
| Trame illisible (longueur, type, version, troncature, octets en trop), message hors séquence, mauvais sens, mauvais rôle | `Ipc(IpcError)` | C15 |
| `Error` annoncé par le fils | `Reported(ErrorCode)` | - |
| Le fils s'arrête seul | `Exited(code)` | C8 |
| Tube fermé, fils encore vivant | `Lost` | C8 |
| Pas de `Hello` sous 10 s | `HandshakeTimeout` | - |
| Pas de sonde sous 10 s (analyse) | `ProbeTimeout` | - |
| Aucune image sous 20 s alors que le principal en attend une | `NoFrame` | C13 |
| Fence d'un `FrameReady` non signalée sous 2 s | `FenceTimeout` | C13 |
| File d'envoi pleine (fils qui ne lit plus) | `Overloaded` | - |

Le chien de garde (`watchdog.rs`) ne connaît pas l'horloge : le temps est un paramètre, d'où des tests à la milliseconde. Le délai d'image ne court que tant que le principal **attend** une image (pool non annoncé, ou au moins un emplacement libre) : un pool plein (pause) ou un `Eos` le suspend, un `FrameRelease` ou un seek le relance. Pour le fils audio (lot son S.3), le même principe s'applique : le délai de 20 s (`NoFrame`) court après `Open`, `AudioRingInit`, `Seek` et `AudioBlockRelease`, est suspendu dès réception d'`AudioBlockReady` (le principal tient le bloc en pause ou en contre-pression WASAPI) et levé par `Eos`. Les valeurs de 10 s (poignée de main, sonde) sont un choix de 1.3, non fixé par LOT-1.md.

**`PoolInit` arrive après la première image (1.4).** Le décodeur lit la première image avant d'annoncer le pool (la taille d'affichage et la matrice ne sont exactes qu'après elle, `docs/DECODAGE.md`). Entre l'`Open` et le `PoolInit`, le fils ouvre le GPU, le lecteur **et décode une première image** : c'est le délai d'image (`Timeouts::frame`, 20 s par défaut, `NoFrame`), armé à l'`Open`, qui couvre cette durée complète, et non le délai de la sonde (celui-ci ne concerne que le processus d'analyse). Un `ReadSample` qui ne revient pas est donc tué au bout de 20 s, comme une absence d'images ensuite.

**Contrat avec le rendu (1.6)** : la fence se surveille à l'arrivée du `FrameReady`, pas à l'affichage. Le rendu arme un événement sur la fence et appelle `Child::fence_signaled(valeur)` dès que le GPU l'atteint ; sinon, 2 s après, le fils est tué. Signaler la fence N libère aussi les fences inférieures ; un seek oublie les fences de l'époque précédente. L'attente GPU elle-même (événement sur la fence D3D12) relève de 1.6.

Les écritures vers le fils passent par une file bornée (256 messages) : le principal n'est jamais bloqué par un fils sourd. Les messages d'une époque périmée (images en route au moment d'un seek) sont jetés, mais l'automate de `utsushi-ipc` en tolère 64 par `Seek` : au-delà, `Ipc(StaleFlood)` tue le fils (test `a_stale_flood_kills_the_child`).

```mermaid
stateDiagram-v2
    [*] --> Running: spawn (Hello du principal envoyé)
    Running --> Running: message livré, envoi accepté, fence signalée
    Running --> Failed: faute (tableau ci-dessus) : fils tué, session fermée
    Running --> Stopped: Child::stop
    Failed --> [*]
    Stopped --> [*]
```

## Le processus d'analyse réel (`utsushi-analyze-child`, sous-lot 1.5)

Binaire livré de la crate `utsushi-analyze` (sans fonctionnalité : `cargo build --release` le construit ; le mode par chemin `utsushi-analyze`, derrière `dev-cli`, n'est pas livré). Il est lancé par `Supervisor::spawn` avec `Peer::Analyze`, **sans aucun argument** (avec un argument il sort avec le code 2 : aucun chemin ne passe par la ligne de commande).

Déroulement : `restrict_dll_search` (C17), puis `Hello` du principal, `Hello(Analyze)`, `Open` (le principal a dupliqué la poignée du fichier avec `Child::open` ; la valeur est dans le message), sonde par cette poignée seulement, réponse `Probe` ou `Error` (code seul), sortie avec le code 0. La boucle est `utsushi_analyze::serve` (entrée, sortie et ouverture du fichier en paramètres, testée en mémoire) ; `child_side::take_handed_file` (dans `utsushi-process`, seul `unsafe`) prend possession de la poignée après avoir refusé une valeur invalide, qui n'est pas un fichier sur disque, l'entrée ou la sortie standard, ou une seconde prise.

Après la réponse, le fils sort seul : `Child::next_event` remonte alors `Failed(Exited(0))` (le tube se ferme). Pour le principal, `Probe` suivi de `Exited(0)` est la fin normale de l'analyse ; un `Exited` avec un autre code, ou toute autre `Failure`, est un échec. Codes de sortie : 0 analyse servie (sonde ou erreur typée envoyée), 2 arguments reçus, 3 faute de protocole ou tube rompu, 4 recherche de DLL non restreinte.

## Mesure : les politiques et Media Foundation (risque de LOT-1.md)

Méthode : le fils du spike 1.2a (copie hors dépôt, décodage H.264 720p et HEVC 1080p par poignée, `--hw 1`, 3 seeks) lancé par ce lanceur avec chaque combinaison de politiques, et avec `SetDefaultDllDirectories(SYSTEM32)` en première instruction. PC fixe, Windows 11, adaptateur par défaut. Le code de mesure était temporaire et n'est pas dans le dépôt.

- **Résultat : aucune politique n'empêche Media Foundation de fonctionner.** Sans politique, avec chacune seule, avec les trois et avec la restriction des DLL : code de sortie 0, image dans une texture D3D11 (décodeur D3D11-aware), **même empreinte de première image** que sans politique (H.264 `6c39411e...`, HEVC `e95d9258...`), mêmes nombres d'images, fuite HEVC inchangée (environ 11 Mo par seek, déjà connue). Toutes les combinaisons ont été essayées en H.264 ; en HEVC, seulement « tout » contre « rien ».
- **Piège trouvé : `CREATE_NO_WINDOW` est incompatible avec « pas de processus fils ».** Un exécutable console démarre alors un hôte de console (`conhost.exe`), qui est un processus fils : le fils meurt à l'initialisation (`0xC0000142`, `STATUS_DLL_INIT_FAILED`) avant sa première instruction, même pour un programme vide. Le lanceur utilise donc `DETACHED_PROCESS` (aucune console). Cela se voit dans `strict_policies_are_in_force_in_the_child`.
- Après la revue : mesure refaite avec `JOB_OBJECT_UILIMIT_HANDLES` au job (H.264 et HEVC, code 0, mêmes empreintes de première image).
- Le chargement d'un pilote GPU **dans le moteur wgpu / D3D12** (partage des textures, fence) sous ces politiques n'est pas mesuré ici : c'est le travail de 1.4 et 1.6.

## Tests

`cargo test -p utsushi-process` : 22 tests unitaires (chien de garde, citation de ligne de commande, politiques, messages d'échec) et 25 tests d'intégration avec de vrais processus (`examples/fils_factice/` joue le fils, `examples/principal_factice.rs` le principal, `examples/utsushi_canary.rs` la DLL canari). Les exemples sont construits par `cargo test` ; lancer un test seul avec `--test processus` ne les reconstruit pas (faire `cargo build -p utsushi-process --examples` avant).

## Confinement AppContainer (lot D10 : D10.1 et D10.2)

Les deux processus fils livrés (`utsushi-analyze-child.exe` et `utsushi-decode.exe`, y compris le fils recréé par le recyclage à la pause de #131 dans `crates/utsushi-app/src/engine.rs`) sont lancés sous **Windows AppContainer sans capacité** (`CapabilityCount = 0`, intégrité basse `0x1000`), avec deux profils distincts (`utsushi.analyze` et `utsushi.decode`, isolation latérale CD13) :

- **Attribut supplémentaire** : `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES` ajouté aux 4 attributs existants (`launch.rs`, `appcontainer.rs`).
- **Profil idempotent sans modification d'ACL** : `CreateAppContainerProfile` suivi de `DeriveAppContainerSidFromAppContainerName` sur `ERROR_ALREADY_EXISTS`, sans jamais modifier les droits sur le disque (zéro `icacls`, zéro code d'écriture d'ACL). Avant lancement, un contrôle en lecture seule vérifie que l'exécutable est lisible et exécutable par le profil ciblé ou par `ALL APPLICATION PACKAGES` (`CD11`, `CD15`).
- **Refus par défaut (CD8)** : tout échec de profil, d'accès en mode portable ou de `CreateProcessW` renvoie une erreur typée (`SpawnError::ExecutableUnreadableByAppContainer`, `AppContainerProfileFailed`, etc.) sans chemin dans le message et ne lance **jamais** le fils hors AppContainer.
- **Environnement minimal et dossier neutre (CD6)** : `CREATE_UNICODE_ENVIRONMENT` ne transmet que `ComSpec`, `SystemDrive`, `SystemRoot`, `WINDIR` ainsi que `LOCALAPPDATA`, `TEMP` et `TMP` pointant vers le stockage isolé du profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>\AC` et `AC\Temp`), avec `%SystemRoot%` comme dossier de travail ; aucune variable utilisateur (`USERPROFILE`, `APPDATA`, `PATH`, jetons) n'est transmise.
- **Argument `--diag` retiré du binaire livré (CD12)** : dans `utsushi-media`, `--diag <fichier>` et `write_diag` sont compilés uniquement sous la fonctionnalité de développement `dev-diag` (absente de `cargo build --release`).

## Portée réelle de C14 (poignée en lecture seule)

C14 garantit que le fils ne reçoit pas le chemin et ne peut pas écrire dans le fichier par cette poignée. Depuis le lot D10 (D10.1 et D10.2), le confinement AppContainer sans capacité bloque également la réouverture par chemin (y compris après `GetFinalPathNameByHandle`), l'accès aux autres fichiers du compte utilisateur et les connexions TCP/UDP sortantes (`crates/utsushi-process/tests/appcontainer.rs`). Le confinement ne supprime pas la surface d'attaque des pilotes GPU côté `utsushi-decode.exe` (voir `docs/MODELE-MENACE.md`).

## Limites connues

- Le mode non confiné (`Confinement::Unconfined`) reste disponible pour les tests unitaires / harnais internes, mais les lancements produit dans `crates/utsushi-app/src/engine.rs` imposent toujours `Confinement::AppContainer` (`ANALYZE` et `DECODE`).
- Les autres créations de processus du principal (autre module, bibliothèque) ne passent pas par le verrou de lancement : tout lancement de fils doit passer par `Supervisor`.
- **CFG est partiel.** La politique `CONTROL_FLOW_GUARD_ALWAYS_ON` est posée à la création, et `.cargo/config.toml` compile les exécutables avec `-C control-flow-guard` (le test `child_executables_are_built_with_control_flow_guard` lit le drapeau Guard CF de l'en-tête PE). Mais la bibliothèque standard de Rust est livrée précompilée **sans** instrumentation CFG : les appels indirects dans son code ne sont pas vérifiés. Une variable `RUSTFLAGS` dans l'environnement remplace cette configuration : le test échoue alors, ce qui est voulu.

## macOS : lancement confiné et supervision (sous-lot M.3)

Code : `crates/utsushi-process/src/macos/`. Critères et écarts acceptés : [LOT-MACOS.md](LOT-MACOS.md) ; voie prouvée par le [spike M.1](../spikes/m1-confinement/RAPPORT.md). Les fils d'analyse (M.4 et M.5b, plus bas), de décodage (M.5c, [DECODAGE.md](DECODAGE.md)) et du son (M.10) s'en servent ; les sous-titres ne sont pas encore portés.

Trois processus : le principal (`Launcher`), le faucheur (`utsushi-reaper`, parent de tous les fils) et le fils (`child_side`).

1. Le principal démarre le faucheur, avec un canal de commande (paire `AF_UNIX` anonyme).
2. `Launcher::spawn` demande un fils. Le faucheur le lance par `posix_spawn` : environnement vide, dossier `/`, seuls descripteurs 0 (entrée), 1 (sortie), 2 (`/dev/null`) et 3 (canal du fichier), plafond mémoire noyau **déduit du rôle** (audio 32 Mio, sous-titres 256 Mio, comme sous Windows).
3. Le fils appelle `child_side::confine` avant de lire quoi que ce soit : profil Seatbelt de son rôle, en refus par défaut, puis annonce.
4. Le principal **ne croit pas l'annonce** : il demande au système si ce processus, vivant et enfant du faucheur, est confiné par le profil de son rôle. Sans preuve, le fils est tué et rien n'est transmis (CM26). `ConfinedChild` n'existe qu'après cette preuve.
5. `ConfinedChild::send_file` transmet le fichier une seule fois, et seulement un fichier ordinaire ouvert en lecture seule.

L'environnement transmis est vide ; CoreFoundation, chargée avec IOSurface, pose elle-même `__CF_USER_TEXT_ENCODING` dans le fils (numéro du compte et encodage du texte).

### Le fils d'analyse (M.4)

`utsushi-analyze-child` est le premier fils livré qui tourne sur macOS. Ses boucles de service sont le **même code** que sous Windows ; seuls le confinement et la réception du fichier diffèrent (`src/child_main.rs`).

| Lancement | Service |
|---|---|
| sans argument | sonde : MP4, MOV, MKV, AVI |
| `--subtitles` | sous-titres SRT, WebVTT, ASS/SSA, PGS |
| `--demux-stream` | lecture continue : sonde, puis paquets vidéo vers le fils de décodage (M.5b, plus bas) |
| autre argument | code 2, avant tout confinement : rien n'est lu |

Sans le canal du principal, donc lancé à la main, il s'arrête avec le code 4, dans tous les modes. Une valeur de fichier autre que `FILE_FROM_CHANNEL` donne `OpenFailed` sans attendre.

Tests : `crates/utsushi-analyze/tests/processus_macos.rs`, sur le vrai programme confiné (corpus corrompu, budget de 100 ms et 16 Mio, descripteurs ouverts). L'accès par chemin et l'écriture (CM4) sont essayés par le faux fils de `tests/confinement_macos.rs`, sous le même profil.

### Paquets et images (M.5b)

Le fils de décodage n'a jamais le fichier : il ne reçoit que des paquets validés, et rend des images que le principal vérifie.

```mermaid
flowchart LR
    F[(fichier)] -- descripteur en lecture seule --> A[fils d'analyse]
    A -- paquets v1, deux tubes --> D[fils de décodage]
    D -- IOSurface par port Mach --> P[principal]
    P <-- messages IPC --> A
    P <-- messages IPC --> D
```

**Paquets** (`packets.rs`) : `packet_link` crée deux tubes à sens unique et donne une extrémité (`PacketEnd`) à chaque fils : `Launcher::supervise_demux` pour l'analyse, `Child::open_packets` pour le décodage. Le principal n'en garde aucune copie : la mort d'un fils se voit chez l'autre. `Child::open` est refusé pour un fils de décodage. Un `open_packets` refusé laisse la liaison à l'appelant. Une surface déjà tenue dans un autre emplacement tue le fils (`surface_in_use`, CM14) : rendre le premier l'autoriserait à réécrire l'image encore affichée. Après un saut (`DemuxChild::seek`), c'est au décodeur d'accorder des crédits pour la nouvelle époque.

**Images** (`images.rs`, `mach.rs`) :

1. Avant de lancer un fils de décodage, le principal enregistre un nom de rendez-vous aléatoire (128 bits) et le lui donne par le canal du lancement.
2. Le fils s'y présente **avant de se confiner** : son profil lui interdit ensuite de chercher un service. Rien ne vient encore du média.
3. Une fois le confinement prouvé, le principal lui envoie un port privé et retire le nom. L'émetteur de chaque message est identifié par le jeton d'audit du noyau, pas par ce qu'il déclare.
4. Le fils envoie chaque IOSurface **avant** son `FrameReady`, avec le même `fence_val`. Il n'y a pas de fence GPU : il n'annonce une image qu'une fois décodée. Le principal appelle quand même `Child::fence_signaled` dès qu'il a pris l'image, sinon le délai de 2 s tue le fils.
5. Le principal compare l'objet du système au `PoolInit` (format, dimensions, plans, longueur des lignes, taille, positions), sans croire l'annonce. Une surface absente, d'un autre numéro ou hors contrat tue le fils (`Failure::Ipc(InvalidField("surface..."))`, CM13).
6. `Child::image` rend l'image d'un emplacement jusqu'à son `FrameRelease` ou au prochain `Seek`.

| Windows | macOS |
|---|---|
| Textures partagées une fois (`PoolInit.handles`), puis réutilisées | une surface par image ; `PoolInit.handles` et `fence` sont des valeurs fictives non nulles |
| `ID3D12Fence` | décodage terminé avant l'annonce ; `fence_val` ne fait que numéroter |
| Poignée de texture en lecture seule | le fils garde le droit d'écrire dans la surface (écart accepté du spike M.2) |

Tests : `tests/images_macos.rs` (vrais fils confinés, dont sept fils compromis) et `crates/utsushi-analyze/tests/processus_macos.rs` (vrai fils d'analyse en lecture continue sur MOV, MKV et AVI, avec saut). Le décodeur : [DECODAGE.md](DECODAGE.md), section « macOS ».

### Session et délais (M.3b)

`Launcher::supervise` lance un fils et rend un `Child` : mêmes règles, mêmes délais, mêmes `Event`, `SendError` et `Failure` que ci-dessus (section Supervision). Le chien de garde (`watchdog.rs`), les causes d'échec (`failure.rs`) et la session (`utsushi-ipc`) sont le **même code** que sous Windows ; seuls le lancement et l'arrêt diffèrent. Le diagramme d'états ci-dessus vaut donc aussi pour macOS.

- **Fichier** : il part par le canal du fichier, pas par une valeur. `file_handle` vaut toujours `child_side::FILE_FROM_CHANNEL` (1). Chaque fils reçoit le fichier rouvert en lecture seule, avec sa propre position de lecture.
- **Fin par un signal** : `Exited(128 + signal)`, par convention.
- **Fils muet, sourd ou qui inonde** : tué par le délai, par la file d'envoi pleine (256) ou par la file de réception pleine (128).
- **Fils qui se suspend** (`SIGSTOP`) : `waitid` l'annonce comme s'il était fini. Le faucheur le récolte donc sans jamais bloquer ; sinon un fils hostile le figerait.
- **Mort ou blocage du faucheur** : le principal surveille le faucheur et tient la liste des fils (PID et heure de démarrage). S'il meurt ou ne répond plus, tous les fils sont tués, et tout lancement suivant est refusé (`ReaperLost`). Une demande restée sans réponse tue aussi le groupe de processus du faucheur, donc un fils lancé mais jamais annoncé.
- **Faucheur occupé** par un lancement lent : l'arrêt d'un autre fils ne l'attend pas. Au pire, la cause remontée est `Lost` au lieu du code de sortie.
- **Appelant en retard** : un message reçu à temps est traité avant l'échéance, même si `next_event` est appelé après elle. Sous Windows, l'échéance passe d'abord.
- **Signaux** : le faucheur et les fils repartent des signaux par défaut. `Launcher::start` rétablit `SIGCHLD` dans le principal s'il l'a hérité ignoré, sinon la fin des processus serait perdue.
- **Mort d'un fils** : vue par la fermeture de son tube, ou en moins d'une seconde par la surveillance du processus si une copie du tube est restée ouverte ailleurs.
- **Écart avec Windows** : `IncompatibleHandshake` ne vaut que pour une sortie volontaire avant le `Hello` ; un fils tué par un signal donne `Exited(128 + signal)`, une fin inconnue donne `Lost`.

| Qui disparaît ou se bloque | Qui tue les fils |
|---|---|
| Le principal | le faucheur |
| Le faucheur | le principal |
| Un fils | le principal, qui demande ensuite sa fin au faucheur |

| Windows | macOS |
|---|---|
| Job object `KILL_ON_JOB_CLOSE` | le faucheur, dans sa propre session, surveille le principal et tue tous les fils à sa mort ou à la coupure du canal |
| Plafond de mémoire engagée, allocation refusée | plafond d'empreinte physique, fils tué (`SIGKILL`), dépassement possible si les allocations sont concurrentes |
| AppContainer posé à la création | profil appliqué par le fils, prouvé avant tout envoi |
| `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` | `POSIX_SPAWN_CLOEXEC_DEFAULT` et liste explicite |

Tests : `tests/confinement_macos.rs`, avec de vrais processus et un témoin non confiné qui montre que les sondes voient bien un accès permis (CM3 à CM9, CM26). `tests/session_macos.rs` couvre la session, les délais et la perte du faucheur. Lancer d'abord `cargo build -p utsushi-process --examples` pour un test isolé. Ils tournent dans la CI `macos`. Les fautes d'essai demandent `test-faults`, refusée en release.

Limites connues :

- **Course du dernier recours** : si le faucheur est perdu, le principal vérifie le PID et l'heure de démarrage du fils avant de le tuer. Il reste quelques microsecondes entre la vérification et le signal ; macOS n'offre pas de poignée de processus qui fermerait cette fenêtre.
- **Faucheur figé** (suspendu, jamais observé hors test) : le fils visé par `Child::stop` meurt aussitôt, mais l'appel peut attendre la réponse du faucheur 5 s de plus, et un lancement jusqu'à 60 s. L'appelant ne doit pas être le fil de l'interface.
- Si le principal **et** le faucheur sont tués en même temps par `SIGKILL`, un fils qui ignore la fermeture de ses tubes leur survit, sans accès au réseau ni aux fichiers.
- La preuve porte sur les opérations que le système sait dire (services Mach, réseau, `fork`, lecture et écriture de quelques chemins : dossier personnel, `/Users`, `/Volumes`, `/private/tmp`, `/private/etc/hosts`). Elle ne voit pas un accès ajouté à un autre dossier, ni la règle IOKit, ni l'exécution ; cette dernière est éprouvée par un test. Elle repose donc aussi sur la confiance dans le binaire du fils, qui contient son profil.
- `sandbox_check` et `posix_spawnattr_setjetsam_ext` sont des interfaces privées d'Apple : absentes, le fils est refusé.
- `Child::open` rouvre le fichier par le chemin que donne son descripteur, puis exige le même fichier (volume et numéro) : un fichier supprimé ou remplacé entre-temps est refusé (`Handoff`), alors que Windows le lirait encore.
- Le son sous ces profils est testé dans `crates/utsushi-audio/tests/son_macos.rs` ; le décodage matériel l'est dans `crates/utsushi-media/tests/decodage_macos.rs`.
