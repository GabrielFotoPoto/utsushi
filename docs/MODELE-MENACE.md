# Modèle de menace d'Utsushi (première version)

Statut : première version courte, écrite avant tout code (2026-12-10), revue à la clôture du lot 1 (sous-lot 1.10, 2026-12-13) puis à la clôture du lot D10 (D10.1 et D10.2, 2026-12-14) : l'état de chaque mesure est donné en fin de ligne dans « Menaces et mesures » et dans « Non vérifié ». Elle sera revue à chaque lot qui touche une entrée non fiable ou une frontière de confiance. Sauf mention « réalisé et testé », les mesures décrites sont des **exigences de conception**, pas des fonctions déjà réalisées ni vérifiées.

## Actifs à protéger

| Actif | Pourquoi |
|---|---|
| Le poste et les fichiers de l'utilisateur | un lecteur vidéo ne doit pas permettre l'exécution de code ni la lecture de fichiers hors de ce qui est ouvert |
| La vie privée de l'utilisateur | noms de fichiers, historique de lecture, récents et reprise de lecture sont des données personnelles |
| La disponibilité du lecteur | un fichier piégé ne doit pas figer ni arrêter le lecteur |
| L'intégrité de la chaîne de livraison | dépendances, binaires publiés, mises à jour |

## Entrées non fiables

Toute donnée venant d'un fichier ou d'un dossier est considérée comme hostile.

