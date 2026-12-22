# Fragments de changelog

Chaque PR ajoute son entrée dans un petit fichier Markdown, au lieu de modifier `CHANGELOG.md` : deux branches qui ajoutent chacune un fragment ne créent pas de conflit.

## Où et comment

Sous-dossier de la catégorie, correspondant à la rubrique de `CHANGELOG.md` :

- `changelog/securite/` : « Sécurité » ;
- `changelog/corrige/` : « Corrigé » ;
- `changelog/ajoute/` : « Ajouté » ;
- `changelog/modifie/` : « Modifié » ;
- `changelog/code-tests-cadrage/` : « Code, tests et cadrage ».

Nom du fichier : `<sujet>.md` ou `<numéro-PR>-<sujet>.md`, en minuscules ASCII avec des tirets (par exemple `avi-opendml.md` ou `123-lecture-avancee.md`). Conseil : reprendre le nom de la branche sans son préfixe (pour `feat/avi-opendml`, `avi-opendml.md`), car le numéro de PR n'est connu qu'après le premier push et l'ajouter après coup relance la CI. Un fichier par PR ; plusieurs fragments d'une même catégorie sont insérés par ordre de nom.

Contenu : encodage UTF-8, une entrée Markdown commençant par `- `. Les sous-puces indentées (`  - ...`) sont permises ; aucun titre Markdown (`#`). Un fragment vide, mal nommé, hors catégorie ou avec un titre fait échouer le rassemblement sans rien modifier.

## Rassemblement

Au moment de la version : `powershell -NoProfile -File scripts/assembler-changelog.ps1` (ou `pwsh -NoProfile -File scripts/assembler-changelog.ps1`). Le script insère les fragments dans la section « Non publié » de `CHANGELOG.md`, dans un ordre stable, conserve les entrées déjà présentes dans cette section (y compris celles ajoutées directement à `CHANGELOG.md`), puis retire les fragments utilisés. Sans fragment, `CHANGELOG.md` n'est pas touché.

Essai : `powershell -NoProfile -ExecutionPolicy Bypass -File scripts/tests/assembler-changelog.essai.ps1` (ou `pwsh -NoProfile -File scripts/tests/assembler-changelog.essai.ps1`).
