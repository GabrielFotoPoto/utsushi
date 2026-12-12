# Utsushi

**Utsushi** (映し, « projeter ») est un projet de lecteur vidéo écrit en Rust, pour Windows, macOS et Linux.

> **Statut : lot 1 en cours.** `utsushi.exe fichier.mp4` lit une vidéo MP4 H.264 sans son (sous-lot 1.7) ; le clavier (ordre de focus) et les langues (français et anglais, à chaud) sont en place (sous-lot 1.8) ; la reprise de lecture, les fichiers récents et les préférences (panneau, langue, thèmes, matrice de couleur, mode privé) sont branchés (sous-lot 1.9) ; l'audio n'est pas fait.

## Objectifs

Les objectifs, dans les mots de l'utilisateur :

> « Un player simple à utiliser, peu de consommation en ressources, une ergonomie très accessible et le max de sécurité et de respect des données à caractère personnel. Usage perso et pro, licence open source. S'il faut recréer un moteur de A à Z, c'est aussi l'opportunité. »

Précision du 2026-12-11 : « Pour Utsushi la priorité c'est pas l'accessibilité RGAA ». Pas de conformité RGAA ni de test avec un lecteur d'écran ; restent les bases utiles à tous (tout au clavier, contrastes lisibles, textes traduits).

## Documentation

- [Cadrage](docs/CADRAGE.md) : besoins exprimés, piste technique, alternatives écartées, décisions ouvertes.
- [Comparaison avec MPC-HC](docs/COMPARAISON-MPC-HC.md) : fonctions retenues par lot et écartées (inspiration seulement). [Texte par-dessus la vidéo](docs/SUPERPOSITION.md) : note de conception.
- [Données locales](docs/DONNEES-LOCALES.md) : préférences, reprise de lecture, fichiers récents, effacement, cinq questions de vie privée.
- [Modèle de menace](docs/MODELE-MENACE.md) : actifs, entrées non fiables, frontières de confiance, mesures.
- [Méthode de travail](docs/METHODE.md) : comment le projet est conduit.
- [Journal des changements](CHANGELOG.md).
- [Politique de sécurité](SECURITY.md) : comment signaler une vulnérabilité en privé.

## Développement

Espace de travail Cargo (`Cargo.toml`, crates dans `crates/`, édition 2024, Rust 1.95 au moins) ; les spikes de `spikes/` ont chacun leur propre espace de travail et ne font pas partie du socle.

| Crate | Rôle (sous-lot) |
|---|---|
| `utsushi-ipc` | contrats IPC versionnés (1.2) |
| `utsushi-media` | processus de décodage, Media Foundation (1.4) |
| `utsushi-analyze` | processus d'analyse sans droits : sonde bornée et boucle IPC (1.5), binaire livré `utsushi-analyze-child` |
| `utsushi-render` | rendu wgpu, surface dédiée (1.6) |
| `utsushi-ui` | interface Slint, table d'actions, ligne de commande, thèmes, anti-veille (1.7) ; langues `@tr` et `.po` fr et en, clavier (1.8) |
| `utsushi-app` | processus principal `utsushi.exe` : moteur de lecture, fenêtres, dialogue d'ouverture (1.7) |
| `utsushi-store` | préférences versionnées, clé locale, reprise de lecture, fichiers récents, journal borné (1.9, partie stockage ; [documentation](docs/DONNEES-LOCALES.md)) |

Contrôles : `scripts/verify.ps1` (format, clippy `-D warnings`, tests, construction, `cargo deny` si installé) ; la CI (`.github/workflows/ci.yml`) fait les mêmes sous Windows, plus `cargo deny` sous Linux. Politique des dépendances : `deny.toml`. Les tests qui exigent un GPU restent locaux.

Fenêtre du lecteur (sous-lot 1.7) : voir [docs/INTERFACE.md](docs/INTERFACE.md). `cargo run -p utsushi-app -- [--fullscreen] [--] [fichier.mp4]` après `cargo build --workspace` (les deux processus fils sont cherchés à côté de `utsushi.exe`). Lit un MP4 H.264 sans son. **Instance unique** (sous-lot 2.2, [docs/INSTANCE-UNIQUE.md](docs/INSTANCE-UNIQUE.md)) : lancer `utsushi.exe fichier.mp4` alors qu'un lecteur est ouvert l'ouvre dans ce lecteur, puis se ferme ; `--new-window` démarre une instance indépendante.

## Licence

Utsushi est distribué sous licence **GPL-3.0-or-later** (décision du 2026-12-10, voir le [cadrage](docs/CADRAGE.md)). Le texte officiel se trouve dans [LICENSE](LICENSE). Le dépôt reste privé jusqu'à la publication.
