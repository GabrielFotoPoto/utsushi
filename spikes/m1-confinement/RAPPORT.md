# Rapport du spike M.1 (macOS) : confinement des fils

Sous-lot M.1 du [portage macOS](../../docs/LOT-MACOS.md). Il compare Seatbelt, App Sandbox par exécutable et les
services XPC, sur un fils factice lancé comme le fera Utsushi (pas par `sandbox-exec`). Il mesure aussi la preuve du
confinement avant l'accès au fichier, les droits effectifs, l'arrêt indépendant du fils, la limite mémoire noyau, les
services média sous confinement et le coût de lancement.

Machine : MacBook Pro M5 Pro, macOS 27.2.1 (Darwin 27.2.0), Rust 1.100.1. Mesures du 2026-12-18.

## Verdict : GO, avec quatre écarts acceptés le 2026-12-21

Le cadrage exige CM4, CM5, CM7, CM9 et CM26 pour un GO. Les cinq tiennent sur ce Mac, sur les trois rôles. Un témoin
non confiné prouve que chaque sonde sait détecter l'accès qu'elle teste ; les refus que le témoin subit aussi ne sont
pas attribués au confinement.

La voie retenue est **Seatbelt appliqué par le fils lui-même avant toute donnée**, lancé par un **faucheur** parent de
tous les fils avec une **limite mémoire noyau**, et **prouvé par le système** avant l'envoi du fichier.

Quatre écarts, acceptés par l'utilisateur le 2026-12-21 (section « Écarts acceptés ») :

1. la limite mémoire arrête toujours le fils, mais avec des allocations concurrentes le pic a dépassé la limite de
   32 Mio de 23,5 Mio au pire ;
2. la preuve du confinement et la limite mémoire passent par des interfaces privées d'Apple, et la preuve ne couvre
   pas toutes les règles du profil ;
3. le fils se confine lui-même au démarrage : son propre code de démarrage tourne un court instant sans
   confinement, avant toute donnée ;
4. le critère CM5 du cadrage est amendé : Seatbelt laisse créer un socket, il en refuse seulement l'usage.

## Architecture retenue

```
principal (Supervisor)                faucheur (reaper)                      fils (child)
  canal de commande (fd 3)   ----->     posix_spawn, environnement vide,  -->   sandbox_init(profil du rôle) en
  paire AF_UNIX par fils     ----->     fd 0 et 2 vers /dev/null, 1, 3,        tout début, avant READY ;
  attend READY, puis prouve :           limite mémoire noyau à la création     aucune exécution permise ensuite
    vivant et enfant du faucheur,       ne récolte un fils que sur demande     reçoit le fichier (SCM_RIGHTS)
    confiné, profil du bon rôle,        (PID réservé, statut et pic gardés)
    encore vivant après le constat      tue tous les fils à la mort du
  puis seulement : envoie le fichier      principal, même pendant une attente
```

- **Confinement avant toute donnée.** Le fils applique son profil en tout début d'exécution, avant de se dire prêt.
  Le profil n'autorise aucune exécution de programme.
- **Preuve par le système, liée au bon processus (CM26).** Après le `READY`, le principal vérifie que le fils est
  vivant, enfant du faucheur et pas en cours de sortie, qu'il est confiné (`sandbox_check`), que son profil est
  celui de son rôle, puis qu'il est toujours vivant. La signature du profil interroge le système opération par
  opération : chaque règle du rôle est permise (services Mach, lectures de fichiers), les règles des autres rôles
  et des opérations interdites à tous (réseau sortant, `fork`, écriture) sont refusées. Le faucheur ne récolte jamais un fils de lui-même : le PID
  ne peut pas être réutilisé pendant la décision.
- **Arrêt indépendant du fils (CM7).** Le faucheur tue tous les fils quand son canal de commande arrive en fin de
  fichier, c'est-à-dire à la mort du principal, y compris pendant qu'il attend la fin d'un fils ou d'un fils qu'il
  vient de tuer. Chaque attente est bornée (5 s) ; un fils reste enregistré jusqu'à sa récolte ; un délai ou une
  erreur est remonté comme tel, jamais comme un statut ordinaire.
- **Limite mémoire noyau (CM8a).** Elle est posée à la création par `posix_spawnattr_setjetsam_ext`, sans privilège.

