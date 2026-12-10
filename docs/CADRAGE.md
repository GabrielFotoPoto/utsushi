# Cadrage initial d'Utsushi

Statut : réflexion, aucun code. Document vivant, mis à jour par pull request.

## Intention

Un lecteur vidéo simple à utiliser, sobre en ressources, très accessible, avec un haut niveau de sécurité et de respect des données personnelles. Usage personnel et professionnel, licence open source. Windows, macOS et Linux.

## Hors périmètre (à ce stade)

- Aucun code n'est écrit : ce document ne décrit que des besoins et une piste.
- Pas de bibliothèque multimédia, de gestion de playlists en ligne, de streaming ni de service en ligne.
- Pas de télémétrie, de compte ni de réseau par défaut.
- Pas d'extensions exécutables (les thèmes sont des données, pas du code).

## Besoins exprimés

Chaque besoin a une issue dans le dépôt (milestone « Cadrage »).

1. **Plusieurs langues** : interface traduisible (i18n), français et anglais au minimum.
2. **Personnalisation de l'interface** par thèmes et templates, **sans code exécutable** : uniquement des fichiers de données déclaratifs.
3. **Indicateur continu du débit** vidéo et audio, affichable à la demande.
4. **Sous-titres** : pistes externes et intégrées, style lisible et réglable.
5. **Choix des pistes audio** : sélection de la langue ou de la piste, mémorisation du choix.
6. **Bonne gestion du son sur installation stéréo** (besoin prioritaire). Les pistes 5.1 rendent souvent les effets plus forts que les voix une fois réduites en stéréo. Il faut donc :
   - un downmix correct qui remonte le canal central (voix) ;
   - un mode « voix claires » ;
   - un mode « nuit » (compression de la dynamique) ;
   - la prise en compte des métadonnées de volume des fichiers ;
   - une normalisation du volume entre fichiers.
7. **Accessibilité** : ergonomie très accessible, y compris aux technologies d'assistance (lecteurs d'écran), au clavier seul et aux contrastes élevés.
8. **Sécurité** : décodage de fichiers non fiables isolé, surface d'attaque minimale.
9. **Vie privée** : aucune télémétrie, aucun réseau par défaut, pas de donnée personnelle dans les journaux.

## Critères (exemples, à compléter par lot)

- GIVEN un fichier en 5.1 lu sur une sortie stéréo WHEN le mode « voix claires » est actif THEN le canal central est remonté par rapport aux effets.
- GIVEN un thème contenant un fichier non déclaratif WHEN il est chargé THEN il est refusé et aucun code n'est exécuté.
- GIVEN une installation par défaut WHEN le lecteur est lancé THEN aucune connexion réseau n'est ouverte.
- GIVEN un fichier vidéo corrompu ou malveillant WHEN le décodage échoue THEN seul le processus de décodage s'arrête et le lecteur reste utilisable.

## Piste technique recommandée (à confirmer par l'étude)

Moteur **hybride** :

- conteneurs, audio, AV1 et sous-titres en Rust ;
- décodage matériel fourni par le système pour H.264 et HEVC : Media Foundation (Windows), VideoToolbox (macOS), VA-API (Linux) ;
- rendu avec wgpu ;
- décodage isolé dans un processus sans droits ;
- aucun réseau ni télémétrie par défaut ;
- accessibilité via AccessKit.

## Alternatives écartées

- **libmpv / FFmpeg** : bibliothèques en C, surface d'attaque importante.
- **GStreamer** : lourd en dehors de Linux.
- **Moteur 100 % maison avec codecs H.264/HEVC réécrits** : des années de travail et des brevets.

## Décisions prises

Décisions validées par l'utilisateur le 2026-12-10. Une issue par décision (milestone « Cadrage », libellé `decision`), fermée avec la décision citée.

