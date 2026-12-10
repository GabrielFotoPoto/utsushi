# Modèle de menace d'Utsushi (première version)

Statut : première version courte, écrite avant tout code (2026-12-10). Elle sera revue à chaque lot qui touche une entrée non fiable ou une frontière de confiance. Les mesures décrites sont des **exigences de conception**, pas des fonctions déjà réalisées ni vérifiées.

## Actifs à protéger

| Actif | Pourquoi |
|---|---|
| Le poste et les fichiers de l'utilisateur | un lecteur vidéo ne doit pas permettre l'exécution de code ni la lecture de fichiers hors de ce qui est ouvert |
| La vie privée de l'utilisateur | noms de fichiers, historique de lecture, récents et reprise de lecture sont des données personnelles |
| La disponibilité du lecteur | un fichier piégé ne doit pas figer ni arrêter le lecteur |
| L'intégrité de la chaîne de livraison | dépendances, binaires publiés, mises à jour |

## Entrées non fiables

Toute donnée venant d'un fichier ou d'un dossier est considérée comme hostile.

- **Fichiers média** (MP4, MKV, flux audio et vidéo) : conteneurs et flux mal formés, tailles annoncées fausses, boucles, fichiers énormes.
- **Sous-titres** : SRT, WebVTT et surtout **ASS** (langage de style et de mise en page : polices, dessins vectoriels, balises imbriquées), externes ou intégrés.
- **Polices embarquées dans les fichiers MKV** : les analyseurs de polices sont une source connue de failles.
- **Thèmes** : fichiers de données fournis par des tiers.
- **Métadonnées** : titres, pistes, chapitres, étiquettes (chaînes longues, caractères de contrôle, injection dans les journaux ou l'interface).
- **Noms et chemins de fichiers** : caractères spéciaux, chemins réseau.

## Frontières de confiance

```
[Utilisateur] --> [Processus principal] --poignée en lecture seule, IPC borné--> [Processus média isolé] --> [Système : décodeurs, GPU]
```

- **Processus principal** : fenêtre, accessibilité, audio, préférences. Il est de confiance partielle : il ne lit jamais directement un fichier média, il l'ouvre et en transmet une poignée en lecture seule.
- **Processus média isolé** (moteur) : démultiplexage, analyseurs, décodeurs logiciels, Media Foundation ; AppContainer sous Windows, service XPC sandboxé sous macOS, Landlock et seccomp sous Linux. Il est considéré comme **compromettable** : tout ce qu'il renvoie est revalidé par le principal.
- **Nombre de processus** : deux au départ (principal ; média isolé) ou trois (analyse sans droits, décodage matériel, principal) : décision en attente de l'utilisateur (issue #16). Le contrat IPC est conçu pour trois dans les deux cas.
- **Système d'exploitation, pilotes graphiques, décodeurs système** : hors de notre contrôle ; on réduit leur exposition (voir mesures) mais on ne les considère pas comme dignes de confiance non plus.

## Menaces et mesures

| # | Menace | Mesure prévue |
|---|---|---|
| 1 | Un fichier média piégé exploite une faille d'un analyseur ou d'un décodeur et exécute du code | analyse et décodage dans le processus isolé sans droit réseau ni accès au système de fichiers, fichier transmis par poignée en lecture seule ; langages sûrs (Rust) pour les analyseurs ; fuzzing des analyseurs |
| 2 | Le processus isolé est compromis et attaque le principal par l'IPC | messages binaires à longueur préfixée et bornée, file bornée, types énumérés, aucune désérialisation de types arbitraires, tout revalidé côté principal, modèle d'erreur unique |
| 3 | Fichier de grande taille ou boucle qui épuise le processeur ou la mémoire | limites de taille, de profondeur et de durée dans le processus isolé ; le principal peut tuer le processus et le relancer |
| 4 | Sous-titre ASS ou police MKV malveillants | sous-ensemble d'ASS écrit en Rust ; analyse des sous-titres et des polices dans le processus isolé ; polices embarquées limitées en nombre et en taille, jamais installées dans le système |
| 5 | Un thème exécute du code ou lit des fichiers | thèmes en jetons typés TOML validés par un schéma ; aucun `.slint` ni script chargé dynamiquement ; tout fichier non déclaratif est refusé |
| 6 | Chargement d'un décodeur ou d'une DLL piégés (détournement de DLL) | `SetDefaultDllDirectories`, énumération explicite des transformations Media Foundation autorisées, aucun codec tiers chargé automatiquement |
| 7 | Fuite de données personnelles par le réseau, les journaux ou les récents | aucun réseau ni télémétrie par défaut (test : zéro socket) ; journaux sans chemin ni titre ; historique désactivable et effaçable ; mode privé |
| 8 | Divulgation par la perte ou le partage d'un contexte GPU (images de l'autre processus) | partage d'images limité à un adaptateur identique (LUID) et à des ressources créées par le principal ; recréation du rendu après perte du périphérique |
| 9 | Dépendance vulnérable ou compromise | `cargo deny` et audit des dépendances dès le premier jour, analyse statique (Clippy, CodeQL), workflows sécurisés, versions verrouillées (notamment wgpu avec Slint) |
| 10 | Binaire publié falsifié, mise à jour piégée | signature du code avant la version publique (SignPath pour l'open source ou signature équivalente à évaluer, issue #20) ; pas de mise à jour automatique ; vérification de mise à jour manuelle et opt-in, plus tard |
| 11 | Déni de service par un fichier (le lecteur plante entièrement) | seul le processus isolé s'arrête ; le principal reste vivant et affiche l'erreur (critère du lot 1) |

## Hors périmètre de cette version

- Un attaquant qui contrôle déjà le poste de l'utilisateur ou le noyau.
- Les failles des pilotes graphiques et des décodeurs système au-delà de la réduction d'exposition décrite.
- La protection des contenus (DRM) et le streaming : non prévus (voir CADRAGE.md).

## Non vérifié

- Le fonctionnement de Media Foundation et de Direct3D dans un AppContainer hors paquet MSIX.
- Le partage d'images entre processus par poignée GPU via `wgpu-hal`, et son isolation réelle.
- Le comportement de VideoToolbox sous le sandbox de macOS.
- L'efficacité du fuzzing prévu : aucun analyseur n'existe encore.

## Revue

Réviser ce document à chaque lot qui ajoute une entrée non fiable, un droit ou une frontière de processus. Une vulnérabilité signalée suit [SECURITY.md](../SECURITY.md).
