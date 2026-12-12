# Spike S73 : superposition transparente au-dessus de la vidéo (rapport)

Jetable. Répond à l'issue #73 et à la question ouverte de [docs/SUPERPOSITION.md](../../docs/SUPERPOSITION.md) :
une fenêtre Slint **possédée, à fond transparent (alpha par pixel), insensible à la souris, qui ne prend jamais le
focus**, posée au-dessus de la fenêtre fille wgpu DX12 de la vidéo, avec le **moteur logiciel** de Slint 1.19.1
(option B). Part de [C37](../c37-fenetre-possedee/README.md). Mode d'emploi : [README.md](README.md).

Date : 2026-12-11. Machine : PC fixe, Windows 11 Pro 10.0.26200, Ryzen 9 9950X3D, NVIDIA RTX 5070 Ti (pilote 32.0.16.2114),
deux écrans (2880 x 1800 et 3840 x 2160) que **le processus voit tous deux à 100 %** (`GetDpiForMonitor` = 96 ; la
mention « 150 % » de S4 ne vaut plus). Période de composition de DWM mesurée : 10,0 ms (`DwmFlush`, médiane de 60).
Poste **partagé** avec l'utilisateur au travail (bruit de 1 à 3 points de CPU entre deux séries identiques, voir
« Témoin »). Slint 1.19.1 (`renderer-software`, `unstable-winit-030`), winit 0.30.13, softbuffer 0.4.8, `windows` 0.62.

## Verdict : **GO** pour l'option B, sous six conditions

