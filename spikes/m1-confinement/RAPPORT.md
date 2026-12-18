# Rapport du spike M.1 (macOS) : confinement des fils

Sous-lot M.1 du [portage macOS](../../docs/LOT-MACOS.md). Il compare Seatbelt, App Sandbox par exécutable et les
services XPC, sur un fils factice lancé comme le fera Utsushi (pas par `sandbox-exec`). Il mesure aussi la preuve du
confinement avant l'accès au fichier, les droits effectifs, l'arrêt indépendant du fils, la limite mémoire noyau, les
services média sous confinement et le coût de lancement.

Machine : MacBook Pro M5 Pro, macOS 27.2.1 (Darwin 27.2.0), Rust 1.100.1. Mesures du 2026-12-18.

## Verdict : GO, avec trois écarts à valider

Le cadrage exige CM4, CM5, CM7, CM9 et CM26 pour un GO. Les cinq tiennent sur ce Mac, avec un témoin non confiné qui
prouve que chaque sonde sait détecter l'accès qu'elle teste. La voie retenue est **Seatbelt posé par un lanceur de
confiance avant `execve`**, sous un **faucheur** parent de tous les fils, avec une **limite mémoire noyau**.

Trois écarts sont à valider par toi (section « Écarts à valider ») :

1. la limite mémoire noyau arrête toujours le fils, mais pas instantanément : avec des allocations concurrentes, le
   pic a dépassé la limite de 32 Mio de 27 Mio au pire ;
2. la preuve du confinement et la limite mémoire passent par des interfaces privées d'Apple ;
3. le fils garde sa sortie d'erreur (descripteur 2), que CM3 ne prévoit pas.

## Architecture retenue

```
principal (Supervisor)                faucheur (reaper)                 lanceur (launch)          fils (child)
  canal de commande (fd 3)   ----->     posix_spawn, environnement vide,   sandbox_init(profil)  -->  même processus,
  paire AF_UNIX par fils     ----->     descripteurs 0 à 3 seulement       puis exec en gardant      jamais exécuté
  attend READY, puis                    (CLOEXEC par défaut)               la limite mémoire          hors confinement
  sandbox_check(pid) == 1               tue tous les fils à la mort        (POSIX_SPAWN_SETEXEC)      READY, puis
  puis seulement : fichier (SCM_RIGHTS)  du principal (fin de fichier)                                 reçoit le fichier
```

- **Confinement avant tout code du fils.** Le lanceur applique le profil, puis s'exécute en fils dans le même
  processus. Le code du fils ne tourne jamais sans confinement, et le confinement est irréversible.
- **Preuve par le système (CM26).** Le principal interroge lui-même `sandbox_check(pid, NULL, 0)` après le `READY` du
  fils et avant de lui envoyer le fichier. Le confinement étant irréversible, une preuve obtenue avant l'envoi reste
  valable après.
- **Arrêt indépendant du fils (CM7).** Le faucheur est un processus de confiance, parent de tous les fils. Il les tue
  tous quand son canal de commande arrive en fin de fichier, c'est-à-dire à la mort du principal.
- **Limite mémoire noyau (CM8a).** Elle est posée à la création par `posix_spawnattr_setjetsam_ext`, sans privilège.
  Un `execve` simple la perd (constaté) : le lanceur s'exécute donc par `posix_spawn` avec `POSIX_SPAWN_SETEXEC`, qui
  garde les attributs de lancement.

## Résultats par critère

`scenarios.sh` lance tous les essais. Chaque essai échoue au premier critère non tenu.