| Décision | Choix retenu | Date | Statut | Issue |
|---|---|---|---|---|
| Licence | GPL-3.0-or-later (cohérence avec Kikan) ; texte officiel dans `LICENSE` | 2026-12-10 | validée par l'utilisateur | [#13](https://github.com/GabrielFotoPoto/utsushi/issues/13) |
| Ordre des systèmes | Windows d'abord, puis macOS, puis Linux | 2026-12-10 | validée par l'utilisateur | [#14](https://github.com/GabrielFotoPoto/utsushi/issues/14) |
| Codecs à brevets (H.264, HEVC, etc.) | uniquement via le décodage du système ou un module optionnel que l'utilisateur installe lui-même, jamais téléchargé automatiquement ; avis juridique avant toute publication | 2026-12-10 | validée par l'utilisateur | [#15](https://github.com/GabrielFotoPoto/utsushi/issues/15) |
| Données par défaut | reprise de lecture et fichiers récents activés, désactivables et effaçables ; aucun réseau ni télémétrie par défaut | 2026-12-10 | validée par l'utilisateur | [#19](https://github.com/GabrielFotoPoto/utsushi/issues/19) |

## Décisions ouvertes

Une issue par décision (milestone « Cadrage », libellé `decision`). Recommandation de l'étude dans la deuxième colonne.

| Décision | Recommandation | Issue |
|---|---|---|
| Moteur | hybride : assemblage de crates Rust et de décodeurs système, sans décodeurs H.264/HEVC maison | [#11](https://github.com/GabrielFotoPoto/utsushi/issues/11) |
| Interface | Slint retenu, egui écarté ; l'issue reste ouverte jusqu'au spike Slint | [#12](https://github.com/GabrielFotoPoto/utsushi/issues/12) |
| Isolation | IPC et processus isolé dès la piste 1 ; nombre de processus (2 ou 3) en attente de décision | [#16](https://github.com/GabrielFotoPoto/utsushi/issues/16) |
| Accessibilité | critères mesurables : contrôle automatique de l'arbre d'accessibilité à chaque PR, test humain aux jalons | [#17](https://github.com/GabrielFotoPoto/utsushi/issues/17) |
| Audio par défaut | BS.775 neutre, « voix claires » en un clic ; cible de sonie (-18 ou -16 LUFS) en attente de décision | [#18](https://github.com/GabrielFotoPoto/utsushi/issues/18) |
| Moyens | à définir (développeurs, signature de code, langues de départ) | [#20](https://github.com/GabrielFotoPoto/utsushi/issues/20) |

Les trois points en attente de décision de l'utilisateur sont détaillés dans « Relectures croisées (2026-12-10) » plus bas. Le périmètre de la première version se décide avec la feuille de route ci-dessous.

## Étude de cadrage (2026-12-10)

### Verdict

La piste hybride est **tenable, avec trois corrections** :

1. Il n'existe pas de décodeur H.264/HEVC mûr en Rust (OpenH264 est en C++ seulement). H.264 et HEVC passent par le décodeur du système ; AV1 passe par dav1d ou rav1d.
2. Linux est le maillon faible : libva 0.1.5, cros-codecs 0.0.6 et vk-video 0.3.1 sont très jeunes.
3. Le décodage matériel limite l'isolation. L'étude initiale prévoyait trois processus :
   - **principal** : fenêtre, audio, traitement du signal ;
   - **analyse, sans aucun droit** : démultiplexage, parseurs, décodeurs logiciels ;
   - **décodage matériel, restreint**.

   Les relectures croisées proposent de démarrer à deux processus (voir « Relectures croisées » : décision en attente). Le partage de textures GPU entre processus reste nécessaire : en copie, un flux 4K NV12 à 60 images par seconde représente environ 746 Mo/s (calcul, pas mesure ; le vrai risque est la synchronisation et la latence de l'IPC, pas le débit).

### Briques

- **Symphonia 0.6.1** (MPL-2.0) : démultiplexage MP4 et MKV, audio. Pas de décodage vidéo, ni HE-AAC, AC-3 ou DTS. Son statut pour Opus est à préciser (voir « Vérifié » et « Non vérifié »). Le démultiplexeur extrait-il les paquets vidéo ? Non vérifié (une relecture l'affirme, l'étude initiale disait le contraire).
- **oxideav-ac3 0.0.12** : AC-3 et E-AC-3 en Rust, très jeune.
- **cpal, rubato, ebur128, wgpu** : matures. La version de wgpu est imposée par celle de Slint (voir « Angles morts »).
- **AV1** : si décodé en logiciel, rav1d (Rust) est la seule option cohérente avec le principe « Rust d'abord » ; dav1d est en C, donc dans la surface d'attaque listée comme écartée pour FFmpeg. Maturité de rav1d : non vérifiée.
- **Sous-titres** : écrire SRT, WebVTT et un sous-ensemble d'ASS sur cosmic-text.

### Interface

- **Slint 1.19.1** : **retenu** (réserve : confirmation par le spike Slint). Traductions intégrées ; GPL-3.0, ou royalty-free, ou licence commerciale. Correction de l'étude initiale : l'accessibilité n'est pas « en option », la fonctionnalité Cargo `accessibility` figure dans les fonctionnalités par défaut de la crate `slint` (voir « Vérifié »).
- **egui/eframe 0.38** : **écarté** (pas de traduction intégrée ; support de l'écriture de droite à gauche non établi, voir « Non vérifié »).
- **iced** : écarté, l'issue d'accessibilité #552 est ouverte.
- **Spike réduit** : Slint seul, sur Windows avec NVDA (puis VoiceOver et Orca aux étapes macOS et Linux). Il porte sur le français, l'anglais et l'écriture de droite à gauche, une texture wgpu dans l'interface et la lecture par NVDA. La comparaison avec egui est abandonnée.
- **Thèmes** : jetons typés dans des fichiers TOML (couleurs, tailles, espacements, polices parmi une liste), validés par un schéma ; jamais de fichier `.slint` chargé dynamiquement, car ce langage contient des expressions. Les « templates » ne sont pas dans la première version : une mise en page modifiable est hors périmètre tant qu'elle n'est pas redéfinie en données seules.

### Brevets (pas un avis juridique)

- Libres : AV1, VP9, Opus, Vorbis, FLAC.
- AC-3 : brevets expirés en 2017 (sources secondaires).
- OpenH264 : couverture seulement pour le binaire fourni par Cisco, pas pour une compilation maison.
- HEVC : via l'OS (extension du Store sous Windows).

### Isolation

- Windows : AppContainer.
- macOS : service XPC sandboxé.
- Linux : Landlock et seccomp.

### Son (priorité)

Downmix propre à Utsushi, en chaîne flottante :

- Lo/Ro selon BS.775 (coefficient 0,707) ;
- canal central renforcé par paliers ;
- DRC et dialnorm AC-3 et E-AC-3 ;
- mode nuit ;
- EBU R128, cible de sonie : **-18 ou -16 LUFS, à trancher** (le -23 LUFS de l'étude initiale est écarté par les deux relectures : valeur de diffusion télévisée, trop basse pour une écoute sur ordinateur) ; voir « Relectures croisées » ;
- métadonnées d'abord (dialnorm, ReplayGain, R128 du fichier), mesure complète en tâche de fond, optionnelle ;
- limiteur à -1 dBTP ;
- rééchantillonnage.

Prérequis : le downmix 5.1 vers stéréo suppose de pouvoir décoder le 5.1 réel des fichiers (AAC 5.1, AC-3, E-AC-3, DTS, TrueHD). Les décodeurs audio multicanal sont évalués dès la piste 0, avec un inventaire des codecs audio des fichiers de l'utilisateur et un comportement défini quand un codec n'est pas couvert (message clair, piste suivante, jamais un silence).

### Vie privée et sécurité

- **Vie privée** : aucune télémétrie ni réseau par défaut. Reprise de lecture 365 jours, récents 10 entrées, cache de sonie 90 jours, mode privé ; tout est désactivable et effaçable.
- **Sécurité** : processus sans droits, fuzzing, IPC borné, thèmes en données seules, `cargo deny` dès le premier jour. Modèle de menace écrit : [MODELE-MENACE.md](MODELE-MENACE.md).
- **Mises à jour** : aucun réseau par défaut, donc aucune vérification automatique. Une vérification de mise à jour **manuelle et opt-in** (désactivée par défaut, déclenchée par l'utilisateur, sans identifiant ni télémétrie) est prévue après la première version ; la décision est prise, l'implémentation est hors première version.

### Feuille de route (lots à critère exécutable)

Les durées en semaines sont retirées : elles n'ont pas de sens pour un projet mené par des agents, et aucune n'a été mesurée. Chaque lot se termine par un critère exécutable (test ou commande qui passe). Les anciennes estimations sont conservées en annexe, marquées non mesurées.

| Piste | Contenu | Critère de fin (exécutable) |
|---|---|---|
| 0 | Spikes jetables, un dossier par spike, chacun avec un exemple exécutable et un rapport de 15 lignes (voir ci-dessous) | les trois exemples s'exécutent ; chaque rapport donne un go ou un no-go chiffré ; l'inventaire des codecs audio réels est rédigé |
| 1 | Premier lecteur sous Windows, **avec isolation et IPC dès ce lot** : processus principal et processus média isolé, contrat IPC versionné (`utsushi-ipc`) | lot 1 ci-dessous ; puis lots suivants cadrés un par un |
| 2 | ASS, chapitres, AC-3, durcissement, macOS puis Linux | critères cadrés lot par lot |
| 3 | HDR, sous-titres bitmap, passthrough, décodeurs maison, séparation de voix | non cadré |

L'isolation n'est plus une piste 2 : elle est dans la piste 1, car on ne rajoute pas une frontière de processus après coup sans réécrire les interfaces (contradiction relevée avec l'issue #16).

#### Piste 0 : spikes proposés

Trois dossiers jetables, un bot par dossier, à lancer en parallèle :

- **(a) Interface** : Slint seul, textes en français, anglais et de droite à gauche, texture wgpu dans la fenêtre, test avec NVDA.
- **(b) Média** : deux processus, décodage H.264 par Media Foundation depuis l'exemple MFT de `windows-rs`, image NV12 transmise au processus principal (mémoire partagée d'abord ; poignée partagée plus fence vers wgpu en variante), critère : 100 images sans fuite.
- **(c) Audio** : ligne de commande WAV vers WAV, fichiers de synthèse pour le DSP 5.1 vers stéréo, un échantillon réel AC-3 et Opus, mesure de l'intelligibilité voix et effets, critère de sonie vérifié par `ebur128` en test ; **évaluation des décodeurs audio multicanal** (AC-3, E-AC-3, DTS, TrueHD, Opus) et inventaire des codecs audio des fichiers de l'utilisateur.

#### Lot 1 (proposition, détail en attente de décision)

Un processus fils, lancé en AppContainer, reçoit une **poignée de fichier en lecture seule** (jamais un chemin) vers un MP4, décode l'H.264 par Media Foundation ; le principal affiche les images avec wgpu.

- GIVEN un fichier MP4 de synthèse WHEN il est lu pendant 10 secondes THEN au moins 240 images sont affichées.
- GIVEN un fichier MP4 tronqué WHEN le décodage échoue THEN le processus fils est arrêté, le principal reste vivant et affiche l'erreur.
- GIVEN une exécution du lot WHEN on observe le processus fils THEN il n'ouvre aucune connexion réseau (zéro socket).

Hors périmètre du lot 1 : audio, sous-titres, interface définitive. L'ampleur du lot (petit ou gros) est en attente de décision, voir « Relectures croisées ».

### Vérifié

Vérifié par l'étude le 2026-12-10 : versions et licences de Symphonia 0.6.1, oxideav-ac3 0.0.12, ebur128, rubato, Slint 1.19.1 et egui/eframe 0.38, absence de décodeur H.264/HEVC mûr en Rust, limites fonctionnelles de Symphonia, état de l'issue d'accessibilité #552 d'iced, couverture de brevets d'OpenH264.

Vérifié lors de l'intégration des relectures (2026-12-10), sur les sources officielles :

- **Slint 1.19.1, accessibilité active par défaut** : dans `api/rs/slint/Cargo.toml` au tag `v1.19.1`, la liste `default` contient `"accessibility"` (fonctionnalité qui expose l'arbre des éléments aux API d'accessibilité du système, via AccessKit). La mention « AccessKit en option » de l'étude initiale était donc inexacte (source : dépôt `slint-ui/slint`, fichier cité, lignes 23 à 31 ; la documentation de Slint sur l'accessibilité n'a pas été relue, seule la liste des fonctionnalités par défaut l'a été).
- **Slint 1.19 et wgpu** : la même crate déclare, au tag `v1.19.1`, les fonctionnalités `unstable-wgpu-29` et `unstable-wgpu-30` (la branche `master` ajoute `unstable-wgpu-31`), et sa documentation donne `slint = { version = "~1.19", features = ["unstable-wgpu-30"] }` : la version de wgpu utilisable avec Slint est imposée par Slint et marquée instable (même fichier, lignes 289 à 301).
- **Symphonia, Opus** : le README du dépôt `pdeljanov/Symphonia` (branche `master`, pas le tag 0.6.1) liste un décodeur Opus (crate `symphonia-codec-opus`, activé par défaut) avec un statut « - » (non évalué) ; il ne liste ni AC-3, ni DTS, ni HE-AAC évalué. L'affirmation « pas d'Opus » de l'étude initiale est donc à nuancer : présent, non évalué, et à confirmer sur la version retenue.

### Non vérifié

- Les versions de libva, cros-codecs et vk-video, citées par le rapport de l'étude sans contrôle séparé ici.
- Toutes les durées de la feuille de route (conservées en annexe).
- **Symphonia démultiplexe les paquets vidéo** (affirmation de la relecture Gemini, contraire à l'étude initiale) : le README ne liste que de l'audio, un commentaire du code mentionne « si des pistes vidéo sont un jour décodées » ; aucune preuve de lecture de paquets vidéo trouvée. À trancher par le spike (b).
- **Slint : écriture de droite à gauche native** (affirmation Gemini) : le journal des changements de Slint mentionne seulement une correction pour le texte de droite à gauche ; une prise en charge complète (bidi, mise en page miroir) n'est pas établie. À tester dans le spike (a).
- **Slint : pluriels dans les traductions** : non vérifié.
- **dav1d en C, rav1d seule option cohérente** : dav1d est écrit en C (connu), mais la maturité et les performances de rav1d ne sont pas vérifiées.
- Media Foundation et D3D11 depuis un AppContainer hors paquet MSIX ; partage d'un handle NV12 via `wgpu-hal` ; présence d'un décodeur AC-3 ou DTS dans Media Foundation sous Windows 11 24H2 (Gemini : non garanti).
- Le comportement de VideoToolbox sous le sandbox macOS.
- L'expiration des brevets AC-3 (sources secondaires seulement) ; plus généralement, tout le point sur les brevets, qui n'est pas un avis juridique.
- Les coûts de partage de textures GPU entre processus (le chiffre de 746 Mo/s est un calcul de copie, pas une mesure).
- L'accessibilité réelle de Slint et d'egui avec les lecteurs d'écran (objet du spike).
- La maturité d'oxideav-ac3 sur des fichiers réels.

## Relectures croisées (2026-12-10)

Deux relectures seniors indépendantes du cadrage (Claude-Fable et Gemini-Neon-3) ont été croisées. Leur contenu est intégré ci-dessus ; cette section résume les accords, les divergences et les angles morts. Les corrections factuelles que Codync n'a pas pu vérifier sont dans « Non vérifié » plus haut.

### Accords

- **Isolation et IPC dès la piste 1** : la feuille de route plaçait l'isolation en piste 2 alors que l'issue #16 la demande dès le début. Corrigé.
- **Décodeurs audio multicanal évalués dès la piste 0** (AC-3, E-AC-3, Opus, DTS) : le downmix 5.1 vers stéréo, besoin prioritaire, en dépend. Un décodeur AC-3 de Media Foundation n'est pas garanti sous Windows 11 24H2 (Gemini, non vérifié).
- **Interface** : Slint retenu, egui écarté ; issue #12 laissée ouverte jusqu'au spike Slint.
- **Thèmes** : jetons typés TOML, pas de `.slint` dynamique.
- **Sonie** : -23 LUFS trop bas ; métadonnées (dialnorm, ReplayGain, R128) d'abord, mesure en tâche de fond.
- **Fichier transmis aux processus isolés par poignée en lecture seule**, jamais par chemin.
- **Lots à critère exécutable** plutôt que des durées en semaines ; `cargo deny` dès le premier jour.
- **Accessibilité** : contrôle automatique de l'arbre d'accessibilité à chaque PR, test humain aux jalons.
- **Signature de code** : pas de signature payante avant une pré-version publique ; SignPath (gratuit pour l'open source) à évaluer.
- **Moteur hybride** confirmé, abandon des décodeurs H.264/HEVC maison.

### Divergences : en attente de décision de l'utilisateur

| Sujet | Claude-Fable | Gemini-Neon-3 | Recommandation de Codync |
|---|---|---|---|
| Nombre de processus | 2 : principal ; média en AppContainer (parseurs et Media Foundation) | 3 : analyse sans droits ; décodage matériel ; principal | Concevoir le contrat IPC pour 3, démarrer à 2 |
| Cible de sonie par défaut | -18 LUFS, limiteur -1 dBTP | -16 LUFS | -18 LUFS par défaut |
| Taille du lot 1 | petit : vidéo seule, mémoire partagée, test du crash du fils | gros : vidéo, audio 5.1, zéro-copie, voix claires, dérive A/V inférieure à 40 ms | lot de Claude-Fable, plus deux critères de Gemini (zéro socket réseau, crash du processus isolé) ; zéro-copie prouvé en spike, pas en lot |

Statut des trois points : **en attente de décision de l'utilisateur**. Rien n'est tranché tant que l'utilisateur n'a pas répondu ; les issues #16 et #18 portent le débat.

### Angles morts ajoutés

Chacun a une issue (milestone « Cadrage »).

- **Synchronisation audio/vidéo** : l'horloge audio est l'horloge maître ; gestion des B-frames, des fréquences d'images variables et des seeks.
- **Colorimétrie** : BT.601 et BT.709, plages limitée et complète, transmises avec chaque image (`VideoFrame`).
- **Perte de périphérique GPU** (`DeviceLost`, TDR sous Windows) : recréation du rendu sans perdre la lecture.
- **Durcissement de Media Foundation** : énumération explicite des transformations (MFT) autorisées, `SetDefaultDllDirectories`, aucun codec tiers chargé.
- **Version de wgpu verrouillée sur celle de Slint** (fonctionnalité `unstable-wgpu-*`).
- **Même adaptateur GPU (LUID) pour les deux processus** : le partage d'images entre processus exige le même adaptateur.
- **Cibles de consommation chiffrées**, vérifiées par des tests : CPU au repos, CPU et mémoire en 1080p H.264 matériel, temps d'ouverture. Les valeurs sont à fixer après les spikes.
- **Vérification de mise à jour opt-in** : manuelle, désactivée par défaut, hors première version (décision prise).
- **Modèle de menace écrit** : [MODELE-MENACE.md](MODELE-MENACE.md).

### Briques proposées

`utsushi-ipc` (types partagés, versionnés), `utsushi-media` (processus isolé), `utsushi-audio` (traitement du signal pur, testable sur WAV), `utsushi-render` (wgpu, NV12), `utsushi-ui` (Slint, i18n, jetons de thème), `utsushi-core` (horloge audio maître, synchronisation, préférences).

IPC : messages binaires à longueur préfixée et bornée (postcard), file bornée, fichier transmis par poignée, temps en nanosecondes entières, dispositions de canaux énumérées, modèle d'erreur unique. `VideoFrame` : date de présentation, format NV12 ou P010, espace colorimétrique, mode de transport (mémoire partagée en v1 ; poignée D3D12 et fence via `wgpu-hal` en v2, non vérifié).

## Annexe : estimations de durée de l'étude initiale (non mesurées)

Conservées pour mémoire seulement ; aucune n'a été mesurée et elles ne servent pas de planning.

| Piste | Contenu | Durée estimée (non mesurée) |
|---|---|---|
| 0 | Spikes | 3 à 4 semaines |
| 1 | Premier lecteur MP4/MKV sous Windows, puis macOS (environ 6 semaines), puis Linux (environ 8) | 14 à 18 semaines pour Windows |
| 2 | Isolation, ASS, chapitres, AC-3 | 10 à 16 semaines |
| 3 | HDR, sous-titres bitmap, passthrough, décodeurs maison, séparation de voix | non estimé |
