# Spike M.1 (macOS) : confinement des fils (Seatbelt, App Sandbox, XPC)

Code **jetable** du sous-lot M.1 du [portage macOS](../../docs/LOT-MACOS.md) : mesure, pas du produit. Verdict, écarts et
limites dans [RAPPORT.md](RAPPORT.md).

## Ce que ça fait

```
essai ... (principal)          reaper (faucheur)                  child (fils)
  demande un fils     ----->     posix_spawn, env vide,     -->     sandbox_init(profil) en tout debut,
  attend READY                   fd 0 et 2 vers /dev/null,          READY, attend le fichier,
  prouve : vivant, enfant,       limite memoire noyau,              aucune execution permise,
  confine, bon profil            ne recolte que sur demande,        lance ses sondes
  envoie le fichier              tue tout a la mort du principal
```

## Commandes

Prérequis : Mac Apple Silicon, Rust stable, outils en ligne de commande Xcode (`clang`, `codesign`) pour la
comparaison.

```
cargo build --release
B=target/release/utsushi-spike-m1
$B essai droits            # CM3, CM4, CM5 sur les trois rôles, plus témoin non confiné
$B essai cm26              # non confiné, mauvais profil, mort avant le constat : tué, rien transmis
$B essai cm6               # profil refusé : fils arrêté avant READY
$B essai cm7               # principal tué pendant une attente : fils obstinés et faucheur terminés
$B essai cm8               # limite mémoire noyau de 32 Mio, pic lu par le noyau, témoin sans limite
$B essai cm8-depassement   # allocations concurrentes : dépassement du pic noyau (target/cm8-depassement.csv)
$B essai cm9               # un fils ne peut ni signaler, ni inspecter, ni lire le stockage d'un autre
$B essai reexec            # un fils ne peut pas se relancer pour perdre sa limite mémoire
$B essai media             # VideoToolbox, IOSurface, AudioToolbox, mémoire partagée par rôle
$B essai lancement         # coût du lancement jusqu'à la preuve du confinement
$B profile decode          # profil Seatbelt d'un rôle (analyze, decode, audio)
./scenarios.sh             # tous les essais, plus profil.sh
./profil.sh                # nécessité de chaque règle, variantes plus étroites insuffisantes
./comparaison/comparaison.sh   # App Sandbox et XPC, avec preuve extérieure (observations)
$B sonde <nom>             # sondes brutes de la première étape (check, rlimit, footprint, jetsam, lateral, orphan)
```

`comparaison.sh` crée deux conteneurs vides dans `~/Library/Containers` (`fr.utsushi.spike-m1.appsandbox` et
`fr.utsushi.spike-m1.xpctest`). Les essais créent un dossier temporaire dans `~/Library/Caches`, retiré à la fin.

## Fichiers

| Fichier | Rôle |
|---|---|
| `src/supervisor.rs` | principal : demande un fils, attend `READY`, exige la preuve, envoie le fichier, lit le rapport |
| `src/reaper.rs` | faucheur : lance les fils avec la limite mémoire, ne les récolte que sur demande (statut et pic gardés), les tue tous quand le principal meurt |
| `src/child.rs` | fils : confinement en tout début, puis sondes de droits et fautes injectées |
| `src/sandbox.rs` | profils par rôle, `sandbox_init`, preuve du confinement liée au processus et au rôle |
| `src/os.rs` | `posix_spawn` avec limite mémoire, passage de descripteurs, état et pic d'un fils sans le récolter |
| `src/media.rs` | VideoToolbox, IOSurface, AudioToolbox, mémoire partagée |
| `src/sondes.rs` | sondes brutes de la première étape, gardées comme preuve |
| `mesures/` | séries brutes du dépassement mémoire (CM8), sur lesquelles reposent les chiffres du rapport |
| `comparaison/` | sondes C pour App Sandbox (avec lanceur qui prouve le confinement) et XPC |
