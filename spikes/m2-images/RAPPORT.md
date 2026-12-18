# Spike M.2 (macOS) : partage des images décodées - rapport

Date : 2026-12-18. Machine : MacBook Apple M5 Pro, macOS 27.2.1 (26B131). Code : `spikes/m2-images/` (jetable, hors
espace de travail). Cadrage : `docs/LOT-MACOS.md`, sous-lot M.2, critères CM12, CM13, CM14 et exigence de protocole
M.2 (section 7). Essais reproductibles : `scenarios.sh` (22 essais, tous verts sur cette machine).

## Verdict : GO, avec deux écarts à faire valider

La chaîne visée tient sur Apple Silicon :

- un **fils confiné** par Seatbelt (refus par défaut) décode en **matériel** par VideoToolbox, sans repli logiciel ;
- chaque image (`CVPixelBuffer` NV12 `420v` adossé à une **IOSurface**) est transmise au principal par **port Mach** ;
- le principal la **revalide** (annonce contre surface réelle, puis contrat et bornes qu'il fixe lui-même), l'importe en
  **deux plans** Metal et l'affiche par **wgpu sur Metal**, sans qu'aucun pixel ne passe par le processeur ;
- une surface n'est rendue au fils qu'une fois **sortie des sources de redessin** et sa **dernière lecture GPU achevée**.

Les deux écarts, de même nature que sous Windows et sans effet sur la frontière fils vers principal, sont détaillés plus
bas : l'import n'est **pas en lecture seule** (le principal peut écrire dans la surface), et un fils compromis **peut
altérer l'image en cours d'affichage**.

## Résultats par critère

| Critère | Résultat | Preuve (`scenarios.sh`) |
|---|---|---|
| **CM12** affichage Metal sans pixel par le processeur | **Tenu.** 120 images 720p30, 240 en 1080p60, 90 en 2160p30 : toutes conformes (motif et numéro d'image relus à la sortie du GPU). | « fils confiné, 120 images », « 1080p60 confiné », « 2160p30 confiné » |
| **CM13** fils compromis refusé, arrêté, principal utilisable | **Tenu.** Annonce mensongère (taille, plans) : `TextureMismatch` ; format hors contrat (BGRA) : `TextureMismatch` ; 7680x4320 : `TextureMismatch` ; pas de ligne de 4096 : `TextureMismatch` ; port qui n'est pas une IOSurface : `HandleRejected` ; plus de surfaces en vol que permis : `HandleRejected`. Chaque fois le fils est tué (`SIGKILL`) et **le même principal** relit aussitôt les 120 images sans défaut. | section « fils compromis » |
| **CM14** aucune IOSurface globale | **Tenu.** Un autre processus du même compte ne trouve pas la surface par son identifiant (`IOSurfaceLookup`). | « surface introuvable par son identifiant » |
| **CM14** import en lecture seule | **Non tenu : écart 1.** | « droits de l'import » |
| **CM14** réutilisation seulement après libération, redessins compris | **Tenu.** Le fils garde chaque `CVPixelBuffer` jusqu'au signal du principal (VideoToolbox ne peut donc pas réutiliser la surface) ; une surface réannoncée encore en vol est refusée (`HandleRejected`, fils arrêté) ; en pause, 20 redessins à quatre tailles donnent une image identique et aucune libération n'est émise. | « surface réannoncée », « pause et redimensionnements » |
| **CM14** essai à chevauchement contrôlé | **Fait, écart 2 constaté.** Voir ci-dessous. | trois derniers essais |

## Essai de chevauchement (exigence de protocole M.2)

La fin d'une commande d'affichage ne date pas la lecture de la surface. Le protocole retenu synchronise donc l'essai sur
**la lecture elle-même** : une commande Metal attend un `MTLSharedEvent`, puis copie les deux plans de la surface vers des
tampons ; c'est **la sortie de cette commande** qui est relue et comparée à l'image de référence (pas une capture séparée).
La lecture ne peut pas commencer avant le déblocage de l'événement (instant processeur) et finit avant l'instant GPU de
fin de la commande. Le fils horodate le début et la fin de sa réécriture sur la même horloge (`mach_absolute_time`). Si
l'ordre n'est pas démontré par ces instants, l'essai est déclaré invalide.

| Mode | Ordre démontré | Sortie de la commande | Lecture |
|---|---|---|---|
| référence (aucune réécriture) | sans objet | `Frame(30)` = référence | le contrôle ne voit rien quand rien ne change |
| **témoin positif** (réécriture complète achevée avant le déblocage) | écriture achevée avant la lecture | `Witness` | le contrôle **détecte** une réécriture complète |
| concurrent (réécriture lente, déblocage au milieu), 3 essais sur 3 | lecture incluse dans l'écriture | `Mixed(832)` | image **mélangée** : écart 2 |

Le premier contrôle ne regardait que 24 points et n'avait pas vu le mélange (les lignes réécrites étaient au-dessus) ;
le contrôle balaie maintenant une ligne sur deux au centre de chaque barre. C'est ce balayage qui donne `Mixed(832)`.

## Écarts à faire valider

1. **Import en écriture.** `IOSurfaceLookupFromMachPort` donne au principal un accès complet : un verrou sans `ReadOnly`
   puis une écriture réussissent (essai « droits de l'import »). Aucune API publique ne donne une IOSurface en lecture
   seule à un autre processus (rien de comparable à l'accès explicite de `DuplicateHandle` sous Windows). La texture
   Metal, elle, est créée avec le seul usage `ShaderRead`. **Portée** : la protection perdue est celle du fils contre le
   principal, qui est déjà le processus le plus privilégié ; la frontière qui compte (fils compromis vers principal)
   n'est pas affaiblie. **Proposition** : accepter, et le consigner dans `docs/MODELE-MENACE.md` au sous-lot M.6.
2. **Image altérée par un fils compromis.** Un fils qui réécrit sa surface pendant la lecture fait afficher une image
   mélangée. Rien ne l'empêche : la surface appartient au fils, qui garde l'écriture (sous Windows, le décodeur garde
   aussi l'écriture sur sa texture). **Portée** : un fils compromis peut déjà choisir les pixels qu'il décode ; il ne
   gagne ici rien de plus que des pixels faux, sans accès au principal. **Proposition** : accepter, comme sous Windows.

## Ce que le confinement exige (profil trouvé par élimination)

Les refus de Seatbelt ne sont pas journalisés pour ces processus sur cette machine (ni `log show`, ni `sandbox-exec`
de contrôle) : le profil a été construit par élimination, en relançant le décodage à chaque essai. Profil final
(`src/sandbox.rs`), en refus par défaut :

| Autorisation | Pourquoi (sans elle) |
|---|---|
| `file-read-data` sous `/System/Library` | VideoToolbox charge ses composants (`-12906`, décodeur introuvable) |
| `file-read-metadata` du **seul** dossier de l'exécutable | CoreFoundation y cherche le paquet principal (blocage) ; en production : le `.app` |
| `mach-lookup` de **`com.apple.coremedia.videodecoder` seulement** | service de décodage d'Apple (`-12911`) |
| `iokit-open-user-client` de la classe **`IOSurfaceRootUserClient` seulement** | IOSurface (le rappel du décodeur échoue) |
| `sysctl-read` des noms `hw.*` | blocage ; `kern.hv_vmm_present` reste refusé (message sans effet du fils) |

**Constat important** : le décodage matériel ne se fait pas dans notre fils, mais dans un service système d'Apple
(`VTDecoderXPCService`, joint par `com.apple.coremedia.videodecoder`). Notre fils n'ouvre aucun périphérique Metal ni
pilote GPU : il n'est que client de ce service et d'IOSurface. Le fils confiné a essayé, et s'est vu refuser, quatre
opérations : rouvrir le média **par son chemin**, joindre le **réseau** (TCP local), **lancer** un processus, **écrire**
un fichier. Contrôle négatif : sans confinement, les quatre réussissent (le contrôle détecte bien).

## Autres réponses du spike

- **Faut-il une barrière (fence) entre décodage et affichage ?** Non sur cette machine : l'image est complète au rappel
  de VideoToolbox (450 images relues sans défaut, aucune attente GPU côté fils). La question de `LOT-MACOS.md`
  (section 1, ligne « Fence D3D12 ») est tranchée en faveur de « image complète au rappel ».
- **Canal Mach.** Le fils n'a pas de port à la naissance. Rendez-vous : le principal enregistre un nom de bootstrap
  aléatoire (128 bits), le fils s'y présente avant de se confiner, et le principal n'accepte que le message dont le
  **jeton d'audit du noyau** porte le PID du fils qu'il a lancé (un intrus qui se présente le premier est ignoré). Le
  nom disparaît dès que le fils s'est présenté ; ensuite, deux ports privés. Un message refusé est détruit, ce qui
  libère les droits qu'il portait.
- **Fichier par descripteur.** Le média est ouvert par le principal et hérité en descripteur 3 (`posix_spawn` avec
  `POSIX_SPAWN_CLOEXEC_DEFAULT`, environnement vide). Piège : sur macOS, `adddup2(fd, fd)` ne retire pas `FD_CLOEXEC` ;
  il faut `posix_spawn_file_actions_addinherit_np`.
- **Débit** (version optimisée, décodage non cadencé, chaîne complète décodage, transmission, import, rendu, attente du
  GPU, sans relecture) : 240 images 1080p en 0,29 s, 90 images 2160p en 0,35 s, lancement du fils compris. Très au-dessus
  du temps réel ; aucune mesure d'énergie ni de cadence.

## Dépendances

Les trois nouvelles crates approuvées (`objc2-video-toolbox`, `objc2-core-media`, `objc2-core-video`, 0.3.2) suffisent
avec celles déjà dans l'arbre (`objc2`, `objc2-core-foundation`, `objc2-io-surface`, `objc2-metal`, `libc`, `wgpu`
30.0.2 avec la fonctionnalité `metal`). `block2`, prévu par le cadrage pour les rappels, n'est pas nécessaire : les
rappels VideoToolbox sont des fonctions C. Les fonctions Mach (`mach_msg`, `bootstrap_check_in`...) et `sandbox_init`
sont déclarées à la main (`src/mach.rs`, `src/sandbox.rs`) : aucune crate de plus.
Licences : MIT, Apache-2.0, Zlib, ISC, BSD-2-Clause, Unicode-3.0 (`deny.toml` du spike, job `deny` du workflow).

## Ce qui n'est PAS vérifié

- **Présentation dans une fenêtre** (`CAMetalLayer`) : l'affichage se fait dans une cible hors écran, avec le même
  pipeline et la même lecture des deux plans. La présentation relève de M.6.
- **Preuve du confinement par le principal** (CM26) : le fils se confine lui-même après le rendez-vous ; le principal
  ne le vérifie pas. C'est l'objet du spike M.1 (Seatbelt, App Sandbox, XPC).
- **Arrêt d'un fils qui ne coopère pas, bornes mémoire** (CM7, CM8) : M.1.
- **HEVC, 10 bits, autres résolutions et pas de ligne** : seul le H.264 8 bits 4:2:0 a été essayé (720p, 1080p, 2160p).
- **Autres Mac et versions de macOS** : seule cette machine (M5 Pro, macOS 27.2.1). La cible proposée est macOS 15 ; le
  profil Seatbelt et le nom du service d'Apple peuvent changer d'une version à l'autre.
- **Ordre de libération réel de VideoToolbox** : on sait que le fils retient chaque tampon jusqu'au signal ; on n'a pas
  instrumenté le pool interne de VideoToolbox.
- **Réutilisation d'un PID** : le jeton d'audit compare le PID, pas sa version (`p_idversion`) ; à ajouter en M.3.
- **Runner GitHub** : le workflow `spike-m2` ne lance que format, clippy, tests unitaires, construction et audit ; le
  décodeur matériel n'est pas garanti dans la machine virtuelle.
