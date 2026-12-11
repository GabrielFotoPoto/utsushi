# Micro-spike 1.2a : ouverture Media Foundation par poignee - rapport

Date : 2026-12-11. Machine : PC fixe, Windows 11, adaptateur par defaut (le PC a une RTX 5070 Ti et un iGPU AMD ; le
programme ne nomme pas l'adaptateur choisi). Code : `spikes/s12a-poignee/` (jetable). Critere : C38 de `docs/LOT-1.md`.

## Verdict : GO, la poignee suffit

Un fils qui ne recoit **aucun chemin** ouvre H.264 et HEVC (MP4) avec Media Foundation, decode en materiel (DXVA, textures
D3D11), fait des seeks, et le fait aussi dans un **AppContainer sans aucune capacite**. Le repli (chemin transmis au fils)
n'est **pas** necessaire : il n'est pas retenu et aucun ecart au cadrage (`docs/CADRAGE.md:202`) n'est a faire valider.

Pistes : `IStream` maison sur la poignee (`src/handle_stream.rs`, 240 lignes dont 60 de tests) enveloppe par
`MFCreateMFByteStreamOnStreamEx`, puis `MFCreateSourceReaderFromByteStream`. **Un `IMFByteStream` maison n'a pas ete
essaye : l'`IStream` a marche du premier coup.** Aucun indice de type MIME n'est necessaire (MF reconnait le MP4 au
contenu ; `--hint` donne le meme resultat).

## Reponses aux trois questions

| Question | Reponse mesuree |
|---|---|
| 1. Un fils ouvre-t-il le fichier par une poignee `DuplicateHandle` en lecture seule ? | **Oui.** Droits donnes : `FILE_READ_DATA`, `FILE_READ_ATTRIBUTES`, `SYNCHRONIZE` (rien d'autre). Sans heritage. H.264 720p, HEVC 1080p et HEVC 4K : decodage materiel (image dans une texture D3D11, MFT D3D11-aware) et **meme empreinte de la premiere image** que l'ouverture par chemin, en materiel comme en logiciel (6c39411e..., e95d9258..., b7b7125d...). Nombre d'images identique (150, 150, 120). Une ecriture sur la poignee est refusee (`ERROR_ACCESS_DENIED`, critere C14). |
| 2. Le seek marche-t-il ? La fuite change-t-elle ? | **Seek : oui**, memes ecarts d'horodatage que par chemin sur les 30 seeks (somme des ecarts identique), 2 a 4 ms en materiel. **Fuite : inchangee**, elle vient de Media Foundation et non de l'ouverture (tableau ci-dessous). |
| 3. Le fils fonctionne-t-il sans droit d'ouverture par chemin ? | **Oui, deux preuves.** (a) `--deny` : apres l'ouverture, une ACL de refus de lecture est posee sur le fichier ; l'ouverture par chemin echoue (`path_open_after_deny=refuse`) mais le fils decode toujours. (b) `--ac` : le fils est un AppContainer sans capacite (`is_appcontainer=true`, jeton lu par le fils), son ouverture par chemin du meme fichier est refusee (`Acces refuse`), il decode quand meme en materiel avec la meme empreinte. A l'inverse, `--mode path` en AppContainer echoue (code 1) : le repli ne serait pas compatible avec le lot 2 sans modifier les ACL des fichiers de l'utilisateur. |

## Mesures (30 seeks, positions 0, 1/2 et 3/4 de la duree, 3 seeks d'echauffement hors mesure)

Une passe complete de la matrice (`measure.ps1`, 30 lignes) ; une premiere passe partielle donnait les memes ordres de grandeur.
`mem/seek` = croissance de la memoire privee du fils (`PagefileUsage`) par seek ; `poignees` = croissance du nombre de poignees du fils sur les 30 seeks.

| Video | Ouverture | Seek | mem/seek | poignees |
|---|---|---|---|---|
| H.264 720p | chemin / poignee / AppContainer | `SetCurrentPosition` | 0,00 / 0,01 / 0,00 Mo | +1 / +4 / +1 |
| H.264 720p | chemin / poignee / AppContainer | lecteur rouvert | 0,02 / 0,03 / 0,01 Mo | 0 / 0 / 0 |
| HEVC 1080p | chemin / poignee / AppContainer | `SetCurrentPosition` | 10,9 / 11,2 / 10,7 Mo | +30 / +31 / +30 |
| HEVC 1080p | chemin / poignee / AppContainer | lecteur rouvert | 0,13 / 0,00 / 0,00 Mo | +30 / +32 / +30 |
| HEVC 4K | chemin / poignee / AppContainer | `SetCurrentPosition` | 30,8 / 28,9 / 30,8 Mo | +32 / +32 / +31 |
| HEVC 4K | chemin / poignee / AppContainer | lecteur rouvert | 0,02 / 0,41 / 0,40 Mo | +32 / +32 / +30 |

- **Fuite en memoire** : HEVC seulement, proportionnelle a la taille de l'image, **identique par chemin et par poignee**
  (S2 mesurait 14 Mo par seek sur un autre fichier). **Rouvrir le lecteur a chaque seek la supprime** (moins de 0,5 Mo par
  seek), par poignee comme par chemin : la decision de 1.4 (recreer le lecteur a chaque seek) tient.
- **Fuite de poignees, nouvelle observation** : en HEVC, environ **une poignee par seek**, y compris **lecteur rouvert** et
  y compris en decodage logiciel (+22 a +29), par chemin comme par poignee. Pas en H.264. Cause non cherchee. Consequence
  pour le test de 1000 seeks de 1.4 : il verrait environ +1000 poignees en HEVC (sans effet sur la memoire) ; le critere doit
  asserter zero croissance en H.264, une memoire plate et une croissance de poignees plafonnee et documentee en HEVC.
- **Notre cote ne fuit pas** : `live_streams_at_end=0` (compteur des `IStream` vivants apres fermeture du lecteur) dans
  toutes les lignes ; la croissance de poignees est la meme par chemin.
- **Ouverture** : 37 a 58 ms par chemin comme par poignee ; 45 a 85 ms en AppContainer (premiere creation du profil et du
  processus comprise, hors decodage). Pas de surcout mesurable de la poignee.
- **Decodage logiciel** (`--hw 0`, sans DXVA) : meme empreinte par poignee et par chemin ; seeks de 12 ms (H.264 720p) a
  1 s (HEVC 4K), donc hors sujet pour le produit mais prouve que la poignee ne depend pas du materiel.

## Cout pour 1.3 et 1.4

| | Option GO (poignee) | Option repli (chemin au fils) |
|---|---|---|
| 1.4 Decodage | **+0,25 j** dans les 3 j prevus : porter `handle_stream.rs` (deja ecrit et teste : lecture, seek, taille, clone, ecriture refusee) et ouvrir par `MFCreateSourceReaderFromByteStream` a la place de `FromURL` (4 lignes dans `decode.rs`). Le test de 1000 seeks suit la remarque sur les poignees HEVC ci-dessus. | **-0,25 j** (rien a porter), mais C14 devient fausse (le chemin est dans l'IPC) a reecrire et a retester. |
| 1.3 Processus et poignees | **0 j** : la duplication est la meme que prevue. Le code de lancement en AppContainer du spike (`appcontainer.rs`, 136 lignes : profil, ACL du dossier de l'executable, `SECURITY_CAPABILITIES` + `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` pour les deux tubes) sert de depart a 1.3 et au lot 2. | **0 j** a 1.3, mais C35 (liste de poignees) et C14 changent de texte. |
| Lot 2 (AppContainer) | **0 j** : deja montre ici (processus sans capacite, ouverture par chemin refusee, decodage materiel OK). | **Dette d'environ 1 j** : le fils en AppContainer ne peut pas ouvrir un fichier de l'utilisateur par chemin ; il faudrait soit modifier l'ACL du fichier de l'utilisateur pour le SID du conteneur (invasif), soit refaire quand meme la poignee. Il faut alors refaire 1.4 et C14 et valider l'ecart au cadrage. |
| Dependance | `windows-core` 0.62 en dependance directe (voir ci-dessous). | aucune |

Recommandation : **GO**. Deux precisions de texte pour `docs/LOT-1.md` (a faire par le principal) :
1. C35 : la liste de poignees heritees est reduite aux **deux extremites du tube** ; la poignee du fichier arrive par
   `DuplicateHandle` apres le lancement (c'est ce qui permet d'ouvrir un autre fichier sans relancer le fils). Le principal
   garde le droit `PROCESS_DUP_HANDLE` sur le fils, ce que le job object de 1.3 ne change pas.
2. C38 est satisfait en H.264 et en HEVC, en materiel, y compris en AppContainer.

## Ecart a la consigne : une dependance directe

La macro `#[implement]` de `windows` ecrit `::windows_core` : sans `windows-core` en dependance directe, l'`IStream` ne
compile pas. `windows-core` 0.62.2 est **deja dans l'arbre** (c'est le coeur de `windows`), meme depot (microsoft/windows-rs),
meme licence (MIT ou Apache-2.0), et `cargo deny check` passe. Si l'ajout direct n'est pas accepte, la solution est une
table virtuelle ecrite a la main (environ +0,5 a 1 j d'`unsafe` pour 1.4) ; non essayee.

## Ce qui n'est PAS verifie

- Seulement trois fichiers **synthetiques** produits par l'encodeur Media Foundation (MP4 H.264 720p, HEVC 1080p et 4K) : pas de
  MP4 reel (moov en fin de fichier, MP4 fragmente, B-frames, fichiers de plus de 4 Go, nom Unicode ou fichier reseau), pas d'autre conteneur.
- Une seule machine, un seul adaptateur par defaut (non nomme dans les sorties), une passe complete de mesures ; le nom du
  decodeur materiel n'est pas lisible (CLSID nul), le decodage materiel est deduit de l'image en texture D3D11 et du
  drapeau D3D11-aware.
- AppContainer : seul le **decodage** est teste dans le conteneur. Le **partage de textures GPU** entre le fils en AppContainer
  et le principal (poignees NT de S2) n'est pas essaye : c'est le risque restant du lot 2, pas de 1.2a.
- Erreurs : fichier tronque ou corrompu par la poignee, poignee fermee en cours de lecture, lectures concurrentes, fichier
  modifie ou supprime pendant la lecture (les poignees ouvertes de ce programme permettent la suppression : `FILE_SHARE_DELETE` de `std`).
- Pas de mesure de CPU ni de debit de lecture : seulement l'ouverture, la premiere image, le decodage complet et les seeks.
- La CI du depot (runner sans GPU) ne lance que format, clippy, 5 tests unitaires (dont 2 sur l'`IStream`) et l'audit.
  Ni le decodage ni l'AppContainer n'y sont executes ; leur resultat est celui de ce rapport.
- `--deny` et `--ac` modifient temporairement des ACL (fichier de test, dossier `target\release\ac`) via `icacls` ; le fichier
  de test est restitue (verifie : 0 entree de refus) mais une interruption brutale en plein `--deny` laisserait l'ACL de refus.