### Pourquoi le fils se confine lui-même

La première version faisait appliquer le profil par un lanceur, puis s'exécuter le fils (`execve`). La relecture et
les essais ont montré deux défauts :

- **un `execve` perd la limite mémoire** (constaté). Il fallait donc permettre au fils d'exécuter son propre
  programme, et un fils compromis pouvait s'en servir pour se relancer sans limite : il a alloué 60 Mio malgré une
  limite de 32 Mio ;
- **`sandbox_check` répond « confiné » pour un PID qui n'existe pas** (constaté). Une preuve non liée au bon
  processus ne prouvait rien.

Le fils lancé directement garde sa limite, son profil n'autorise plus aucune exécution (`essai reexec` : refusée,
`EPERM`), et la preuve est liée au processus et au rôle. En échange, le code de démarrage du fils tourne sans
confinement jusqu'à `sandbox_init` (point 3).

## Résultats par critère

`scenarios.sh` lance tous les essais ; chacun échoue au premier critère non tenu.

| Critère | Essai | Résultat |
|---|---|---|
| CM3 descripteurs | `essai droits` | Avant le transfert : 0 et 2 (`/dev/null`, chacun vérifié par le périphérique), 1 (sortie vers le principal) et le canal (3). Après : 0, 1, 2 et le fichier, le canal étant fermé. Le descripteur reçu est un fichier ordinaire. Le message d'envoi est reçu par fragments jusqu'à `FIN`, borné à 4 096 octets ; un envoi partiel est refusé. |
| CM4 droits sur le fichier | `essai droits` | Lecture par le descripteur permise. Refusés (`EPERM`) : rouvrir le fichier par son chemin (connu du principal), par le chemin que rend `F_GETPATH` (lui-même permis), ouvrir le dossier personnel, ouvrir un fichier fictif du dossier personnel. L'écriture par le descripteur échoue (`EBADF`), mais le témoin subit le même refus : il tient au descripteur en lecture seule, pas au confinement. |
| CM5 réseau, processus, services | `essai droits` | Créer un socket TCP, UDP ou `AF_UNIX` est **permis** ; s'en servir (`connect`, `sendto`) est refusé (`EPERM`). Refusés : `posix_spawn`, `fork`, service Mach non autorisé (`0x44c`). Aucun accès réseau n'aboutit. Le cadrage exige le refus de la création : **point 4**. |
| Témoin non confiné | `essai droits`, `essai cm9` | Constaté non confiné par le système, aucune preuve enregistrée. Il obtient chacun des accès ci-dessus, et le stockage de l'autre rôle. |
| CM6 confinement refusé | `essai cm6` | Profil invalide : le fils s'arrête avec un code dédié (6) avant `READY`, avant toute opération ; le statut est remonté tel quel ; rien n'est transmis, aucune relance sans confinement. |
| CM7 mort du principal | `essai cm7` | Principal tué (`SIGKILL`, statut vérifié) avec deux fils qui ignorent les signaux et bouclent, juste après avoir demandé au faucheur d'attendre la fin de l'un d'eux : les deux fils et le faucheur terminés en 6 à 12 ms (échéance exigée : 2 s). Les cibles d'essai du principal tué sont retirées par l'essai. |
| CM8a limite mémoire | `essai cm8`, `essai cm8-depassement` | Limite de 32 Mio sur le fils audio ; le pic est le maximum tenu par le noyau sur toute la vie du fils, lu après sa fin et avant sa récolte. 24 Mio : termine normalement. Un fil d'allocation à 40 ou 96 Mio : tué au premier franchissement, pic noyau 32,0004 Mio (moins d'une page au-delà). Témoin sans limite : 96 Mio alloués, fin normale. Allocations concurrentes : **point 1**. Le motif noyau de l'arrêt (jetsam) n'est pas lu : `SIGKILL` seul est constaté, l'attribution à la limite repose sur le témoin. |
| CM8 re-exécution | `essai reexec` | Un fils qui tente de se relancer pour perdre sa limite : refusé (`EPERM`). |
| CM9 isolation latérale | `essai cm9`, `essai droits` | Refusés : signaler un autre fils vivant (`EPERM`), lire un stockage fictif d'un autre rôle (`EPERM`). Le témoin obtient les deux. `task_for_pid` est refusé, mais aussi au témoin (protection du système) : ce refus n'est pas attribué au confinement. |
| CM26 preuve du confinement | `essai cm26` | Refusés sans rien transmettre, fils tué : fils non confiné ; fils de décodage confiné par le profil de l'analyse ; fils de décodage confiné par son profil élargi au réseau sortant, ou à la lecture des composants audio (l'ancienne signature, limitée aux services Mach, l'acceptait) ; fils mort entre `READY` et le constat (son statut réel est remonté). Le principal reste utilisable. |
| Services média | `essai media` | Détail ci-dessous. |
| Coût de lancement | `essai lancement` | Du lancement à la preuve : 29 à 56 ms selon la charge du Mac (20 lancements par mesure). Plus lent que la voie par lanceur (10 à 29 ms) ; la cause n'est pas isolée. |