La superposition transparente fonctionne avec le moteur logiciel : DWM compose bien l'alpha par pixel de la fenêtre
(texte anticrénelé, fond semi-transparent, centre à alpha 0), le clic la traverse, le focus ne bouge jamais, elle suit la
vidéo en quelques microsecondes à millisecondes, y compris en plein écran fenêtré sans bordure et sur le second écran.
Le coût CPU est nul à très faible (+2 à +3 points d'un cœur seulement dans le pire cas, un redessin à chaque image).

Conditions (chacune est un piège rencontré, voir les sections) :

1. **`with_transparent(true)` dans le hook d'attributs winit** de la fenêtre de superposition, et fond Slint `transparent`.
   Sans cela : fond noir **opaque** (alpha 255 partout), mesuré.
2. **Clic traversant** : `set_cursor_hittest(false)` de winit (pose `WS_EX_LAYERED | WS_EX_TRANSPARENT`) **après** la création
   de la fenêtre système, ou, sans `WS_EX_LAYERED`, un sous-classement qui répond `HTTRANSPARENT` à `WM_NCHITTEST`.
   Sans l'un des deux, la superposition capte les clics (mesuré).
3. **Masquer et remontrer par Win32** (`ShowWindow(SW_HIDE)` / `SW_SHOWNOACTIVATE`, comme la barre de 1.7), pas par
   `hide()` / `show()` de Slint : ces derniers font réécrire le style étendu par winit et **perdent les bits posés à la
   main** (`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`) ; ceux que winit pose lui-même (`LAYERED`, `TRANSPARENT`) survivent.
3 bis. Si on garde `hide()` / `show()`, réappliquer ces bits après chaque `show()`.
4. **Suivi** : recaler la fenêtre sur le rectangle d'écran de la fenêtre fille à chaque `Moved`, `Resized`,
   `ScaleFactorChanged` de la fenêtre du lecteur (`on_winit_window_event`) **et** après chaque placement de la fenêtre
   fille (callback `video-rect`) ; en pixels physiques, sans activation ni changement d'ordre Z.
5. **Échec de création** : `show()` rend `Ok` mais la création réelle échoue **plus tard, dans la boucle**, qui rend alors
   `Err` et s'arrête (le lecteur **ne continue pas** de lui-même). Reprise validée : jeter la superposition, désactiver
   l'OSD et **relancer `slint::run_event_loop()`** (la fenêtre du lecteur, la vidéo et la mise en page survivent). À
   coder, avec un contrôle préalable (propriétaire valide, taille non nulle).
6. **Vérification visuelle finale par l'utilisateur** (une minute, voir « Non vérifié ») : la composition vidéo + texte
   à l'écran n'a pas pu être vue sans capturer le bureau.

Si la vérification visuelle (condition 6) montre un défaut que cette mesure ne voit pas (clignotement, bord, image
décalée), **le repli est l'option A** (couche dans la passe wgpu), qui exige une décision sur une dépendance de texte.

## 1. Rendu : le fond est transparent et l'alpha est correct

Méthode (aucune capture du bureau) : `PrintWindow` d'une fenêtre ; **Windows.Graphics.Capture d'UNE fenêtre**
(`src/wgc.rs`) qui rend ce que DWM a composé pour la superposition **seule**, alpha compris ; la composition avec la vidéo
est faite **hors ligne** dans le code (`win::compose_over`, `src/win.rs:262`).

| Variante (`S73_VARIANT`) | Styles étendus | Alpha vu par DWM (WGC), 1376 x 834 | Clic |
|---|---|---|---|
| `blur` (**retenue**) : `with_transparent(true)` + `set_cursor_hittest(false)` | `LAYERED \| TRANSPARENT` | centre **0** ; 22 177 pixels à 0xA0 (fond du sous-titre) ; 39 553 partiels (bords du texte, ombre) ; 1 752 pleins | traverse |
| `blur-nohit` : `with_transparent(true)` seul | aucun (ni layered) | **identique** : le blur-behind de winit suffit à l'alpha | **capté** par la superposition |
| `blur-httransparent` : `with_transparent(true)` + sous-classement `HTTRANSPARENT` | aucun (ni layered) | identique | traverse (`WM_NCHITTEST` = -1) |
| `blur-layeredattr` : `blur` + `SetLayeredWindowAttributes(255, LWA_ALPHA)` | `LAYERED \| TRANSPARENT` | identique (l'alpha constant 255 ne casse rien) | traverse |
| `opaque` : sans `with_transparent` (ce que fait Slint seul sous Windows) | `LAYERED \| TRANSPARENT` | **alpha 255 partout, fond noir** | traverse |
| `ulw` : `UpdateLayeredWindow` depuis `take_snapshot` | `LAYERED \| TRANSPARENT` | alpha correct dans la fenêtre, mais **cadre système visible** et rendu non refait après redimensionnement ; non retenu, non creusé | traverse, puis capté après `hide()`/`show()` Slint (styles perdus) |

Journaux : `captures/<variante>/probe.log`. Captures : `captures/blur/t2-initial-composee-hors-ligne.png` (composition
hors ligne : la vidéo se voit autour du « +5 s » et du sous-titre, le fond du sous-titre est gris sur le carré blanc),
`t2-initial-wgc-superposition.png` (superposition seule), `t6-plein-ecran-composee-hors-ligne.png`.

**Mécanique nécessaire avec le moteur logiciel sous winit (Windows)** :

- Slint ne demande **pas** la transparence à winit sous Windows (seul macOS le fait, `winitwindowadapter.rs`,
  `wants_transparent`). Il faut donc `with_transparent(true)` dans notre hook : winit appelle alors
  `DwmEnableBlurBehindWindow` avec une région vide, ce qui fait lire l'alpha de la surface de redirection par DWM.
- softbuffer 0.4.8 présente par `BitBlt` d'un DIB 32 bits (alpha dans l'octet de poids fort) et le moteur logiciel de
  Slint écrit en **alpha prémultiplié** (`SoftBufferPixel`, `renderer/sw.rs`) : c'est ce que DWM attend. Mesuré : pixel
  de fond du sous-titre `a0000000` (noir prémultiplié, alpha 160). Aucun `UpdateLayeredWindow`, aucun alpha à convertir.
- `WS_EX_LAYERED` (posé par `set_cursor_hittest(false)`) **ne casse pas** l'alpha par pixel dans ce montage (variantes
  `blur`, `blur-layeredattr`). Il n'est utile que pour le clic traversant.
- **Ombre portée** (`drop-shadow-*`) : le moteur logiciel la dessine (halo visible sur la capture hors ligne autour du
  rectangle bleu) ; texte anticrénelé en niveaux de gris (partiels). Non évalué plus finement (qualité, coût).
- `PrintWindow` ne sert **pas** à lire l'alpha : il rend toujours alpha 255 sur fond noir pour cette fenêtre
  (`*-printwindow-superposition.png`), quelle que soit la valeur de remplissage. À ne pas utiliser pour juger la
  transparence ; il montre bien la vidéo DX12 (`t2-initial-video.png`, barres de couleur).
