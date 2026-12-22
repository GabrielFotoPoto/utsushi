# Fragments de changelog

Chaque PR ajoute son entrée dans un petit fichier Markdown, au lieu de modifier `CHANGELOG.md` : deux branches qui ajoutent chacune un fragment ne créent pas de conflit.

## Où et comment

Sous-dossier de la catégorie, correspondant à la rubrique de `CHANGELOG.md` :

- `changelog/ajoute/` : « Ajouté » ;
- `changelog/corrige/` : « Corrigé » ;
- `changelog/code-tests-cadrage/` : « Code, tests et cadrage ».

Nom du fichier : `<numéro-PR>-<sujet>.md`, en minuscules ASCII avec des tirets (par exemple `123-lecture-avancee.md`). Un fichier par PR ; plusieurs fragments d'une même catégorie sont insérés par ordre de nom.

Contenu : encodage UTF-8, une entrée Markdown commençant par `- `. Les sous-puces indentées (`  - ...`) sont permises ; aucun titre Markdown (`#`). Un fragment vide, mal nommé, hors catégorie ou avec un titre fait échouer le rassemblement sans rien modifier.

## Rassemblement

Au moment de la version : `powershell -NoProfile -File scripts/assembler-changelog.ps1` (ou `pwsh -NoProfile -File scripts/assembler-changelog.ps1`). Le script insère les fragments dans la section « Non publié » de `CHANGELOG.md`, dans un ordre stable, conserve les entrées déjà présentes dans cette section (y compris celles ajoutées directement à `CHANGELOG.md`), puis retire les fragments utilisés. Sans fragment, `CHANGELOG.md` n'est pas touché.

Essai : `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/tests/assembler-changelog.essai.ps1` (ou `pwsh -NoProfile -File scripts/tests/assembler-changelog.essai.ps1`).
