# Spike M.1 (macOS) : confinement des fils (Seatbelt, App Sandbox, XPC)

Code **jetable** du sous-lot M.1 du [portage macOS](../../docs/LOT-MACOS.md) : mesure, pas du produit. Verdict, écarts et
limites dans [RAPPORT.md](RAPPORT.md).

## Ce que ça fait

```
essai ... (principal)          reaper (faucheur)            launch (lanceur)              child (fils)
  demande un fils     ----->     posix_spawn, env vide,       sandbox_init(profil),  -->   READY, attend la preuve,
  attend READY                   fd 0 à 3 seulement,          exec en gardant la           reçoit le fichier,
  sandbox_check(pid)             tue tout à la mort           limite mémoire               lance ses sondes
  envoie le fichier              du principal
```

## Commandes

Prérequis : Mac Apple Silicon, Rust stable, outils en ligne de commande Xcode (`clang`, `codesign`) pour la
comparaison.

```
cargo build --release
B=target/release/utsushi-spike-m1
$B essai droits            # CM3, CM4, CM5 sur les trois rôles, plus témoin non confiné
$B essai cm26              # fils non confiné : constaté par le système, tué, rien transmis
$B essai cm6               # profil refusé : le code du fils ne tourne jamais
$B essai cm7               # principal tué : fils obstiné et faucheur terminés
$B essai cm8               # limite mémoire noyau de 32 Mio
$B essai cm8-depassement   # allocations concurrentes : dépassement mesuré avant l'arrêt
$B essai cm9               # un fils ne peut ni signaler ni inspecter un autre fils
$B essai media             # VideoToolbox, IOSurface, AudioToolbox, mémoire partagée par rôle
$B essai lancement         # coût du lancement jusqu'à la preuve du confinement
$B profile decode          # profil Seatbelt d'un rôle (analyze, decode, audio)
./scenarios.sh             # tous les essais, plus profil.sh
./profil.sh                # nécessité de chaque règle des profils
./comparaison/comparaison.sh   # App Sandbox et XPC (observations)
$B sonde <nom>             # sondes brutes de la première étape (check, rlimit, footprint, jetsam, lateral, orphan)
```

`comparaison.sh` crée deux conteneurs vides dans `~/Library/Containers` (`fr.utsushi.spike-m1.appsandbox` et
`fr.utsushi.spike-m1.xpctest`).

## Fichiers

| Fichier | Rôle |
|---|---|
| `src/supervisor.rs` | principal : demande un fils, attend `READY`, exige la preuve, envoie le fichier, lit le rapport |
| `src/reaper.rs` | faucheur : lance les fils, les tue tous quand le principal meurt |
| `src/child.rs` | lanceur (confinement puis exec) et fils (sondes de droits, fautes injectées) |
| `src/sandbox.rs` | profils par rôle, `sandbox_init`, `sandbox_check` |
| `src/os.rs` | `posix_spawn` (limite mémoire, `SETEXEC`), passage de descripteurs |
| `src/media.rs` | VideoToolbox, IOSurface, AudioToolbox, mémoire partagée |
| `src/sondes.rs` | sondes brutes de la première étape, gardées comme preuve |
| `comparaison/` | sondes C pour App Sandbox et XPC |
