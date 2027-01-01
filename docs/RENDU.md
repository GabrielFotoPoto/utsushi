# Rendu de la vidéo (sous-lot 1.6)

Code : `crates/utsushi-render` (issue #45, [lot 1](LOT-1.md), D1 option b). Le rendu importe le pool de textures NV12 et la fence que le fils de décodage annonce par `PoolInit` ([IPC](IPC.md)), les convertit en RGB sur le GPU et les présente sur une surface wgpu DX12 dédiée, dans une **fenêtre fille** de la fenêtre du lecteur. Le CPU ne touche jamais un pixel (sauf `Renderer::capture`, réservé aux vérifications).

## Qui tient quoi

| Module | Rôle | `unsafe` |
|---|---|---|
| `matrix` | BT.601 ou BT.709 : flux, heuristique par taille (signalée), préférence ; coefficients du shader ; référence CPU | non |
| `geometry` | rapport d'aspect (`fit_rect`), pixels logiques vers physiques (DPI) | non |
| `pacer` | présentation cadencée : montrer, attendre ou jeter selon `pts_us` | non |
| `validate` | LUID, emplacement dans le pool, description réelle d'une texture contre l'annonce | non |
| `error` | erreurs lisibles ; `blames_child()` dit si le principal doit arrêter le fils | non |
| `d3d` | duplication des poignées du fils (`Child::import_handle`, accès explicite), `OpenSharedHandle`, description réelle, attente de fence avec délai, sonde du partage NT | oui, commenté par bloc |
| `gpu` | choix de l'adaptateur, périphérique, perte et erreurs non rattrapées | oui (`as_hal`) |
| `window` | fenêtre fille Win32 (`STATIC`, la souris la traverse) | oui |
| `renderer` | `Renderer` : import, `show`, `redraw`, `resize`, `take_releasable`, `quiesce_for_seek`, `capture` | surface seulement |

## Ce que le principal doit faire

1. `Renderer::new` (avec `WindowTarget` d'une `VideoWindow`, ou sans fenêtre pour les tests). Un GPU logiciel (WARP, bureau à distance) ou sans NV12 ou sans partage NT donne `GpuSharingUnsupported` : pas de repli au lot 1 (D2).
2. Donner `renderer.luid()` au décodeur ; à réception de `PoolInit`, `import_pool(&pool, SourceProcess::Child(poignée du fils))`. Un autre LUID est refusé **avant** toute duplication (C12). Le rapport dit la matrice appliquée ; si `must_be_reported()`, l'interface le signale (C5).
3. À chaque `FrameReady` : `show(slot, fence_val)` attend la fence au plus 2 s (C13), dessine, présente. Après chaque image : `take_releasable()` donne les emplacements à rendre par `FrameRelease` (remplacés **et** lus en entier par le GPU).
4. Seek : `quiesce_for_seek()` **avant** d'émettre le `Seek` (le fils peut réécrire les textures dès qu'il le traite) ; l'écran reste noir jusqu'à la première image de la nouvelle époque. Fin de session : `release_pool()`.
5. Toute `RenderError` avec `blames_child()` arrête le fils ; sur une perte du périphérique (`is_device_lost`), le moteur détruit le rendu, en crée un autre, relance le fils et reprend au même endroit, au plus 2 fois par minute ; au-delà, l'erreur propose de rouvrir le fichier (#26). L'ancien rendu doit être détruit **avant** : tant qu'une référence reste, D3D12 rend le même périphérique perdu.

La fenêtre fille se crée, se place et se détruit sur le fil de l'interface ; le fil de rendu ne reçoit que son HWND (`VideoWindow::hwnd`). La surface doit être détruite avant la fenêtre. Le rendu travaille en pixels physiques : la conversion DPI (`to_physical`) est faite par l'appelant, qui connaît le facteur d'échelle.

## Contrôles de frontière (le fils est compromettable)

- Annonce hors des bornes du contrat : `InvalidAnnouncement` (revalidée ici, pas seulement par la session).
- Poignée qui n'existe pas, événement ou fence à la place d'une texture, texture à la place de la fence : `HandleRejected`.
- **Description réelle** de chaque texture lue par D3D12 : texture 2D, NV12, largeur et hauteur annoncées, une image, un niveau, sans multi-échantillonnage, deux sous-ressources ; sinon `TextureMismatch` avec le premier écart (C16).
- Fence jamais signalée : `FenceTimeout` après 2 s, l'état du rendu est intact. L'événement armé est abandonné (pas fermé) après un délai dépassé : D3D12 pourrait le signaler plus tard et fausser l'attente suivante (défaut trouvé par un test).
- Emplacement hors du pool, second pool : refusés.
- Aucun message d'erreur n'affiche de valeur brute du fils (LUID, valeurs de poignées).
- Un LUID nul est refusé (c'est la valeur d'un identifiant absent) ; un adaptateur dont le LUID est illisible fait échouer l'ouverture du rendu au lieu de rendre 0.
- Le délai d'attente passé à Windows est borné à `u32::MAX - 1` ms : aucune durée ne devient `INFINITE`.

## Limites connues

- **Chaque attente de fence avortée (délai dépassé ou échec d'attente) fuit une poignée** d'événement, volontairement : `SetEventOnCompletion` reste armée et D3D12 pourrait la signaler après une fermeture. L'appelant doit donc arrêter la session sur toute erreur d'attente (`FenceTimeout` ou `Gpu`) : le fils est tué. À vérifier au sous-lot 1.7, qui ne doit jamais réessayer en boucle sur le même rendu.
- **La fence partagée est signalable par le fils** avant que le GPU ait fini d'écrire la texture. Pire cas : une image déchirée ou mélangée, sans atteinte à la mémoire du principal (il ne fait que lire la texture). Accepté au lot 1.

## Essai C37 : barre du plein écran dans une fenêtre Slint possédée

Voir `spikes/c37-fenetre-possedee/README.md` et, pour le choix du moteur (mesures et recommandation), `spikes/c37-fenetre-possedee/MESURES-MOTEURS.md`. Résumé : **possédée et sans activation, oui** ; arbre UI Automation intact et actions `Invoke`/`SetValue` sans clavier, oui ; au-dessus de la vidéo en fenêtre et en plein écran, oui. **Mais** avec le moteur de D1 (Slint femtovg OpenGL) la seconde fenêtre Slint reste **blanche** ; elle s'affiche avec le moteur logiciel et avec `femtovg-wgpu` (repli (a) de D1). Décision à prendre avant 1.7.

## Tests

- Sans GPU (CI) : 30 tests unitaires (matrice, géométrie, cadence, validation, erreurs) ; `tests/sans_gpu.rs` : refus d'un adaptateur logiciel (WARP) et attente de fence sur un vrai périphérique D3D12 logiciel (déjà signalée, expirée, signalée pendant l'attente).
- Sur GPU matériel (`#[ignore]`, lancés par `scripts/verify.ps1`) : 15 tests de `tests/gpu.rs` avec un producteur de synthèse qui joue le fils (`tests/support`, D3D11 + poignées NT + fence partagée) : 300 images à 720p justes (couleurs et numéro d'image), matrices 601 et 709 annoncées, heuristique signalée, préférence à chaud, autre adaptateur, fence jamais signalée, textures mensongères (taille, format), poignées qui n'en sont pas, emplacements hors du pool, second pool, seek, perte du périphérique, surface d'une fenêtre fille avec redimensionnement.
- Exemple : `cargo run -p utsushi-render --release --example fenetre_nue -- --seconds 6 --size 1920x1080 --verify` : fenêtre nue à 60 i/s, ligne `RESULT`. Mesuré sur RTX 5070 Ti à 720p, 1080p et 2160p : 360 images affichées et vérifiées en 6 s, 0 fausse, 0 jetée.

## Non vérifié

- Le décodeur réel (sous-lot 1.4) : les textures viennent d'un producteur D3D11 de synthèse dans le même processus ; la duplication depuis un **autre** processus (`SourceProcess::Child`) passe par `Child::import_handle` de `utsushi-process` (accès explicite `GENERIC_READ`, jamais `DUPLICATE_SAME_ACCESS`), testé par 1.3 et 1.4 ; ici, le même accès explicite est testé sur le processus courant (texture et fence ouvertes par D3D12), mais pas encore avec le vrai décodeur de bout en bout (1.7).
- Le chemin d'échec de la sonde `probe_nt_sharing` sur un GPU matériel : aucun GPU matériel sans partage NT sous la main ; seul le refus d'un adaptateur logiciel est testé.
- Le GPU intégré (Radeon) : les tests ont tourné sur la RTX 5070 Ti seule.
- Mode HDR, plage complète en vrai, 10 bits, rognage de 1088 à 1080 lignes (C6 : l'annonce ne porte qu'une taille ; relève de 1.4 et du contrat), DPI à plusieurs écrans, perte réelle du GPU (TDR) : elle est seulement simulée (`Device::destroy` et `ID3D12Device5::RemoveDevice`, limités au processus de test).
- Redimensionnement à la souris (fluidité), occlusion de la fenêtre (`Presented::Skipped`) : non essayés à la main.

## macOS

Sous-lot M.6 du [portage](LOT-MACOS.md). Code : `crates/utsushi-render/src/macos/`. `matrix`, `geometry`, `pacer`, `error` et le shader sont communs avec Windows ; l'API garde les mêmes noms et les mêmes règles, avec ces différences.

| Sujet | Windows | macOS |
|---|---|---|
| Images | pool de textures ouvert à `import_pool` | une surface par image, donnée à `show` ; elle arrive déjà vérifiée par `utsushi-process` (`Image`, CM13) |
| Fin d'écriture | fence attendue par `show` | le décodeur n'annonce que des images finies : rien à attendre |
| Lecture par le GPU | texture partagée NV12 ou P010 | deux textures Metal sur la même mémoire, en lecture seule ; aucun pixel copié (CM12) |
| Vue | fenêtre fille `STATIC` | `VideoView`, `NSView` portée par un `CAMetalLayer` ; les clics la traversent |
| Remplacement du décodeur | l'ancien pool est gardé | l'image à l'écran porte sa surface ; seules ses couleurs sont gardées, pour suivre la préférence |

- **Fils d'exécution** : `VideoView` se crée, se place et se détruit sur le fil principal. Le fil de rendu ne reçoit que `WindowTarget`, qui garde la couche Metal vivante. Arrêter le rendu avant de libérer la vue : dans l'autre ordre, la vue n'est jamais rendue au système (AppKit interdit qu'elle le soit hors du fil principal).
- **Libération (CM14)** : une image n'est rendue au décodeur que remplacée à l'écran et lue en entier par le GPU. Après `quiesce_for_seek`, plus rien n'est lu ni rendu.
- **Couleurs** : la sortie est annoncée en sRGB au système, qui l'adapte à l'écran.
- **Fenêtre masquée** (recouverte, réduite, écran verrouillé) : `show` rend `Skipped` mais retient l'image ; la lecture continue, et `refresh`, appelé en boucle, la dessine au retour de la fenêtre.
- **`unsafe`** : `gpu.rs` (périphérique, import des plans) et `view.rs` (vue AppKit) seulement.

**Tests** : `tests/gpu_macos.rs` (surfaces fabriquées, 8 essais) et, du fichier à l'image affichée avec le vrai fils confiné, `un_film_decode_sous_confinement_s_affiche_avec_ses_couleurs` dans `crates/utsushi-media/tests/decodage_macos.rs`. Ils exigent un GPU ou le décodeur matériel : ignorés par défaut, lancés par `scripts/verify.sh`. Fenêtre : `cargo run -p utsushi-render --example fenetre_nue -- 5`. Mesuré à 60 images par seconde en 720p, fenêtre redimensionnée chaque seconde : 257 images montrées, 5 jetées (une par redimensionnement), aucune fausse.

**Non vérifié** : placement et couleurs à l'œil, ou au colorimètre ; clics à travers la vue ; écran sans Retina ou changement d'écran ; fenêtre masquée ; vraie perte du GPU ; débit en 4K dans une fenêtre. Quand le système n'a plus d'image à fournir pour la fenêtre, wgpu attend sans limite de durée : le fil de rendu pourrait alors rester bloqué.
