# Cadrage initial d'Utsushi

Statut : cadrage de départ (réflexion du 2026-12-10, décisions et avis Gemini-Carbon). **Le lot 1 est réalisé** : clôture et recette du sous-lot 1.10 le 2026-12-13, bilan dans [LOT-1.md](LOT-1.md), « Rapport de clôture du lot 1 ». Ce document garde le cadrage d'origine ; le lot 2 se cadre dans [LOT-2.md](LOT-2.md). Document vivant, mis à jour par pull request.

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
7. **Ergonomie accessible** : simple à utiliser, au clavier seul, avec des contrastes lisibles. *Décision du 2026-12-11 : la conformité RGAA, les lecteurs d'écran (NVDA) et leurs tests ne sont pas une priorité ; seules les bases à coût quasi nul sont gardées (voir `docs/LOT-1.md`, « Décision du 2026-12-11 »).*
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

- **Fonctions de MPC-HC écartées** (comparaison du 2026-12-11, `docs/COMPARAISON-MPC-HC.md`) : serveur web, flux par URL et yt-dlp, téléchargement de sous-titres, filtres DirectShow et shaders externes, DVD, Blu-ray, télévision, archives RAR, extinction du poste en fin de lecture. Les autres fonctions utiles sont des issues des lots 2 à 4.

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
| Isolation | **3 processus** : principal (broker : interface, horloge audio, rendu) ; analyse **sans aucun droit** (démultiplexage, parseurs, sous-titres, polices) ; décodage matériel restreint. Contrats IPC en place dès le lot 1 ; confinement par le système (AppContainer sous Windows) activé au lot 2 | 2026-12-10 | validée par l'utilisateur | [#16](https://github.com/GabrielFotoPoto/utsushi/issues/16) |
| Sonie par défaut | BS.775 neutre ; cible **-18 LUFS**, réglable de -23 à -16 ; limiteur -1 dBTP ; métadonnées d'abord (dialnorm, ReplayGain, R128 du fichier), mesure complète en tâche de fond ; « voix claires » en un clic | 2026-12-10 | validée par l'utilisateur | [#18](https://github.com/GabrielFotoPoto/utsushi/issues/18) |
| Taille du lot 1 | **petit** : vidéo seule (MP4 H.264 par Media Foundation dans le processus de décodage, affichage wgpu dans le principal). Audio et synchronisation au lot 2. Le zéro-copie GPU est prouvé à part par le spike S2 (voir « Lot 1 ») | 2026-12-10 | validée par l'utilisateur | (point du cadrage, sans issue) |
| Interface | **Slint**, avec un spike court de 3 jours au plus (S3). Thèmes = jetons TOML appliqués aux propriétés globales Slint, jamais de `.slint` chargé à l'exécution | 2026-12-10 | validée par l'utilisateur ; l'issue #12 reste ouverte jusqu'au spike S3 | [#12](https://github.com/GabrielFotoPoto/utsushi/issues/12) |

Ces cinq lignes (dont l'interface, encore sous réserve du spike) résolvent les divergences des trois relectures croisées ; le détail des positions est dans « Relectures croisées (2026-12-10) » plus bas.

## Décisions ouvertes

Une issue par décision (milestone « Cadrage », libellé `decision`). Recommandation de l'étude dans la deuxième colonne.

| Décision | Recommandation | Issue |
|---|---|---|
| Moteur | hybride : assemblage de crates Rust et de décodeurs système, sans décodeurs H.264/HEVC maison (les trois relectures concordent) | [#11](https://github.com/GabrielFotoPoto/utsushi/issues/11) |
| Accessibilité | **remplacée le 2026-12-11** : pas de conformité RGAA, pas de contrôle de l'arbre d'accessibilité ni de test NVDA ; clavier seul et contrastes lisibles de texte en version simple (`docs/LOT-1.md`, C21 et C22). Proposition initiale : contrôle automatique à chaque PR et test humain aux jalons | [#17](https://github.com/GabrielFotoPoto/utsushi/issues/17) |
| Moyens | à définir (développeurs, signature de code ; langues de départ : français et anglais, voir #20) | [#20](https://github.com/GabrielFotoPoto/utsushi/issues/20) |
| Licence de rav1d-safe et ASM de rav1d | vérifier avant tout AV1 (voir « Relectures croisées ») | [#33](https://github.com/GabrielFotoPoto/utsushi/issues/33) |

Le périmètre de la première version se décide avec la feuille de route ci-dessous.

## Étude de cadrage (2026-12-10)

### Verdict

La piste hybride est **tenable, avec trois corrections** :

1. Il n'existe pas de décodeur H.264/HEVC mûr en Rust (OpenH264 est en C++ seulement). H.264 et HEVC passent par le décodeur du système ; AV1 passe par dav1d ou rav1d.
2. Linux est le maillon faible : libva 0.1.5, cros-codecs 0.0.6 et vk-video 0.3.1 sont très jeunes.
3. Le décodage matériel limite l'isolation. **Trois processus** (décision du 2026-12-10, voir « Décisions prises ») :
   - **principal (broker)** : interface, horloge audio, rendu ;
   - **analyse, sans aucun droit** : démultiplexage, parseurs, sous-titres, polices ;
   - **décodage matériel, restreint**.

   Le partage de textures GPU entre processus reste nécessaire : en copie, un flux 4K NV12 à 60 images par seconde représente environ 746 Mo/s (calcul, pas mesure ; le vrai risque est la synchronisation et la latence de l'IPC, pas le débit). Le mécanisme réel de partage, bien plus délicat qu'une simple poignée, est décrit dans « Partage GPU sous Windows » ci-dessous.

### Briques

- **Symphonia 0.6.1** (MPL-2.0) : démultiplexage MP4 et MKV, audio. Pas de décodage vidéo, ni HE-AAC, AC-3 ou DTS. Son statut pour Opus est à préciser (voir « Vérifié » et « Non vérifié »). Le démultiplexeur extrait-il les paquets vidéo ? Non vérifié (une relecture l'affirme, l'étude initiale disait le contraire).
- **oxideav-ac3 0.0.12** : AC-3 et E-AC-3 en Rust, très jeune.
- **cpal, rubato, ebur128, wgpu** : matures. La version de wgpu est imposée par celle de Slint (voir « Angles morts »).
- **AV1** : si décodé en logiciel, rav1d (Rust) est la seule option cohérente avec le principe « Rust d'abord » ; dav1d est en C, donc dans la surface d'attaque listée comme écartée pour FFmpeg. Maturité de rav1d : non vérifiée.
- **Sous-titres** : écrire SRT, WebVTT et un sous-ensemble d'ASS sur cosmic-text.

### Interface

- **Slint 1.19.1** : **retenu** (décision du 2026-12-10 ; réserve : confirmation par le spike S3). Traductions intégrées ; GPL-3.0, ou royalty-free, ou licence commerciale. Correction de l'étude initiale : l'accessibilité n'est pas « en option », la fonctionnalité Cargo `accessibility` figure dans les fonctionnalités par défaut de la crate `slint` (voir « Vérifié »).
- **egui/eframe 0.38** : **écarté** (pas de traduction intégrée ; support de l'écriture de droite à gauche non établi, voir « Non vérifié »).
- **iced** : écarté, l'issue d'accessibilité #552 est ouverte.
- **Spike S3** : Slint seul, **3 jours au plus**, sans vidéo, sur Windows avec NVDA (puis VoiceOver et Orca aux étapes macOS et Linux). Il porte sur le français, l'anglais et l'écriture de droite à gauche, la lecture de l'arbre d'accessibilité par NVDA et l'application d'un thème TOML. La comparaison avec egui est abandonnée ; Gemini-Carbon penchait pour egui à cause des thèmes (le `.slint` est compilé), ce que la règle ci-dessous contourne.
- **Thèmes** : jetons typés dans des fichiers TOML (couleurs, tailles, espacements, polices parmi une liste), validés par un schéma et **appliqués aux propriétés globales Slint** ; jamais de fichier `.slint` chargé à l'exécution, car ce langage contient des expressions. Les « templates » ne sont pas dans la première version : une mise en page modifiable est hors périmètre tant qu'elle n'est pas redéfinie en données seules.
- **Traductions** : fichiers Fluent (`.ftl`), proposés par Gemini-Carbon. À confronter aux traductions intégrées de Slint dans le spike S3 (non tranché ; les pluriels de Slint ne sont pas vérifiés).

### Brevets (pas un avis juridique)

- Libres : AV1, VP9, Opus, Vorbis, FLAC.
- AC-3 : brevets expirés en 2017 (sources secondaires).
- OpenH264 : couverture seulement pour le binaire fourni par Cisco, pas pour une compilation maison.
- HEVC : via l'OS (extension du Store sous Windows).

### Isolation

Trois processus (voir « Décisions prises »). Les contrats IPC des trois frontières sont définis dès le lot 1 ; le **confinement par le système est activé au lot 2** :

- Windows : AppContainer.
- macOS : service XPC sandboxé.
- Linux : Landlock et seccomp.

#### Partage GPU sous Windows (apport de l'avis Gemini-Carbon, non vérifié)

L'avis Carbon qualifie ce point de bloquant : un simple « partage de poignée NV12 » sous-estime le problème. Media Foundation produit une `ID3D11Texture2D` en **tableau de textures** (le DPB, tampon d'images de référence du décodeur) dont une tranche ne peut pas être partagée seule. Mécanisme proposé :

- un **pool de 4 à 6 textures unitaires** NV12 ou P010, créées avec `SHARED_NTHANDLE` ;
- une **copie GPU** de la tranche décodée vers une texture du pool (`CopySubresourceRegion`) ;
- une synchronisation par **fences** (`ID3D11Fence` côté décodage, `ID3D12Fence` côté wgpu/D3D12 : les keyed mutexes ne sont pas acceptés par wgpu/D3D12) ;
- la **duplication des poignées par le broker** (le principal) vers l'autre processus.

Protocole IPC proposé :

```
PoolInit      { handles[N], fence_handle }
FrameReady    { slot, fence_val, pts_us, color_space }
FrameRelease  { slot, fence_val }
```

Ce protocole est le contrat visé par le spike S2 ; le lot 1 n'en dépend pas (voir « Lot 1 »). L'issue #29 (même adaptateur GPU) et l'issue #26 (perte de périphérique) restent liées.

### Son (priorité)

Downmix propre à Utsushi, en chaîne flottante :

- Lo/Ro selon BS.775 (coefficient 0,707) ;
- canal central renforcé par paliers ;
- DRC et dialnorm AC-3 et E-AC-3 ;
- mode nuit ;
- EBU R128, cible de sonie : **-18 LUFS par défaut, réglable de -23 à -16** (décision du 2026-12-10 ; le -23 LUFS de l'étude initiale n'est plus la valeur par défaut : valeur de diffusion télévisée, trop basse pour une écoute sur ordinateur) ;
- « voix claires » en un clic : +3 à +6 dB sur le centre, passe-haut sur le canal LFE, compression de dynamique légère, réglage mémorisé (proposition Gemini-Carbon, valeurs à régler par le spike S1) ;
- métadonnées d'abord (dialnorm, ReplayGain, R128 du fichier), mesure complète en tâche de fond, optionnelle ;
- limiteur à -1 dBTP ;
- rééchantillonnage.

Prérequis : le downmix 5.1 vers stéréo suppose de pouvoir décoder le 5.1 réel des fichiers (AAC 5.1, AC-3, E-AC-3, DTS, TrueHD). Les décodeurs audio multicanal sont évalués dès la piste 0, avec un inventaire des codecs audio des fichiers de l'utilisateur et un comportement défini quand un codec n'est pas couvert (message clair, piste suivante, jamais un silence).

### Vie privée et sécurité

- **Vie privée** : aucune télémétrie ni réseau par défaut. Reprise de lecture 365 jours, récents 10 entrées, cache de sonie 90 jours, mode privé ; tout est désactivable et effaçable. Les identifiants de cache (sonie, reprise) sont **hachés** (sel local + BLAKE3) ou effaçables sélectivement : issue [#32](https://github.com/GabrielFotoPoto/utsushi/issues/32) (BLAKE3 est une dépendance à valider avant ajout).
- **Sécurité** : processus sans droits, fuzzing, IPC borné, thèmes en données seules, `cargo deny` dès le premier jour. Modèle de menace écrit : [MODELE-MENACE.md](MODELE-MENACE.md).
- **Mises à jour** : aucun réseau par défaut, donc aucune vérification automatique. Une vérification de mise à jour **manuelle et opt-in** (désactivée par défaut, déclenchée par l'utilisateur, sans identifiant ni télémétrie) est prévue après la première version ; la décision est prise, l'implémentation est hors première version.

### Feuille de route (lots à critère exécutable)

Les durées en semaines sont retirées : elles n'ont pas de sens pour un projet mené par des agents, et aucune n'a été mesurée. Chaque lot se termine par un critère exécutable (test ou commande qui passe). Les anciennes estimations sont conservées en annexe, marquées non mesurées.

| Piste | Contenu | Critère de fin (exécutable) |
|---|---|---|
| 0 | Spikes jetables, un dossier par spike, chacun avec un exemple exécutable et un rapport de 15 lignes (voir ci-dessous) | les trois exemples s'exécutent ; chaque rapport donne un go ou un no-go chiffré ; l'inventaire des codecs audio réels est rédigé |
| 1 | Premier lecteur sous Windows, **avec les contrats IPC des trois processus dès ce lot** (`utsushi-ipc`, versionné) | lot 1 ci-dessous ; puis lots suivants cadrés un par un |
| 2 | Audio et synchronisation audio/vidéo, confinement AppContainer, puis ASS, chapitres, AC-3, durcissement, macOS puis Linux | critères cadrés lot par lot |
| 3 | HDR, sous-titres bitmap, passthrough, décodeurs maison, séparation de voix | non cadré |

L'isolation n'est plus une piste 2 : les contrats IPC sont dans la piste 1, car on ne rajoute pas une frontière de processus après coup sans réécrire les interfaces (contradiction relevée avec l'issue #16). Seul le confinement par le système est repoussé au lot 2.

#### Piste 0 : spikes

Trois dossiers jetables, un bot par dossier, de moins de 250 lignes chacun, avec un exemple exécutable et un rapport de 15 lignes (go ou no-go chiffré). Ils peuvent être lancés en parallèle.

- **S1, audio sans interface** (« headless ») : fichier WAV 5.1 de synthèse, downmix BS.775, « voix claires », limiteur ; critères : valeurs RMS attendues et crête **inférieure ou égale à -1 dBTP**, sonie vérifiée par `ebur128` en test. **Évaluation des décodeurs audio multicanal** (AC-3, E-AC-3, DTS, TrueHD, Opus) et inventaire des codecs audio des fichiers de l'utilisateur.
- **S2, GPU sans interface** : `winit` + décodage Media Foundation + poignée NT partagée + fence + wgpu DX12 dans un processus fils. Il éprouve le pool et le protocole `PoolInit` / `FrameReady` / `FrameRelease` de « Partage GPU sous Windows ». Critère : N images affichées sans fuite et **0 octet de pixel copié par le processeur** (mesure à définir dans le spike). Repli si no-go : mémoire partagée.
- **S3, interface sans vidéo** : Slint, 3 jours au plus ; textes en français, anglais et de droite à gauche ; arbre d'accessibilité lu par NVDA ; thème TOML appliqué aux propriétés globales ; comparaison des traductions Slint et Fluent.

Critère de fin de la piste 0 : les trois exemples s'exécutent et chaque rapport donne un go ou un no-go chiffré.

#### Lot 1 (décidé le 2026-12-10)

Lot **petit : vidéo seule**. Le processus de décodage décode un MP4 H.264 par Media Foundation ; le principal affiche les images avec wgpu. Le fichier est transmis par **poignée en lecture seule** (jamais un chemin). Les contrats IPC des trois processus sont écrits et testés dans ce lot. Le transport des images du lot 1 est la mémoire partagée ; le zéro-copie est éprouvé à part par le spike S2 et adopté ensuite si le spike est un go.

- GIVEN un fichier MP4 H.264 de synthèse WHEN il est lu pendant 10 secondes THEN au moins 240 images sont affichées.
- GIVEN un processus de décodage tué en cours de lecture WHEN le principal le détecte THEN une erreur est affichée et l'interface répond encore (le principal accepte une nouvelle commande).
- GIVEN un fichier MP4 tronqué WHEN le décodage échoue THEN une erreur est affichée et l'interface reste vivante.
- GIVEN une exécution du lot WHEN on observe les processus THEN aucun socket réseau n'est ouvert.

Hors périmètre du lot 1 : audio et synchronisation audio/vidéo (lot 2), confinement AppContainer (lot 2), sous-titres, AV1, zéro-copie GPU (spike S2), interface définitive.

Alternatives écartées : lot gros avec audio 5.1, zéro-copie et critère de dérive audio/vidéo inférieure à 25 ms (Gemini-Neon-3 et Gemini-Carbon) : l'utilisateur a choisi le lot petit, la dérive dépend de l'audio du lot 2 ; deux processus au départ (Claude-Fable) : écarté, une frontière ajoutée après coup oblige à réécrire les interfaces.

À préciser dans le cadrage détaillé du lot 1 (non décidé) : le démultiplexage MP4 du lot 1 est-il déjà dans le processus d'analyse sans droits, ou provisoirement dans le processus de décodage ?

**Clôture du lot 1 (2026-12-13)** : les quatre critères ci-dessus sont vérifiés par `scripts/verify.ps1` sur le PC fixe (détail et limites dans [LOT-1.md](LOT-1.md)). Point par point : (1) 10 s à 60 i/s lues par le vrai `utsushi.exe` en trois processus, **cadence réelle** vérifiée par le moteur (fin annoncée après 10 s, positions croissantes) ; le **compte** d'au moins 240 images affichées n'est pas observable depuis l'exécutable : il est vérifié aux étages du dessous (600 images décodées justes, 300 images affichées justes en capture) ; (2) et (3) fils tué, fichier tronqué : erreur lisible, principal vivant ; (4) aucun socket TCP ni UDP chez le principal, le décodage et l'analyse (menace 7, [MODELE-MENACE.md](MODELE-MENACE.md)). Question laissée ouverte ci-dessus, tranchée au cadrage détaillé : la sonde bornée est dans le processus d'analyse sans droits (poignée seule) ; le décodage par Media Foundation est dans le processus de décodage.

### Vérifié

Vérifié par l'étude le 2026-12-10 : versions et licences de Symphonia 0.6.1, oxideav-ac3 0.0.12, ebur128, rubato, Slint 1.19.1 et egui/eframe 0.38, absence de décodeur H.264/HEVC mûr en Rust, limites fonctionnelles de Symphonia, état de l'issue d'accessibilité #552 d'iced, couverture de brevets d'OpenH264.

Vérifié lors de l'intégration des relectures (2026-12-10), sur les sources officielles :

- **Slint 1.19.1, accessibilité active par défaut** : dans `api/rs/slint/Cargo.toml` au tag `v1.19.1`, la liste `default` contient `"accessibility"` (fonctionnalité qui expose l'arbre des éléments aux API d'accessibilité du système, via AccessKit). La mention « AccessKit en option » de l'étude initiale était donc inexacte (source : dépôt `slint-ui/slint`, fichier cité, lignes 23 à 31 ; la documentation de Slint sur l'accessibilité n'a pas été relue, seule la liste des fonctionnalités par défaut l'a été).
- **Slint 1.19 et wgpu** : la même crate déclare, au tag `v1.19.1`, les fonctionnalités `unstable-wgpu-29` et `unstable-wgpu-30` (la branche `master` ajoute `unstable-wgpu-31`), et sa documentation donne `slint = { version = "~1.19", features = ["unstable-wgpu-30"] }` : la version de wgpu utilisable avec Slint est imposée par Slint et marquée instable (même fichier, lignes 289 à 301).
- **Symphonia, Opus** : le README du dépôt `pdeljanov/Symphonia` (branche `master`, pas le tag 0.6.1) liste un décodeur Opus (crate `symphonia-codec-opus`, activé par défaut) avec un statut « - » (non évalué) ; il ne liste ni AC-3, ni DTS, ni HE-AAC évalué. L'affirmation « pas d'Opus » de l'étude initiale est donc à nuancer : présent, non évalué, et à confirmer sur la version retenue.

Vérifié le 2026-12-10 lors de l'intégration de l'avis Gemini-Carbon (sources : métadonnées de crates.io et texte de la licence du dépôt) :

- **rav1d 1.1.0** : licence `BSD-2-Clause` ; **rav1d-safe 0.7.0** : licence `AGPL-3.0-only OR LicenseRef-Imazen-Commercial` (donc bien une licence AGPL, double licence commerciale). L'incompatibilité avec la GPL-3.0 affirmée par Carbon n'est pas confirmée : le §13 de la GPL-3.0 (`LICENSE`, lignes 552 à 560) autorise de combiner une œuvre GPL-3.0 avec une œuvre AGPL-3.0. Ce n'est pas un avis juridique ; suite dans l'issue [#33](https://github.com/GabrielFotoPoto/utsushi/issues/33).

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
- **Avis Gemini-Carbon, affirmations non vérifiées** : MF produit un tableau de textures (DPB) non partageable par tranche, et wgpu/D3D12 refuse les keyed mutexes (à éprouver par le spike S2) ; rav1d embarque environ 160 000 lignes d'ASM (à compter, issue #33) ; Symphonia 0.6.1 : le démultiplexeur MP4 (`isomp4`) est désactivé par défaut et les traits vidéo sont sous `exp-video-codecs` sans garantie SemVer (recoupe le point « Symphonia démultiplexe les paquets vidéo » ci-dessus) ; `symphonia-opus` en Rust pur avec `forbid(unsafe_code)`.
- L'accessibilité réelle de Slint et d'egui avec les lecteurs d'écran (objet du spike).
- La maturité d'oxideav-ac3 sur des fichiers réels.

## Relectures croisées (2026-12-10)

Trois relectures seniors indépendantes du cadrage ont été croisées : Claude-Fable, Gemini-Neon-3 et Gemini-Carbon (avis sur le commit 39023a9). Leur contenu est intégré ci-dessus ; cette section résume les accords, les apports de la troisième relecture et la résolution des divergences. Les corrections factuelles que Codync n'a pas pu vérifier sont dans « Non vérifié » plus haut.

### Accords

- **Isolation et IPC dès la piste 1** : la feuille de route plaçait l'isolation en piste 2 alors que l'issue #16 la demande dès le début. Corrigé.
- **Décodeurs audio multicanal évalués dès la piste 0** (AC-3, E-AC-3, Opus, DTS) : le downmix 5.1 vers stéréo, besoin prioritaire, en dépend. Un décodeur AC-3 de Media Foundation n'est pas garanti sous Windows 11 24H2 (Gemini, non vérifié).
- **Interface** : Slint retenu, egui écarté ; issue #12 laissée ouverte jusqu'au spike.
- **Thèmes** : jetons typés TOML, pas de `.slint` dynamique.
- **Sonie** : -23 LUFS trop bas ; métadonnées (dialnorm, ReplayGain, R128) d'abord, mesure en tâche de fond.
- **Fichier transmis aux processus isolés par poignée en lecture seule**, jamais par chemin.
- **Lots à critère exécutable** plutôt que des durées en semaines ; `cargo deny` dès le premier jour.
- **Accessibilité** : *remplacé le 2026-12-11* : plus de contrôle de l'arbre d'accessibilité (AccessKit) en CI ni de recette NVDA (proposition initiale des relectures croisées) ; clavier et contrastes lisibles seulement.
- **Signature de code** : pas de signature payante avant une pré-version publique ; SignPath (gratuit pour l'open source) à évaluer ; zéro budget de signature tant que le dépôt est privé (Gemini-Carbon).
- **Moteur hybride** confirmé (les trois relectures), abandon des décodeurs H.264/HEVC maison.
- **Langues** : français et anglais dès l'écran 0 (Gemini-Carbon).

### Apports de l'avis Gemini-Carbon (troisième relecture)

Intégrés ci-dessus, chacun avec son niveau de vérification :

- **Partage GPU Windows** (qualifié de bloquant) : tableau de textures (DPB) non partageable par tranche, pool `SHARED_NTHANDLE`, copie GPU, fences, protocole `PoolInit` / `FrameReady` / `FrameRelease` : voir « Partage GPU sous Windows ». Non vérifié, objet du spike S2.
- **AV1** : rav1d embarque environ 160 000 lignes d'ASM ; rav1d-safe est annoncé AGPL-3.0 et jugé incompatible avec la GPL-3.0 par Carbon. Licences vérifiées, incompatibilité non confirmée, ASM non compté : issue [#33](https://github.com/GabrielFotoPoto/utsushi/issues/33). L'AV1 vient plus tard, en processus isolé.
- **Symphonia 0.6.1** : démultiplexage vidéo MP4/MKV existant mais désactivé par défaut et sans garantie SemVer ; `symphonia-opus` en Rust pur. Non vérifié.
- **Vie privée du cache** : identifiants de sonie et de reprise hachés (sel local + BLAKE3) ou effaçables sélectivement : issue [#32](https://github.com/GabrielFotoPoto/utsushi/issues/32).
- **Horloge maître** : les frames audio consommées par cpal font foi, et un **`epoch_id`** monotone, incrémenté à chaque seek, permet de purger les files entre processus (une image ou un paquet d'une ancienne époque est jeté). Ajouté à l'issue [#24](https://github.com/GabrielFotoPoto/utsushi/issues/24).
- **Voix claires** : +3 à +6 dB sur le centre, passe-haut sur le LFE, compression de dynamique légère, réglage mémorisé (valeurs à régler par le spike S1).
- **Traductions** : fichiers Fluent `.ftl`.

### Divergences tranchées

Résolues par l'utilisateur le 2026-12-10 ; les choix sont dans « Décisions prises ».

| Sujet | Claude-Fable | Gemini-Neon-3 | Gemini-Carbon | Décision |
|---|---|---|---|---|
| Nombre de processus | 2 (principal ; média en AppContainer) | 3 (analyse sans droits ; décodage matériel ; principal) | 3, contrats IPC dès le lot 1, AppContainer au lot 2 | **3 processus**, contrats IPC au lot 1, AppContainer au lot 2 |
| Cible de sonie | -18 LUFS, limiteur -1 dBTP | -16 LUFS | -18 LUFS, réglable de -23 à -16, limiteur -1 dBTP | **-18 LUFS**, réglable de -23 à -16, limiteur -1 dBTP |
| Taille du lot 1 | petit : vidéo seule | gros : vidéo, audio 5.1, zéro-copie, voix claires | gros (critère A/V sous 25 ms sur 60 s) | **petit** : vidéo seule ; audio et synchronisation au lot 2 ; zéro-copie par le spike S2 |
| Interface | Slint | Slint | spike court Slint contre egui, penchant egui pour les thèmes | **Slint**, spike S3 de 3 jours au plus ; thèmes TOML appliqués aux propriétés globales |

Décompte : processus 3 contre 2 ; -18 LUFS (Fable, Carbon) contre -16 (Neon) ; lot 1 gros (Neon, Carbon) contre petit (Fable) ; Slint (Fable, Neon) contre spike avec penchant egui (Carbon). L'avis Carbon est à l'origine du protocole de pool GPU et de l'`epoch_id`.

### Angles morts ajoutés

Chacun a une issue (milestone « Cadrage »).

- **Synchronisation audio/vidéo** : l'horloge maître est celle de l'audio (frames consommées par cpal) ; gestion des B-frames, des fréquences d'images variables et des seeks, avec un `epoch_id` monotone incrémenté à chaque seek pour purger les files inter-processus. Le critère de dérive est au lot 2 (l'audio n'est pas dans le lot 1).
- **Colorimétrie** : BT.601 et BT.709, plages limitée et complète, transmises avec chaque image (`VideoFrame`).
- **Perte de périphérique GPU** (`DeviceLost`, TDR sous Windows) : recréation du rendu sans perdre la lecture.
- **Durcissement de Media Foundation** : énumération explicite des transformations (MFT) autorisées, `SetDefaultDllDirectories`, aucun codec tiers chargé.
- **Version de wgpu verrouillée sur celle de Slint** (fonctionnalité `unstable-wgpu-*`).
- **Même adaptateur GPU (LUID) pour les processus qui partagent des images** : le partage d'images entre processus exige le même adaptateur.
- **Cibles de consommation chiffrées**, vérifiées par des tests : CPU au repos, CPU et mémoire en 1080p H.264 matériel, temps d'ouverture. Les valeurs sont à fixer après les spikes.
- **Vérification de mise à jour opt-in** : manuelle, désactivée par défaut, hors première version (décision prise).
- **Modèle de menace écrit** : [MODELE-MENACE.md](MODELE-MENACE.md).

### Briques proposées

`utsushi-ipc` (types partagés, versionnés), `utsushi-media` (processus isolé), `utsushi-audio` (traitement du signal pur, testable sur WAV), `utsushi-render` (wgpu, NV12), `utsushi-ui` (Slint, i18n, jetons de thème), `utsushi-core` (horloge audio maître, synchronisation, préférences).

IPC : messages binaires à longueur préfixée et bornée (postcard), file bornée, fichier transmis par poignée, temps en nanosecondes entières, dispositions de canaux énumérées, modèle d'erreur unique, **`epoch_id` monotone incrémenté à chaque seek** (voir « Relectures croisées »). `VideoFrame` : date de présentation, format NV12 ou P010, espace colorimétrique, mode de transport (mémoire partagée en v1 ; pool de textures `SHARED_NTHANDLE` avec fences et protocole `PoolInit` / `FrameReady` / `FrameRelease` en v2 si le spike S2 est un go, non vérifié).

## Annexe : estimations de durée de l'étude initiale (non mesurées)

Conservées pour mémoire seulement ; aucune n'a été mesurée et elles ne servent pas de planning.

| Piste | Contenu | Durée estimée (non mesurée) |
|---|---|---|
| 0 | Spikes | 3 à 4 semaines |
| 1 | Premier lecteur MP4/MKV sous Windows, puis macOS (environ 6 semaines), puis Linux (environ 8) | 14 à 18 semaines pour Windows |
| 2 | Isolation, ASS, chapitres, AC-3 | 10 à 16 semaines |
| 3 | HDR, sous-titres bitmap, passthrough, décodeurs maison, séparation de voix | non estimé |
