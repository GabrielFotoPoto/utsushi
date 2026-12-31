# Processus de décodage d'Utsushi : Media Foundation par poignée, pool de textures, seek

Sous-lot 1.4 du [lot 1](LOT-1.md) (issue #43). Code : `crates/utsushi-media`, binaire `utsushi-decode`. Le contrat des messages est dans [IPC.md](IPC.md), le lancement et la supervision dans [PROCESSUS.md](PROCESSUS.md) ; les menaces visées sont celles de [MODELE-MENACE.md](MODELE-MENACE.md) (2, 3, 8 et 13 : le décodeur est **compromettable**, il parle à un fichier hostile).

## Ce que fait le processus

| Étape | Ce qui se passe | Où |
|---|---|---|
| Démarrage | `restrict_dll_search` (C17) en première instruction ; arguments : `--luid <hex>` seulement (jamais un chemin ; tout autre argument est refusé, code 2) ; COM et Media Foundation démarrés | `main.rs`, `lib.rs` |
| Poignée de main | lit `Hello` du principal, répond `Hello` en rôle décodage | `decoder.rs` |
| Premier `Open` | adopte la poignée du fichier (refus `OpenFailed` si ce n'est pas un fichier sur disque), ouvre l'adaptateur par LUID (`GpuMismatch` s'il n'existe pas), ouvre le lecteur, **lit la première image**, crée le pool de 5 textures NV12 partagées et la fence, annonce `PoolInit` **une seule fois** | `decoder.rs`, `gpu.rs`, `source.rs` |
| Image | copie **sur le GPU** la zone affichée vers un emplacement libre (aucun `Map`, le processeur ne voit jamais un pixel), signale la fence, annonce `FrameReady` (fence strictement croissante, toutes époques confondues) | `gpu.rs`, `decoder.rs` |
| Pool plein | plus d'emplacement libre : le décodeur attend un `FrameRelease` ou un `Seek` (le délai d'image du principal est alors suspendu, C13) | `decoder.rs` |
| Seek | message `Seek` (époque supérieure, mode, cible) : **seek sur place** (`seek_in_place` : vidage MFT + `SetCurrentPosition`, ou réouverture du lecteur après `Eos`), tous les emplacements sont rendus. Mode précis : les images antérieures à la cible que le lecteur décode depuis l'image clé précédente sont **jetées** (C3). Mode image clé : rien n'est jeté, la première image est l'image clé qui précède la cible (2.1, C45) | `decoder.rs`, `source.rs` |
| Image par image | message `Step` (époque courante, 2.9) : le décodeur livre **une** image puis attend un autre `Step` ou un `Seek` ; à la fin du flux, sans effet ni erreur (C67) ; avant `Open` ou d'une autre époque, `Error(Internal)` puis arrêt (C69) | `decoder.rs` |
| Fin | `Eos` ; le lecteur est libéré aussitôt ; un seek ultérieur rejoue. Un seek après la fin de la vidéo donne `Eos` sans image, pas une erreur ; `Eos` sans une seule image depuis le début et sans piste son active est une erreur côté principal (`Corrupt`) | `decoder.rs`, `source.rs` |
| Faute | un seul `Error { code }` typé, puis arrêt (code de sortie 1). Aucun texte, chemin ni code brut ne sort du processus | `error.rs`, `decoder.rs` |
| Principal parti | tube fermé ou trame illisible : arrêt silencieux (code 0) | `decoder.rs` |

```mermaid
stateDiagram-v2
    [*] --> AwaitHello
    AwaitHello --> AwaitOpen: Hello du principal, réponse Hello
    AwaitOpen --> Streaming: premier Open (GPU, lecteur, pool, PoolInit)
    Streaming --> Streaming: image décodée, FrameReady ; FrameRelease ; Seek (sur place)
    Streaming --> Waiting: aucun emplacement libre
    Waiting --> Streaming: FrameRelease ou Seek
    Streaming --> Ended: fin du flux, Eos
    Ended --> Streaming: Seek
    AwaitHello --> Failed: message inattendu (Internal)
    AwaitOpen --> Failed: OpenFailed, GpuMismatch, GpuSharingUnsupported...
    Streaming --> Failed: CorruptMedia, UnsupportedFormat, LimitExceeded...
    Failed --> [*]: Error annoncé, code de sortie 1
    Ended --> [*]: tube fermé
    Streaming --> [*]: tube fermé
```

Version BPMN 2.0 : [`diagrammes/decodage-boucle.drawio`](diagrammes/decodage-boucle.drawio) (séquence nominale et fautes ; le Mermaid ci-dessus décrit les états exacts).

## Choix et pourquoi

- **Poignée, pas chemin** (C14, C38) : un `IStream` en lecture seule sur la poignée (`handle_stream.rs`, porté du spike 1.2a) enveloppé par `MFCreateMFByteStreamOnStreamEx`. Dépendance directe `windows-core` 0.62 (la macro `#[implement]` écrit `::windows_core`) : déjà dans l'arbre par `windows`, validée au micro-spike.
- **La première image est lue avant d'annoncer le pool.** Le type de sortie du lecteur change avec la première image décodée (taille d'affichage, matrice) : annoncer avant, c'est annoncer une taille fausse (premier essai : 1920 x 1088 annoncé, 1920 x 1080 réel, détecté par le contrôle de changement de taille). L'ouverture lit donc jusqu'au premier échantillon (au plus 10 000 trous, sinon `CorruptMedia`). Un changement de taille **après** la première image est refusé (`UnsupportedFormat`) : le pool est fixé.
- **Taille d'affichage** (C6) : l'ouverture d'affichage du type (`MF_MT_MINIMUM_DISPLAY_APERTURE`) si elle tient dans l'image, sinon l'image entière, ramenée à des bords pairs (NV12) en restant à l'intérieur. Mesuré : H.264 et HEVC 1080p décodent dans des textures de **1920 x 1088**, la zone copiée et annoncée est **1920 x 1080**. Bornes : 8192 de côté et 8192 x 4608 pixels (`LimitExceeded`), plus étroites que celles du contrat (16 384).
- **Matrice et plage** (C5) : lues dans le type décodé, à défaut dans le type natif. Les fichiers de synthèse déclarent leur matrice ; un H.264 sans matrice déclarée donne `Unknown` et c'est au principal d'appliquer son heuristique par hauteur (moins de 720 lignes : BT.601, sinon BT.709, spike S2), de la **signaler** et de la rendre réglable (1.6 et 1.7, #25). Le spike S2 disait que MF n'expose jamais la matrice H.264 : c'était **avant la première image** ; après, les fichiers de synthèse H.264 l'exposent (mesuré). Un H.264 d'un autre encodeur sans VUI reste à essayer.
- **Pas de repli mémoire** (D2) : un échantillon qui n'est pas dans une texture GPU (décodeur logiciel) est refusé (`UnsupportedFormat`). Un adaptateur qui refuse le partage par poignée NT (WARP, mesuré) donne `GpuSharingUnsupported`.
- **Démultiplexage seul, décodage direct (issue #165)** : pour MP4 comme pour AVI, `IMFSourceReader` ne fait que démultiplexer (sortie compressée native, `MF_READWRITE_DISABLE_CONVERTERS`, aucun décodeur ni gestionnaire D3D) et `assert_no_reader_decoder_transform` le vérifie à l'ouverture et après chaque seek ; le décodage passe par `MftDecoder` (H.264 chargé depuis `System32\msmpeg2vdec.dll`, HEVC depuis l'extension Store vérifiée), qui reçoit le flux Annex B du lecteur tel quel. Exception : un AVI copié depuis un MP4 garde l'`avcC` dans `strf` (`MF_MT_USER_DATA`) et des paquets préfixés par leur longueur ; ils sont convertis en Annex B (`AviPackets`). Le premier paquet lisible fixe le format (longueurs ou Annex B) pour tout le fichier, sauts compris ; dans le format à longueurs, un paquet abîmé (`CorruptMedia`) est sauté et la lecture continue, avec des images dégradées au plus jusqu'à la prochaine image clé. Un seek se fait sur place : H.264 vidé par `FLUSH`, HEVC détruit puis réactivé (≤ 1 sémaphore par seek, #124), puis `SetCurrentPosition` sur le démultiplexeur. L'ancienne note « lecteur recréé à chaque seek » (fuite de `SetCurrentPosition` répété sur un lecteur qui décode, spikes S2 et 1.2a) ne vaut plus : le lecteur ne décode plus. Le lecteur ne sélectionne que le flux vidéo (les autres pistes s'accumuleraient sans être lues).
- **Un `ReadSample` bloqué, ou qui boucle en `Gap`, n'est détecté que par le délai du principal** (C10). Le décodeur ne s'impose aucun délai : un `ReadSample` qui ne revient pas (Media Foundation figé sur un fichier hostile) bloque le fil de décodage ; la boucle de trous avant la première image est bornée (10 000), mais après elle un flux de `Gap` sans fin n'est pas borné. Dans les deux cas le principal n'entend plus rien : `NoFrame` (20 s sans image, 2 s pour une fence non signalée) tue le fils (`Failure::NoFrame`), et le principal reste vivant. Le corpus et les mutations rejoués n'en ont montré aucun (0 blocage), mais ce n'est pas prouvé impossible.
- **Une seule adoption de la poignée, un seul point de vérité** : `OwnedFile::adopt` appelle `utsushi_process::child_side::take_handed_file` (refus d'une valeur qui n'est pas un fichier sur disque, de l'entrée, de la sortie et de l'erreur standard, et de toute seconde adoption ; test `tests/adoption.rs`). Les seeks réutilisent le `File` déjà adopté.
- **Import côté principal (1.6)** : le principal importe les textures et la fence avec `Child::import_handle(valeur, accès)` (`utsushi-process`), par la poignée du processus qu'il a lancé et non par un PID (réutilisable), avec un accès explicite (`access::SHARED_TEXTURE_READ`, `access::SHARED_FENCE_READ`) et jamais `DUPLICATE_SAME_ACCESS` : la valeur vient du fils. Mesuré en D3D11 : `GENERIC_READ` suffit pour ouvrir et attendre la fence ; `SYNCHRONIZE` seul ne l'ouvre pas. Une poignée qui n'est pas la ressource annoncée (fence prise pour une texture ou l'inverse, valeur inconnue) est refusée (`given_a_handle_that_is_not_the_announced_d3d_resource_…`). La fence reste créée en `GENERIC_ALL` côté décodeur, non resserrée : D3D12 (1.6) n'a pas été essayé avec un accès réduit.
- **Un seul fil lit le tube** : le décodage et l'attente d'un emplacement ne cachent jamais un seek ou la fermeture du tube au décodeur.
- **Diagnostic** : `--diag <fichier>` (développement : tests et mise au point) ajoute une ligne `code= at= hresult=` (aucun chemin, aucun nom) **avant** d'annoncer `Error`, car le principal tue le fils à la lecture de l'`Error`. La sortie d'erreur du fils est fermée par le lanceur.
- **Codes d'erreur** (`error.rs`) : conteneur ou codec que MF ne prend pas en charge : `UnsupportedFormat` (un en-tête assez abîmé pour n'être plus reconnu donne la même réponse, MF ne les distingue pas) ; lecture refusée par la poignée : `OpenFailed` ; le reste à l'ouverture ou à la lecture : `CorruptMedia` ; adaptateur introuvable : `GpuMismatch` ; périphérique, texture partagée ou fence refusés : `GpuSharingUnsupported` ; image démesurée : `LimitExceeded`.

