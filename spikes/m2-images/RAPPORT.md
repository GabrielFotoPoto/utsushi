# Spike M.2 (macOS) : partage des images décodées - rapport

Date : 2026-12-18. Machine : MacBook Apple M5 Pro, macOS 27.2.1 (26B131). Code : `spikes/m2-images/` (jetable, hors
espace de travail). Cadrage : `docs/LOT-MACOS.md`, sous-lot M.2, critères CM12, CM13, CM14 et exigence de protocole
M.2 (section 7). Preuves reproductibles, toutes vertes sur cette machine :

- `scenarios.sh` : 29 essais, chacun exige le statut de sortie et un motif exact de la sortie ;
- `profil.sh` : nécessité de chaque règle du profil de confinement ;
- `mesures.sh` : débits et service de décodage d'Apple ;
- `cargo test` : 12 tests unitaires (motif, format de fichier, revalidation des surfaces).

Cette version suit trois relectures de la PR #192 par un autre agent (Codex). Ce qu'elles ont changé, et ce qui reste
ouvert, est résumé en fin de rapport.

## Verdict : GO, avec deux écarts acceptés

La chaîne visée tient sur Apple Silicon, mesurée sur cette machine :

- un **fils confiné** par Seatbelt (refus par défaut, 4 autorisations) obtient un décodage **matériel** par
  VideoToolbox, sans repli logiciel (`kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder`) ;
- chaque image (`CVPixelBuffer` NV12 `420v` adossé à une **IOSurface**) est transmise au principal par **port Mach** ;
- le principal la **revalide** (annonce contre surface réelle, puis contrat et bornes qu'il fixe lui-même, étendue de
  chaque plan comprise), l'importe en **deux plans** Metal et l'affiche par **wgpu sur Metal** ; le chemin
  d'affichage ne copie aucun pixel par le processeur (la relecture de la cible ne sert qu'à vérifier les essais et
  se coupe : `--no-verify`) ;
- une surface n'est rendue au fils qu'une fois **sortie des sources de redessin** et sa **dernière lecture GPU
  achevée**.

Deux écarts, de même nature que sous Windows, sont détaillés plus bas : l'import n'est **pas en lecture seule**, et un
fils compromis **peut faire afficher un état intermédiaire de son image**. Le second est établi par un protocole
causal qui **remplace le protocole cadré** (commande volontairement retenue, preuve horodatée) ; ce remplacement a
été validé par le porteur du projet le 2026-12-18.

## Résultats par critère

