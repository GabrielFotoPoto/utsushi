# Lot fuzzing guide dans un conteneur Docker dedie

Statut : **livre** (image Docker libFuzzer `fuzz/` et job `fuzz-guided` actifs dans `.github/workflows/fuzz.yml` ; cibles dans `crates/utsushi-fuzz/src/targets/` et `fuzz/fuzz_targets/`). Le texte ci-dessous conserve le cadrage initial a 4 cibles (2026-12-13).

## Intention

Completer le fuzzing aveugle existant (`crates/utsushi-fuzz`, execute sous Windows dans `.github/workflows/fuzz.yml`) par du **fuzzing guide par la couverture** (`cargo-fuzz` + `libfuzzer-sys`) execute dans un conteneur Docker Linux dedie, sans installer de chaine Rust nightly ni de dependances de fuzzing dans le workspace principal ni sur le poste Windows.

Les 4 cibles de `crates/utsushi-fuzz` sont reutilisees sans duplication de logique :
- `probe` : sonde MP4 (`utsushi-analyze`) ;
- `ipc` : trames et flux IPC (`utsushi-ipc`) ;
- `preferences` : fichier TOML de preferences (`utsushi-store::prefs`) ;
- `recent` : liste des fichiers recents (`utsushi-store::recent`).

## Hors perimetre

- Les crates d'interface et de rendu GPU (`utsushi-app`, `utsushi-ui`, `utsushi-render`, `utsushi-media`, `utsushi-process`), liees a Windows, Slint ou wgpu.
- L'ajout de nouvelles cibles de fuzzing (autres conteneurs ou codecs audio/video : prevus dans `docs/LOT-FORMATS.md`).
- La persistance automatique de corpus entre executions CI sur une branche ou un stockage externe.
- Tout changement de dependance dans le workspace principal (`Cargo.toml` racine et `Cargo.lock`).

## Criteres (GIVEN / WHEN / THEN)

- **CFZ1 (isolation du workspace)** : GIVEN le workspace principal (`Cargo.toml`) WHEN `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` et `cargo deny --manifest-path Cargo.toml --all-features check` sont executes THEN `fuzz/` est exclu du workspace et toutes les verifications passent sans nouvelle dependance dans `Cargo.lock`.
- **CFZ2 (image Docker securisee)** : GIVEN `fuzz/Dockerfile` WHEN l'image `utsushi-fuzz-guided` est construite THEN l'image de base Rust nightly est epinglee par digest SHA256, le processus du conteneur tourne sous un utilisateur non root (`uid != 0`), et aucun secret ni fichier `.env` n'est embarque.
- **CFZ3 (fuzzing guide des 4 cibles)** : GIVEN l'image `utsushi-fuzz-guided` construite WHEN le conteneur est lance avec `docker run --rm` sur les 4 cibles (`probe`, `ipc`, `preferences`, `recent`) pour une duree bornee THEN chaque cible s'execute avec libFuzzer (couverture activee), ne produit aucun plantage ni violation d'invariant, et ecrit son corpus dans le dossier de sortie monte.
- **CFZ4 (cas d'erreur : cible inconnue ou duree invalide)** : GIVEN l'image `utsushi-fuzz-guided` WHEN le conteneur est lance avec un nom de cible inconnu (ex. `inconnue`) ou une duree invalide (ex. `0` ou `abc`) THEN le script d'entree refuse l'execution immediatement avec un message clair et un code de sortie non nul (`2`), sans lancer `cargo-fuzz`.
- **CFZ5 (CI Linux)** : GIVEN le workflow `.github/workflows/fuzz.yml` WHEN le job Linux (`fuzz-guided`) s'execute sur `ubuntu-latest` THEN il utilise `permissions: contents: read`, des actions epinglees par SHA, construit la meme image Docker, lance les 4 cibles quelques minutes chacune et publie le corpus et les eventuels plantages en artefacts.

## Alternatives ecartees

- Installer Rust nightly et `cargo-fuzz` directement sur Windows : prise en charge incomplete des sanitisers libFuzzer sous MSVC et pollution de l'environnement de developpement.
- Integrer `fuzz/` dans le workspace Cargo principal : tirerait `libfuzzer-sys` dans `Cargo.lock` et `cargo deny check` du binaire livre.
- Dupliquer le code des 4 cibles dans `fuzz/` : risque de derive entre le fuzzing aveugle et le fuzzing guide ; les fonctions de controle de `crates/utsushi-fuzz/src/targets/` (`targets/mod.rs` et un fichier par format de sous-titres) sont donc reutilisees directement.
- Utiliser une balise flottante `rustlang/rust:nightly-slim` sans digest : construction non reproductible et risque de chaine d'approvisionnement.

## Securite et vie privee (RGPD)

- **Dependances ajoutees (uniquement dans `fuzz/`)** :
  - `cargo-fuzz` (`0.13.2`, licence `MIT OR Apache-2.0`, maintenu par `rust-fuzz`).
  - `libfuzzer-sys` (`0.4.13`, licence `(MIT OR Apache-2.0) AND NCSA`, maintenu par `rust-fuzz`).
- **Donnees** : uniquement des octets synthetiques generes par libFuzzer et des donnees fictives (`ZZ-TEST-*`), aucune donnee personnelle, aucun reseau pendant l'execution du fuzzer (`--network=none` possible au `docker run`).
- **Execution sans privileges** : conteneur en utilisateur non root (`fuzzer`, UID 10001).

## Guide d'execution locale (PC fixe Windows)

Depuis la racine du depot :

1. Construire l'image (nommee `utsushi-fuzz-*`) :

```powershell
docker build -f fuzz/Dockerfile -t utsushi-fuzz-guided .
```

2. Creer un dossier local pour recuperer le corpus et les eventuels plantages, puis lancer les 4 cibles (ex. 30 secondes par cible, sans reseau, conteneur supprime a la fin) :

```powershell
New-Item -ItemType Directory -Force -Path .\fuzz-out\corpus, .\fuzz-out\artifacts | Out-Null
docker run --rm --network=none -v "${PWD}\fuzz-out:/out" utsushi-fuzz-guided 30
```

3. Lancer une seule cible (parmi `probe`, `ipc`, `preferences`, `recent`), par exemple `probe` pendant 60 secondes :

```powershell
docker run --rm --network=none -v "${PWD}\fuzz-out:/out" utsushi-fuzz-guided 60 probe
```

Les corpus sont ecrits dans `.\fuzz-out\corpus\<cible>\` et les entrees fautives eventuelles dans `.\fuzz-out\artifacts\<cible>\`. Le conteneur est supprime automatiquement grace a `--rm`.