- La fenêtre de Slint n'efface pas son fond sur `WM_ERASEBKGND` pour le moteur logiciel
  (`presentation_may_use_transparency` est faux) : aucun fond blanc ni artefact observé ni au démarrage ni pendant
  120 + 150 pas de déplacement et de redimensionnement (voir 4).

## 2. Insensibilité à la souris, jamais de focus

Aucune souris, aucune touche envoyées. Test au point (centre, texte OSD, sous-titre), `captures/*/probe.log`
(`tN.hit.*`), lecteur devant (`S73_TOPMOST=1`) :

| Variante | `WindowFromPoint` | `WM_NCHITTEST` envoyé à la superposition |
|---|---|---|
| `blur` (`LAYERED \| TRANSPARENT`) | **fenêtre du lecteur** (la superposition est sautée) | 1 (le système ne lui envoie rien) |
| `blur-httransparent` | fenêtre du lecteur | **-1** |
| `blur-nohit` | **la superposition** (clic capté) | 1 |

Le point est identique en fenêtre, en plein écran, après masquage et remontrée. La fenêtre fille vidéo répond -1 ; un
`ChildWindowFromPointEx(CWP_SKIPTRANSPARENT)` rend la fenêtre fille. Limite : un vrai clic de souris n'a pas été envoyé
(règle du poste partagé) : seules les requêtes de test de clic du système sont mesurées.

**Focus** : le lecteur du spike est créé avec `with_active(false)` : il ne prend **jamais** le premier plan, qui reste à
l'utilisateur ; la mesure « le premier plan appartient-il à notre processus ? » est donc un test strict de la
superposition. `GetForegroundWindow` relevé avant et après création, à chaque changement de texte (20 changements d'affilée
et un par pas de 100 ms), après masquage, remontrée, réduction, restauration, plein écran : **0 fois sur 696 contrôles**
d'une exécution `bench`, 0 sur toutes les exécutions `probe` et `track`. Aucun `SetForegroundWindow` n'a été appelé.
`with_active(false)` suffit à la création (comme en C37) ; le bit `WS_EX_NOACTIVATE` est un durcissement facultatif,
sans effet observable ici, à réappliquer après chaque `show()` de Slint (condition 3).

## 3. Coût CPU, moteur logiciel, 1080p60

Source : le producteur de synthèse de `utsushi-render` (**1920 x 1080, 60 i/s**, importé en zéro copie dans la fenêtre
fille wgpu DX12, Fifo), comme en C37. **Le décodage Media Foundation (autre processus) n'est pas dans la mesure** : il
est identique avec et sans superposition (voir « Non vérifié »). CPU = temps noyau + utilisateur du processus du spike
(`GetProcessTimes`) en % d'un cœur ; mémoire = `GetProcessMemoryInfo`. Fenêtre du lecteur 1416 x 939 (vidéo 1376 x
834, superposition de la même taille) puis plein écran 2880 x 1800 (superposition 2856 x 1734). Phases de 4 s après
1,5 à 2 s de stabilisation. **Médiane de 5 exécutions** (`tools/bench.ps1`, brut `captures/bench/bruts.txt`, résumé
`resume.txt`) en alternant une exécution avec superposition et une exécution **témoin** de même chronologie sans
aucune fenêtre de superposition.