## Mesures (PC fixe, Windows 11, RTX 5070 Ti et Radeon intégré, 2026-12-11)

Le décodage tourne sous `Policies::STRICT` (pas de processus fils, pas de DLL distante, CFG) et `SetDefaultDllDirectories` dans **tous** les tests de `decodage.rs` : **Media Foundation, D3D11, DXVA et le partage de textures par poignée NT fonctionnent sous les trois politiques** (complète la mesure de 1.3, qui ne couvrait pas D3D11 ni le partage ; wgpu / D3D12 reste pour 1.6).

### C4 : 1000 seeks (`given_1000_seeks_on_*`)

Positions pseudo-aléatoires (graine fixe) dans 600 images 1080p60 ; chaque seek attend, contrôle (numéro d'image et couleurs relus sur le GPU) puis rend la première image de la nouvelle époque. Mémoire privée validée (`PagefileUsage`) et poignées du **fils**, après 20 seeks d'échauffement.

| | H.264 1080p60 | HEVC 1080p60 |
|---|---|---|
| Durée des 1000 seeks | 23 s | 19 s |
| Mémoire après 20 seeks | 215,0 Mio | 202,6 Mio |
| Mémoire après 1000 seeks | 222,3 Mio (+7,3) | 204,2 Mio (+1,6) |
| Poignées après 20 seeks | 689 | 714 |
| Poignées après 1000 seeks | 693 (+4) | 1701 (+987) |
| Pour comparaison (S2, `SetCurrentPosition`) | +18 à +25 Mio par 100 boucles | +11 Mio par seek |

- **Seuils des tests** : H.264, croissance mémoire inférieure à **16 Mio** (4 passes : +4,5 à +9,4) et poignées **+12 au plus** (4 passes : +1 à +6, le bruit des fils de Media Foundation) ; HEVC, mémoire inférieure à **16 Mio** (mesuré 1,6) et poignées **1,2 par seek au plus**.
- **Fuite de poignées en HEVC (#124), cause externe et atténuation** :
  - **Cause** : l'extension `Microsoft.HEVCVideoExtension` 2.5.25.0 (`HEVCVideoExtension`) fuit exactement une poignée NT de type `Semaphore` par seek (et non notre `IStream`, `IMFSourceReader`, `D3D11` ou le pool).
  - **Preuves** : `given_1000_seeks_on_hevc` (+981 à +987 poignées sur 980 seeks) ; diagnostic par type NT (`NtQueryInformationProcess` + `NtQueryObject`) montrant une fuite uniquement sur `Semaphore` (+445 en 10 s, 276 -> 721, autres types stables) ; isolation directe d'`IMFTransform` (`HEVCVideoExtension`) sans `IMFSourceReader`, `D3D11` ni `HandleStream` : +20 poignées sur 20 cycles `Activate + ProcessInput + Shutdown` et +20 sur 20 cycles `COMMAND_FLUSH + ProcessInput`.
  - **Atténuation** : le principal (`utsushi-app`) lit le nombre de poignées du fils `utsushi-decode` sur sa propre poignée (`GetProcessHandleCount` dans `utsushi-process`). Au-delà de `DECODE_HANDLE_RECYCLE_THRESHOLD` (5 000 poignées), une mise en pause hors seek en cours relance `utsushi-decode` sur le même fichier, à la même position et en gardant l'état pause ; l'ancien pool reste actif dans `PoolHold` pour maintenir la dernière image affichée sans écran noir jusqu'à ce qu'une image du nouveau fils soit réellement présentée (`Presented` non `Skipped` ; si `draw` renvoie `Presented::Skipped`, `PoolHold` conserve l'ancien pool). Un seek reçu pendant le recyclage avant que le nouveau pool soit prêt est mémorisé (la dernière cible gagne) et appliqué dès `PoolInit` (aucun recyclage pendant la lecture continue, pendant un seek en cours - reporté à la prochaine pause stable - ni sous le seuil ; un changement de fichier ouvre déjà un fils neuf).

### Fichiers corrompus (C9, C10)

- **Troncatures** d'une vraie vidéo (un octet en moins, 90 %, 50 %, 10 %, 32 octets, vide) : 6 sur 6 donnent une erreur typée (`CorruptMedia` ou `UnsupportedFormat`), jamais un blocage. Le `moov` est à la fin du fichier : sans lui, rien ne se lit.
- **Corpus de 1.5** (`utsushi-analyze`, feature `corpus`) : 748 fichiers générés (le défaut rejoue un échantillon sur quatre, 187 fichiers, 40 s ; `UTSUSHI_CORPUS_ALL=1` les rejoue tous). **Les 747 fichiers rejoués donnent 747 erreurs typées** (157 s), aucun blocage, aucun décodeur sorti sans erreur annoncée ; un fichier fabriqué (`stsd` de 4 Gio) a été retiré par l'antivirus du poste dès son écriture : le test le signale et en tolère au plus 5.
- **60 mutations à graine fixe** d'une vraie vidéo H.264 : 37 erreurs typées, 23 lectures menées au bout (Media Foundation relit des images abîmées sans rien annoncer : le contenu d'une image décodée n'est pas garanti, seule la sécurité du processus l'est), 0 blocage, 0 sortie sans erreur.

### Adaptateurs (C12)

- LUID inconnu : `GpuMismatch`, sans toucher au fichier (test de CI).
- Les deux adaptateurs matériels du poste (RTX 5070 Ti, Radeon intégré) décodent, partagent et annoncent leur LUID, images justes.
- WARP (adaptateur logiciel de Windows) : `GpuSharingUnsupported` (partage par poignée NT refusé), pas de repli (D2). Le contrôle du LUID du **principal** et la comparaison de la description réelle des textures relèvent de 1.6.

## Tests

| Fichier | Nombre | Où |
|---|---|---|
| `src/**` (unitaires : `IStream`, classement des erreurs, taille d'affichage, arguments) | 24 | CI |
| `tests/adoption.rs` (adoption de la poignée : standard refusées, une seule fois) | 1 | CI |
| `tests/protocole.rs` (arguments, poignée de main, bruit sur le tube, poignée invalide, message inattendu) | 6 | CI |
| `tests/decodage.rs` (C1, C3, C4, C5, C6, C12, pool plein) | 17, dont 1 (LUID inconnu) en CI | **local** pour les 16 autres (`#[ignore]`) |
| `tests/corrompus.rs` (C9, C10) | 3 | **local** (`#[ignore]`) |

Les tests marqués `#[ignore]` exigent un GPU, que le runner GitHub n'a pas (décision de moyens : #20). Ils tournent avec `scripts/verify.ps1` (étape « tests GPU (locaux) », `cargo test -p utsushi-media -- --ignored`). Les vidéos de synthèse (H.264 et HEVC, 640 x 360 à 3840 x 2160) sont encodées par Media Foundation au premier besoin et gardées dans `target/tmp` : aucun fichier dans le dépôt, aucun média réel. Le principal de test lance le vrai `utsushi-decode` par le vrai superviseur, duplique les poignées de textures et de fence depuis le fils, relit les pixels pour les comparer au motif de synthèse (couleurs de référence à 14 niveaux, numéro d'image dans les 16 cases du bas) : une image fausse, une matrice fausse ou une zone décalée fait échouer le test (contrôle vérifié par `…the_announced_matrix_reproduces_the_reference_colors`, qui exige que la mauvaise matrice soit détectée).

## Non vérifié

- **Contenu réel** : seulement des vidéos de synthèse encodées par Media Foundation (GOP, B-frames et débit non maîtrisés, faciles à coder) ; ni MP4 réel d'un autre encodeur (x264, x265, caméra), ni fragmenté, ni 10 bits (P010), HDR, entrelacé, fréquence variable, rotation ou changement de résolution en cours de flux (refusé : `UnsupportedFormat`).
- **Matrice H.264 sans VUI d'un autre encodeur** : le cas `Unknown` est éprouvé avec un fichier de synthèse sans matrice déclarée, pas avec un vrai fichier.
- **Autres GPU et pilotes** (Intel, anciennes générations), poste sans extension HEVC, Windows 10, perte du périphérique GPU (TDR, #26).
- **C17 sur le vrai décodeur** : `restrict_dll_search` est la première instruction de `main` (relu), mais le test de la DLL canari de 1.3 tourne sur le faux fils, pas sur `utsushi-decode`.
- **Fence en `GENERIC_ALL` côté décodeur** (comme S2, ouverte par D3D12) : non resserrée ; le principal l'importe en `GENERIC_READ` (mesuré en D3D11, pas en D3D12).
- **AppContainer** (lot 2), attente de la fence côté GPU et import dans wgpu / D3D12 (1.6).

## macOS

Sous-lot M.5c du [portage](LOT-MACOS.md). Code : `crates/utsushi-media/src/macos/`. Rien n'est partagé avec le décodeur de Windows, sauf le contrat des messages ; les règles de session sont celles de `packet_bridge.rs`.

| Étape | Ce qui se passe | Où |
|---|---|---|
| Démarrage | `confine(Decode)` en première instruction : code 4 si le confinement manque, donc à tout lancement à la main ; un argument est refusé (code 2) | `main.rs` |
| Ouverture | reçoit la liaison des paquets, jamais le fichier ; lit `avcC` ou `hvcC` et refuse ce que le rendu n'affiche pas (`UnsupportedBitDepth`, `UnsupportedChroma`) avant de créer le décodeur | `player.rs`, `parameters.rs` |
| Pool | `PoolInit` porte les dimensions du flux lui-même, pas celles du conteneur ; 5 emplacements ; `handles`, `fence` et `luid` sont sans usage | `player.rs` |
| Décodage | VideoToolbox, un paquet à la fois, décodeur matériel **exigé** ; surfaces `420v` (8 bits) ou `x420` (10 bits) | `video_toolbox.rs` |
| Ordre | le système rend les images dans l'ordre du fichier : elles sont retenues autant que le flux l'annonce (`max_num_reorder_frames`, `sps_max_num_reorder_pics`), sinon autant que son niveau le permet | `reorder.rs`, `utsushi_ipc::h264`, `utsushi_ipc::hevc` |
| Image | la surface part par le port Mach juste avant `FrameReady`, sans copie ; le fils la garde jusqu'à `FrameRelease` | `player.rs` |

**Groupe ouvert.** Après un saut sur une image clé qui n'est pas une IDR, les images qui la suivent dans le fichier et s'affichent avant elle dépendent d'images jamais reçues : elles sont sautées.

**Fichier abîmé.** Une image indécodable est sautée. Un en-tête de flux abîmé, ou un arrêt du matériel, coûte un groupe : la lecture reprend à l'image clé suivante, avec un décodeur neuf. Elle s'arrête sur une erreur typée après 30 échecs de suite, après 3 échecs étalés sur plus de 10 s de film, si aucune image n'est lisible jusqu'à la fin, ou si plus de 16 images de suite arrivent après leur tour (heures du fichier fausses). Un paquet dont les longueurs sont fausses arrête la lecture, comme sous Windows (contrat des paquets).

**Mesuré** (vidéos de synthèse, construction de développement, puce de ce Mac) : 700 à 1 100 images par seconde en 1080p selon la charge, 15 Mio de mémoire résidente dans le fils, stable sur 3 000 images.

**Tests** : session, files, paramètres et ordre sans matériel (`cargo test -p utsushi-media`) ; vrai fils confiné dans `tests/decodage_macos.rs`, dont cinq essais ignorés par défaut car ils exigent le décodeur matériel (`scripts/verify.sh` les lance, la CI non).

**Limites** : un flux dont l'en-tête ne porte aucun SPS (paramètres seulement dans les images) est refusé ; un changement de dimensions en cours de lecture aussi, comme sous Windows ; la plage étendue n'est pas lue par les démultiplexeurs, VideoToolbox convertit donc en plage vidéo.
