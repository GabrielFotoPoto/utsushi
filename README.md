# Utsushi

![Logo Utsushi : sept traits clairs en triangle de lecture sur une tuile prune](assets/logo/utsushi.svg)

**Utsushi** (映し, « projeter ») est un projet de lecteur vidéo écrit en Rust, pour Windows, macOS et Linux.

> **Statut : en développement (pré-version Windows `v0.3.0-rc.1`, non signée).** Le lot 1 est terminé (recette et clôture du sous-lot 1.10 le 2026-12-13 : bilan, fait, non fait et non vérifié, dans [docs/LOT-1.md](docs/LOT-1.md), « Rapport de clôture du lot 1 ») : `utsushi.exe fichier.mp4` lit une vidéo avec son en quatre processus confinés (principal, analyse, décodage vidéo, décodage audio) **sans aucun socket réseau**. Windows 11 (64 bits) seulement pour l'instant (Windows 10 non testé ; macOS et Linux sont en préparation). Voir la [notice Windows](docs/PREVERSION-WINDOWS.md) (SmartScreen, empreintes SHA-256, confinement, codecs, limites connues), [Utiliser Utsushi](#utiliser-utsushi) et le [CHANGELOG](CHANGELOG.md).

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
- [Notice Windows](docs/PREVERSION-WINDOWS.md) : installateur et zip portable, vérification SHA-256, SmartScreen (binaire non signé), confinement, codecs et limites connues.

## Utiliser Utsushi

Les versions Windows sont livrées sous deux formes non signées : l'installateur Inno Setup `utsushi-<version>-windows-x64-setup.exe` (installation par utilisateur sans droits administrateur, raccourci, entrée de désinstallation et associations proposées dans « Ouvrir avec ») et l'archive zip portable `utsushi-<version>-windows-x64.zip`. Les deux contiennent les mêmes quatre exécutables et `Nettoyer-Utsushi.ps1` ; `SHA256SUMS` est publié à côté avec les empreintes du zip, de l'installateur et des quatre exe. Vérifiez l'empreinte SHA-256 de chaque fichier téléchargé avec `SHA256SUMS` ; si elle diffère, ne lancez pas le fichier et signalez-le selon `SECURITY.md`. Voir [docs/PREVERSION-WINDOWS.md](docs/PREVERSION-WINDOWS.md) pour la vérification SHA-256, l'avertissement SmartScreen, l'installation, la désinstallation et l'autorisation du dossier ; on peut aussi construire depuis les sources (voir [Développement](#développement)), puis lancer `utsushi.exe`. Les images de cette page sont des captures de l'exécutable construit depuis `main`, avec une vidéo de synthèse (mires de couleur) générée par le dépôt : aucun fichier ni dossier personnel n'y figure.

```
utsushi.exe [--fullscreen] [--new-window] [--] [fichier.mp4]
```

`--fullscreen` ouvre en plein écran (il l'emporte sur le réglage des préférences) ; `--new-window` démarre une instance indépendante ; `--` signale que ce qui suit est un nom de fichier. Une ligne invalide affiche l'usage et sort avec le code 2, sans ouvrir de fenêtre. Sans fichier, la fenêtre s'ouvre vide ; on ouvre un fichier avec « Ouvrir » (`Ctrl+O`) ou en le glissant dans la fenêtre (non vérifié, voir plus bas).

### La fenêtre

| Fenêtre vide | Avec des fichiers récents |
|---|---|
| ![Fenêtre vide : Aucun fichier ouvert, bouton Ouvrir un fichier](docs/captures/lecteur-vide.png) | ![Écran vide avec la liste des fichiers récents](docs/captures/lecteur-recents.png) |

L'écran vide dit les formats lus (MP4 et AVI en H.264, MKV et MOV en H.264 et HEVC) et propose « Ouvrir un fichier ». Les fichiers récents (4 visibles, 10 au plus ; nom du fichier sans son dossier, et date d'ouverture) sont des boutons ; « Effacer la liste » demande confirmation. Un fichier n'entre dans la liste qu'à sa première image : un fichier en échec n'y entre pas.

