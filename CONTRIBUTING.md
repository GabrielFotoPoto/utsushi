# Contribuer à Utsushi

Merci de votre intérêt. Le projet est publié sous GPL-3.0-or-later (voir `LICENSE`) et suit la méthode décrite dans [`docs/METHODE.md`](docs/METHODE.md). En participant, vous acceptez le [code de conduite](CODE_OF_CONDUCT.md).

Une faille de sécurité ne s'ouvre **pas** en issue : voir [`SECURITY.md`](SECURITY.md).

## Avant de commencer

- Pour toute évolution ou correction non triviale, ouvrez d'abord une issue (modèles « bug » et « idée ») : le périmètre de chaque lot est cadré dans `docs/` (par exemple `docs/LOT-2.md`).
- N'utilisez que des **données fictives** (fichiers, noms, chemins) dans les issues, les captures, les tests et les journaux : aucune donnée personnelle réelle.

## Proposer un changement

1. Une **branche par sujet**, nommée `type/sujet` (par exemple `fix/notification`, `docs/maj-readme`), créée depuis `main` à jour. `main` est protégée : pas de poussée directe.
2. Une **PR petite**, un seul sujet ; un correctif sans rapport est une PR séparée. Utilisez le modèle de PR : Intention, Hors périmètre, Critères, Vérifié, Non vérifié.
3. La PR est **fusionnée en squash**, une fois la CI verte (travaux `windows`, `macos` et `deny`, voir `.github/workflows/ci.yml`).
4. Ajoutez un **fragment de changelog** quand le changement se voit ou change un comportement : un petit fichier Markdown dans `changelog/<catégorie>/`, nommé `<sujet>.md` ou `<numéro-PR>-<sujet>.md` (conseil : nom de la branche sans son préfixe, par exemple `avi-opendml.md`), dont le contenu commence par `- `. Catégories et format : [`changelog/README.md`](changelog/README.md). Ne modifiez pas `CHANGELOG.md` pour cela : `scripts/assembler-changelog.ps1` rassemble les fragments dans la section « Non publié » au moment de la version ; une entrée déjà écrite directement dans `CHANGELOG.md` reste valide et est conservée.

## Contrôles à lancer avant de pousser

Ce sont ceux de la CI (`.github/workflows/ci.yml`), dans cet ordre :

```
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny --manifest-path Cargo.toml --all-features check
```

Sous Windows, `scripts/verify.ps1` les enchaîne et ajoute les tests qui exigent un GPU (marqués `#[ignore]`, le runner de la CI n'en a pas). `cargo-deny` s'installe avec `cargo install cargo-deny --locked`.

## Règles du dépôt

- **Aucune nouvelle dépendance sans accord** : proposez-la d'abord dans une issue (nom, licence, maintenance). `deny.toml` et le travail `deny` de la CI contrôlent les licences et les avis de sécurité.
- **Textes d'interface** : tout texte visible passe par `@tr` avec un contexte vide (`@tr("" => "Texte")`), dans `crates/utsushi-ui/ui/*.slint` (la plupart sont dans `texts.slint`) ; mettez à jour `crates/utsushi-ui/translations/fr/LC_MESSAGES/utsushi-ui.po` et `crates/utsushi-ui/translations/en/LC_MESSAGES/utsushi-ui.po` (le test `crates/utsushi-ui/tests/traductions.rs` échoue si une traduction manque).
- **Tests** : toute fonction nouvelle a ses tests, y compris un cas d'erreur ou de droits.
- **Vie privée** : n'ajoutez aucune donnée personnelle aux journaux, aux URL ni aux tests (voir `docs/DONNEES-LOCALES.md`).