## Services média sous confinement

`essai media` vérifie chaque case du tableau.

| Service | Décodage | Audio | Analyse |
|---|---|---|---|
| Session VideoToolbox, décodeur matériel exigé (H.264) | permise | refusée | refusée |
| Création d'une IOSurface | permise | refusée | refusée |
| Décodage AAC par AudioToolbox (PCM d'un paquet silencieux vérifié, dans un tampon prérempli d'une valeur témoin) | refusé : le fils tombe (`SIGBUS`) | permis | refusé : le fils tombe (`SIGBUS`) |
| Mémoire partagée reçue du principal, écrite par le fils, relue par le principal | permise | permise | permise |

Hors du rôle audio, AudioToolbox fait tomber le fils au lieu de rendre une erreur ; seul le fils audio s'en sert.

**Metal n'est pas testé dans un fils.** Le cadrage le cite dans la recette M.1, mais d'après le spike M.2 l'affichage
Metal se fait dans le principal et le fils de décodage n'a besoin que de VideoToolbox et d'IOSurface. Cette
adaptation de la recette vient de M.2 ; elle est signalée ici, sans décision séparée.

## Profils

Refus par défaut, environnement vide, aucune exécution. `profil.sh` retire chaque règle à son tour (chacune est
nécessaire), et vérifie que des variantes plus étroites ne suffisent pas. Une règle n'est déclarée nécessaire que si
le profil a bien été appliqué et confiné, et que les contrôles média ont été atteints (ou que le fils tombe sur un
signal) ; sinon c'est une panne du banc, qui fait échouer le script. Dans ce banc seulement, la signature du rôle
n'est pas exigée, puisque le profil essayé diffère volontairement.

| Rôle | Règles | Variantes plus étroites essayées, insuffisantes |
|---|---|---|
| Analyse | aucune | |
| Décodage | lecture de `/System/Library/Video/Plug-Ins` ; métadonnées du dossier de l'exécutable ; service `com.apple.coremedia.videodecoder` ; classe IOKit `IOSurfaceRootUserClient` | le seul greffon `AppleVideoDecoder.bundle` ; ce greffon et `AppleGVAHEVCDecoder.bundle` |
| Audio | lecture (données et métadonnées) de `/System/Library/Components` et `/System/Library/Frameworks` ; service `com.apple.audio.AudioComponentRegistrar` | `Components` seul ; `Components` et `AudioToolbox.framework` seul |

Les chemins insérés dans un profil sont échappés (guillemets, antislashs) ; un test le vérifie sur la chaîne produite,
mais Seatbelt n'a pas été éprouvé avec un chemin contenant ces caractères.

## Écarts acceptés

1. **Limite mémoire : dépassement avec des allocations concurrentes.** La limite est appliquée par le noyau et tue
   toujours le fils. Avec un seul fil d'allocation, l'arrêt tombe au premier franchissement (moins d'une page
   au-delà). Avec 8, 16 ou 32 fils qui allouent en même temps, l'arrêt arrive un peu plus tard. Sur 1 200 essais
   (4 séries de 300) mesurés par le pic noyau, tous tués : dépassement médian 0,8 Mio, 95e centile 1,7 Mio,
   99e centile 2,4 Mio, 5 essais au-delà de 5 Mio, **pire 23,5 Mio** (pic de 55,5 Mio pour une limite de 32 Mio),
   tous avec 8 fils de 16 Mio. Les sessions concurrentes durent moins de 150 ms, lancement compris ; le délai entre
   le franchissement et l'arrêt n'est pas mesuré.
   - Les quatre séries brutes sont dans `mesures/cm8-depassement-serie-{1..4}.csv` ; chaque nouvelle série est
     écrite dans un fichier horodaté de `target/`, sans écraser les précédentes.
   - Métrique différente de Windows : l'empreinte physique (pages modifiées, compressées comprises), pas la mémoire
     engagée. Une réservation jamais touchée ne compte pas.
   - Windows refuse l'allocation tout de suite (`job.rs:45-47`). C'est donc plus faible que Windows, mais nettement
     plus fort que la surveillance par le principal (CM8b), qui n'a plus lieu d'être.
   - Le seuil proposé au cadrage pour CM8b (48 Mio de pic) n'est pas tenu au pire. Au sens strict, CM8a n'est pas
     satisfait.
