# Micro-spike 1.2a : ouverture Media Foundation par poignee

Code **jetable** du sous-lot 1.2a du [lot 1](../../docs/LOT-1.md) (critere C38, issue #50). Verdict, mesures et cout pour
1.3 et 1.4 : [RAPPORT.md](RAPPORT.md).

## Ce que ca fait

```
utsushi-spike-s12a run (principal)                 utsushi-spike-s12a child (fils)
  ouvre le fichier en lecture                        recoit UNE valeur de poignee sur stdin, aucun chemin
  DuplicateHandle (lecture seule, sans heritage) --> HandleStream : IStream sur la poignee (ReadFile a decalage absolu)
  [--deny : retire le droit de lecture par chemin]   MFCreateMFByteStreamOnStreamEx -> MFCreateSourceReaderFromByteStream
  [--ac : fils lance en AppContainer sans capacite]  decodage NV12 (DXVA, texture D3D11) ou logiciel, seeks, mesures
```

`src/handle_stream.rs` est le seul code utile au produit : un `IStream` en lecture seule sur une poignee (`Read`, `Seek`,
`Stat`, `Clone` ; `Write` refuse). Le reste est de l'outillage de mesure.

## Commandes

Pre-requis : Windows 10 ou 11, Rust (MSVC), un GPU compatible DXVA (sinon `--hw 0`).

```
cargo build --release
$E = "target\release\utsushi-spike-s12a.exe"
$E gen media\h264-720p30.mp4  --codec h264 --size 1280x720  --fps 30 --frames 150   # videos synthetiques (encodeur MF)
$E gen media\hevc-1080p30.mp4 --codec hevc --size 1920x1080 --fps 30 --frames 150
$E gen media\hevc-4k30.mp4    --codec hevc --size 3840x2160 --fps 30 --frames 120
$E run --file media\h264-720p30.mp4 --mode handle --seeks 30            # poignee ; --mode path = reference par chemin
$E run --file media\hevc-4k30.mp4 --mode handle --seeks 30 --reopen     # lecteur recree a chaque seek
$E run --file media\h264-720p30.mp4 --mode handle --deny                # droit de lecture par chemin retire apres l'ouverture
$E run --file media\h264-720p30.mp4 --mode handle --ac                  # fils en AppContainer sans capacite
.\measure.ps1                                                           # toute la matrice du rapport
```

Options du fils : `--hw 0` (decodage logiciel, sans gestionnaire D3D), `--hint` (type MIME `video/mp4` sur le flux),
`--reopen`, `--seeks N`. Le fils affiche des lignes `cle=valeur` ; `first_hash` est l'empreinte FNV-1a de la luminance de
la premiere image (identique par chemin, par poignee, en materiel et en logiciel = memes pixels).

Les videos sont **generees par le code** (motif synthetique, aucun fichier tiers) ; `media/` n'est pas suivi par git.
`--deny` pose puis retire une ACL de refus sur le fichier de test (`icacls`) ; `--ac` cree puis supprime le profil
AppContainer `utsushi.spike.s12a` et accorde la lecture a son SID sur `target\release\ac\` seulement.
