# Rapport du spike S2 : GPU zero-copie (Media Foundation vers wgpu DX12)

Date : 2026-12-11. Machine : PC fixe, Windows 11 (10.0.26200), Ryzen 9 9950X3D (32 coeurs logiques), NVIDIA GeForce RTX 5070 Ti
(pilote 32.0.16.2114) et AMD Radeon integre (pilote 32.0.21042.62). wgpu 30.0.2 (la version de Slint 1.19, issue #28),
`windows` 0.62.2, `winit` 0.30.13. Les pourcentages de CPU sont en **pourcentage d'un coeur logique** (100 % = 3,1 % de la machine).

## Verdict : GO technique

Decoder en H.264 et HEVC par Media Foundation (DXVA) dans un processus fils, partager des textures NV12 et une fence entre
processus par poignees NT, et les afficher avec wgpu DX12 dans le processus principal **fonctionne, sans copie CPU**, sur les
deux GPU de la machine. Les 4 videos de test (H.264 et HEVC, 1080p60 et 4K30, 600 images chacune) sont affichees avec les
bonnes couleurs et dans le bon ordre (`--verify` : 0 image fausse sur 2400). Le repli « memoire partagee » du cadrage n'est pas
necessaire pour la faisabilite ; il reste utile comme secours (voir « Recommandations »).

## Reponses aux questions du cadrage

| Question | Reponse mesuree |
|---|---|
| Le tableau de textures du decodeur (DPB) est-il partageable ? | Non directement : on copie la tranche vers une texture unitaire d'un pool de N textures NV12 `SHARED \| SHARED_NTHANDLE` avec `CopySubresourceRegion` (copie **GPU**), comme propose par l'avis Carbon. Fonctionne en 1080p et 4K, H.264 et HEVC. |
| wgpu DX12 accepte-t-il du NV12 importe ? | Oui : `OpenSharedHandle` -> `Device::texture_from_raw` -> `create_texture_from_hal(.., TextureUses::UNINITIALIZED)`, vues `Plane0` (R8) et `Plane1` (Rg8), fonctionnalite `TEXTURE_FORMAT_NV12`. Aucune initialisation parasite : la 1re image de chaque emplacement est la bonne. |
| Fence entre D3D11 et wgpu/D3D12 | `ID3D11Device5::CreateFence(SHARED)` cote fils, `ID3D12Fence` ouverte par le principal, `ID3D12CommandQueue::Wait` sur la file reelle de wgpu (`queue.as_hal::<Dx12>().as_raw()`) avant le `submit`. **Necessaire** : sans elle, 0 image fausse en 1080p (3 essais de 600) mais **16 images fausses sur 600 en 4K** (contenu d'une image precedente). |
| Duplication des poignees par le broker | `DuplicateHandle` depuis le fils, par le principal (qui l'a lance, donc detient `PROCESS_DUP_HANDLE`). Poignees de textures creees en lecture seule (`DXGI_SHARED_RESOURCE_READ`) ; la fence est en `GENERIC_ALL` (a resserrer, non teste). Aucune poignee ne fuit dans le principal (456 -> 456 sur 60 000 images). |
| Protocole `PoolInit` / `FrameReady` / `FrameRelease` | Valide tel quel. Octets IPC par image : **25 a 27** (aucun pixel). Le `FrameRelease` n'est envoye que **apres** la fin du travail GPU du principal (attente de la soumission), ce qui evite que le fils reecrive une texture encore lue. |
| Taille du pool | **2 textures : blocage** (le principal garde 2 images en vol avant d'en liberer une). 3 fonctionne, 4 a 8 donnent le meme debit (1400 a 1600 i/s). Recommande : 5 (profondeur de soumission 2 + 1 en copie + 2 d'avance). |
| Meme adaptateur (issue #29) | Le fils recoit le LUID du principal. Un LUID different est **refuse avant l'ouverture** avec un message clair (`--child-luid`). Le partage fonctionne aussi sur l'iGPU AMD (decode + partage + rendu, 313 i/s, 0 image fausse). L'ouverture reelle d'une poignee d'un autre adaptateur n'a pas ete tentee. |
| Perte du processus de decodage (critere du lot 1) | Fils tue apres 100 images : le principal detecte la fermeture du tube, affiche `CHILD_LOST` et reste vivant, code de sortie 0. |
| Colorimetrie (issue #25) | **HEVC** : matrice (601 ou 709) et plage lues correctement dans le flux. **H.264** : la matrice n'est **jamais** exposee par Media Foundation (ni dans nos fichiers, ni dans un H.264 x264 avec VUI BT.601), la plage l'est. Il faut donc une heuristique (BT.601 sous 720 lignes, sinon BT.709) signalee a l'utilisateur et une surcharge. Un fichier BT.601 lu en BT.709 donne 120 images sur 120 aux couleurs fausses (detecte par `--verify`) ; avec `--matrix 601`, 0. |

## Mesures

Lecture a cadence reelle (`--paced`, rendu hors fenetre), 20 s, **3 repetitions** + une passe de 40 s ; le CPU est la somme principal + fils
(`GetProcessTimes`), le GPU vient des compteurs Windows `\GPU Engine` (passe de 40 s, un echantillon par seconde environ).

| Cas | CPU total (% d'un coeur) | GPU : moteur VideoDecode | GPU : 3D principal (NV12 vers RGB) | GPU : 3D fils (copie) |
|---|---|---|---|---|
| H.264 1080p60, zero-copie | 6,8 / 7,1 / 7,4 (+ 7,8) | 4,9 % (max 8,6) | 2,9 % | 1,9 % |
| HEVC 1080p60, zero-copie | 7,2 / 7,7 / 2,0 (+ 8,5) | 3,3 % (max 6,7) | 1,7 % | 1,1 % |
| H.264 4K30, zero-copie | 3,8 / 2,1 / 2,7 (+ 4,8) | 5,6 % (max 16,1) | 1,1 % | 1,0 % |
| HEVC 4K30, zero-copie | 4,1 / 3,3 / 1,9 (+ 2,2) | 6,5 % (max 12,0) | 1,7 % | 1,5 % |
| H.264 1080p60, **repli CPU** (`--cpu-readback`) | 20,3 / 17,6 / 11,3 (+ 12,3) | 3,1 % | 1,5 % | 4,5 % |
| H.264 4K30, **repli CPU** | 18,2 / 16,8 / 12,4 (+ 14,7) | 7,3 % | 1,4 % | 8,7 % |

Lecture : la lecture materielle est confirmee par le moteur **VideoDecode** du GPU (3 a 7 %) ; le CPU total reste de l'ordre de
**2 a 8 % d'un coeur** en zero-copie, contre **11 a 20 %** quand le fils relit les pixels vers la memoire (repli mesure en
mappant une texture de transfert puis en copiant, donc un **minimum** : le vrai repli ecrirait et relirait une memoire partagee).
Le zero-copie divise le CPU par 2 environ en 1080p60 et par 4 a 5 en 4K30. La dispersion entre repetitions est grande
(1,9 a 8,5 % pour un meme cas) : la machine faisait tourner d'autres taches en parallele. **Ne pas en tirer de seuil
pour l'issue #30 sans une machine au repos.** Le CPU du principal seul est de 0,1 a 3 %.

Debit maximal (sans cadence, sans relecture) : H.264 1080p environ **2600 i/s** ; en 4K, **600 a 675 i/s** (HEVC 4K sur 6000 images :
675 i/s), soit 20 fois le temps reel. Memoire (1080p H.264, `Get-Process`) : principal 145 Mo residents (381 Mo de memoire privee validee, pilote DX12 compris, sans croissance), fils 88 Mo residents (140 Mo prives) ; en 4K le fils prive passe a 255-325 Mo. Memoire video du fils : 55 Mo (1080p) a 196 Mo (4K) pour 5 textures et le decodeur.

Fenetre (`--window`, winit + surface wgpu, present en Fifo) : 600 images H.264 1080p a 60,1 i/s, CPU total 4,5 %, sortie propre.
L'affichage n'a pas ete regarde a l'ecran (le meme shader est controle par `--verify`).

## Pieges decouverts

1. **Fuite a chaque seek** (`SetCurrentPosition`), forte en HEVC : 30 retours au debut d'un HEVC 4K font passer le fils de 266 a
   687 Mo et sa memoire video a 509 Mo (environ 14 Mo par seek). Reouvrir le lecteur (`--reopen`) ramene la memoire video a 161 Mo
   et la memoire a +72 Mo, mais **la croissance n'est pas nulle** (environ 1 poignee par boucle). Sans seek, 6000 images HEVC 4K : +35 Mo.
   En H.264 1080p, 100 boucles : +18 a +25 Mo. Cause non identifiee (decodeur ou extension HEVC) ; a retester au lot 1 avec 1000 seeks.
2. **HEVC encode par l'encodeur materiel de Media Foundation** : le flux sort en 1088 lignes sans fenetre de rognage (le decodeur
   rend 1920x1088). Un HEVC x265 (rognage declare) sort bien en 1080. Les types media ne declarent aucune ouverture d'affichage
   (`MF_MT_MINIMUM_DISPLAY_APERTURE`) : le lot 1 doit lire la taille d'affichage et l'appliquer au rendu.
3. Decodeurs de la machine (`decoders`) : H.264 = « Microsoft H264 Video Decoder MFT » (integre, DXVA) ; HEVC = « HEVCVideoExtension »
   (extension du Store, presente ici). Ni l'un ni l'autre ne porte l'indicateur « materiel » de MFT : la preuve du decodage materiel est le moteur
   VideoDecode, pas l'indicateur. L'absence de l'extension HEVC sur un autre poste n'a pas ete testee.
4. `wgpu::Queue::submit` n'est pas atomique avec notre `Wait` : toute autre soumission entre les deux (par exemple celle de Slint) attendra aussi
   la fence. Sans consequence ici, a garder en tete si l'interface partage la file.
5. Dependances : `windows` doit rester a la version de `wgpu-hal` (0.62) sinon les types COM ne se correspondent pas.

## Recommandations pour le lot 1

1. **Adopter le protocole du spike** dans `utsushi-ipc` (3 messages + `Eos`, 25 octets par image), y compris `epoch_id` deja prevu, avec un transport
   `FrameSource` double : poignees GPU (spike) et memoire partagee (repli). Les messages sont les memes ; seul le contenu des poignees change.
2. Faire du zero-copie le transport par defaut. Condition : le principal doit porter wgpu. S3 mesure le moteur wgpu de Slint (`unstable-wgpu-30`) a environ +80 Mo et +700 ms au lancement par rapport a femtovg, et recommande de ne pas l'activer avant S2 : S2 est un go, mais il faut trancher entre (a) le moteur wgpu de Slint partage avec la video, (b) une surface wgpu dediee a la video a cote d'une interface femtovg (ce que fait ce spike : son propre device, sans Slint). Aucun des deux n'est mesure ensemble ; sinon le repli memoire
   partagee coute environ 8 points de CPU de plus en 1080p60 et 12 en 4K30 (mesure minimale, sur medianes).
3. Pool de 5 textures, profondeur de soumission 2, `FrameRelease` apres fin du travail GPU, attente de fence sur la file wgpu avant `submit`.
4. Le principal choisit l'adaptateur, passe son LUID au fils et **refuse** un LUID different ; elargir aux machines a 2 GPU (testees : NVIDIA et AMD ici).
5. Colorimetrie : lire la matrice dans le flux (HEVC) ; pour H.264, heuristique par hauteur + reglage utilisateur ; toujours signaler le repli.
6. Lire la taille d'affichage reelle (rognage) ; ajouter des tests `--verify` equivalents sur des videos synthetiques dans la suite du lot 1.
7. Au seek, **recreer le lecteur** plutot que `SetCurrentPosition` tant que la fuite n'est pas expliquee ; test de 1000 seeks dans le lot 1.
8. Resserrer les droits des poignees (fence en lecture, poignee de fichier en lecture seule) et les tester sous AppContainer au lot 2.

## Non verifie

- **Autres GPU** : Intel, autres generations NVIDIA/AMD, pilotes anciens ; poste sans extension HEVC ; Windows 10.
- Ouverture reelle d'une poignee d'un autre adaptateur (on la refuse avant) ; perte du peripherique GPU / TDR (issue #26, non provoquee).
- AppContainer, durcissement de Media Foundation (issue #27), `SetDefaultDllDirectories` ; fichier transmis par poignee (le spike passe un chemin).
- Contenu reel : nos videos sont faciles a coder (1 Mo pour 10 s), donc la charge du decodeur est **sous-estimee** ; pas de B-frames controlees,
  de frequence variable, de 10 bits (P010), de HDR, d'entrelace, de changement de resolution en cours de flux, de seek exact (issue #24).
- Aucun test de bout en bout avec Slint ; l'integration (device partage, version de wgpu) est l'objet de S3.
- Le CPU en pourcentage varie de 1,9 a 8,5 % pour un meme cas : mesures non fiables en dessous de quelques points ; la CI (runner sans GPU)
  ne verifie que format, clippy, tests unitaires, construction et audit des dependances.
- Le spike depasse largement les « 250 lignes » du cadrage (environ 1400 lignes de Rust, dont la generation de video, la mesure et le controle) : il est jetable,
  mais son code est reutilisable au lot 1.

## Reproduire

Voir [README.md](README.md). Resultats bruts : `measure.ps1` (compteurs GPU) et les lignes `RESULT` de `play` ; les videos sont regenerees par `gen`.