2. **Interfaces privées d'Apple, et preuve partielle du profil.** `sandbox_check` (preuve du confinement et signature du profil) et
   `posix_spawnattr_setjetsam_ext` (limite mémoire) ne sont pas dans les en-têtes publics ; `sandbox_init` est public
   mais déprécié. Apple peut les changer avec macOS.
   - `sandbox_check` répond « confiné » pour un PID inexistant : la preuve n'est donc acceptée que pour un fils vivant,
     enfant du faucheur, avant et après le constat.
   - Elles échouent fermées : sans `sandbox_check`, le programme ne se charge pas ; sans la limite, le lancement
     échoue ; une preuve absente, négative ou d'un autre profil fait tuer le fils.
   - Elles interdisent l'App Store, qui n'est pas visé. L'effet sur la notarisation n'est pas vérifié.
   - Il faut un essai de non-régression à chaque version de macOS (en M.3).
   - La signature interroge le système sur chaque règle du rôle et sur des opérations interdites, mais la règle
     IOKit et `process-exec` ne sont pas interrogeables ainsi. Le refus de l'exécution est éprouvé à part
     (`essai reexec`). La preuve vaut donc pour ces opérations, et repose sur la confiance dans le binaire du fils
     et dans son profil, qui y est compilé.
3. **Le fils se confine lui-même.** Entre son lancement et `sandbox_init`, le fils exécute son propre code de
   démarrage (le nôtre) sans confinement, avant d'avoir reçu la moindre donnée. Le principal ne lui envoie rien sans
   la preuve du système, ce que CM26 accepte. C'est le prix de la limite mémoire qui ne peut pas être perdue
   (voir « Pourquoi le fils se confine lui-même »).

4. **Critère CM5 du cadrage.** Le cadrage exige que la création d'un socket TCP, UDP ou `AF_UNIX` soit refusée.
   Seatbelt la laisse passer, même avec une règle `deny system-socket` explicite (essayé) ; il refuse en revanche
   tout usage (`connect`, `sendto`). Un socket créé ne mène donc nulle part. CM5 est amendé : « la
   création peut réussir, tout usage réseau est refusé ».

La sortie d'erreur du fils, présente dans la première version, va maintenant vers `/dev/null` : CM3 est tenu.

Les modes d'injection de fautes du fils (dont la lecture d'un profil externe, `profil:<fichier>`) n'existent que
dans ce banc. Le fils de production (M.3) n'en aura aucun : son profil sera compilé dans son binaire.

## Alternatives comparées

`comparaison/comparaison.sh` reproduit ces observations, avec les mêmes jalons que la voie retenue (du lancement à
la preuve extérieure, sur un processus vivant et prêt). Ce sont des observations sur les combinaisons essayées, pas
des essais à réussir.