![Lecture d'une vidéo, barre de commandes sous l'image](docs/captures/lecteur-lecture.png)

La barre de commandes est fixe sous la vidéo :

![Barre de commandes : temps, position, Ouvrir, Pause, Préférences, Plein écran](docs/captures/lecteur-barre.png)

De gauche à droite : le temps écoulé, la position (un curseur), la durée (en cliquant dessus ou avec `Ctrl+Maj+T`, le temps restant « -mm:ss », jamais enregistré), puis « Ouvrir », « Lecture » ou « Pause », « Préférences » et « Plein écran ». Le texte du dessous dit l'état. Un clic sur l'image met en pause puis reprend, un double clic passe en plein écran, la molette règle le volume de 5 % par cran (l'OSD affiche la valeur), `Maj+molette` ou la molette horizontale avance ou recule de 5 s par cran.

### Plein écran

| L'image | La barre |
|---|---|
| ![Plein écran : la vidéo occupe tout l'écran](docs/captures/lecteur-plein-ecran.png) | ![Barre du plein écran : Pause, temps, position, Quitter le plein écran](docs/captures/lecteur-barre-plein-ecran.png) |

La barre du plein écran est une seconde fenêtre, au bas de l'écran : les deux captures sont donc prises séparément. Elle apparaît quand la souris bouge ou qu'on appuie sur une touche, et se masque après 3 s, sauf si un de ses boutons a le focus clavier. `Tab` y donne le focus ; `Échap` (ou « Quitter le plein écran ») revient à la fenêtre. Le curseur de la souris est masqué après 3 s d'immobilité.

### Erreurs

![Erreur lisible : Format non pris en charge](docs/captures/lecteur-erreur.png)

Un fichier absent, refusé, d'un autre format (WebM, DivX, AV1), abîmé, un GPU ou un décodeur qui lâche, un délai dépassé : le lecteur affiche un titre et une explication lisibles (jamais le chemin du fichier) et reste utilisable. « Ouvrir un autre fichier » rouvre le dialogue, « Fermer » (ou `Échap`) ferme le message. Quand l'erreur vient d'une action sur une vidéo déjà ouverte (dossier illisible, emplacement impossible à ouvrir), elle s'affiche par-dessus la vidéo, en pause, et `Échap` ramène à l'image.

### Raccourcis clavier

Tout se fait au clavier ; `M` (muet) est la seule lettre seule liée (les autres raccourcis utilisent un modificateur pour ne pas déclencher d'action par erreur). `Tab` et `Maj+Tab` parcourent les boutons dans l'ordre de lecture ; la zone vidéo n'est jamais un arrêt de focus.

| Touche | Action |
|---|---|
| `Ctrl+O` | ouvrir un fichier |
| `Espace`, clic sur l'image | lecture ou pause |
| `Gauche`, `Droite`, `Maj+molette`, molette horizontale | reculer, avancer de 5 s |
| Molette (verticale), `↑` / `↓`, `Ctrl+Haut` / `Ctrl+Bas` | volume +5 % ou -5 % par cran (0 à 100 %, l'OSD et la barre affichent la valeur ; le volume est conservé d'un lancement à l'autre, écrit après un court délai ou à la fermeture). `↑` / `↓` seuls laissent les flèches au menu, à une liste ou à un champ qui a le focus ; `Ctrl+Haut` / `Ctrl+Bas` restent liés. |
| `M` | muet : coupe le son (OSD « Muet ») ou rétablit le volume d'avant ; le muet n'est jamais conservé d'un lancement à l'autre, le volume mémorisé reste celui d'avant la coupure ; monter ou baisser le volume rétablit aussi le son |
| `Maj+Gauche`, `Maj+Droite` | reculer, avancer de 30 s |
| `Ctrl+Maj+Gauche`, `Ctrl+Maj+Droite` | reculer, avancer de 5 min |
| `Début`, `Fin` | début, fin de la vidéo |
| `Ctrl+Maj+Haut` / `Ctrl+Maj+Bas` | Vitesse vidéo suivante ou précédente, de 0,25x à 4x. Le bouton Vitesse donne accès aux neuf valeurs. |
| `Ctrl+Maj+Entrée` | Retour à 1x. Chaque ouverture de fichier rétablit aussi 1x. |
| `Ctrl+T` | « Aller à un temps » (`mm:ss` ou `h:mm:ss`, `Entrée` valide, `Échap` annule) ; la lecture continue |
| `Ctrl+Maj+T` | durée ou temps restant |
| `Ctrl+Page suiv.`, `Ctrl+Page préc.` | fichier suivant, précédent du même dossier (ordre naturel : 2, 3, 10 ; sans boucle) |
| `Ctrl+E` | ouvrir l'emplacement : l'Explorateur montre le fichier |
| `Ctrl+W` | fermer le fichier sans quitter le lecteur |
| `F11`, `Alt+Entrée`, double clic | plein écran |
| `Ctrl+virgule` | préférences |
| `Ctrl+Maj+A` | « toujours au-dessus des autres fenêtres » |
| `Ctrl+Maj+V` | vue minimale : la vidéo seule, sans barre ni ligne d'état (`Échap` pour en sortir) |
| `Échap` | ferme, dans l'ordre : la boîte « Aller à un temps », le panneau des préférences, l'erreur, le plein écran, la vue minimale |

Ce tableau rassemble les raccourcis principaux ; la référence complète (y compris image par image, boucles A-B, action de fin, indicateur de débit et contextes) se trouve dans [docs/INTERFACE.md](docs/INTERFACE.md#une-action-un-chemin-c39). La vue minimale garde la barre de titre de Windows ; une erreur y reste affichée avec un bouton pour la quitter.

### Préférences

`Ctrl+virgule` ou le bouton « Préférences » ouvre un panneau à la place de l'image : la lecture est mise en pause, le plein écran est quitté ; `Échap` ou « Fermer les préférences » le referme. Chaque choix s'applique tout de suite.

| Français | English |
|---|---|
| ![Panneau des préférences en français](docs/captures/lecteur-preferences.png) | ![Preferences panel in English](docs/captures/lecteur-preferences-en.png) |

**Sous-titres** : une section en bas du panneau règle le style des sous-titres texte, avec un aperçu en direct sur une image claire et une image sombre : taille (3 à 10 % de la hauteur de l'image, donc proportionnelle à la fenêtre et au plein écran), couleur du texte, fond (aucun, semi-transparent, opaque) et sa couleur, position (haut ou bas), marge (0 à 30 %) et « Respecter le style du fichier » (sous-titres ASS). Le contraste est mesuré contre le pire fond possible et signalé s'il manque (moins de 4,5 pour 1). Pour des sous-titres en image, taille, couleurs et fond ne s'appliquent pas (le panneau le dit). La **langue préférée** (aucune, français, anglais, japonais, allemand, espagnol, italien) ne fait que proposer une piste : un sous-titre n'est jamais affiché d'office. Tout se règle au clavier (Tab, Espace, Entrée) ; en mode privé, rien n'est enregistré.

![Section Sous-titres du panneau des préférences : aperçu, taille, couleurs, fond, position, marge, langue préférée](docs/captures/lecteur-preferences-sous-titres.png)

- **Langue** : langue du système (français, sinon anglais), Français ou English. Le changement est immédiat, sans relancer ; le nom de chaque langue s'écrit dans cette langue.
- **Thème** : sombre ou clair (« Sumi Prune » : papier, encre et indigo), ou contraste élevé (bordures pleines, texte plus grand, focus épais). Le thème s'applique aussi à la barre du plein écran.
- **Matrice de couleur** : automatique (d'après la taille de l'image, quand le fichier n'indique rien), BT.601 ou BT.709. Elle s'applique à l'image affichée et aux suivantes.
- **Vie privée** : reprise de la lecture, liste des fichiers récents, mode privé, « Effacer l'historique... » et « Réinitialiser les réglages... » (chacun demande confirmation), et **dossiers exclus** (les fichiers de ces dossiers ne laissent aucune trace).
- **Fenêtre** : « toujours au-dessus » et « ouvrir en plein écran au démarrage ». La position et la taille de la fenêtre sont retenues ; le zoom ne l'est pas.

| Sombre | Clair | Contraste élevé |
|---|---|---|
| ![Thème sombre](docs/captures/lecteur-lecture.png) | ![Thème clair](docs/captures/lecteur-theme-clair.png) | ![Thème contraste élevé](docs/captures/lecteur-theme-contraste-eleve.png) |

### Langues

Français et anglais, tous les textes traduits (erreurs, états, panneau, messages). Au démarrage : le réglage enregistré, sinon la langue d'affichage de Windows (français si c'est le français, anglais pour toute autre langue). La barre de titre reste « Utsushi » dans les deux langues.

### Données locales

Tout reste dans `%LOCALAPPDATA%\Utsushi\` : aucun envoi réseau. Rien n'est créé tant qu'il n'y a rien à écrire.

![Message de première utilisation](docs/captures/lecteur-premiere-utilisation.png)

À la première utilisation, un message le dit et propose « Préférences » ou « Compris ». Ce qui est gardé : les réglages (langue, thème, matrice, options, volume 0 à 100 %, le muet n'est pas gardé, style des sous-titres et langue préférée) et la position et la taille de la fenêtre ; la **reprise de lecture** (la position, sous une empreinte HMAC du chemin : ni chemin ni nom en clair, 365 jours) ; les **10 derniers fichiers** (chemin complet : c'est la seule trace en clair) ; un journal de fautes borné, sans chemin.

![Lecture reprise à 00:11](docs/captures/lecteur-reprise.png)

À la réouverture d'un fichier, la lecture reprend là où elle s'était arrêtée (si c'est à 5 s au moins du début et de la fin) et une note le dit. Pour ne rien garder : décocher la reprise ou les récents (cela **efface** leurs données), activer le **mode privé** (aucune écriture, pour la session), exclure un dossier, « Effacer l'historique... », « Réinitialiser les réglages... », ou supprimer le dossier `Utsushi`. La liste « Documents récents » de Windows n'est jamais alimentée par le dialogue d'ouverture d'Utsushi. Détail, bornes et limites : [docs/DONNEES-LOCALES.md](docs/DONNEES-LOCALES.md).

### Nettoyer toutes les données

Pour effacer aussi les profils AppContainer et les clés HKCU restantes, le zip portable et le dossier d'installation contiennent `Nettoyer-Utsushi.ps1` ; à la fin de la désinstallation, une case **décochée par défaut** propose de le lancer. Il lit le dossier local par le dossier connu Windows (pas par la variable `LOCALAPPDATA`), affiche d'abord la liste complète des cibles existantes (les douze fichiers possédés dans `%LOCALAPPDATA%\Utsushi`, les trois profils `utsushi.analyze`, `utsushi.decode` et `utsushi.audio`, et les seules clés/valeurs `Utsushi.Media.*`, `OpenWithProgids`, `RegisteredApplications` et `Capabilities` qui lui appartiennent), puis demande de taper `o` pour confirmer ; il revalide ensuite les cibles et les liens avant toute suppression. Sans confirmation, rien n'est retiré. Les fichiers et le dossier de données vide partent à la Corbeille quand elle est disponible sur le volume ; sinon le script dit que la suppression sera **définitive** et demande de taper `SUPPRIMER`, toute autre réponse annulant sans rien retirer. Un fichier étranger dans le dossier de données est signalé et conservé ; les clés partagées `.ext` et `UserChoice` ne sont jamais modifiées. Sans droits administrateur, sans réseau et sans journal. Le script n'étant pas signé, la commande passe `-ExecutionPolicy Bypass` pour ce seul processus : pour voir les cibles sans rien supprimer, `powershell -NoProfile -ExecutionPolicy Bypass -File .\Nettoyer-Utsushi.ps1 -WhatIf` ; pour lancer le nettoyage, la même commande sans `-WhatIf`.

### Ce qui n'est pas vérifié

Les captures viennent d'une exécution réelle sur un seul poste (Windows 11 en français, affichage à 100 %), prises par lecture de la fenêtre du processus et pilotées par des messages envoyés à ses seules fenêtres, pas par frappe réelle. Non vérifié : le glisser-déposer d'un fichier, `Maj+Tab` et les raccourcis avec `Ctrl` sur l'exécutable réel et un vrai clavier, le curseur masqué en plein écran, la boîte « Aller à un temps » et la vue minimale (pas de capture), plusieurs écrans, une échelle d'affichage autre que 100 %, l'interface en anglais d'un Windows en anglais, et les lecteurs d'écran (non prioritaire). La vidéo des captures est de synthèse : fluidité et consommation ne se jugent pas dessus (sous-lot 1.10).

## Développement

Espace de travail Cargo (`Cargo.toml`, crates dans `crates/`, édition 2024, Rust 1.95 au moins) ; les spikes de `spikes/` ont chacun leur propre espace de travail et ne font pas partie du socle.

| Crate | Rôle (sous-lot) |
|---|---|
| `utsushi-ipc` | contrats IPC versionnés (1.2) |
| `utsushi-process` | lancement, confinement AppContainer, job object et supervision des fils (1.3, D10) |
| `utsushi-media` | processus de décodage vidéo `utsushi-decode`, Media Foundation (1.4) |
| `utsushi-analyze` | processus d'analyse sans droits : sonde bornée et boucle IPC (1.5), binaire livré `utsushi-analyze-child` |
| `utsushi-audio` | processus de décodage audio confiné `utsushi-audio` (lot son) |
| `utsushi-render` | rendu wgpu, surface dédiée (1.6) |
| `utsushi-ui` | interface Slint, table d'actions, ligne de commande, thèmes, anti-veille (1.7) ; langues `@tr` et `.po` fr et en, clavier (1.8) |
| `utsushi-app` | processus principal `utsushi.exe` : moteur de lecture, fenêtres, dialogue d'ouverture (1.7) |
| `utsushi-store` | préférences versionnées, clé locale, reprise de lecture, fichiers récents, journal borné (1.9, partie stockage ; [documentation](docs/DONNEES-LOCALES.md)) |
| `utsushi-fuzz` | harnais de fuzzing court en CI (non livré) |

Contrôles : `scripts/verify.ps1` (format, clippy `-D warnings`, tests, tests GPU et de bout en bout sur le vrai exécutable, **recette du lot 1 en release** : lecture de 10 s, sockets des quatre processus, consommation C30 ; construction, `cargo deny` si installé) ; la CI (`.github/workflows/ci.yml`) fait les mêmes sous Windows, plus `cargo deny` sous Linux, et lance les essais de l'installeur, du script de nettoyage et de la chaîne de release (`scripts/tests/release.essai.ps1`, `UTSUSHI_ESSAI_INSTALLEUR=1` en local). Sur un clone neuf ou un worktree Windows, les tests de bout en bout sur `utsushi.exe` exigent l'ACE AppContainer `*S-1-15-2-1:(OI)(CI)RX` sur `target\debug` et `target\release` (`icacls target\debug /grant *S-1-15-2-1:(OI)(CI)RX` et `icacls target\release /grant *S-1-15-2-1:(OI)(CI)RX`, sans jamais toucher à `target\tmp`). Sur macOS (portage en cours, sous-lot M.0) : `scripts/verify.sh` et le job `macos` de la CI construisent l'espace de travail et passent les tests portables ; le lecteur lui-même reste Windows seulement. Politique des dépendances : `deny.toml`. Les tests qui exigent un GPU restent locaux.

Fenêtre du lecteur (sous-lot 1.7) : voir [docs/INTERFACE.md](docs/INTERFACE.md). `cargo run -p utsushi-app -- [--fullscreen] [--] [fichier.mp4]` après `cargo build --workspace` (les trois processus fils sont cherchés à côté de `utsushi.exe`). Lit MP4 et AVI (H.264), MKV et MOV (H.264, HEVC) avec le son. **Instance unique** (sous-lot 2.2, [docs/INSTANCE-UNIQUE.md](docs/INSTANCE-UNIQUE.md)) : lancer `utsushi.exe fichier.mp4` alors qu'un lecteur est ouvert l'ouvre dans ce lecteur, puis se ferme ; `--new-window` démarre une instance indépendante.

## Identité visuelle

Direction « Sumi Prune » (choisie par l'utilisateur le 2026-12-11) : papier, encre, indigo, et un logo violet prune `#903fa6`.

- **Logo** : [`assets/logo/utsushi.svg`](assets/logo/utsushi.svg), sept traits papier (`#f6f0e4`) en triangle de lecture sur une tuile prune. Aplats seulement, aucun texte ni police.
- **Icône de `utsushi.exe`** : [`assets/icone/utsushi.ico`](assets/icone/utsushi.ico), six tailles (16, 20, 24, 32, 48, 256), régénérée par `scripts/icone.ps1` (aucune dépendance) et intégrée à l'exécutable par `crates/utsushi-app/build.rs` (`rc.exe` du kit de développement Windows, déjà exigé par l'éditeur de liens MSVC) ; la fenêtre la reprend en barre de titre et en barre des tâches.
- **Thèmes** : `crates/utsushi-ui/themes/sombre.toml` et `clair.toml` (dix couleurs et cinq tailles, contrastes testés, voir [docs/INTERFACE.md](docs/INTERFACE.md)). Le violet n'est pas un jeton de thème : l'interface reste en indigo, le violet est celui du logo.
- **Police** : pas de police embarquée (le rendu garde celle du système).

## Contributions IA

![Claude](https://img.shields.io/badge/Claude-orange) ![Gemini](https://img.shields.io/badge/Gemini-blue) ![ChatGPT / Codex](https://img.shields.io/badge/ChatGPT%20%2F%20Codex-green) ![Qwen](https://img.shields.io/badge/Qwen-purple) ![DeepSeek](https://img.shields.io/badge/DeepSeek-blueviolet)

**Utsushi est conçu et dirigé par son auteur.** Conception, architecture, cadrage de chaque lot et de ses critères, choix de sécurité et de vie privée, arbitrages, validation et fusion sont des décisions humaines. L'intelligence artificielle aide à développer, mais le plus important est ce que l'auteur a en tête : c'est lui qui décide de ce qui est construit et pourquoi.

L'auteur pilote pour cela plusieurs modèles, comme une équipe outillée où chacun a un rôle :

| Famille de modèles | Rôle dans le projet |
|---|---|
| **Claude** (Anthropic : Opus, Sonnet, Fable) | développement, tests, documentation, relecture croisée |
| **Gemini** (Google) | avis de conception et propositions (cadrage, traductions, fonctionnalités audio, partage GPU), relectures croisées et second avis sur le cadrage et le modèle de menace, pré-version Windows (PR n° 182) |
| **ChatGPT / Codex** | relectures de code, revues de sécurité et second avis (ChatGPT/Sol) ; relectures du portage macOS (Codex, sous-lot M.0 fusionné, PR n° 172) |
| **Qwen** (Alibaba) | relecture (revue de la PR n° 119, Qween-4-Max) |
| **IA-Locale** (bot local, Qwen 4 35B-A3B Code) | semences de fuzzing du protocole IPC v7 (`SubtitleCues`, drapeaux `TrackInfo`) |
| **DeepSeek** (4.1 Flash) | documentation (badges de la section Contributions IA, PR n° 187), diagnostic et correctif du saut audio MKV |

Tout est relu, et les fusions se font sous le contrôle de l'auteur. Chaque commit porte une ligne `Co-authored-by:` par IA qui y a contribué, avec le nom exact du modèle ; les adresses sont en liste fermée (Claude `noreply@anthropic.com`, Codex `noreply@openai.com`, Qwen Code `qwen-coder@alibabacloud.com`) ; toute autre IA utilise `<modele>@ia.invalid`, jamais une adresse `users.noreply.github.com`, inventée sur un vrai domaine ou privée. L'auteur du commit reste l'auteur humain. Les commits antérieurs à cette règle peuvent ne pas porter toutes ces mentions.

## Licence

Utsushi est distribué sous licence **GPL-3.0-or-later** (décision du 2026-12-10, voir le [cadrage](docs/CADRAGE.md)). Le texte officiel se trouve dans [LICENSE](LICENSE). Le dépôt est public ; la première version publiée est `v0.1.0`.