| Critère | Résultat | Preuve |
|---|---|---|
| **CM12** affichage Metal, pas de pixel par le processeur | **Tenu, hors écran.** 120 images 720p30, 240 en 1080p60, 90 en 2160p30, toutes conformes. Le contrôle relit la cible de la commande d'affichage et vérifie **des points** : les barres de couleur et les bits du numéro de l'image ; ce n'est pas une comparaison de chaque pixel. | `scenarios.sh`, section CM12 |
| **CM13** fils compromis refusé, arrêté, principal réutilisable | **Tenu.** 11 fils compromis : annonce mensongère (largeur, nombre de plans, format BGRA annoncé NV12) : `TextureMismatch` « surface différente de l'annonce » ; format hors contrat annoncé honnêtement (BGRA, puis `y420` à trois plans, qui échoue aussi au contrôle du format, avant celui du nombre de plans, couvert par les tests unitaires) : « format hors contrat » ; 7680x4320 : « dimensions » ; pas de ligne de 4096 : « pas de ligne » ; allocation de 64 Mio de trop : « taille allouée » ; port qui n'est pas une IOSurface, séquence hors ordre, surfaces en vol au-delà du nombre permis : `HandleRejected`. Chaque fois, motif exact du refus, fils **vivant puis tué** par le principal (`SIGKILL` constaté), puis **le même principal** relit les 120 images, toutes conformes. | section CM13 |
| **CM13** plans qui se chevauchent | **Non produit** : IOSurface refuse de créer une surface dont la chrominance chevauche la luminance (essai `overlap-planes`). La vérification du principal (étendues disjointes, dans l'allocation, arithmétique contrôlée) n'est éprouvée que par les tests unitaires. | `overlap-planes`, `proto.rs` |
| **CM14** aucune IOSurface globale | **Tenu, sur la première surface importée.** Un autre processus du même compte ne la trouve pas par son identifiant (`IOSurfaceLookup`) ; la sonde doit rendre un code dédié, sinon l'essai échoue. | « surface introuvable » |
| **CM14** import en lecture seule | **Non tenu : écart 1.** | « droits de l'import » |
| **CM14** réutilisation seulement après libération, redessins compris | **Tenu.** Une surface réannoncée encore en vol est refusée. Pendant une pause de 25 redessins à 3 tailles : pixels identiques entre les redessins d'une même taille, et identiques à l'image affichée quand la taille d'origine revient ; surface source inchangée ; **aucune libération émise** ; le fils, qui continue de décoder, a **3 annonces en attente** (réserve de 4 surfaces) : il attend une libération qui ne vient pas. Après la reprise, la surface n'est libérée qu'une fois l'image suivante affichée, puis le décodeur la **réutilise** : le même identifiant IOSurface revient dans une annonce que le fils a émise **après avoir reçu** cette libération (chaque annonce porte le nombre de libérations reçues par le fils ; déclaratif, valable pour cet essai coopératif seulement). Une réannonce partie avant le signal fait échouer l'essai. Le principal échoue si l'une de ces conditions manque (vérifié en supprimant la détection de la réutilisation : l'essai échoue). | « pause et redimensionnements » |
| **CM14** essai à chevauchement contrôlé | **Fait, écart 2 constaté.** Protocole causal ci-dessous, qui remplace le protocole cadré (commande volontairement retenue, preuve horodatée) ; remplacement validé le 2026-12-18. | 5 derniers essais |

Le fils retient chaque `CVPixelBuffer` jusqu'au signal du principal. Avec une réserve de 8 surfaces, un essai à la main
a donné 5 annonces en attente et non 7 ; la cause n'est pas instrumentée.

## Essai de lecture pendant une réécriture (exigence de protocole M.2)

La lecture mesurée est **la commande de rendu de l'affichage** (même pipeline et même texture que l'affichage d'une
image), vers une cible hors écran : la présentation dans une fenêtre relève de M.6. Sa sortie est relue et comparée
**pixel par pixel**, à 24 niveaux près par composante. L'ordre entre lecture et écritures est établi **par
causalité**, sans horloge :

1. le fils prend le verrou en écriture et écrit le motif témoin sur la **moitié haute**, puis l'annonce ;
2. le principal redessine et attend la fin de la commande sur le GPU, puis envoie `CONTINUE` ;
3. le fils écrit la **moitié basse**, rend le verrou et l'annonce ;
4. un redessin final vérifie que la moitié basse a bien changé **après** la lecture.

La sortie du rendu porte elle-même la preuve de l'ordre : haut nouveau et bas d'origine ne peuvent coexister que si la
lecture s'est faite après la première écriture et avant la seconde. Ce que l'essai montre, c'est que le principal
**affiche un état intermédiaire** d'une réécriture faite par le fils ; il ne mesure pas une lecture GPU et une écriture
CPU simultanées au même instant, ce que nous ne savons pas instrumenter.

| Mode | Ce qui est comparé | Résultat |
|---|---|---|
| référence (aucune réécriture) | redessin contre image affichée | 0 pixel d'écart |
| **témoin positif** (réécriture complète achevée avant le redessin) | redessin contre motif témoin partout | 0 pixel d'écart : une réécriture est vue sur tous les pixels |
| **entre les deux moitiés de la réécriture**, 3 fois | redessin contre image composite (haut témoin, bas d'origine) | 0 pixel d'écart, exactement 460 800 pixels d'écart à l'image d'origine (la moitié haute en 1280x720, exigé par l'essai), puis 0 écart au témoin complet après la fin : **écart 2** |

## Écarts acceptés

Les deux écarts ont été acceptés par le porteur du projet le 2026-12-18.

1. **Import en écriture.** Sur une surface reçue, le principal a pris un verrou en écriture et modifié un octet
   (essai « droits de l'import »). L'import public (`IOSurfaceLookupFromMachPort`) n'a pas de paramètre de droits,
   et nous n'avons pas trouvé d'option qui impose la lecture seule à un autre processus. Nous n'avons pas prouvé
   qu'aucune n'existe. La texture Metal, elle, n'est créée qu'avec l'usage `ShaderRead`. **Analyse, non mesurée** :
   la protection perdue est celle du fils contre le principal, déjà le plus privilégié ; la frontière fils compromis
   vers principal n'en dépend pas. **Décision** : accepté (2026-12-18) ; à consigner dans `docs/MODELE-MENACE.md` en M.6.
2. **Image altérée par un fils compromis.** Un fils qui réécrit sa surface pendant l'affichage fait afficher une image
   mélangée (essai ci-dessus). La surface appartient au fils, qui garde l'écriture ; sous Windows aussi, le décodeur
   garde l'écriture sur sa texture. **Analyse, non mesurée** : un fils compromis peut déjà choisir les pixels qu'il
   décode. Sur le chemin GPU, le principal ne fait qu'échantillonner une texture ; sur le chemin de contrôle CPU
   (`--cpu`), il copie les octets par lectures volatiles avant de les interpréter et ne forme jamais de référence
   Rust sur la mémoire partagée. **Décision** : accepté (2026-12-18), comme sous Windows.

## Confinement

Le profil (`src/sandbox.rs`) est en refus par défaut et n'autorise que ceci. `profil.sh` montre, par élimination, que
chaque règle est nécessaire : le profil complet décode les 120 images conformes (vérifié dans la sortie), et le
profil privé de chaque règle échoue **à l'étape et avec le message attendus**, ci-dessous ; tout autre échec
(lancement, plantage, délai) fait échouer le script.

| Autorisation | Échec sans elle |
|---|---|
| `file-read-data` sous `/System/Library` | `VTDecompressionSessionCreate` : -12906 (décodeur introuvable) |
| `file-read-metadata` du **seul** dossier de l'exécutable | fils bloqué (CoreFoundation cherche le paquet principal ; en production : le `.app`) |
| `mach-lookup` de **`com.apple.coremedia.videodecoder` seulement** | `VTDecompressionSessionCreate` : -12911 |
| `iokit-open-user-client` de la classe **`IOSurfaceRootUserClient` seulement** | le rappel du décodeur échoue |

**Contrôle du confinement.** Le fils confiné tente quatre opérations, chacune avec un résultat explicite :

- rouvrir le média par son chemin ;
- joindre un serveur TCP local réellement prêt (ouvert par le principal) ;
- lancer `/usr/bin/true` ;
- écrire dans un dossier privé créé par le principal.

Confiné, les quatre sont refusées avec `EPERM`. **Contrôle négatif** : sans confinement, les quatre réussissent. Le
contrôle sait donc distinguer un refus d'un échec du dispositif. Les refus de Seatbelt ne sont pas journalisés pour
ces processus sur cette machine.

**Où se fait le décodage : hypothèse.** `mesures.sh` relève deux processus `VTDecoderXPCService` (service de
VideoToolbox, parent `launchd`) pendant une session de 1 800 images dont il vérifie qu'elle tourne encore au relevé
et qu'elle se termine sans erreur ; il ne relie pas leur PID à notre fils. Sans l'accès à
`com.apple.coremedia.videodecoder`, le décodage échoue, et le profil n'autorise l'ouverture d'aucun pilote autre
qu'IOSurface. Notre **hypothèse** est que le décodage matériel se fait dans ce service d'Apple, dont le fils n'est que
client ; elle n'est pas démontrée.

## Autres réponses du spike

- **Faut-il une barrière (fence) entre décodage et affichage ?** Pas dans l'usage mesuré, limité au décodeur
  synchrone : le fils attend `VTDecompressionSessionWaitForAsynchronousFrames` avant d'annoncer une image, et les 450
  images ainsi annoncées étaient conformes au contrôle par points, sans attente GPU supplémentaire. Le mode
  asynchrone de VideoToolbox n'a pas été essayé.
- **Canal Mach.**
  - Le fils ne reçoit à la naissance que le port de bootstrap commun à la session ; aucun canal privé n'existe
    avant le rendez-vous.
  - Le principal enregistre un nom de bootstrap aléatoire (128 bits) ; le fils s'y présente avant de se confiner.
  - Le principal n'accepte que le message dont le **jeton d'audit du noyau** porte le PID du fils lancé : un intrus
    qui se présente le premier est ignoré.
  - Le nom est retiré dès le bonjour du fils : un intrus tardif reçoit `0x44e` (service inconnu). Ensuite, deux
    ports privés.
  - Chaque message reçu garde son tampon d'origine ; sa forme exacte est vérifiée selon son type avant toute
    lecture : taille, aucun port de réponse, nombre et nature des descripteurs, remorque d'audit de format 0 et de
    taille suffisante.
  - Seul le droit attendu est extrait, et seulement s'il a été validé ; le reste est détruit dans ce même tampon par
    `mach_msg_destroy`, qui ne libère pas un descripteur de mémoire hors ligne volatile (voir « non vérifié »). Un
    message partiel (`MACH_RCV_BODY_ERROR`) est détruit dans son tampon et arrête la session.
  - Les échéances sont absolues : des messages étrangers ne repoussent pas le chien de garde, et une échéance dépassée
    ne reçoit plus rien, même si la file est alimentée.
  - La file des messages mis de côté est bornée.
  - Les séquences doivent se suivre exactement.
- **Revalidation en deux temps.** Les métadonnées (format, dimensions, plans, pas de ligne, taille allouée) sont
  validées sans verrou ni projection de la surface ; seulement ensuite, les décalages des plans sont lus sous verrou en
  lecture seule, puis vérifiés (dans l'allocation, sans chevauchement). La séquence, le nombre d'images de l'en-tête et
  le nombre de surfaces en vol sont contrôlés avant même de résoudre le port en IOSurface.
- **Fichier par descripteur.** Le principal ouvre le média, en lit l'en-tête borné par `pread` sur ce même
  descripteur, puis le transmet en descripteur 3 (`posix_spawn` avec `POSIX_SPAWN_CLOEXEC_DEFAULT`, environnement
  vide, chaque appel de préparation contrôlé). Piège : sur macOS, `adddup2(fd, fd)` ne retire pas `FD_CLOEXEC` ; il
  faut `posix_spawn_file_actions_addinherit_np`.
- **Débit** (`mesures.sh`, 5 sessions par vidéo). Chaque session comprend le lancement du fils confiné, le décodage
  non cadencé, la transmission, la revalidation, l'import, le rendu et l'attente du GPU, sans relecture.
  - 240 images 1080p : 0,25 à 0,27 s (trois séries de 5).
  - 90 images 2160p : 0,26 à 0,30 s (trois séries de 5).
  - C'est très au-dessus du temps réel. Il n'y a aucune mesure d'énergie ni de cadence.

## Dépendances

Les trois crates approuvées (`objc2-video-toolbox`, `objc2-core-media`, `objc2-core-video`, 0.3.2) suffisent, avec
des crates déjà dans l'arbre :

- `objc2`, `objc2-core-foundation`, `objc2-io-surface`, `objc2-metal` ;
- `libc` ;
- `wgpu` 30.0.2 avec la fonctionnalité `metal`.

`block2`, prévu par le cadrage, n'est pas nécessaire : les rappels VideoToolbox sont des fonctions C. Mach et
`sandbox_init` sont déclarés à la main. Licences : MIT, Apache-2.0, Zlib, ISC, BSD-2-Clause, Unicode-3.0 (`deny.toml`
du spike).

## Ce qui n'est PAS vérifié

- **Présentation dans une fenêtre** (`CAMetalLayer`) : le rendu se fait dans une cible hors écran, avec le même
  pipeline. La présentation relève de M.6.
- **Preuve du confinement par le principal** (CM26) : le fils se confine lui-même après le rendez-vous et le principal
  ne le constate pas. C'est l'objet du spike M.1 (Seatbelt, App Sandbox, XPC).
- **Arrêt d'un fils qui ne coopère pas, bornes mémoire** (CM7, CM8) : M.1.
- **Chemins d'erreur Mach** : message partiel (`MACH_RCV_BODY_ERROR`), message à descripteur de mémoire hors ligne,
  envoi qui échoue après cession d'un droit (le droit cédé peut alors fuir : le code ne libère pas un nom qui ne
  serait plus le nôtre). Le code traite les deux premiers (destruction dans le tampon, arrêt de la session), mais
  aucun essai ne les provoque.
- **Annonce au-delà du nombre d'images** : refusée par le code, sans essai qui la provoque.
- **Descripteur de mémoire hors ligne volatile** : `mach_msg_destroy` ne le libère pas. Un fils compromis qui en joint
  un à un message rejeté laisserait une projection dans le principal (fuite de mémoire, pas d'accès aux données du
  principal). Non traité dans le spike ; à traiter et éprouver en M.3.
- **Plans qui se chevauchent** : non produits (IOSurface refuse) ; la vérification du principal n'est éprouvée que par
  tests unitaires.
- **Coût de la revalidation** : la lecture des décalages sous verrou projette la surface en mémoire du principal. Le
  coût n'est pas mesuré à part ; il est compris dans les débits.
- **HEVC, 10 bits, autres résolutions et pas de ligne** : seul le H.264 8 bits 4:2:0 a été essayé.
- **Autres Mac et versions de macOS** : seule cette machine (M5 Pro, macOS 27.2.1). La cible proposée est macOS 15 ;
  le profil et le nom du service d'Apple peuvent changer d'une version à l'autre (à rejouer avec `profil.sh`).
- **Réutilisation d'un PID** : le jeton d'audit compare le PID, pas sa version (`p_idversion`) ; à ajouter en M.3.
- **Runner GitHub** : le workflow `spike-m2` ne lance que format, clippy, tests unitaires, construction et audit ; le
  décodeur matériel n'est pas garanti dans la machine virtuelle.

## Changements après les relectures de la PR #192

**Première relecture** : 4 points bloquants et 7 importants.

- **L'essai de chevauchement mesurait une autre commande** : une copie Metal séparée, et non l'affichage. Son ordre
  reposait sur des horodatages trop larges. Il est remplacé par l'essai causal ci-dessus, sur la commande de rendu de
  l'affichage.
- **Le rapport affirmait à tort que le rendez-vous disparaissait après le bonjour** : le code gardait le nom jusqu'à
  la fin. C'est corrigé, et l'essai « intrus tardif » le vérifie (il échoue si le nom reste ouvert).
- **Un rejet Mach pouvait détruire le message à partir d'une copie tronquée** : chaque message est désormais détruit
  dans son tampon d'origine.
- **Une séquence répétée pouvait faire libérer l'image affichée** : les séquences doivent maintenant se suivre, et une
  réserve de 1 surface n'est plus acceptée (minimum 2).
- **Revalidation** : elle conserve les tailles natives, contrôle l'étendue de chaque plan et calcule en arithmétique
  contrôlée.
- **Contrôle de confinement** :
  - un résultat explicite par opération, avec un serveur et un dossier réellement prêts ;
  - la règle `sysctl-read hw.*`, présentée comme nécessaire, ne l'était pas (`profil.sh`) : elle est retirée.
- **Essais** :
  - statut de sortie et motif exact exigés ;
  - refus, fils tué et reprise complète exigés pour chaque fil compromis ;
  - trois fils compromis de plus : format mensonger, allocation démesurée, format à trois plans ;
  - témoin et pause comparés pixel par pixel ;
  - sonde de recherche à sortie normale exigée.
- **Mesures citées par le rapport** : débits, nécessité du profil et service d'Apple sont maintenant produits par des
  scripts.

**Seconde relecture** : 1 point bloquant et 3 importants nouveaux, plus des affirmations trop fortes.

- **Bloquant : un message sans descripteur pouvait faire libérer un droit du principal.** Le droit était construit à
  partir d'une donnée du fils même quand aucun descripteur n'avait été validé. Il n'est plus construit que dans la
  branche validée.
- **Message partiel** : détruit dans son tampon avant l'arrêt de la session.
- **Annonces au-delà du nombre d'images** : refusées avant l'import.
- **Chemin CPU** : il formait des références Rust sur une mémoire que le fils peut écrire en même temps ; il copie
  maintenant par lectures volatiles.
- **Revalidation** : les métadonnées sont validées avant toute projection de la surface.
- **Échéances** : une échéance dépassée ne reçoit plus de message.
- **Pause** : la libération après la reprise et la réutilisation de la surface sont exigées. Le décompte des
  redessins est corrigé (25 à 3 tailles).
- **Contrôle de confinement** : il est obligatoire quand il est demandé.
- **Intrus tardif** : sa sortie normale est exigée.
- **Rapport** :
  - contrôle par points des images ;
  - « état intermédiaire » plutôt que « chevauchement » ;
  - lieu du décodage présenté comme une hypothèse ;
  - port de bootstrap présent dès la naissance ;
  - observation non instrumentée de la réserve de 8 surfaces ;
  - nombre de plans couvert seulement par les tests unitaires.

**Troisième relecture** : 1 point bloquant pour le GO (le protocole de l'essai CM14), 6 importants et 1 mineur.

- **Protocole CM14** : non changé ; le remplacement du protocole cadré par le protocole causal a ensuite été validé
  par le porteur du projet (2026-12-18).
- **Pause** : la réutilisation doit suivre la réception de la libération par le fils, sinon l'essai échoue.
- **Attente des processus** : le statut d'un processus n'est plus jamais supposé (retour de `waitpid` vérifié, reprise
  sur `EINTR`) ; « tué par le principal » exige que le signal ait été remis à un fils vivant ; les sondes rendent des
  codes dédiés.
- **Port** : séquence, nombre d'images et surfaces en vol sont contrôlés avant la résolution en IOSurface.
- **Reprise après refus** : le contrôle de confinement demandé s'applique aussi à la session de reprise.
- **`profil.sh`** : étape et message attendus exigés pour chaque règle retirée.
- **Mesures** : 460 800 exigé par l'essai ; `mesures.sh` vérifie que la session observée tourne et réussit.
- **Mémoire hors ligne volatile** : non traitée, consignée comme non vérifiée (M.3).

**Restent ouverts**, et listés plus haut :

- la présentation dans une fenêtre (M.6) ;
- une lecture GPU et une écriture CPU simultanées, que nous ne savons pas instrumenter ;
- les chemins d'erreur Mach rares, traités dans le code mais sans essai ;
- la preuve du confinement par le principal (M.1) ;
- la mémoire hors ligne volatile (M.3).