| Phase | CPU avec (médiane, plage) | CPU témoin (médiane, plage) | Écart | Résidente avec / témoin (Mo) | Images jetées, lentes |
|---|---|---|---|---|---|
| fenêtre, aucune superposition | 8,6 (7,0 à 10,5) | 7,4 (5,5 à 9,8) | +1,2 (bruit) | 121 / 121 | 0, 0 |
| fenêtre, (a) créée puis masquée | 7,8 (6,2 à 12,9) | 7,8 (4,3 à 9,4) | 0 | 126 / 121 | 0, 0 |
| fenêtre, (b) visible, statique | 8,2 (5,5 à 10,2) | 7,8 (5,9 à 8,6) | +0,4 | 126 / 121 | 0, 0 |
| fenêtre, (c) texte toutes les 500 ms | 9,0 (8,2 à 11,3) | 9,0 (3,1 à 9,8) | 0 | 126 / 121 | 0, 0 |
| fenêtre, (d) redessin à chaque image | **11,3** (10,5 à 12,9) | 8,2 (4,3 à 11,3) | **+3,1** | 126 / 121 | 0, 0 |
| plein écran, aucune superposition | 9,4 (7,0 à 12,5) | 8,2 (6,3 à 12,5) | +1,2 (bruit) | 138 / 137 | 0, 0 |
| plein écran, (a) masquée | 9,8 (6,6 à 12,9) | 6,6 (5,9 à 9,8) | +3,2 (bruit : 6,6 est bas) | 157 / 137 | 0, 0 |
| plein écran, (b) statique | 8,6 (7,0 à 10,2) | 9,0 (3,5 à 10,9) | -0,4 | 157 / 137 | 0, 0 |
| plein écran, (c) 500 ms | 10,2 (6,2 à 11,3) | 10,5 (4,7 à 11,7) | -0,3 | 157 / 137 | 0, 0 |
| plein écran, (d) chaque image | **11,7** (9,8 à 13,7) | 9,4 (4,7 à 12,1) | **+2,3** | 157 / 137 | 0, 0 |

