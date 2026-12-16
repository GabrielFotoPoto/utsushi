# Mesures des droits de confinement (lot pré-version Windows, sous-lot V1)

Date : 2026-12-16. Poste : Windows 11 Professionnel 10.0.26200 (français), un seul poste, session utilisateur standard. Outil : `scripts/mesure-droits-confinement.ps1` (lecture seule, aucun droit modifié ; essai : `scripts/tests/mesure-droits-confinement.Tests.ps1`, dossiers fabriqués `ZZ-TEST`). Contexte : `docs/LOT-PREVERSION-WINDOWS.md` section 4.

## Ce qui est mesuré

Pour chaque dossier : existe-t-il une entrée de contrôle d'accès **autorisant** lecture et exécution à `S-1-15-2-1` (« TOUS LES PACKAGES D'APPLICATION ») **héritable par les fichiers**, sans entrée **refusant** ? C'est la condition que le lancement des fils confinés exige pour le SID `ALL APPLICATION PACKAGES` (`crates/utsushi-process/src/appcontainer.rs:120-160`) ; l'autre voie (droit pour le SID du profil du fils) n'est pas mesurée ici.

## Résultats

| Dossier | Droit pour `S-1-15-2-1` |
|---|---|
| `%USERPROFILE%\Downloads` (Téléchargements) | **absent** |
| `%USERPROFILE%\Desktop`, `Documents` | **absent** |
| `%LOCALAPPDATA%`, `%LOCALAPPDATA%\Programs` | **absent** |
| `%TEMP%` | **absent** |
| `%USERPROFILE%\Downloads\ZZ-TEST-zip` (zip extrait par `Expand-Archive`) | **absent** (hérite du parent) |
| `C:\Program Files`, `C:\Program Files (x86)` | **présent** (lecture et exécution, héritable) |
| `C:\` (racine) | absent |

**Conclusion** : l'hypothèse du cadrage est **confirmée sur ce poste**. Un zip extrait dans Téléchargements, Bureau, Documents ou `%LOCALAPPDATA%` n'a pas le droit, donc les fils confinés ne démarreront pas (message `SandboxFolderUnreadable`) tant que la réparation « Autoriser ce dossier » (sous-lot V2) n'est pas faite. `Program Files` l'a d'office. Aucun dossier utilisateur usuel n'est lisible d'office : l'option « dossier cible imposé sous `%LOCALAPPDATA%` » du cadrage est donc **écartée** par la mesure.

## Limites et non fait

- **Un seul poste** (Windows 11 Professionnel français) ; Windows 10, éditions Famille, comptes d'entreprise (stratégies de groupe) et dossiers synchronisés (OneDrive) ne sont pas mesurés : à refaire par script sur d'autres postes (le script est fait pour cela).
- Mesure par lecture des droits, **pas par un vrai lancement** d'un fils dans l'AppContainer : l'accord entre cette lecture et `Player::launch` n'est pas prouvé ici (les tests `crates/*/tests/confinement.rs` couvrent le contrôle du produit).
- **Non mesurés** (aucun binaire de livraison construit dans ce clone, `dumpbin` absent) : DLL requises par les quatre exe (runtime Visual C++), Windows minimal, effet de la marque d'origine (Mark of the Web) d'un zip téléchargé. Ils restent à faire avant la pré-version (V5).
- Le propriétaire d'un dossier peut-il y ajouter lui-même le droit sans élévation ? **Non mesuré** (aucune modification de droits dans ce sous-lot) : à prouver en V2.