| Voie | Ce qui est constaté | Retenue ? |
|---|---|---|
| **Seatbelt appliqué par le fils** | Les critères ci-dessus, aux écarts acceptés près. Pas de signature requise. Lancement jusqu'à la preuve en 29 à 56 ms. | **Oui** |
| Seatbelt par un lanceur, puis `execve` | Première version de ce spike. La limite mémoire se perd à l'`execve` ; la garder impose de permettre l'exécution, et un fils compromis se relance sans limite. Lancement en 10 à 29 ms. | Non |
| **App Sandbox par exécutable** (signature ad hoc avec l'entitlement `com.apple.security.app-sandbox`) | Confinement constaté de l'extérieur par le lanceur, sur la sonde vivante qui a annoncé `PRET`. Refusés : fichier hors du dossier temporaire, fichier personnel, TCP, service Mach, signal. **Permis : `fork`, `posix_spawn`**, et l'ouverture par chemin d'un fichier du dossier temporaire. Le seul essai de profil Seatbelt imbriqué est refusé (`EPERM`) ; d'autres entitlements de resserrement ne sont pas essayés. Premier lancement en 213 à 227 ms (conteneur), puis 4 à 6 ms. | Non : plus permissif, pas de resserrement trouvé |
| **Service XPC** (dans une application, confiné par App Sandbox) | Le client constate lui-même le confinement du pair de la connexion, et vérifie que ce pair est le service qui a répondu. Du lancement à la preuve : 87 à 100 ms. Le service meurt 7 à 15 ms après le client, même s'il ignore `SIGTERM` (l'attribution à launchd est une hypothèse). Lancé par launchd, il n'est pas l'enfant du faucheur : la limite mémoire par `posix_spawn` ne s'applique pas (autre moyen non vérifié). Hérite des permissions d'App Sandbox. | Non : plus lent, plus permissif, limite non maîtrisée |
| Paire `AF_UNIX` anonyme | Canal entre le principal et chaque fils. Pas de jeton du pair fiable sur une paire anonyme (celui du créateur) : la preuve passe par le PID du fils, réservé par le faucheur. | Oui, comme canal |

La comparaison n'éprouve pas les mêmes droits que la voie retenue (pas de CM9, pas de signature de profil) ; App
Sandbox et XPC sont écartés sur ce qu'ils permettent, constaté. Le Hardened Runtime et la validation des
bibliothèques en signature ad hoc ne sont pas comparés.

Les essais d'App Sandbox et de XPC ont créé deux conteneurs vides dans `~/Library/Containers`
(`fr.utsushi.spike-m1.appsandbox` et `fr.utsushi.spike-m1.xpctest`). Ils ne sont pas supprimés sans ton accord. Les
essais créent aussi un dossier temporaire dans `~/Library/Caches` (fichier personnel fictif), retiré à la fin.

## Dépendances

Aucune nouvelle : `libc` 0.2.191 seulement, déjà dans le `Cargo.lock` de l'espace de travail. Les frameworks Apple
(CoreFoundation, CoreMedia, VideoToolbox, IOSurface, AudioToolbox) sont liés directement, sans crate. Le spike est
hors espace de travail (`[workspace]` vide).

## Correction constatée en M.3a (2026-12-21)

La sonde d'écriture de la signature du profil ne prouvait rien : elle vise un fichier inexistant, pour lequel
`sandbox_check` répond toujours « refusé ». Un profil élargi à l'écriture, ou à la lecture d'un dossier précis, aurait
donc été accepté par ce spike. Les profils eux-mêmes ne sont pas en cause : les accès réels du fils sont refusés
(CM4). Le code de production (`crates/utsushi-process/src/macos/profile.rs`) sonde des chemins qui existent, avec un
test par élargissement ; le spike, jetable, n'est pas corrigé.

## Ce qui n'est PAS vérifié

- Le décodage d'images réelles dans le fils confiné de cette architecture. Seule la création d'une session matérielle
  est testée ici ; le décodage complet sous confinement l'a été en M.2.
- Le passage d'une IOSurface au principal sous ce profil. Prouvé en M.2, pas refait ici.
- La sortie du son (CoreAudio) : le fils audio décode, il ne joue pas. Elle relève du principal en M.10.
- Une borne supérieure garantie au dépassement mémoire : seuls des maxima observés sont donnés.
- Un autre moyen de limiter la mémoire d'un service XPC.
- L'effet des interfaces privées sur la notarisation, et leur stabilité d'une version de macOS à l'autre.
- Les autres Mac et les autres versions de macOS. Le workflow manuel `spike-m1` lancera les essais de confinement
  sur un runner macOS 15 une fois fusionné.
- Le cadrage des messages entre principal et fils : le message d'envoi est reçu par fragments jusqu'à `FIN` et
  analysé strictement, `READY` et les réponses du faucheur restent des messages courts lus en une fois ; un
  protocole à longueur annoncée reste à écrire en M.3. Les chemins sont transmis par lignes (un chemin contenant
  un saut de ligne n'est pas géré).
- Le motif noyau de l'arrêt d'un fils par la limite mémoire (seul `SIGKILL` est constaté).
- Seatbelt avec un chemin d'exécutable contenant des guillemets ou des antislashs (échappement testé sur la chaîne
  seulement).
