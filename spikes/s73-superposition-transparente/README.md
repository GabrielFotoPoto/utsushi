# Spike S73 : superposition transparente au-dessus de la vidéo

Jetable. Répond à la question laissée ouverte par [docs/SUPERPOSITION.md](../../docs/SUPERPOSITION.md) (issue #73) :
une **fenêtre Slint possédée, à fond transparent, insensible à la souris, qui ne prend jamais le focus**, posée
au-dessus de la fenêtre fille wgpu DX12 de la vidéo, avec le **moteur logiciel** de Slint (option B). Verdict, mesures
et pièges : [RAPPORT.md](RAPPORT.md).

Part de [c37-fenetre-possedee](../c37-fenetre-possedee/README.md) (fenêtre possédée sans activation :
`with_winit_window_attributes_hook` + `with_owner_window` + `with_active(false)`) et de son producteur de synthèse
(`crates/utsushi-render/tests/support`, inclus par `#[path]`).

## Règles du spike

- **Aucune touche, aucune souris envoyées**, aucun `SetForegroundWindow` : le programme joue une chronologie interne.
  Le lecteur est créé avec `with_active(false)` : il ne prend jamais le premier plan, qui reste à l'utilisateur.
- **Aucune capture du bureau ni d'un écran.** Une fenêtre à la fois : `PrintWindow` (vidéo) et
  Windows.Graphics.Capture d'une seule fenêtre (la superposition seule, alpha compris : `src/wgc.rs`). La composition
  « vidéo + superposition » des images est faite **hors ligne** dans le code (`win::compose_over`), ce n'est pas
  ce que DWM affiche : voir « Non vérifié » du rapport et le mode `demo`.
- Aucune dépendance nouvelle : seulement des fonctionnalités de plus de la crate `windows` déjà dans l'arbre.

## Modes

```powershell
cd spikes/s73-superposition-transparente
cargo build --release --locked
$E = 'target/release/utsushi-spike-s73.exe'
$env:S73_TOPMOST = '1'          # le lecteur reste devant les autres fenêtres (sinon les essais de clic voient les fenêtres de l'utilisateur)
& $E probe                      # ~16 s : rendu, alpha, styles, clic, focus, masquage, réduction, plein écran ; captures dans captures/probe
& $E track                      # ~12 s : suivi pendant un déplacement et un redimensionnement (SetWindowPos depuis un autre fil)
& $E fail                       # ~9 s  : la création de la superposition échoue (propriétaire invalide)
& $E bench                      # ~66 s : CPU et mémoire, fenêtre puis plein écran, 4 états de la superposition
& $E demo                       # ~30 s : à regarder soi-même (fenêtre, puis plein écran), voir le rapport
powershell -File tools/bench.ps1 -Tours 5        # 5 x (avec + témoin sans superposition), médianes dans captures/bench/resume.txt
powershell -File tools/vers-png.ps1 captures/probe   # convertit les .bgra en PNG
```

Variables : `S73_VARIANT` (`blur` par défaut, `blur-nohit`, `blur-httransparent`, `opaque`, `blur-layeredattr`, `ulw`),
`S73_OUT` (dossier des captures), `S73_MAIN=x,y,largeur,hauteur` (pixels physiques), `S73_SIZE=720p`,
`S73_NOSHADOW`, `S73_BENCH_NOOVERLAY` (témoin), `SLINT_SCALE_FACTOR` (simule une autre densité côté Slint).