- **Fichiers média** (MP4, MOV, MKV, WebM, OGG, WAV, FLAC, MP3, AVI, MPEG-TS, flux audio et vidéo, tags ID3/Vorbis) : conteneurs et flux mal formés, tailles annoncées fausses, boucles, profondeur d'imbrication excessive, index démesurés, fichiers énormes.
- **Sous-titres** : SRT, WebVTT et surtout **ASS** (langage de style et de mise en page : polices, dessins vectoriels, balises imbriquées), externes ou intégrés.
- **Polices embarquées dans les fichiers MKV** : les analyseurs de polices sont une source connue de failles.
- **Thèmes** : fichiers de données fournis par des tiers.
- **Métadonnées** : titres, pistes, chapitres, étiquettes (chaînes longues, caractères de contrôle, injection dans les journaux ou l'interface).
- **Noms et chemins de fichiers** : caractères spéciaux, chemins réseau.
- **Commande reçue d'un autre processus du même compte** (instance unique, sous-lot 2.2) : un message sur un tube nommé local, qui porte un chemin et un drapeau. Taille, forme, durée et origine sont hostiles jusqu'à preuve du contraire.

## Frontières de confiance

```
                          --poignée en lecture seule, IPC borné--> [Processus d'analyse, sans aucun droit]
[Utilisateur] --> [Processus principal (broker)]
                          --poignée en lecture seule, IPC borné--> [Processus de décodage matériel, restreint] --> [Système : décodeurs, GPU]
```

Trois processus (décision du 2026-12-10, issue #16). Les contrats IPC des trois frontières existent dès le lot 1 ; le confinement par le système d'exploitation sous Windows (AppContainer sans capacité, profils distincts `utsushi.analyze` et `utsushi.decode`, environnement minimal, refus par défaut sans modification d'ACL) est **réalisé et testé au lot D10 (D10.1 et D10.2)** sur `utsushi-analyze-child.exe` et `utsushi-decode.exe` (recyclage de #131 compris). Le confinement macOS (XPC) et Linux (Landlock / seccomp) reste hors périmètre tant que ces plateformes ne sont pas portées.

- **Canal de l'instance unique (sous-lot 2.2)** : un autre processus, **du même compte**, parle au principal par un tube nommé local (jamais un socket). Il ne peut transmettre que la `Command` de C42 (ouvrir un fichier, plein écran) : aucun pilotage de la lecture (D13). Le compte, la session et l'intégrité sont contrôlés par le système (liste de contrôle d'accès du tube), le contenu par un décodeur strict (`docs/INSTANCE-UNIQUE.md`).
- **Processus principal (broker)** : fenêtre, accessibilité, interface, horloge audio, rendu, préférences. Il est de confiance partielle : il ne lit jamais directement un fichier média, il l'ouvre et en transmet une poignée en lecture seule. C'est lui qui duplique les poignées de textures GPU entre processus.
- **Processus d'analyse, sans aucun droit** : démultiplexage, analyseurs, sous-titres (dont ASS) et polices embarquées. Aucun droit réseau, aucun accès au système de fichiers hors de la poignée reçue. Il est considéré comme **compromettable** : tout ce qu'il renvoie est revalidé par le principal.
- **Processus de décodage matériel, restreint** : Media Foundation (Windows), VideoToolbox (macOS), VA-API (Linux) ; il a accès au GPU et aux décodeurs système, donc des droits plus larges que le processus d'analyse. AppContainer sous Windows, service XPC sandboxé sous macOS, Landlock et seccomp sous Linux (au lot 2 pour Windows). Également **compromettable**.
- **Système d'exploitation, pilotes graphiques, décodeurs système** : hors de notre contrôle ; on réduit leur exposition (voir mesures) mais on ne les considère pas comme dignes de confiance non plus.

## Menaces et mesures

| # | Menace | Mesure prévue |
|---|---|---|
| 1 | Un fichier média piégé exploite une faille d'un analyseur ou d'un décodeur et exécute du code | analyse et décodage dans un processus isolé sans droit réseau ni accès aux fichiers utilisateur, fichier transmis par poignée en lecture seule ; langages sûrs (Rust) pour les analyseurs ; fuzzing des analyseurs ; **réalisé et testé sous Windows au lot D10 (D10.1 et D10.2)** : AppContainer sans capacité (`utsushi.analyze` et `utsushi.decode`), intégrité basse, bloc d'environnement minimal, refus lecture/écriture disque et TCP/UDP, isolation latérale entre profils, refus par défaut sans repli non confiné ni modification d'ACL (`crates/utsushi-process/tests/appcontainer.rs`, `crates/utsushi-analyze/tests/confinement.rs`, `crates/utsushi-media/tests/confinement.rs`) |
| 2 | Le processus isolé est compromis et attaque le principal par l'IPC | messages binaires à longueur préfixée et bornée, file bornée, types énumérés, aucune désérialisation de types arbitraires, tout revalidé côté principal, modèle d'erreur unique |
| 3 | Fichier de grande taille ou boucle qui épuise le processeur ou la mémoire | limites de taille, de profondeur et de durée dans le processus isolé ; le principal peut tuer le processus et le relancer |
| 4 | Sous-titre ASS ou police MKV malveillants | sous-ensemble d'ASS écrit en Rust ; analyse des sous-titres et des polices dans le processus isolé ; polices embarquées limitées en nombre et en taille, jamais installées dans le système |
| 5 | Un thème exécute du code ou lit des fichiers | thèmes en jetons typés TOML validés par un schéma ; aucun `.slint` ni script chargé dynamiquement ; tout fichier non déclaratif est refusé |
| 6 | Chargement d'un décodeur ou d'une DLL piégés (détournement de DLL) | `SetDefaultDllDirectories`, énumération explicite des transformations Media Foundation autorisées, aucun codec tiers chargé automatiquement |
| 7 | Fuite de données personnelles par le réseau, les journaux ou les récents | aucun réseau ni télémétrie par défaut (test : zéro socket) ; journaux sans chemin ni titre ; historique désactivable et effaçable ; mode privé ; **réalisé et testé au lot 1 (sous-lot 1.10, C18)** : le vrai `utsushi.exe` lit 10 s de vidéo et on liste, tout du long, les sockets TCP et UDP (IPv4 et IPv6, tous états) du principal et de ses fils par les tables du système (`GetExtendedTcpTable`, `GetExtendedUdpTable`) : aucun ; le processus d'analyse, qui ne vit que quelques millisecondes, est retenu après sa poignée de main pour être listé ; un contrôle négatif (un vrai socket du test est vu, puis disparaît à sa fermeture) prouve que le listeur n'est pas aveugle ; limites dans « Non vérifié » (`crates/utsushi-app/tests/recette.rs`) |
| 8 | Divulgation par la perte ou le partage d'un contexte GPU (images de l'autre processus) | partage d'images limité à un adaptateur identique (LUID) ; **modèle réel** : le processus fils confiné (`utsushi-decode.exe`, profil `utsushi.decode`) crée les textures NV12 et la fence partagées via `CreateSharedHandle` (`crates/utsushi-media/src/gpu.rs:179-192`), puis le principal les importe par `Child::import_handle` (`crates/utsushi-process/src/child.rs:136`) et `ID3D12Device::OpenSharedHandle` (`crates/utsushi-render/src/d3d.rs:67-96`) avec droits bornés (`DXGI_SHARED_RESOURCE_READ` / lecture fence) et revalidation (`slot`, `fence_val`, dimensions, format NV12) ; recréation du rendu après perte du périphérique ; **risque résiduel** : la surface d'attaque des pilotes GPU (mode utilisateur et noyau) reste exposée au fils de décodage et n'est pas éliminée par AppContainer |
| 9 | Dépendance vulnérable ou compromise | `cargo deny` et audit des dépendances dès le premier jour, analyse statique (Clippy, CodeQL), workflows sécurisés, versions verrouillées (notamment wgpu avec Slint) |
| 10 | Binaire publié falsifié, mise à jour piégée | signature du code avant la version publique (SignPath pour l'open source ou signature équivalente à évaluer, issue #20) ; pas de mise à jour automatique ; vérification de mise à jour manuelle et opt-in, plus tard |
| 11 | Déni de service par un fichier (le lecteur plante entièrement) | seul le processus fils concerné s'arrête ; le principal reste vivant et affiche l'erreur (critère du lot 1) ; **réalisé et testé au lot 1** : fils tué en lecture (C8), fichier tronqué (C9), au moins 50 fichiers corrompus générés (C10), absent, sans droit, MKV, HEVC (C11), absence d'image sous 20 s et fence sous 2 s (C13) ; le vrai `utsushi.exe` lancé sur un MP4 tronqué reste vivant et sa fenêtre répond (recette 1.10) |
| 12 | Les caches de sonie et de reprise révèlent l'historique des fichiers vus (vie privée) | identifiants de cache calculés par **HMAC-SHA256 (Windows CNG) avec une clé aléatoire de 32 octets propre à l'installation** (un simple hachage salé se retrouve par force brute sur les chemins probables ; décision D5 du lot 1, sans BLAKE3), jamais de chemin ni de titre en clair ; effaçables en totalité ou sélectivement ; aucune écriture en mode privé (issue #32) ; **réalisé et testé dans `utsushi-store` (sous-lot 1.9, partie stockage : vecteurs RFC 4231, aucun chemin dans les fichiers de reprise ni le journal, effacement des entrées, de la liste et de la clé, `docs/DONNEES-LOCALES.md`) ; limite : la clé est dans le même dossier, le HMAC empêche l'énumération de l'historique, pas la vérification d'un chemin connu** |
| 15 | Contournement du filtre d'exclusion de vie privée : un fichier d'un dossier exclu laisse quand même une trace (récent, reprise), ou la liste est jetée par un fichier abîmé et des dossiers exclus sont alors enregistrés | liste dans un fichier séparé, comparaison sur le chemin **résolu par le système** à chaque dossier parent (sous-dossier, `..`, casse, barres, `\\?\`, jonction, lien symbolique, nom court 8.3, lettre substituée, partage administratif local) et par composantes (`D2` n'est pas `D`) ; chemin non résolu (fichier ou dossier parent) = exclu ; récents purgés **avant** l'écriture de la liste (purge rejouable) ; liste bornée en octets à l'écriture comme à la lecture ; fichier d'exclusion illisible : **rien n'est enregistré et le fichier n'est jamais écrasé** ; récents d'un dossier ajouté retirés du disque tout de suite ; aucun chemin dans les erreurs ni le journal ; `FOS_DONTADDTORECENT` sur le dialogue de dossier ; **réalisé et testé dans `utsushi-store` (sous-lot 2.7, `tests/exclusions.rs`)** ; reste hors de portée : lien physique, partage réseau autre que l'administratif local, lancement par l'Explorateur (liste Windows alimentée avant Utsushi) |
| 13 | Messages d'une ancienne époque (après un seek) acceptés comme actuels, ou files inter-processus saturées | `epoch_id` monotone incrémenté à chaque seek, messages d'une ancienne époque jetés par le principal ; files bornées |
| 14 | Un processus (autre compte, processus bridé, ou tube pré-créé) abuse du canal de l'instance unique : lit ou envoie à la place de l'instance, envoie un message malformé, énorme ou lent, ou usurpe le tube pour recevoir le chemin d'un second lancement | tube nommé local `PIPE_REJECT_REMOTE_CLIENTS`, DACL protégée limitée au compte courant, étiquette d'intégrité moyenne « ni lecture ni écriture depuis un niveau inférieur » ; `FILE_FLAG_FIRST_PIPE_INSTANCE` et une seule instance du tube (créateur garanti) ; le client vérifie que le processus qui tient le tube est du même compte, de la même session et d'un niveau au moins moyen avant d'envoyer, et ouvre au niveau d'identification seulement ; le serveur vérifie la session et le niveau du client avant de lire ; une commande abandonnée (délai, fermeture) n'est jamais exécutée après coup ; message unique de 65 544 octets au plus, décodé strictement (signature, version, drapeaux, bornes, chemin absolu sans unité nulle), lecture à échéance de 500 ms, une réponse d'un octet ; ce que la commande peut faire est borné (ouvrir, plein écran) ; aucun chemin dans un journal ni une erreur ; **réalisé et testé (sous-lot 2.2) ; limites : un processus d'un autre compte qui réserve le nom d'avance fait démarrer le lecteur seul (déni de service) ; un processus du même compte et de même intégrité peut envoyer une commande valide (ouvrir un fichier) ou occuper le tube (le second lancement démarre alors seul, C54) : même pouvoir que lancer `utsushi.exe fichier`** |

## Hors périmètre de cette version

- Un attaquant qui contrôle déjà le poste de l'utilisateur ou le noyau.
- Les failles des pilotes graphiques et des décodeurs système au-delà de la réduction d'exposition décrite.
- La protection des contenus (DRM) et le streaming : non prévus (voir CADRAGE.md).

## Non vérifié

- Le comportement d'AppContainer avec Media Foundation, Direct3D et les extensions du Microsoft Store sur **Windows 10** et sur d'autres pilotes GPU (**Intel**, **AMD**) : les validations D10.0 et D10.2 proviennent d'un seul poste Windows 11 avec GPU NVIDIA RTX 5070 Ti (`spikes/d10-appcontainer/RAPPORT.md`).
- L'endurance des fuites sur **300 seeks en HEVC 4K** sous AppContainer (résultat non concluant en D10.0 en raison de la variance propre de Media Foundation en 4K ; le contrôle à 30 seeks est validé et le recyclage de `utsushi-decode` à la pause > 5 000 poignées est actif sous AppContainer).
- Le comportement de VideoToolbox sous le sandbox de macOS et de VA-API sous Landlock / seccomp (Linux).
- Le refus du canal de l'instance unique à un client d'un **autre compte** : la liste de contrôle d'accès est relue et le refus d'un client bridé est éprouvé, mais aucun second compte n'a servi aux tests (sous-lot 2.2).
- L'efficacité du fuzzing : le lot 1 rejoue un **jeu fixe** d'au moins 50 fichiers corrompus générés (C10), et la CI lance un **fuzzing court à mutations** de 60 s par cible (`fuzz.yml` : sonde MP4, trames IPC, préférences, récents ; le canal de l'instance unique et la ligne de commande n'y sont pas, voir `CHANGELOG.md`), sans guidage par la couverture ; aucun fuzzer continu ni guidé n'est en place.
- **Portée de la preuve « zéro socket »** (menace 7, C18) : elle porte sur les tables TCP et UDP de Windows pour les processus **du lot 1** (principal, analyse, décodage) sur la machine de développement. Elle ne voit ni un socket brut ou ICMP, ni un tube nommé (le canal IPC en est un, par construction), ni une connexion faite par un pilote ou par le système pour le compte d'un processus (le pilote graphique ou Media Foundation pourraient en ouvrir : non observé). Pas d'analyse du trafic réseau, pas de recherche de la présence de `ws2_32` dans les modules chargés.
- **Un exécutable de test n'est pas le principal** : le test moteur de C18 fait porter le moteur par le processus de test (le principal est alors ce processus, ses deux fils sont les vrais) ; la lecture de 10 s et le cas du fichier tronqué sont, eux, vus sur le vrai `utsushi.exe`.

## Revue

Réviser ce document à chaque lot qui ajoute une entrée non fiable, un droit ou une frontière de processus. Une vulnérabilité signalée suit [SECURITY.md](../SECURITY.md).
