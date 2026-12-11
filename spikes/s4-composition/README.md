# Spike S4 : composition de la vidéo et de l'interface (rapport)

Code **jetable** (piste 0 du [cadrage](../../docs/CADRAGE.md), question laissée ouverte par [S2](../s2-gpu/RAPPORT.md) et [S3](../s3-ui/README.md)). Le principal doit porter wgpu pour la vidéo. Deux options mesurées avec le même décodeur et la même fenêtre :

- **(a)** le moteur wgpu de Slint (`unstable-wgpu-30`) porte aussi la vidéo, qui est une `Image` de la scène Slint : `src/mode_a.rs`.
- **(b)** Slint en femtovg (OpenGL) pour l'interface, et une surface wgpu dédiée à la vidéo dans une fenêtre fille native placée sur la zone vidéo : `src/mode_b.rs`.

Date : 2026-12-11. Machine : PC fixe, Windows 11 (10.0.26200), Ryzen 9 9950X3D, NVIDIA RTX 5070 Ti, écran à 150 %. La machine était **utilisée en même temps** (bruit possible). Slint 1.19.1, wgpu 30.0.2, `windows` 0.62.

## Verdict : recommandation (b), avec une contrainte de maquette

**Option (b) pour le lot 1** : surface wgpu dédiée à la vidéo, Slint en femtovg.

| Critère (médiane de 5 exécutions) | (a) wgpu de Slint | (b) surface dédiée |
|---|---|---|
| CPU total en lecture 1080p60 (principal + décodeur, % d'un cœur) | **11,1** (10,6 à 13,3) | **5,8** (4,5 à 8,1) |
| CPU total en lecture 4K30 | 7,7 | 2,3 |
| CPU de l'interface seule, au repos, 10 s | 0,2 | 0,2 |
| Mémoire résidente du principal, interface seule | 98 Mo (privée 323 Mo) | **73 Mo** (privée 76 Mo) |
| Mémoire résidente du principal, 1080p60 | **104 Mo** (privée 328 Mo) | 139 Mo (privée 390 Mo) |
| Mémoire résidente du fils de décodage, 1080p60 | 95 Mo | 97 Mo |
| Première image de la **fenêtre** (depuis `main`) | 727 ms | **150 ms** |
| Première image **vidéo** (depuis `main`) | 767 ms | **682 ms** |
| Images affichées / jetées (1080p60, 10 s) | 604 / 18 | 605 / 11 |

Les plages de CPU (a : 10,6 à 13,3 ; b : 4,5 à 8,1 sur 5 exécutions chacune, une seconde série) ne se recouvrent pas : (a) coûte **environ 5 points de cœur de plus** en 1080p60, parce que la scène Slint est redessinée entièrement à chaque image vidéo (`src/mode_a.rs:64`, un redessin par image), alors qu'en (b) Slint ne redessine que ce qui change. Le seul avantage mesuré de (a) est la mémoire résidente en lecture (-35 Mo), qui s'explique par un seul périphérique et une seule chaîne d'affichage ; la mémoire **privée** (engagée) est en revanche plus haute (323 Mo contre 76 Mo au repos) à cause du pilote DX12 chargé par Slint. Le chiffre de S3 (+80 Mo et +700 ms pour le moteur wgpu) est reproduit en temps de démarrage (+577 ms), mais pas en mémoire résidente (+25 Mo ici ; S3 laissait Slint créer son périphérique, ici c'est le nôtre, `Manual`).

Autres raisons de préférer (b) :

