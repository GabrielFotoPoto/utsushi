# Spike M.2 (macOS) : décodage VideoToolbox confiné, IOSurface par port Mach, affichage wgpu Metal

Code **jetable** du sous-lot M.2 du [portage macOS](../../docs/LOT-MACOS.md) : mesure, pas du produit. Verdict, écarts et
limites dans [RAPPORT.md](RAPPORT.md).

## Ce que ça fait

```
utsushi-spike-m2 play ... (principal)                 utsushi-spike-m2 child ... (fils, lancé par posix_spawn)
  nom de bootstrap aléatoire, jeton d'audit   <---     bonjour (avant confinement), puis sandbox_init (refus par défaut)
  revalidation de chaque IOSurface (proto.rs)          média hérité en descripteur 3, décodage VideoToolbox matériel
  import Metal 2 plans (R8, RG8) -> wgpu      <---     ANNOUNCE + droit d'envoi sur l'IOSurface (port Mach)
  RELEASE quand l'image n'est plus affichée   --->     le CVPixelBuffer est retenu jusqu'au signal
```

Aucun pixel ne passe par le processeur sur le chemin d'affichage ; la relecture (motif et numéro de chaque image) ne
sert qu'à la vérification et se coupe avec `--no-verify`.

## Commandes

Prérequis : Mac Apple Silicon, Rust stable.

```
cargo build --release
B=target/release/utsushi-spike-m2
$B gen media/h264-720p30.m2v --frames 120                 # vidéo de test (encodeur VideoToolbox du système)
$B check media/h264-720p30.m2v                            # décodage dans le processus, contrôle CPU (référence)
$B play media/h264-720p30.m2v --check-confinement         # fils confiné, affichage Metal, contrôle du confinement
./scenarios.sh                                            # les 29 essais du rapport
./profil.sh                                               # necessite de chaque regle du profil Seatbelt
./mesures.sh                                              # debits et service de decodage d'Apple
```

Options de `play` : `--no-sandbox`, `--pool N` (surfaces en vol, de 2 à 16, défaut 4), `--cpu` (conversion CPU au lieu
de Metal), `--no-verify`, `--check-confinement`, `--probe-lookup`, `--try-write`, `--pause-at N`, `--fault KIND`
(`size`, `planes`, `format`, `lie-format`, `planar`, `huge`, `stride`, `alloc`, `overlap-planes`, `not-surface`,
`flood`, `reannounce`, `sequence`, `rewrite`), `--hold`, `--then-normal`, `--intruder`, `--late-intruder`,
`--overlap-at N --overlap-mode reference|witness|split`, `--profile SBPL`. `profile` affiche le profil compilé.

Les vidéos sont **générées** à partir d'un motif synthétique (`src/pattern.rs`) ; `media/` n'est pas suivi par git.
Le format `.m2v` du spike (paramètres SPS/PPS puis échantillons AVCC, `src/codec.rs`) évite tout démultiplexeur : le
démultiplexage MP4/MOV est l'objet de M.5.

## Isolation du `unsafe`

Appels VideoToolbox, CoreMedia et CoreVideo (`src/codec.rs`), IOSurface (`src/surface.rs`), Metal et wgpu-hal
(`src/gpu.rs`), Mach et `posix_spawn` (`src/mach.rs`, `src/parent.rs`), `sandbox_init` (`src/sandbox.rs`). Chaque bloc
porte un commentaire `SAFETY`.