| Critère | Essai | Résultat |
|---|---|---|
| CM3 descripteurs | `essai droits` | Avant le transfert : 0, 1, 2 et le canal (3). Après : 0, 1, 2 et le fichier, le canal étant fermé. **Écart 3** : la sortie d'erreur (2) est présente. |
| CM4 droits sur le fichier | `essai droits` | Lecture par le descripteur permise. Refusés : rouvrir le fichier par son chemin (`F_GETPATH`), lister le dossier personnel, lire un fichier du dossier personnel (`EPERM`), écrire par le descripteur (`EBADF`). Sur les trois rôles. |
| CM5 réseau, processus, services | `essai droits` | Refusés : socket TCP, UDP et `AF_UNIX`, `posix_spawn`, `fork` (`EPERM`), service Mach non autorisé (`com.apple.coreservices.launchservicesd`, `0x44c`). Sur les trois rôles. |
| Témoin non confiné | `essai droits` | Le même fils sans confinement voit les 9 accès permis : les sondes détectent bien ce qu'elles testent. |
| CM6 confinement refusé | `essai cm6` | Profil invalide : le lanceur s'arrête avec un code dédié (6) avant `execve`. Le code du fils ne tourne jamais (aucune ligne écrite), aucun descripteur n'est transmis, aucune relance sans confinement. |
| CM7 mort du principal | `essai cm7` | Principal tué (`SIGKILL`) avec un fils qui ignore les signaux et boucle : fils et faucheur terminés en 6 ms. |
| CM8a limite mémoire | `essai cm8`, `essai cm8-depassement` | Limite de 32 Mio sur le fils audio. 24 Mio : termine normalement. Un seul fil d'allocation à 40 ou 96 Mio : tué par le noyau à 31,8 Mio constatés, avant tout dépassement. Allocations concurrentes (8, 16, 32 fils) : toujours tué, mais **écart 1** (voir plus bas). Le principal reste utilisable après chaque arrêt. |
| CM9 isolation latérale | `essai cm9` | Un fils de décodage ne peut ni signaler un fils d'analyse vivant (`EPERM`), ni obtenir son port de tâche (`task_for_pid`, `0x5`). Témoin non confiné : le signal est permis. `task_for_pid` est aussi refusé sans confinement (protection du système), donc seul le signal discrimine. Aucun profil ne permet d'écrire où que ce soit : il n'existe pas de stockage d'un fils que l'autre pourrait ouvrir. |
| CM26 preuve du confinement | `essai cm26` | Fils qui saute son confinement puis annonce `READY` : le principal constate par le système qu'il n'est pas confiné, ne lui transmet rien et le tue. Le principal reste utilisable ensuite. |
| Services média | `essai media` | Détail ci-dessous. |
| Coût de lancement | `essai lancement` | Du lancement à la preuve du confinement : 10 à 29 ms, médiane 11 à 21 ms selon la charge du Mac (20 lancements par mesure). |

## Services média sous confinement

Le confinement est posé avant `execve` : les bibliothèques se chargent déjà confinées, contrairement au spike M.2
(confinement posé après leur chargement). `essai media` vérifie chaque service dans chaque rôle.

| Service | Décodage | Audio | Analyse |
|---|---|---|---|
| Session VideoToolbox, décodeur matériel exigé (H.264) | permise | refusée | refusée |
| Création d'une IOSurface | permise | refusée | refusée |
| Décodage AAC par AudioToolbox | refusé (le fils tombe) | permis | refusé (le fils tombe) |
| Mémoire partagée reçue du principal, écrite par le fils, relue par le principal | permise | permise | permise |

Hors du rôle audio, AudioToolbox fait tomber le fils (`SIGBUS`) au lieu de rendre une erreur. Sans conséquence ici :
seul le fils audio s'en sert.

Metal n'est pas testé dans un fils : d'après le spike M.2, l'affichage Metal se fait dans le principal, et le fils de
décodage n'a besoin que de VideoToolbox et d'IOSurface.

## Profils

Refus par défaut, environnement vide. `profil.sh` retire chaque règle à son tour : chacune des 16 est nécessaire (le
fils ne démarre plus, ou le service de son rôle est refusé).

| Rôle | Règles |
|---|---|
| Tous | `process-exec` du seul exécutable du fils ; lecture du répertoire `/` ; sysctl `hw.p*` |
| Décodage | lecture de `/System/Library` ; métadonnées du dossier de l'exécutable ; service `com.apple.coremedia.videodecoder` ; classe IOKit `IOSurfaceRootUserClient` |
| Audio | lecture des données et métadonnées de `/System/Library` ; service `com.apple.audio.AudioComponentRegistrar` |
| Analyse | rien de plus |

Sans la lecture de `/` ou des sysctl `hw.p*`, le programme abandonne au démarrage. Le nom exact de la sysctl nécessaire
n'apparaît pas dans `sysctl -a`, d'où le préfixe.

## Écarts à valider

1. **Limite mémoire : arrêt asynchrone avec des allocations concurrentes.** La limite est appliquée par le noyau et
   tue toujours le fils. Avec un seul fil d'allocation, l'arrêt tombe avant tout dépassement constaté. Avec 8, 16 ou
   32 fils qui allouent en même temps, l'arrêt arrive un peu plus tard. Sur environ 800 essais, le dépassement reste
   en général sous 2,5 Mio, mais il a atteint **27 Mio au pire**, soit un pic d'environ 59 Mio pour une limite de
   32 Mio.
   - Mesure : le fils annonce chaque tranche de 64 Kio qu'il a touchée. Le pic est borné par en bas par l'empreinte
     de départ plus les tranches annoncées, et par en haut à une tranche par fil près.
   - Métrique différente de Windows : la limite porte sur l'empreinte physique (pages modifiées, compressées
     comprises), pas sur la mémoire engagée. Une réservation jamais touchée ne compte pas.
   - Comparaison : Windows refuse l'allocation tout de suite (`job.rs:45-47`). C'est donc plus faible que Windows,
     mais nettement plus fort que la surveillance par le principal (CM8b), qui n'a plus lieu d'être.
   - Le seuil proposé au cadrage pour CM8b (48 Mio de pic, 100 ms) n'est pas tenu au pire. L'arrêt, lui, tombe en
     moins de 50 ms dans tous les essais.