- **wgpu n'est plus lié à Slint** : en (b) la version de wgpu n'est contrainte que par `windows` et `wgpu-hal` (piège 5 de S2), pas par la fonctionnalité instable `unstable-wgpu-30` de Slint (issue #28 : la vérification en CI devient inutile). Le binaire et le démarrage restent ceux du moteur femtovg de S3.
- Le code vidéo est **le même** dans les deux options (`src/video.rs` : un paramètre `own_target` les distingue). Passer de (b) à (a) plus tard coûte l'écriture d'un module de composition, pas une réécriture : voir « Coût d'un retour en arrière ».

## Accessibilité et focus clavier : (b) ne les dégrade pas, une contrainte de maquette en revanche

Mesuré avec `tools/compat-check.ps1` et `tools/uia3-dump.ps1` (UI Automation, sans souris ; touches seulement après avoir vérifié que le focus est dans notre processus : **aucune touche n'est partie vers une autre fenêtre**).

- **Ordre de Tab identique** dans les deux options : curseur de position, bouton Pause, curseur de volume, retour au début. Le focus reste dans le processus du spike à chaque touche. Espace sur un curseur n'a pas d'effet inattendu.
- **Souris** : la fenêtre fille est de classe système `STATIC` (`src/mode_b.rs:56-75`), qui répond `HTTRANSPARENT` à `WM_NCHITTEST` (mesuré : -1 au centre de la zone vidéo) : un clic sur la vidéo traverse jusqu'à Slint et la fenêtre fille ne prend jamais le focus clavier. Aucune procédure de fenêtre à écrire.
- **Arbre UI Automation** : 6 nœuds en (a) (`captures/uia-a.txt`), dont l'`Image` de la vidéo, exposée comme un nœud `img` **sans nom** (à neutraliser avec `accessible-role: none`, piège de S3) ; 6 nœuds en (b) (`captures/uia-b.txt`), dont un `Pane` **sans nom** qui est la fenêtre fille. Dans les deux cas un nœud muet de plus ; ni l'un ni l'autre n'est focalisable. Lecture réelle par NVDA : **non vérifiée** (NVDA absent, issue #12).
- **Redimensionnement** : fenêtre agrandie par UI Automation, la fenêtre fille suit la zone vidéo (`captures/maximise-b.png`, 2880 x 1729). Fluidité pendant un glissement à la souris : non mesurée.
- **Contrainte de (b) : le problème de l'« espace aérien »** (une fenêtre native est toujours au-dessus du contenu de la fenêtre parente). **Aucun élément Slint ne peut se dessiner par-dessus la vidéo** : pas de barre de commandes qui se superpose en plein écran, pas de sous-titres ni d'indicateur de débit dessinés par Slint sur l'image. Les sous-titres du lot suivant seront rendus dans la passe wgpu de la vidéo (c'est naturel : texte déjà prévu sur cosmic-text), la barre de commandes doit rester **à côté** de la vidéo dans la fenêtre normale. **Piste retenue pour le plein écran (relecture de la PR #38, non essayée ici)** : une **seconde fenêtre Slint possédée, créée sans activation**, placée au-dessus de la vidéo, donne la barre en plein écran avec un arbre UI Automation intact (c'est une vraie fenêtre Slint) ; elle est exigée dans la maquette (sous-lot 1.0) et essayée au sous-lot 1.6, avec l'option (a) comme repli si elle vole le focus ou casse UI Automation.
- Le rendu (b) n'applique pas la règle `image-fit: contain` de Slint : la vidéo est étirée sur la zone (`captures/mode-b.png`), à calculer dans le rendu au lot 1. Les coins arrondis de la zone vidéo sont perdus (la fenêtre fille est rectangulaire).

## Pièges découverts

1. **Première image OpenGL blanche** en (b) : tant que rien ne redessine la scène, la fenêtre reste blanche à l'écran (constaté par capture ; `captures/mode-b-novideo.png`). Contournement du spike : un redessin 300 ms après la première image (`src/mode_b.rs:153-162`). À traiter dans le lot 1 (cause non établie).
2. La fenêtre fille doit être placée en **pixels physiques** (échelle de l'écran, ici 150 %) à partir des pixels logiques de Slint ; la zone est suivie par des gestionnaires `changed` des propriétés `absolute-position` et taille (`ui/player.slint:116-123`).
3. En (b) la vidéo démarre après la fenêtre (le fils de décodage n'est lancé qu'à la première image de Slint) : 682 ms jusqu'à la vidéo pour 150 ms jusqu'à la fenêtre. Lancer le décodage avant d'ouvrir la fenêtre ramènerait la première vidéo vers 150 à 300 ms (non essayé).
4. Un `Surface` wgpu sur une fenêtre fille se crée avec `create_surface_unsafe` et un `RawWindowHandle::Win32` (`src/mode_b.rs:86-93`) ; le fil de rendu a son propre périphérique, présent en Fifo.
5. Le moteur wgpu de Slint accepte notre périphérique (`WGPUConfiguration::Manual`, `src/mode_a.rs:15-20`) et l'image vidéo est une `Image` créée à partir d'une texture `Rgba8Unorm` (`src/mode_a.rs:48`) : le NV12 est converti par notre shader dans cette texture, pas par Slint. Un seul périphérique : toute perte de périphérique (#26) touche aussi l'interface.
6. Avec les deux moteurs compilés, le moteur par défaut de Slint est wgpu : il faut choisir explicitement `femtovg` (`BackendSelector::renderer_name`, `src/mode_b.rs:133`).

## Coût d'un retour en arrière (b vers a)

Le lot 1 isole la vidéo derrière une petite interface (`VideoSurface` : donner une taille, présenter une image, recevoir les événements de redimensionnement) ; le décodage, le pool, la fence et le shader sont communs. Mesuré ici : `src/video.rs` (462 lignes) est commun aux deux options ; la composition propre à chacune fait 106 lignes en (a) (`src/mode_a.rs`) et 222 en (b) (`src/mode_b.rs`). Estimation du retour en (a) : 2 à 3 jours (non mesuré).

## Non vérifié

- NVDA, Narrator ; la lecture réelle de l'arbre ; le plein écran ; le glissement et le redimensionnement à la souris ; le passage d'un écran à un autre de densité différente ; Windows 10.
- Un second GPU, un GPU Intel ; la perte de périphérique (#26).
- Plusieurs fenêtres, ou la fenêtre fille derrière une autre fenêtre ; capture d'écran par d'autres outils (CopyFromScreen fonctionne en (a) et (b)).
- Les mesures sont des **médianes de 5 exécutions** sur une machine partagée avec l'utilisateur ; seule la plage de CPU 1080p60 a été répétée (une seconde série de 5). Elles ne portent que sur H.264 de synthèse facile à décoder (voir S2), sans sous-titres ni audio.
- La mémoire privée est la mémoire engagée (`PagefileUsage`), pas la mémoire GPU ; la mémoire vidéo n'a pas été mesurée.
- Le spike dépasse largement les 250 lignes du cadrage (environ 1080 lignes de Rust propres, interface Slint comprise, hors modules de S2 inclus par `#[path]`) ; il est jetable.

## Reproduire

```
cargo build --release
E=target/release/utsushi-spike-s4.exe
$E gen media/h264-1080p60.mp4 --codec h264 --size 1920x1080 --fps 60 --frames 600     # générateur de S2
$E gen media/h264-4k30.mp4 --codec h264 --size 3840x2160 --fps 30 --frames 300
$E play --mode a --file media/h264-1080p60.mp4 --loops 4 --seconds 10                 # option a (--mode b : option b)
powershell -File tools/measure.ps1                  # le tableau ci-dessus (résultat dans mesures.txt)
powershell -File tools/compat-check.ps1 -Mode b     # focus, souris, redimensionnement (garde de focus avant chaque touche)
powershell -File tools/uia3-dump.ps1 -Title "Utsushi S4 (spike)"
```

Aucune dépendance nouvelle : `slint` (S3), `wgpu` et `windows` (S2) ; `winit` et `raw-window-handle` s'utilisent par les ré-exportations de Slint (`slint::winit_030`) et de wgpu (`wgpu::rwh`). `src/main.rs` inclut par `#[path]` `decode.rs`, `gen.rs`, `ipc.rs`, `pattern.rs`, `sys.rs` de S2 et `src/video.rs` reprend `play.rs` de S2 (`State::new`, `init_pool`, `render`, `release_oldest`) ; `ui/player.slint` reprend les composants de S3.