- Le jeton d'audit du pair (`LOCAL_PEERTOKEN`, `sandbox_check_by_audit_token`) : non utilisé, donc non vérifié.

## Changements après la relecture de la PR #197

Relecture par Codex (4 constats bloquants, 7 importants), tous traités :

- **Preuve liée au bon processus et au rôle** : PID réservé par le faucheur, fils vivant avant et après le constat,
  signature du profil ; `sandbox_check` répond « confiné » pour un PID inexistant (découvert en traitant ce constat).
- **Le fils se confine lui-même, sans exécution permise** : un `execve` perdait la limite mémoire (découvert en
  traitant le constat sur la persistance du plafond).
- **Faucheur** : plus de récolte spontanée (statuts et pics gardés), fin du canal surveillée pendant les attentes,
  arrêt sur délai ou message inattendu. CM7 éprouvé avec deux fils et une attente en cours (6 à 12 ms).
- **Sondes** : chaque appel et son code vérifiés à part (chemin connu, `F_GETPATH`, création puis usage des sockets),
  cibles fictives (fichier personnel, stockage d'un autre rôle), témoin vérifié un accès à la fois, refus non
  attribuables signalés comme tels.
- **CM8** : pic lu par le noyau après la fin du fils, témoin sans limite, 100 essais par cas, résultats bruts.
- **CM3** : sortie d'erreur vers `/dev/null`, inventaire jusqu'à la limite du processus, type du fichier reçu,
  message d'envoi terminé par `FIN` (un message tronqué est refusé ; un tampon trop petit en tronquait un).
- **Profils** : règles de démarrage devenues inutiles retirées, lectures restreintes, variantes plus étroites
  éprouvées, panne du banc distinguée d'un refus.
- **Média** : chaque case du tableau vérifiée, PCM contrôlé, cause de l'arrêt (`SIGBUS`) vérifiée.
- **Comparaison** : preuve extérieure pour App Sandbox (lanceur C) et XPC (client), mêmes jalons de mesure.
- **Sonde brute `orphan`** : identité du fils par un fichier propre au lancement et son instant de démarrage.

## Changements après la seconde relecture

Seconde relecture par Codex (verdict « à reprendre »), points traités :

- **Preuve du profil** : signature étendue à chaque règle interrogeable du rôle et à des opérations interdites ;
  un profil du bon rôle élargi (réseau, lecture d'un autre rôle) est refusé ; un processus en cours de sortie
  n'est plus accepté.
- **Faucheur** : `K` garde le fils enregistré jusqu'à sa récolte, borne son attente, surveille la mort du
  principal et remonte une erreur de `waitid` comme telle ; un délai ou une erreur n'est plus un statut ordinaire
  pour le principal, et un fils qui ne finit pas est tué et signalé.
- **Messages** : envoi partiel refusé, message d'envoi reçu par fragments et borné (deux tests unitaires).
- **CM3** : entrée et sortie d'erreur vérifiées par le périphérique.
- **CM7** : entrée du principal dans l'attente annoncée, statut `SIGKILL` vérifié, échéance de 2 s exigée,
  lectures bornées, cibles du principal tué retirées.
- **Cibles d'essai** : retirées aussi en cas d'erreur pendant leur création.
- **Média** : tampon PCM prérempli d'une valeur témoin.
- **Banc des profils** : règle déclarée nécessaire seulement si le profil est appliqué et les contrôles atteints ;
  variante plus étroite sous-ensemble des greffons.
- **CM8** : quatre séries brutes conservées dans `mesures/`, chiffres recalculés sur elles.
- **Comparaison** : preuve App Sandbox sur la sonde vivante et prête ; XPC mesuré jusqu'à la preuve, pair vérifié.
- **CM5** : la création des sockets ne peut pas être refusée par Seatbelt ; cadrage amendé (point 4).

Non traités, consignés : motif noyau de l'arrêt mémoire, accusé d'entrée du faucheur dans `W` (l'essai attend
l'annonce du principal puis 100 ms), identité du fils de la sonde brute `orphan` transmise par fichier,
réception du fichier sans accusé du fils au principal.
