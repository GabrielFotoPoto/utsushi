# Spike S2 : decodage materiel Media Foundation, zero-copie vers wgpu

Code **jetable** (piste 0 du [cadrage](../../docs/CADRAGE.md)), mesure, pas du produit. Les resultats chiffres et les
recommandations pour le lot 1 sont dans [RAPPORT.md](RAPPORT.md).

## Ce que ca fait

```
utsushi-spike-s2 play ...                      utsushi-spike-s2 decode ... (processus fils)
  wgpu DX12 (processus principal)                 Media Foundation Source Reader + DXVA
  OpenSharedHandle (textures NV12, fence)  <---   texture D3D11 NV12 partageable (SHARED_NTHANDLE) x N
  ID3D12CommandQueue::Wait(fence, v)              CopySubresourceRegion (GPU) + ID3D11DeviceContext4::Signal
  rendu NV12 -> RGB (shader.wgsl)                 FrameReady { slot, fence_val, pts_us } sur stdout
  FrameRelease { slot, fence_val }  --------->    emplacement rendu au pool
```

Aucun pixel ne passe par le CPU : les messages (`src/ipc.rs`) font 25 a 27 octets par image ; le fils n'appelle jamais
`Map` (sauf avec `--cpu-readback`, qui sert de mesure de comparaison) ; le principal ne relit une image que pour
`--verify`, hors mesure.

## Commandes

Pre-requis : Windows 10 ou 11, Rust (MSVC), un GPU compatible DXVA.

```
cargo build --release
E=target/release/utsushi-spike-s2.exe
$E gen media/h264-1080p60.mp4 --codec h264 --size 1920x1080 --fps 60 --frames 600     # video synthetique (encodeur MF)
$E gen media/hevc-4k30.mp4    --codec hevc --size 3840x2160 --fps 30 --frames 600
$E decoders                                                                             # MFT H.264 / HEVC du systeme
$E play --file media/h264-1080p60.mp4 --verify                                          # controle des couleurs et du numero de chaque image
$E play --file media/h264-4k30.mp4 --loops 3 --paced                                    # lecture a cadence reelle
$E play --file ... --window                                                             # affichage dans une fenetre (winit)
.\measure.ps1 -File media\h264-1080p60.mp4 -Loops 4 -Paced -Label essai                 # + compteurs GPU Windows
```

Options de `play` : `--pool N` (2 a 8, defaut 5), `--loops K`, `--paced`, `--verify` (relecture CPU de chaque image
rendue, controle des 8 barres de couleur et du numero code en bas de l'image), `--adapter I`, `--child-luid HEX`
(force un autre adaptateur pour le fils : le partage doit etre refuse), `--kill-after N` (tue le fils), `--no-fence`
(controle negatif), `--cpu-readback` (repli de comparaison), `--matrix 601|709` (surcharge).

Les videos de test sont **generees par le code** (`gen`) a partir d'un motif synthetique (`src/pattern.rs`) ; les
fichiers `media/` ne sont pas suivis par git. Les videos `media/ffmpeg/` (barres SMPTE de `ffmpeg -f lavfi`, aussi
synthetiques) ne servent qu'a verifier la lecture des metadonnees de couleur (VUI) : ffmpeg est un outil local, pas une
dependance du projet.

## Isolation du `unsafe`

Le `unsafe` est confine a trois endroits, chacun avec un commentaire `SAFETY` : appels COM / D3D11 / Media Foundation
du fils (`src/decode.rs`), duplication et ouverture des poignees partagees (`src/play.rs`, `init_pool` et `open_shared`),
appels Win32 de mesure (`src/sys.rs`).
