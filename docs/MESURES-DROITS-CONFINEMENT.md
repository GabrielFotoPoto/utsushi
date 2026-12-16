# Mesures des droits de confinement (lot pré-version Windows, sous-lot V1)

Date : 2026-12-16. Poste : Windows 11 Professionnel 10.0.26200 (français), un seul poste, session utilisateur standard. Outil : `scripts/mesure-droits-confinement.ps1` (lecture seule, aucun droit modifié, **aucun chemin écrit** : libellés fixes ou `dossier-N` ; essai autonome `scripts/tests/mesure-droits-confinement.essai.ps1` sur dossiers fabriqués `ZZ-TEST`, qui compare les droits avant et après).

**Ces résultats sont des indicateurs, pas un verdict de démarrage** : le produit contrôle les droits effectifs de **chaque exécutable** (`crates/utsushi-process/src/appcontainer.rs:183`, `launch.rs:362-374`) et accepte aussi le SID propre du profil du fils. Seul un essai du produit sur un dossier réel dit si le lecteur démarre (sous-lot V5). Contexte : `docs/LOT-PREVERSION-WINDOWS.md` section 4.

## Ce qui est mesuré (indicateur)

Pour chaque dossier : existe-t-il une entrée de contrôle d'accès **autorisant** lecture et exécution à `S-1-15-2-1` (« TOUS LES PACKAGES D'APPLICATION ») **héritable par les fichiers**, sans entrée **refusant** ? C'est la condition que le lancement des fils confinés exige pour le SID `ALL APPLICATION PACKAGES` (`crates/utsushi-process/src/appcontainer.rs:120-160`) ; l'autre voie (droit pour le SID du profil du fils) n'est pas mesurée ici.

## Résultats

| Libellé (dossier) | Droit pour `S-1-15-2-1` (indicateur) |
|---|---|
| `Telechargements` | **absent** |
| `Bureau`, `Documents` | **absent** |
| `LocalAppData`, `LocalAppData-Programs` | **absent** |
| `Temp` | **absent** |
| zip extrait par `Expand-Archive` sous Téléchargements | **absent** (hérite du parent) |
| `ProgramFiles`, `Program Files (x86)` | **présent** (lecture et exécution, héritable) |
| `C:\` (racine) | absent |

**Lecture** : l'hypothèse du cadrage est **cohérente avec l'indicateur sur ce poste** (elle n'est pas prouvée par un lancement réel). Un zip extrait dans Téléchargements, Bureau, Documents ou `%LOCALAPPDATA%` n'a pas le droit, donc les fils confinés risquent de ne pas démarrer (message `SandboxFolderUnreadable`) tant que la réparation « Autoriser ce dossier » (sous-lot V2) n'est pas faite. `Program Files` l'a d'office. Aucun dossier utilisateur usuel ne porte le droit d'office : l'option « dossier cible imposé sous `%LOCALAPPDATA%` » du cadrage est donc **écartée à titre provisoire** (à confirmer par l'essai du produit).

## Limites et non fait

- **Un seul poste** (Windows 11 Professionnel français) ; Windows 10, éditions Famille, comptes d'entreprise (stratégies de groupe) et dossiers synchronisés (OneDrive) ne sont pas mesurés : à refaire par script sur d'autres postes (le script est fait pour cela).
- Mesure par lecture des droits **du dossier**, **pas par un vrai lancement** d'un fils dans l'AppContainer, et sans lire les droits de chaque exe ni le SID du profil : l'accord avec `Player::launch` n'est pas prouvé (les tests `crates/*/tests/confinement.rs` couvrent le contrôle du produit).
- **Non mesurés** (aucun binaire de livraison construit dans ce clone, `dumpbin` absent) : DLL requises par les quatre exe (runtime Visual C++), Windows minimal, effet de la marque d'origine (Mark of the Web) d'un zip téléchargé. Ils restent à faire avant la pré-version (V5).
- Le propriétaire d'un dossier peut-il y ajouter lui-même le droit sans élévation ? **Non mesuré** (aucune modification de droits dans ce sous-lot) : à prouver en V2.