2. **Interfaces privées d'Apple.** La preuve du confinement (`sandbox_check`) et la limite mémoire
   (`posix_spawnattr_setjetsam_ext`) ne sont pas dans les en-têtes publics. `sandbox_init` est public mais déprécié.
   Apple peut les changer avec macOS.
   - Les trois échouent fermés : sans `sandbox_check`, le programme ne se charge pas ; sans la limite, le lanceur
     s'arrête et le fils ne tourne pas ; une preuve absente ou négative fait tuer le fils.
   - Elles interdisent l'App Store, qui n'est pas visé. L'effet sur la notarisation n'est pas vérifié.
   - Il faut un essai de non-régression à chaque version de macOS (en M.3).
3. **Sortie d'erreur du fils.** Le fils garde le descripteur 2, hérité du faucheur. CM3 ne prévoit que l'entrée, la
   sortie, le tube et le fichier. Le lanceur s'en sert pour dire pourquoi le confinement a échoué ; le principal, lui,
   ne se fie qu'au code de sortie. En M.3, soit on le redirige vers `/dev/null` ou vers un tube lu par le principal,
   soit on accepte l'écart.

## Alternatives comparées

`comparaison/comparaison.sh` reproduit ces observations. Ce sont des observations, pas des essais à réussir.

| Voie | Ce qui est constaté | Retenue ? |
|---|---|---|
| **Seatbelt par lanceur** | Tous les critères ci-dessus. Lancement en 10 à 29 ms. Pas de signature requise. | **Oui** |
| **App Sandbox par exécutable** (signature ad hoc avec l'entitlement `com.apple.security.app-sandbox`) | Confiné (preuve 1). Refusés : fichier personnel, TCP, service Mach, signal. **Permis : `fork` et `posix_spawn`**, et l'ouverture par chemin d'un fichier du dossier temporaire (un fichier hors de ce dossier est refusé). Un profil Seatbelt ne peut pas être ajouté par-dessus (`sandbox_init` : `EPERM`). Crée un conteneur dans `~/Library/Containers` ; premier lancement en 230 ms, puis environ 10 ms. | Non : plus permissif que Seatbelt, et impossible à resserrer |
| **Service XPC** (dans une application, confiné par App Sandbox) | Confiné (preuve 1). Le service meurt 9 à 12 ms après la mort du client, même s'il ignore `SIGTERM` (launchd l'arrête). Premier message en 98 à 142 ms. Lancé par launchd, il n'est pas l'enfant du faucheur : la limite mémoire par `posix_spawn` ne s'applique pas (autre moyen non vérifié). Hérite des permissions d'App Sandbox. | Non : plus lent, plus permissif, limite mémoire non maîtrisée |
| Paire `AF_UNIX` anonyme | Utilisée par la voie retenue comme canal entre le principal et chaque fils. Pas de jeton du pair fiable sur une paire anonyme (celui du créateur) : la preuve passe par `sandbox_check` sur le PID du fils, que le faucheur lance lui-même. | Oui, comme canal |

Les deux essais d'App Sandbox et de XPC ont créé deux conteneurs vides dans `~/Library/Containers`
(`fr.utsushi.spike-m1.appsandbox` et `fr.utsushi.spike-m1.xpctest`). Ils ne sont pas supprimés sans ton accord.

## Dépendances

Aucune nouvelle : `libc` 0.2.191 seulement, déjà dans le `Cargo.lock` de l'espace de travail. Les frameworks Apple
(CoreFoundation, CoreMedia, VideoToolbox, IOSurface, AudioToolbox) sont liés directement, sans crate. Le spike est
hors espace de travail (`[workspace]` vide).

## Ce qui n'est PAS vérifié

- Le décodage d'images réelles dans le fils confiné de cette architecture. Seule la création d'une session matérielle
  est testée ici ; le décodage complet sous confinement l'a été en M.2 (confinement posé après le chargement).
- Le passage d'une IOSurface au principal sous ce profil. Prouvé en M.2, mais pas refait avec le lanceur.
- La sortie du son (CoreAudio) : le fils audio décode, il ne joue pas. Elle relève du principal en M.10.
- Une borne supérieure garantie au dépassement mémoire : seuls des maxima observés sont donnés.
- Un autre moyen de limiter la mémoire d'un service XPC.
- L'effet des interfaces privées sur la notarisation, et leur stabilité d'une version de macOS à l'autre.
- Les autres Mac et les autres versions de macOS. Le workflow manuel `spike-m1` lancera les essais de confinement
  sur un runner macOS 15 une fois fusionné.
- Le jeton d'audit du pair sur la paire anonyme (`LOCAL_PEERTOKEN`) : non utilisé, donc non vérifié.
