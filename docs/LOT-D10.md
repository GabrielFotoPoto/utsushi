# Lot D10 : cadrage du confinement AppContainer

Statut : **D10.0 fusionné** (GO limité, #122), **D10.1 en revue** (#135), **D10.2 implémenté** (confinement `utsushi-decode.exe`, `--diag` derrière `dev-diag`, documentation à jour), aucune dépendance ajoutée. Document vivant, mis à jour par pull request.

Méthode (`docs/METHODE.md`) : ce cadrage fixe l'intention, le périmètre, les capacités minimales, les risques, les seuils de performance, les critères GIVEN/WHEN/THEN (qui deviennent des tests), le hors périmètre, les alternatives écartées et un découpage en petits sous-lots vérifiés, précédé d'un micro-spike pour lever les inconnues bloquantes.

## 1. Intention

Activer le **confinement par le système d'exploitation (AppContainer sous Windows)** sur les processus fils d'Utsushi qui traitent des fichiers média non fiables, conformément à :
- la décision **D10** du 2026-12-11 (`docs/LOT-2.md:48,82`) : AppContainer fait l'objet d'un lot séparé, placé **après** le protocole IPC v2 (sous-lot 2.1, fusionné dans `main`), et **la performance prime** (coût mesuré, seuils fixés avant de coder) ;
- le prérequis de sécurité du **lot formats** (`docs/LOT-FORMATS.md:25,231,251-253`) et du **micro-spike F.2** (`docs/SPIKE-F2.md`, PR #112) : D10 est obligatoire avant d'exposer les nouveaux parseurs (MKV, MOV, puis audio/vidéo libre) à des fichiers non fiables.

### État réel constaté dans le code (`main`)

Aujourd'hui, les fils sont séparés mais **non confinés par le système** (`docs/MODELE-MENACE.md:34`, `docs/PROCESSUS.md:74`) :
- `Supervisor::spawn` (`crates/utsushi-process/src/child.rs:46-69`) délègue à `launch::launch` (`crates/utsushi-process/src/launch.rs:102-171`), qui crée deux tubes anonymes (`launch.rs:108-111,290-302`) et appelle `CreateProcessW` (`launch.rs:145-157`) avec `DETACHED_PROCESS`, `hStdError = 0` et quatre attributs (`launch.rs:122-130`) :
  - `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (C35 : uniquement les deux extrémités de tube `stdin`/`stdout`, `launch.rs:118,126`) ;
  - `PROC_THREAD_ATTRIBUTE_JOB_LIST` (C34 : `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` et `JOB_OBJECT_UILIMIT_HANDLES`, `crates/utsushi-process/src/job.rs:28-54`) ;
  - `PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY` (C36 : `CHILD_PROCESS_RESTRICTED`, `launch.rs:41,120,128`) ;
  - `PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY` (C36 : CFG + `IMAGE_LOAD_NO_REMOTE_ALWAYS_ON`, `launch.rs:43-45,119,129`).
- Le fichier média est dupliqué après lancement par `launch::duplicate_read_only` (`launch.rs:186-203`) avec `FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE` (C14) et pris côté fils par `child_side::take_handed_file` (`crates/utsushi-process/src/child_side.rs:40-60`).
- Chaque fils appelle `child_side::restrict_dll_search()` en première instruction (`crates/utsushi-analyze/src/child_main.rs:23`, `crates/utsushi-media/src/main.rs:19`, `child_side.rs:25-28`).
- **Limites actuelles** : les fils tournent avec le même compte, la même intégrité et le même environnement (`lpEnvironment = None`, `launch.rs:152`, `docs/PROCESSUS.md:78`) que le principal. Un fils compromis peut retrouver le chemin du fichier via `GetFinalPathNameByHandle`, ouvrir n'importe quel fichier du compte utilisateur, ouvrir une socket réseau ou se connecter au tube nommé de l'instance unique.

---

## 2. Périmètre : processus confinés et hors périmètre

| Processus | Binaire et point de lancement | Confiné dans D10 ? | Raison |
|---|---|---|---|
| **Analyse** | `utsushi-analyze-child.exe` (`crates/utsushi-analyze/src/child_main.rs:16`), lancé par `Worker::begin_analysis` (`crates/utsushi-app/src/engine.rs:299-310`) | **Oui (AppContainer sans capacité)** | Lit directement les octets bruts des conteneurs (MP4 aujourd'hui, MKV/MOV/autres dès F.2). N'a besoin ni du disque par chemin, ni du réseau, ni du GPU, ni de Media Foundation. |
| **Décodage** | `utsushi-decode.exe` (`crates/utsushi-media/src/main.rs:17`), lancé par `Worker::begin_decode` (`crates/utsushi-app/src/engine.rs:344-355`) | **Oui (AppContainer sans capacité)** | Expose Media Foundation, les MFT matérielles et les pilotes GPU à des flux média hostiles. Doit rester sans accès disque par chemin ni réseau. |
| **Principal (broker)** | `utsushi.exe` (`crates/utsushi-app`) | **Non (hors périmètre)** | Ouvre les fichiers choisis par l'utilisateur (`engine.rs:300`), affiche les dialogues système, gère préférences/récents/exclusions (`utsushi-store`), tient le tube d'instance unique (`crates/utsushi-app/src/single/server.rs:92`), lance `explorer.exe` (`crates/utsushi-app/src/app.rs:135`) et ne lit jamais d'octets média (`docs/MODELE-MENACE.md:37`). Le confiner obligerait à lui accorder des capacités disque qui annuleraient l'isolation. |
| **CLI dev d'analyse** | `utsushi-analyze.exe` (feature `dev-cli`, `crates/utsushi-analyze/src/main.rs:5`) | **Non (hors périmètre)** | Outil de développement non livré qui prend un chemin en argument. |

Point particulier sur `utsushi-decode.exe` : l'argument de développement `--diag <fichier>` (`crates/utsushi-media/src/lib.rs:67-90`) écrit dans un fichier ouvert par chemin (`crates/utsushi-media/src/decoder.rs:41`). Sous AppContainer sans accès disque, cette ouverture échoue ; D10.2 le place derrière une fonctionnalité de compilation de développement, absente du binaire livré (décision section 9, critère CD12).

---

## 3. Capacités minimales par processus

Les deux processus fils sont lancés en AppContainer avec **zéro capacité** (`SECURITY_CAPABILITIES { AppContainerSid, Capabilities: null, CapabilityCount: 0 }`) : aucun droit réseau (`internetClient`, `privateNetworkClientServer`), aucun droit sur les bibliothèques utilisateur, aucune capacité facultative.

**Portée réelle du confinement** : un AppContainer sans capacité bloque l'accès aux fichiers du compte utilisateur, au réseau et aux processus d'intégrité moyenne, mais **ne constitue pas un isolement absolu**. Il conserve les accès inhérents à un AppContainer Windows : ressources portant une ACE `ALL APPLICATION PACKAGES` (bibliothèques système, extensions Store, objets système en lecture) ou une ACE accordée au SID propre du profil AppContainer, activation COM/WinRT autorisée aux AppContainers, clés de registre lisibles par `ALL APPLICATION PACKAGES` ou par le SID du profil, et lecture/écriture dans son propre dossier de stockage local de profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>` et sa sous-clé de registre dédiée). Le confinement complète donc les garde-fous existants (moindre privilège, validation IPC, Job Object) sans s'y substituer.

### Profils AppContainer

Deux profils distincts recommandés (par exemple `utsushi.analyze` et `utsushi.decode`, aucun chemin ni identifiant utilisateur dans le nom) afin d'empêcher tout échange latéral entre le processus d'analyse et celui de décodage. Les exécutables fils doivent résider dans un emplacement déjà lisible et exécutable par l'AppContainer (par exemple `Program Files` avec `ALL APPLICATION PACKAGES:(RX)` en version installée, lot 4) ; Utsushi ne modifie aucune ACL sur le disque (décision 3, section 9).

### Matrice des accès réels

| Ressource | `utsushi-analyze-child.exe` | `utsushi-decode.exe` | Mécanisme dans le code |
|---|---|---|---|
| **Fichier média** | Poignée en lecture seule uniquement | Poignée en lecture seule uniquement | `launch::duplicate_read_only` (`launch.rs:186-203`, `FILE_READ_DATA \| FILE_READ_ATTRIBUTES \| SYNCHRONIZE`, sans héritage), transmise dans `Open`, prise par `child_side::take_handed_file` (`child_side.rs:40-60`). Aucun accès par chemin. |
| **Canal IPC principal <-> fils** | Deux tubes anonymes hérités (`stdin`/`stdout`) | Deux tubes anonymes hérités (`stdin`/`stdout`) | `CreatePipe` (`launch.rs:108-111,290-302`) + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` (`launch.rs:118,126`). **Précision** : l'IPC principal <-> fils utilise des **tubes anonymes**, pas un tube nommé. Le tube nommé (`crates/utsushi-app/src/single/server.rs:92`) sert uniquement à l'instance unique entre deux `utsushi.exe` et refuse les clients d'intégrité inférieure (`server.rs:249`, `MODELE-MENACE.md:60`). |
| **Futur canal de paquets (F.2)** | Poignée anonyme (tube ou section mémoire partagée), si retenu en F.2a | Poignée anonyme correspondante | Ne jamais passer par un objet nommé global ; dupliquer ou hériter explicitement par `Supervisor` (hors périmètre D10, contrainte d'interface pour F.2a). |
| **GPU / D3D11 et DXGI** | **Aucun** | Adaptateur par LUID, D3D11 vidéo, pool NV12 partagé + fence | `CreateDXGIFactory1`, `EnumAdapterByLuid`, `D3D11CreateDevice` (`crates/utsushi-media/src/gpu.rs:100-116`). **Modèle réel** : c'est le **fils** (`utsushi-decode.exe`) qui crée les textures NV12 et la fence partagées via `CreateSharedHandle` (`crates/utsushi-media/src/gpu.rs:179-192`) - et non le principal comme l'indique encore `docs/MODELE-MENACE.md:53` (à corriger en D10.2) -, puis le principal les importe par `Child::import_handle` (`crates/utsushi-process/src/child.rs:136`, qui délègue à `launch::import_handle`, `launch.rs:215-237`) et `ID3D12Device::OpenSharedHandle` (`crates/utsushi-render/src/d3d.rs:67-96`) avec droits bornés et revalidation. **Risque résiduel** : la surface d'attaque des pilotes GPU (mode utilisateur et noyau) reste exposée au fils de décodage et n'est pas éliminée par AppContainer. |
| **Media Foundation et MFT** | **Aucun** | COM MTA + `MFStartup` + `IMFDXGIDeviceManager` + `IMFSourceReader` / MFT système | `Runtime::start` (`crates/utsushi-media/src/lib.rs:42-53`), `gpu.rs:124-135`, `source.rs`. |
| **Réseau (TCP/UDP)** | **Aucun** | **Aucun** | Bloqué par l'absence de capacité réseau AppContainer (prouvé en TCP et UDP par CD4, en complément de C18). La résolution DNS via le résolveur système Windows (`getaddrinfo` / `DnsQuery`) n'a pas de test automatisé déterministe hors ligne (limite notée en section 10). |
| **Disque par chemin** | **Aucun fichier utilisateur** (hors `System32` / `ALL APPLICATION PACKAGES` et stockage propre du profil AppContainer) | **Aucun fichier utilisateur** (hors `System32` / `ALL APPLICATION PACKAGES`, pilotes/extensions système et stockage propre du profil AppContainer) | Bloqué par le jeton AppContainer ; `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)` conservé (C17). |
| **Environnement et dossier de travail** | Bloc minimal (variables système strictement nécessaires), dossier neutre | Bloc minimal (variables système strictement nécessaires), dossier neutre | Remplace `lpEnvironment = None` (`launch.rs:152`, limite notée dans `docs/PROCESSUS.md:78`). Aucune variable utilisateur (`USERPROFILE`, `APPDATA`, jetons, proxy) exposée aux fils. |
| **Politiques et Job Object existants** | Conservés (C34, C35, C36, `DETACHED_PROCESS`, `hStdError = 0`) | Conservés (C34, C35, C36, `DETACHED_PROCESS`, `hStdError = 0`) | `launch.rs:122-138`, `job.rs:28-54`. |

---

## 4. Risques et compatibilité

| Risque | Détail et preuve dans le dépôt | Stratégie de levée |
|---|---|---|
| **R1 - Partage GPU D3D11 -> D3D12 depuis un AppContainer (inconnue bloquante)** | `spikes/s12a-poignee/RAPPORT.md:8-9,23` a prouvé le décodage H.264 et HEVC en AppContainer sans capacité, **mais pas le partage de textures NV12 (`SHARED_NTHANDLE`) ni de fences vers le principal** (`RAPPORT.md:82-83`, `MODELE-MENACE.md:70-71`). Les `CreateSharedHandle` passent actuellement `None` comme `SECURITY_ATTRIBUTES` (`gpu.rs:180,191`). | Vérifier en **D10.0** l'enchaînement complet : `CreateSharedHandle` dans le fils AppContainer -> `DuplicateHandle` (`launch::import_handle`) -> `ID3D12Device::OpenSharedHandle` dans le principal, lecture GPU et attente fence. Si `None` échoue, tester un descripteur explicite accordant l'accès au SID du principal. |
| **R2 - MFT matérielles et extensions du Microsoft Store (HEVC, VP9, AV1) hors MSIX** | Les extensions Store résident sous `WindowsApps` avec des ACL `ALL APPLICATION PACKAGES`. En `s12a`, `HEVCVideoExtension` a fonctionné en AppContainer sur une machine (Windows 11, RTX 5070 Ti), mais le comportement avec `SetDefaultDllDirectories(SYSTEM32)` + AppContainer + extensions VP9/AV1 ou sur d'autres pilotes (Intel, AMD) reste à éprouver. Un repli silencieux en décodage logiciel violerait D2. | Vérifier en **D10.0** que `MF_SA_D3D11_AWARE == 1` et la sortie `IMFDXGIBuffer` NV12 sans `Map` tiennent sous AppContainer pour H.264 et HEVC (et VP9/AV1 si installés sur le poste), et documenter ce qui reste non vérifié (autres GPU, Windows 10). |
| **R3 - Combinaison des 5 attributs `CreateProcessW`** | `s12a` n'a testé que 2 attributs (`SECURITY_CAPABILITIES` + `HANDLE_LIST`, `spikes/s12a-poignee/src/appcontainer.rs:69-92`). Le produit en a déjà 4 (`HANDLE_LIST`, `JOB_LIST`, `CHILD_PROCESS_POLICY`, `MITIGATION_POLICY`, `launch.rs:122-130`) avec `DETACHED_PROCESS`. | Valider la combinaison des 5 attributs + bloc d'environnement minimal en **D10.0** avant toute intégration. |
| **R4 - Gestion du profil et droits du dossier des binaires (mode portable)** | `spikes/s12a-poignee/src/appcontainer.rs:50-60,133` appelle `icacls.exe` (lent, fragile) et supprime le profil à chaque sortie (incompatible avec deux lancements concurrents et coûteux en latence). Hors `Program Files` (mode portable ou `target\debug`), le dossier des binaires n'a pas toujours l'ACE `ALL APPLICATION PACKAGES:(RX)`. | Utiliser un profil persistant créé de façon idempotente (`CreateAppContainerProfile` puis `DeriveAppContainerSidFromAppContainerName` sur `HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS)`), sans `DeleteAppContainerProfile` en fin de lecture et **sans aucune modification d'ACL** (zéro `icacls`, zéro code ACL Win32). En version installée (`Program Files`, lot 4), `ALL APPLICATION PACKAGES:(RX)` est déjà présent. En version portable, si le dossier des binaires n'est pas lisible par l'AppContainer, Utsushi refuse de démarrer le confinement avec un message clair (quoi, pourquoi, que faire : installer via l'installateur ou déplacer le dossier dans un emplacement lisible), sans chemin dans le journal (section 9, CD11 et CD15). |
| **R5 - Cache de shaders et fichiers temporaires des pilotes GPU** | Certains pilotes GPU écrivent un cache de shaders dans `%LOCALAPPDATA%`. Dans un AppContainer, seul le dossier local du profil AppContainer est inscriptible ; un pilote mal conçu peut échouer ou ralentir l'initialisation D3D11 si l'environnement ne lui convient pas. | Mesurer l'initialisation à froid et à chaud en **D10.0** avec bloc d'environnement minimal et comparer les temps de 1re image. |
| **R6 - Compatibilité Windows 10 et Windows 11** | AppContainer existe depuis Windows 8, mais les politiques d'atténuation combinées, WDDM (2.7 sur Win10 vs 3.x sur Win11) et les extensions Store peuvent différer. | Cibler Windows 10 (1903+) et Windows 11 ; signaler explicitement dans les rapports ce qui n'est testé que sur Windows 11. |
| **R7 - Limite des runners CI (sans GPU)** | Les runners GitHub Actions Windows n'ont pas de GPU matériel (`spikes/s12a-poignee/RAPPORT.md:87-88`). | Exécuter en CI tous les tests AppContainer sans GPU (`utsushi-process`, `utsushi-analyze-child`, refus disque/réseau/tube/environnement) ; exécuter les tests GPU/MF et les mesures de performance sur poste local et joindre les résultats dans la PR. |

---

## 5. Coût en performance à mesurer et seuils (D10)

La décision **D10** (`docs/LOT-2.md:48`) impose : **la performance prime**. Avant tout code produit (D10.1 / D10.2), le micro-spike **D10.0** mesure le coût réel en comparant **hors AppContainer** (référence `main`) contre **avec AppContainer** (profil déjà créé, puis 1er lancement à froid séparé) sur la même machine et les mêmes vidéos synthétiques (MP4 H.264 1080p, HEVC 1080p, HEVC 4K ; 30 itérations, médiane et P95).

### Seuils validés (décision du 2026-12-13)

| Indicateur | Mesure | Seuil maximal acceptable (surcoût AppContainer vs référence) |
|---|---|---|
| **Démarrage d'un fils (chaud, profil existant)** | `Supervisor::spawn` -> réception de `Hello` | `<= +15 ms` (médiane), `<= +30 ms` (P95) |
| **Premier démarrage à froid (création du profil)** | 1re exécution uniquement | `<= +100 ms` (payé une seule fois par installation) |
| **Latence d'ouverture -> 1re image GPU** | `Open` -> `PoolInit` + `OpenSharedHandle` + 1er `FrameReady` | `<= +20 ms` (médiane) |
| **Latence de seek** | 30 seeks (H.264 et HEVC), médiane et P95 | `<= +5 ms` (médiane) |
| **Voie GPU et débit (D2)** | Images NV12 sur GPU, lecture 1080p60 et 4K60 | **0 repli CPU** (100 % `IMFDXGIBuffer` NV12), **0 image sautée supplémentaire** |
| **CPU en lecture** | % CPU moyen (`utsushi.exe` + `utsushi-decode.exe`) | `<= +1 point` de CPU (ou `<= +5 %` relatif) |
| **Mémoire privée par fils** | `WorkingSet` / `PagefileUsage` | `<= +10 Mo` par processus fils |
| **Fuites de poignées / mémoire** | 30 seeks H.264 et HEVC | **0 nouvelle fuite** par rapport à la référence (`docs/DECODAGE.md:62-72`) |

**Règle d'arrêt (D10)** : si un indicateur dépasse son seuil lors de D10.0, l'intégration est arrêtée et les chiffres sont soumis à l'utilisateur pour décider (optimisation, ex. pré-chauffage ou ajustement ciblé, ou révision du seuil). Le confinement n'est jamais déployé en silence au-delà du seuil.

---

## 6. Critères d'acceptation (GIVEN / WHEN / THEN)

Données de test fictives uniquement (fichiers canaris `ZZ-TEST-*` dans un répertoire temporaire nettoyé après le test). Chaque critère devient un test automatisé.

- **CD1 (jeton AppContainer sans capacité, vérifié côté principal et côté fils)** : GIVEN `utsushi-analyze-child.exe` ou `utsushi-decode.exe` lancé par `Supervisor::spawn` WHEN le processus principal inspecte le jeton du fils (via `OpenProcessToken` sur la poignée du fils et `GetTokenInformation` avec `TokenIsAppContainer`, `TokenCapabilities` et `TokenIntegrityLevel`) et que le fils interroge son propre jeton THEN `TokenIsAppContainer` vaut `1`, `CapabilityCount` vaut `0` et le niveau d'intégrité est bas (`SECURITY_MANDATORY_LOW_RID`).
- **CD2 (refus lecture disque par chemin)** *(cas de refus)* : GIVEN un fichier canari `ZZ-TEST-secret.txt` dans `%TEMP%` et un fichier média de test dont le test a préalablement vérifié que les droits effectifs accordent la lecture au compte utilisateur courant mais refusent la lecture à chaque profil AppContainer (`utsushi.analyze` et `utsushi.decode`, en vérifiant les droits effectifs du SID propre de chaque profil et pas seulement l'absence d'ACE `ALL APPLICATION PACKAGES`), et un processus fils confiné de chaque profil ayant reçu une poignée de fichier valide par `Open` WHEN il tente d'ouvrir `ZZ-TEST-secret.txt` par chemin ou de rouvrir le fichier média après avoir appelé `GetFinalPathNameByHandle` sur la poignée reçue THEN Windows refuse l'ouverture (`ERROR_ACCESS_DENIED`) pour chaque profil.
- **CD3 (refus écriture disque)** *(cas de refus)* : GIVEN des cibles de test dans `%TEMP%` (dossier canari `ZZ-TEST-write`) et le dossier/fichier média dont le test a préalablement vérifié que les droits effectifs accordent l'écriture au compte utilisateur courant mais la refusent à chaque profil AppContainer (`utsushi.analyze` et `utsushi.decode`, en vérifiant les droits effectifs du SID propre de chaque profil et pas seulement l'absence d'ACE `ALL APPLICATION PACKAGES`), ainsi que le dossier des exécutables et la poignée dupliquée en lecture seule WHEN un processus fils confiné de chaque profil tente d'y créer ou d'y écrire un fichier (hors stockage local propre au profil AppContainer) ou d'écrire dans la poignée dupliquée THEN Windows refuse l'opération (`ERROR_ACCESS_DENIED`) pour chaque profil.
- **CD4 (refus réseau TCP et UDP)** *(cas de refus, ajusté suite au spike D10.0, `spikes/d10-appcontainer/RAPPORT.md:122, 125`)* : GIVEN aucune exemption de boucle locale enregistrée pour les profils `utsushi.*` (vérifiée par le test), un serveur de test local lancé par le test sur `127.0.0.1` (et `::1` si disponible) en TCP et en UDP, et un témoin non confiné dont le test vérifie préalablement qu'il atteint réellement ce serveur (connexion TCP acceptée et datagrammes UDP bien reçus par le serveur) WHEN un processus fils confiné de chaque profil tente une connexion TCP et un envoi de datagramme UDP vers ce même serveur local (ainsi qu'une tentative hors boucle locale sur `192.0.2.1` et `2001:db8::1`) THEN Windows bloque la connexion TCP (`WSAEACCES` / refus réseau AppContainer) et, pour l'UDP (jugé sur l'effet car Windows filtre silencieusement le datagramme tout en pouvant renvoyer `Ok(4)` côté client sous AppContainer, `RAPPORT.md:122, 125`), aucun datagramme ni aucune connexion TCP du fils confiné n'est reçu par le serveur local (le test documente explicitement le comportement en cas d'exemption loopback système externe).
- **CD5 (refus accès au principal et au tube d'instance unique)** *(cas de refus)* : GIVEN `utsushi.exe` tenant son tube nommé d'instance unique (`crates/utsushi-app/src/single/server.rs:92,249`) et un fils confiné WHEN le fils tente d'ouvrir ce tube nommé ou d'ouvrir le processus principal via `OpenProcess` avec `PROCESS_VM_READ`, `PROCESS_VM_WRITE`, `PROCESS_DUP_HANDLE` ou `PROCESS_CREATE_THREAD` THEN Windows refuse chaque accès (`ERROR_ACCESS_DENIED`).
- **CD6 (environnement minimal)** *(ajusté suite au spike D10.0, `spikes/d10-appcontainer/RAPPORT.md:20`)* : GIVEN une variable canari `UTSUSHITEST_SECRET` et les variables utilisateur (`USERPROFILE`, `APPDATA`, `PATH`) présentes dans le processus principal WHEN un fils confiné lit son environnement THEN seules les variables système strictement nécessaires (`ComSpec`, `SystemDrive`, `SystemRoot`, `WINDIR`) ainsi que `LOCALAPPDATA`, `TEMP` et `TMP` pointant vers le stockage isolé du profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>\AC` et `AC\Temp`, requis par `CreateProcessW` sous AppContainer sous peine de `ERROR_ENVVAR_NOT_FOUND`, `RAPPORT.md:20`) sont présentes ; `USERPROFILE`, `APPDATA`, `PATH` et `UTSUSHITEST_SECRET` sont exclues. Ces valeurs (qui contiennent le nom du compte Windows) n'apparaissent jamais dans un journal, un message d'erreur, `--diag` ni une capture (vérifié par tests sur les messages d'erreur et la sortie de `--diag`).
- **CD7 (chaîne nominale analyse + décodage GPU + partage D3D12)** : GIVEN un fichier MP4 H.264 synthétique et (si l'extension HEVC est présente) un fichier MP4 HEVC synthétique WHEN le principal lance `utsushi-analyze-child` puis `utsushi-decode` confinés THEN la sonde retourne les métadonnées exactes, `utsushi-decode` décode en matériel D3D11 sans retour CPU (D2), crée les poignées partagées (`gpu.rs:179-192`), le principal les importe (`child.rs:136`) et les ouvre en D3D12 (`OpenSharedHandle`), la première image a la même empreinte que hors AppContainer, et 30 seeks réussissent sans nouvelle fuite.
- **CD8 (refus par défaut en cas d'échec du confinement)** *(cas d'erreur)* : GIVEN un échec d'initialisation du profil AppContainer ou de `CreateProcessW` avec `SECURITY_CAPABILITIES` (testé pour `utsushi-analyze-child.exe` en D10.1 et pour `utsushi-decode.exe` en D10.2) WHEN `Supervisor::spawn` est appelé THEN il renvoie une erreur typée et ne lance **jamais** le processus fils hors AppContainer (aucun repli silencieux non confiné).
- **CD9 (respect des seuils de performance D10)** : GIVEN le banc de mesure comparatif (section 5) WHEN il est exécuté sur poste avec GPU THEN tous les indicateurs mesurés restent sous les seuils validés.
- **CD10 (non-régression des garde-fous existants)** : GIVEN un fils confiné en AppContainer WHEN on exécute les contrôles de non-régression de `utsushi-process` (C8, C13, C14, C15, C17, C34, C35, C36) sans réutiliser les variantes qui font écrire le fils par chemin (`crates/utsushi-process/tests/processus.rs:173-182` et `494-526`, remplacées pour le cas confiné par une remontée de résultat via IPC ou poignée transmise) THEN tous les contrôles passent sans affaiblir ni désactiver aucun test existant.
- **CD11 (refus en version portable si le dossier des binaires n'est pas lisible par l'AppContainer)** *(cas de refus)* : GIVEN une exécution portable placée dans un dossier temporaire `ZZ-TEST-portable-bloque` contenant les binaires fils dont les droits effectifs n'accordent pas la lecture/exécution au profil AppContainer ciblé (même si l'utilisateur courant peut en modifier l'ACL ; testé pour `utsushi-analyze-child.exe` en D10.1 puis rejoué pour `utsushi-decode.exe` en D10.2) WHEN `utsushi.exe` tente de lancer le confinement THEN il refuse de démarrer le confinement avec un message clair (quoi, pourquoi, que faire : installer via l'installateur ou déplacer le dossier dans un emplacement lisible), ne lance jamais le fils hors AppContainer, ne modifie aucun droit sur le disque (DACL identique avant/après), et aucun chemin de dossier ou de fichier n'est écrit dans le journal.
- **CD12 (absence de `--diag` dans le binaire livré)** *(cas de refus)* : GIVEN `utsushi-decode.exe` compilé dans sa configuration livrée (sans la fonctionnalité de compilation de développement) WHEN le binaire est lancé avec un `--luid` hexadécimal valide et `--diag ZZ-TEST-diag.log` (`crates/utsushi-media/src/lib.rs:86-90`, `decoder.rs:41`) THEN l'option `--diag` est rejetée avec un code de sortie non nul et aucun fichier `ZZ-TEST-diag.log` n'est créé sur le disque.
- **CD13 (isolation latérale entre AppContainers)** *(cas de refus)* : GIVEN deux fils confinés lancés simultanément avec des profils AppContainer distincts (`utsushi.analyze` et `utsushi.decode`), ainsi qu'un autre AppContainer tiers de test WHEN un fils tente d'ouvrir le processus de l'autre fils (`OpenProcess`), d'accéder à un objet nommé ou au stockage local du profil de l'autre fils ou de l'AppContainer tiers THEN Windows refuse l'accès (`ERROR_ACCESS_DENIED` ou objet introuvable dans son espace de noms isolé).
- **CD14 (résistance du principal à un fils compromis)** *(cas de refus / résilience)* : GIVEN un fils confiné (ou harnais simulant un fils compromis) WHEN il envoie au principal des trames IPC malformées, hors bornes, hors époque ou en rafale (épuisement de ressources), ou annonce dans `PoolInit` des poignées GPU hostiles (valeur invalide, objet non-GPU, accès excessif, dimensions/slots/fence hors bornes) THEN le principal rejette les trames et poignées sans paniquer ni divulguer de données, termine le fils dans le délai prévu et reste opérationnel. (Risque résiduel documenté : une faille interne du pilote GPU ou de D3D11/DXGI reste hors de portée du confinement AppContainer.)
- **CD15 (démarrage en version portable dans un dossier lisible par l'AppContainer)** : GIVEN une exécution portable placée dans un dossier temporaire `ZZ-TEST-portable-lisible` contenant les binaires fils dont l'ACL accorde déjà la lecture/exécution au profil AppContainer ciblé (ex. `ALL APPLICATION PACKAGES:(RX)` ; testé pour `utsushi-analyze-child.exe` en D10.1 puis rejoué pour `utsushi-decode.exe` en D10.2) WHEN `utsushi.exe` lance un fils confiné THEN le lancement en AppContainer réussit, le fils répond à `Hello` et aucun droit n'est modifié sur le disque (DACL identique avant/après).

---

## 7. Hors périmètre et alternatives écartées

### Hors périmètre
- Confinement du processus principal `utsushi.exe` (broker).
- Empaquetage MSIX ou distribution Microsoft Store (AppContainer est utilisé hors paquet MSIX).
- Confinement macOS (service XPC / sandbox) et Linux (Landlock / seccomp) : traités lors des lots de portage correspondants.
- Confinement d'éventuels modules/plugins externes (lot séparé F.6, `docs/LOT-FORMATS.md:207`).
- Modification du protocole IPC v2 ou ajout d'un canal de paquets pour F.2 (traité dans F.2a).
- Signature de code Authenticode (#20).

### Alternatives écartées
- **Job object seul (état actuel)** : déjà en place (`crates/utsushi-process/src/job.rs`), tue les fils à la fermeture du principal et bloque les handles UI, mais ne bloque ni la lecture/écriture des fichiers de l'utilisateur ni le réseau (`docs/PROCESSUS.md:74`).
- **Low Integrity Level (Low IL) seul** : empêche l'écriture sur les objets d'intégrité moyenne, mais laisse la lecture de la quasi-totalité du disque utilisateur et les connexions réseau sortantes ouverts (ne couvre ni la menace 1 en confidentialité ni la menace 7).
- **Restricted Token sans AppContainer** : configuration fragile avec COM, Media Foundation et les pilotes GPU ; ne dispose pas du SID `ALL APPLICATION PACKAGES` requis par les pilotes et les extensions du Store.
- **Sandbox tierce (ex. Chromium Sandbox)** : dépendance C++ lourde à maintenir et auditer, alors que les API Win32 AppContainer natives sont déjà exposées par la crate `windows` du workspace sans aucune nouvelle dépendance.
- **Ajout automatique d'une ACE `(RX)` sur le dossier des binaires en mode portable (API Win32 ou `icacls`)** : écarté (décision utilisateur du 2026-12-13 suite à la revue de sécurité) ; expose à une course TOCTOU (jonction ou remplacement du dossier avant modification d'ACL) et propage des droits par héritage aux fichiers voisins du dossier portable.

---

## 8. Découpage en sous-lots

```mermaid
flowchart LR
  D100["D10.0 Micro-spike GPU/D3D12 + mesures perf"] --> D101["D10.1 Socle utsushi-process + utsushi-analyze-child"]
  D101 --> D102["D10.2 Confinement utsushi-decode + recette GPU"]
  D102 --> F2["F.2 Demultiplexeurs MKV / MOV (debloque)"]
```

| Sous-lot | Objectif et livrable | Effort indicatif | Vérification |
|---|---|---|---|
| **D10.0 - Micro-spike de levée de risques et mesures** | Code jetable (`spikes/d10-appcontainer/`), hors binaires livrés : prouver `CreateSharedHandle` (fils AppContainer) -> `DuplicateHandle` -> `ID3D12Device::OpenSharedHandle` (principal), les 5 attributs `CreateProcessW` + environnement minimal + `SetDefaultDllDirectories`, H.264/HEVC (et VP9/AV1 si présents), et produire le rapport chiffré avant/après face aux seuils D10 (**verdict GO / NO-GO**). | 1 à 2 j | Exécution locale sur poste avec GPU ; rapport `spikes/d10-appcontainer/RAPPORT.md`. |
| **D10.1 - Socle AppContainer + `utsushi-analyze-child.exe`** | Intégrer dans `utsushi-process` le profil AppContainer idempotent (API Win32, sans `icacls` ni modification d'ACL), le refus propre avec message clair sans chemin dans le journal si le dossier des binaires n'est pas lisible par l'AppContainer en mode portable (CD11, CD15), `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`, le bloc d'environnement minimal et le refus par défaut (CD8). Activer sur `utsushi-analyze-child.exe`. | 2 à 3 j | Tests automatisés **en CI Windows (sans GPU)** sur `utsushi-analyze-child.exe` : CD1, CD2, CD3, CD4, CD5, CD6, CD8, CD10, CD11, CD13, CD14 (volet IPC / épuisement), CD15. |
| **D10.2 - Confinement de `utsushi-decode.exe` + mise à jour doc** | Activer AppContainer (profil dédié) sur `utsushi-decode.exe` (y compris le fils recréé par le recyclage à la pause de #131), placer `--diag` (`crates/utsushi-media/src/lib.rs:86`, `decoder.rs:41`) derrière une fonctionnalité de compilation de développement absente du binaire livré (CD12), appliquer l'éventuel ajustement `CreateSharedHandle` issu de D10.0, mettre à jour `docs/MODELE-MENACE.md` (lever les « Non vérifié » couverts et corriger la ligne 53 : le fils crée les ressources GPU), `docs/PROCESSUS.md` et `CHANGELOG.md`. | 2 à 3 j | CI verte (tests sans GPU sur `utsushi-decode.exe` : CD1 à CD6, CD8, CD11, CD12, CD13, CD14 poignées hostiles, CD15) + validation locale GPU : CD7 (H.264/HEVC, 30 seeks), CD9 (seuils perf), recette `utsushi.exe`. |

**Vie privée (RGPD)** : aucune nouvelle donnée personnelle collectée ni stockée. Les noms de profils AppContainer sont des constantes techniques sans donnée personnelle ; leur suppression à la désinstallation sera documentée. Le confinement renforce la protection des données personnelles en empêchant tout fils compromis de lire les fichiers ou les variables d'environnement de l'utilisateur.

---

## 9. Décisions du 2026-12-13

Tranchées par le pilote (sous l'autonomie donnée par l'utilisateur) avant D10.0 :

1. **Seuils de performance (section 5)** : acceptés tels que proposés (`+15 ms` lancement chaud, `+20 ms` 1re image, `+5 ms` seek, 0 repli CPU, `+1 pt` CPU, `+10 Mo` RAM), avec la règle d'arrêt GO/NO-GO en D10.0.
2. **Découpage (section 8)** : accepté tel quel : D10.0 (micro-spike) -> D10.1 (socle + `utsushi-analyze-child`) -> D10.2 (`utsushi-decode` + GPU).
3. **Mode portable et droits du dossier des binaires (décision utilisateur)** : **aucune modification automatique des droits** (pas d'ajout d'ACE, zéro code ACL). En version portable, si le dossier des binaires n'est pas lisible par l'AppContainer, Utsushi refuse de démarrer le confinement avec un message clair (quoi, pourquoi, que faire : installer via l'installateur ou déplacer le dossier dans un emplacement lisible), sans chemin dans le journal (critères **CD11** et **CD15**). La version installée (`Program Files`, lot 4) reste inchangée.
4. **Argument `--diag <fichier>` de `utsushi-decode`** (`crates/utsushi-media/src/lib.rs:86`) : passe derrière une fonctionnalité de compilation de développement, absente du binaire livré (critère **CD12**).

---

## 10. Non vérifié dans ce cadrage

- Le partage de textures GPU NV12 et de fences (`CreateSharedHandle` -> `DuplicateHandle` -> `ID3D12Device::OpenSharedHandle`) depuis un processus en AppContainer sans capacité (objet principal de **D10.0**).
- La compatibilité des 5 attributs `CreateProcessW` simultanés avec `DETACHED_PROCESS` et un bloc d'environnement minimal (objet de **D10.0**).
- **Réserve D10.0 - endurance 300 seeks en HEVC 4K** : lors du spike D10.0 (`spikes/d10-appcontainer/RAPPORT.md`, verdict GO LIMITÉ), le contrôle obligatoire sur 30 seeks (section 5) est validé sur H.264 1080p, HEVC 1080p et HEVC 4K, et l'endurance sur 300 seeks est validée en H.264 1080p et HEVC 1080p, mais reste **non concluante** sur 300 seeks en HEVC 4K en raison de la variance propre de Media Foundation en 4K (cf. #124 et le recyclage de `utsushi-decode` à la pause > 5000 poignées livré dans #131). Le recyclage de #131 relancera également `utsushi-decode.exe` en AppContainer dès D10.2.
- Le comportement sur **Windows 10** et sur d'autres pilotes GPU (Intel, AMD) : les mesures antérieures (`spikes/s12a-poignee/RAPPORT.md`, `docs/SPIKE-F2.md`) proviennent d'un seul poste Windows 11 avec GPU NVIDIA RTX 5070 Ti.
- Le fonctionnement des extensions du Microsoft Store autres que HEVC (VP9, AV1) sous AppContainer hors paquet MSIX.
- Le surcoût exact du confinement sur un lancement à chaud avec profil persistant (objet de **D10.0**).
- Le blocage de la résolution DNS via le résolveur système Windows (`getaddrinfo` / `DnsQuery`) : CD4 prouve de façon déterministe hors ligne le blocage des sockets TCP et UDP (boucle locale avec témoin non confiné et adresses hors boucle locale), mais aucun test automatisé fiable hors ligne n'est retenu pour le résolveur système (`getaddrinfo` ne permet pas de cibler un serveur DNS local sur port éphémère sans dépendre d'Internet ni du fichier `hosts` ; `DnsQuery_W` et `DNS_CUSTOM_SERVER_TYPE_UDP` ciblent le port 53, souvent occupé ou privilégié, et `DNS_QUERY_REQUEST3` n'est disponible qu'à partir de Windows 11 ; la résolution du nom local de la machine peut être satisfaite localement sans requête réseau). Une vérification ponctuelle avec témoin non confiné via le résolveur système pourra être exécutée en **D10.0** sur poste connecté et consignée dans `RAPPORT.md`.