Lecture : 60,0 i/s partout, **0 image jetée, 0 intervalle de plus de 25 ms**, plus grand écart 17 à 18 ms (la cadence), avec
et sans superposition. Les cas (a), (b), (c) ne se distinguent pas du témoin (plages qui se recouvrent largement, écarts
de -0,4 à +0,4 hors les +3,2 de « masquée » en plein écran, dû à un témoin bas). Seul le pire cas (d), deux textes qui
changent à chaque image, ressort : **+2,3 à +3,1 points d'un cœur**. **Mémoire** : +5 Mo résidents en fenêtre et **+19 Mo
en plein écran** (tampon de 2856 x 1734 x 4 octets = 19,8 Mo), dès que la fenêtre existe, même masquée. L'ordre de
grandeur est celui de C37 (barre statique : CPU non distinguable, +18 Mo en plein écran pour la surface de l'interface).
Rendu partiel de Slint : seules les zones qui changent sont redessinées et présentées (`present_with_damage`), ce qui
explique le coût faible ; DWM recompose la fenêtre entière à chaque mise à jour (GPU, pas dans ce CPU).

Témoin : deux séries identiques (« aucune superposition » avec et sans fenêtre) diffèrent de 1,2 point en médiane et
de 4 à 8 points en plage. Les écarts de moins de 3 points ne sont pas interprétables.

## 4. Transparence réelle sur DX12 : pas de scintillement, bord ni fond, suivi

`track` (3 exécutions sur l'écran principal, 1 sur le second, 2 x 150 pas de 12 ms, `SetWindowPos` depuis un **autre
fil**, ce qui reproduit un glisser sans souris), avec en parallèle une capture Windows.Graphics.Capture de la
superposition seule, image par image :

| Mesure (3 exécutions + écran 2) | Résultat |
|---|---|
| Images composées par DWM pour la superposition pendant les mouvements | 148, 150, 149, 149 : **0** image avec un point du milieu non transparent (fond opaque, noir ou blanc), **0** avec un bord non transparent |
| Déplacement : la fenêtre fille change après (appel `SetWindowPos`) | médiane 1,0 à 1,8 ms, p95 1,6 à 3,2 ms, max 3,0 à 4,8 ms |
| Déplacement : la superposition rejoint la fenêtre fille après | **0 µs** (même appel : le suivi s'exécute dans l'événement `Moved`) |
| Redimensionnement : la fenêtre fille change après | médiane 1,4 à 1,7 ms, p95 2,9 à 5,3 ms, max 4,3 à 6,6 ms (relayout de Slint) |
| Redimensionnement : la superposition rejoint la fenêtre fille après | médiane 466 à 512 µs, p95 0,9 à 1,4 ms, **max 2,5 ms** |
| Pas où la superposition a plus d'une image de retard (16,7 ms) | **0** |

Journaux : `captures/track/track-1.log` à `track-3.log`, `track-ecran2.log`. 299 recalages en tout pour 300 pas.

Lecture : au niveau de l'état des fenêtres, le décalage maximal entre vidéo et superposition est de 2,5 ms (redimensionnement),
soit au plus un quart de période de DWM (10 ms) : **dans l'ordre de grandeur de la probabilité qu'une composition tombe
entre les deux appels** (environ 5 % des redimensionnements, rien au déplacement). Ce n'est pas une mesure de ce qui
est affiché : le décalage visible dépend de DWM (voir « Non vérifié »). Le redimensionnement du swapchain DX12 se fait
sur le fil de rendu (`renderer.resize`), de façon asynchrone à ce suivi, ce qui est le même défaut que sans superposition.

**Deux densités** : les deux écrans sont à 100 % pour le processus ; le réglage Windows n'a pas été modifié (poste de
l'utilisateur). Simulation côté Slint (`SLINT_SCALE_FACTOR` 1,5 puis 2) : Slint rend à l'échelle (partiels 87 344 puis
154 883 pixels contre 39 553 : texte plus grand), la fenêtre fille et la superposition coïncident au pixel physique
(`captures/scale15`, `scale20`), le centre reste à alpha 0, y compris en plein écran. Un vrai changement de DPI (événement
`WM_DPICHANGED`, déplacement entre deux écrans de densités différentes) n'a pas été essayé.

## 5. Plein écran

`set_fullscreen(true)` de Slint (plein écran **fenêtré sans bordure**, `main_style_popup` faux, rectangle 2880 x 1800 ou
3840 x 2160 sur le second écran), `probe` :

- La superposition suit : rectangles égaux à la fenêtre fille (2856 x 1734 en fenêtre de test ; 3816 x 2094 sur l'écran 2) ;
  elle revient à la sortie (1376 x 834).
- Elle reste **au-dessus** : `is_above(superposition, lecteur)` vrai en fenêtre, en plein écran et après ; propriétaire =
  fenêtre du lecteur. Une fenêtre possédée est toujours au-dessus de son propriétaire et donc de sa fenêtre fille.
- Le centre reste à alpha 0 (WGC), le clic traverse, le premier plan n'est jamais le nôtre.
- **Plein écran exclusif** : non essayé (le projet n'utilise que le plein écran fenêtré sans bordure). Une surface DX12
  en mode exclusif ne se compose pas avec les fenêtres : la superposition serait invisible. À ne pas introduire sans
  repenser l'OSD.

## 6. Échec de création de la superposition

`fail` : propriétaire inexistant (`CreateWindowEx` échoue, erreur 1400). Constats (`captures/fail/fail.log`) :

- `OverlayWindow::new()` et `show()` rendent `Ok` ; aucune fenêtre n'existe (HWND absent).
- L'erreur arrive **dans la boucle d'événements**, qui s'arrête avec `Err("Error creating native window for software
  rendering: ...")`. Sans traitement, `slint::run_event_loop()?` termine le lecteur (code de sortie 1) : **le lecteur ne
  continue pas tout seul**.
- **Reprise validée** : après l'`Err`, la fenêtre du lecteur existe encore, le fil de rendu continue (60 images par seconde,
  347 images en 5,8 s), et **un second appel à `slint::run_event_loop()` fonctionne** : les minuteurs reprennent, un
  redimensionnement est suivi par la fenêtre fille (`1376x834` vers `1076x634`), la superposition est recréée sans erreur et
  se cale (`echec.apres-recreation`). Le code de reprise du spike est `src/main.rs:533`.
- Aucune panique (`catch_unwind` autour de la création : `Ok`).

## 7. Robustesse

| Cas | Résultat |
|---|---|
| Changement de texte sans recréer la fenêtre | même HWND après 20 changements d'affilée ; `set_osd`/`set_subtitle` seulement ; foreground intact |
| Masquer / remontrer par Slint (`hide()`/`show()`) | `show()` : 1 ms ; même HWND ; **styles posés à la main perdus** (`NOACTIVATE`, `TOOLWINDOW`), `LAYERED \| TRANSPARENT` conservés |
| Masquer / remontrer par Win32 (`SW_HIDE` / `SW_SHOWNOACTIVATE`) | styles conservés ; alpha du centre toujours 0 (WGC après la remontrée) ; premier plan intact |
| Réduction du lecteur (`SW_SHOWMINNOACTIVE`) | la superposition devient invisible (`IsWindowVisible` faux, déplacée hors écran par le système) ; restauration : visible, au bon rectangle, au-dessus ; foreground intact |
| Plein écran puis sortie | voir 5 |
| Premier plan à chaque étape | jamais notre processus |

## Non vérifié

- **La composition finale vidéo + texte à l'écran** (ce que DWM affiche réellement par-dessus la surface DX12) : aucune
  capture du bureau n'a été faite (règle). Vérifié à la place : DWM compose la superposition **seule** avec le bon alpha
  (WGC d'une fenêtre), l'ordre Z, les styles, le suivi ; la composition « vidéo + alpha » est un calcul hors ligne
  dans le code. **Vérification de l'utilisateur, une minute :**
  `cd C:\Users\Utilisateur\utsushi-lot2-spike\spikes\s73-superposition-transparente` puis
  `$env:S73_TOPMOST='1'; .\target\release\utsushi-spike-s73.exe demo` (après `cargo build --release --locked`).
  Il doit voir, pendant 30 s : une fenêtre de barres de couleur (vidéo) ; en haut à gauche « +N s » jaune qui change
  chaque seconde, la vidéo visible **entre les lettres et autour** ; en bas un sous-titre blanc sur fond noir
  **semi-transparent** (la vidéo se devine derrière) ; en haut à droite un rectangle bleu arrondi avec une ombre douce ;
  **aucun** rectangle noir ou blanc, aucun cadre, aucun clignotement, aucun saut quand la superposition apparaît (à
  environ 2,5 s) ; plein écran vers 14 s puis retour vers 23 s, le texte suit ; un clic sur la vidéo ne fait rien d'anormal.
- Le premier affichage à la création (une image noire ou blanche avant le premier rendu de Slint) : non observé (la
  capture commence après 700 ms) ; à regarder dans la vérification ci-dessus.
- Le décalage **visible** d'une image (vidéo contre superposition) au glisser réel à la souris ; seuls les instants des
  appels système sont mesurés.
- Un vrai clic de souris et un vrai changement de DPI (événement `WM_DPICHANGED`, déplacement entre écrans de densités
  différentes) ; le réglage Windows n'a pas été modifié ; la densité est simulée côté Slint seulement.
- Le coût du **décodage Media Foundation** (autre processus) : hors mesure, identique avec et sans superposition ; la
  source est le producteur de synthèse en processus. Un lecteur plein de vraies vidéos (4K, HDR) non plus.
- Plein écran exclusif ; Windows 10 ; GPU autre que NVIDIA ; plusieurs superpositions ; lecteur d'écran (l'arbre UI
  Automation de la superposition n'a pas été examiné : elle ne devrait porter aucun nom accessible).
- Qualité du texte (crénage, polices de sous-titres, droite à gauche) et de l'ombre : non évalués.
- La bordure jaune que Windows.Graphics.Capture peut dessiner autour de la fenêtre capturée (`SetIsBorderRequired(false)`
  est demandé, résultat non contrôlé) : elle ne concerne que le spike.
- Mesures sur un seul poste partagé : écarts de CPU inférieurs à 3 points non interprétables.

## Dépendances

**Aucune crate nouvelle.** `cargo deny check` : advisories, bans, licences, sources OK. Le spike retire les moteurs
femtovg de C37 (`renderer-femtovg`, `renderer-femtovg-wgpu`, `unstable-wgpu-30`) de ses fonctionnalités Slint : son
`Cargo.lock` est plus petit. Fonctionnalités de `windows` 0.62 (déjà dans l'arbre, aucun coût de dépendance) ajoutées pour
le spike : `Win32_Graphics_Dwm`, `Win32_Storage_Xps` (`PrintWindow`), `Win32_UI_HiDpi`, `Win32_UI_Shell`
(`SetWindowSubclass`), et pour la capture d'une fenêtre (spike seulement, `src/wgc.rs`) `Graphics_Capture`,
`Graphics_DirectX`, `Graphics_DirectX_Direct3D11`, `Foundation`, `Win32_System_WinRT`, `Win32_System_WinRT_Direct3D11`,
`Win32_System_WinRT_Graphics_Capture`. La production n'a besoin d'aucune de ces fonctionnalités pour l'OSD (voir ci-dessous).

## Ce que le sous-lot de production devra faire

Base : `crates/utsushi-app/src/app.rs` (barre de C37/1.7). Les lignes `spikes/s73-superposition-transparente/...` sont
le code d'essai.

1. **Fabrique de fenêtre possédée avec le paramètre « transparente »** (la fabrique `window_attributes`,
   `crates/utsushi-app/src/app.rs:103`) : ajouter `.with_transparent(true)` pour la superposition (`src/main.rs:123`) ;
   le composant Slint de la superposition a `background: transparent` et `no-frame: true` (`ui/s73.slint`, `OverlayWindow`).
   La barre reste opaque.
2. **Création** unique (premier besoin d'un texte) via le même schéma `NEXT_OWNER` / `NEXT_RECT` (`app.rs:96`, `create_bar`
   `app.rs:677`), rectangle initial = rectangle d'écran de la fenêtre fille (`GetWindowRect`), **sans activation**
   (`with_active(false)`, déjà là, `app.rs:113`). Prévoir une **seule** fenêtre pour OSD, débit et sous-titres texte.
3. **Une fois le HWND disponible** (au tour de boucle suivant, comme `show_bar`, `app.rs:661`) : `set_cursor_hittest(false)`
   par `with_winit_window` (`src/main.rs:294`) pour le clic traversant. Variante sans `WS_EX_LAYERED` :
   `SetWindowSubclass` avec une procédure qui répond `HTTRANSPARENT` (`src/win.rs:132`, fonctionnalité `Win32_UI_Shell`).
   Facultatif : `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` **après** `set_cursor_hittest` (`src/main.rs:319`, `harden`), car winit
   réécrit tout le style étendu à chaque changement de ses propres drapeaux.
4. **Masquer et montrer par Win32** comme `place_bar` / `hide_bar` (`app.rs:727`, `app.rs:738`) :
   `ShowWindow(SW_HIDE)` / `SW_SHOWNOACTIVATE`. Ne pas passer par `hide()`/`show()` de Slint.
5. **Suivi** : dans le gestionnaire d'événements winit déjà branché pour le glisser-déposer (`app.rs:377`), traiter
   `WindowEvent::Moved`, `Resized`, `ScaleFactorChanged` ; et appeler le recalage après le placement de la fenêtre fille
   (`child.place` dans le callback `video-rect`). Recalage : `SetWindowPos(superposition, rectangle de la fenêtre fille,
   SWP_NOACTIVATE | SWP_NOZORDER)` seulement si le rectangle change (`src/main.rs:341`, `sync_overlay`). Ne pas
   recalculer le rectangle à partir de coordonnées logiques : lire la fenêtre fille.
6. **Reprise sur échec de création** : remplacer `slint::run_event_loop().map_err(...)` (`app.rs:175`) par une boucle qui,
   sur `Err`, si une superposition était en cours de création, la jette (`OSD indisponible`, ne plus la recréer), consigne
   l'erreur et **relance** `run_event_loop()` (`src/main.rs:533`) ; toute autre erreur reste fatale. Ajouter un contrôle
   préalable (`IsWindow(owner)`, taille non nulle) qui évite le cas observé.
7. **Texte** : tailles en pixels logiques Slint proportionnelles à la hauteur de la vidéo (la superposition couvre la
   zone vidéo, polices à l'échelle de la fenêtre) ; rien de dessiné ailleurs que dans les zones de texte pour garder le
   rendu partiel (le coût ne vient que des zones qui changent).
8. **Tests** (le lot 2 a des fenêtres réelles : tests locaux seulement, `#[ignore]` comme les 16 du moteur) : alpha du
   centre 0 par capture **de la fenêtre seule** (Windows.Graphics.Capture ou, au minimum, styles et ordre Z ; jamais
   `PrintWindow` pour l'alpha, jamais le bureau), clic traversant par `WindowFromPoint`, `GetForegroundWindow` à chaque
   changement de texte, reprise sur échec de création.
9. **Mettre à jour `docs/SUPERPOSITION.md`** (confié à un autre agent) : l'option B est validée sous les conditions
   ci-dessus ; la ligne « Non vérifié » sur la transparence par pixel est levée ; reste la vérification visuelle finale.
