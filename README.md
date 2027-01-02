<p align="center">
  <img src="assets/logo/utsushi.svg" alt="Logo Utsushi" width="140" height="140">
</p>

<h1 align="center">Utsushi</h1>

<p align="center">
  <b>映し</b> &middot; Lecteur vidéo en Rust, sobre, <b>confiné et sans réseau</b> (Windows)
</p>

<p align="center">
  <a href="https://github.com/GabrielFotoPoto/utsushi/actions/workflows/ci.yml"><img src="https://github.com/GabrielFotoPoto/utsushi/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/GabrielFotoPoto/utsushi/releases/latest"><img src="https://img.shields.io/github/v/release/GabrielFotoPoto/utsushi?color=903fa6&label=version" alt="Dernière version"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-GPL--3.0--or--later-2a4796" alt="Licence GPL v3"></a>
  <img src="https://img.shields.io/badge/plateforme-Windows%20x64%20%C2%B7%20Rust-903fa6" alt="Plateforme Windows x64 Rust">
</p>

<p align="center">
  <a href="https://github.com/GabrielFotoPoto/utsushi/releases/latest">Télécharger</a> &middot;
  <a href="#utiliser-utsushi">Utiliser</a> &middot;
  <a href="#documentation">Documentation</a> &middot;
  <a href="CHANGELOG.md">Journal des changements</a> &middot;
  <a href="SECURITY.md">Sécurité</a>
</p>

---

**Utsushi** (映し, « projeter ») est un lecteur vidéo libre écrit en Rust, conçu pour rester simple, léger, pilotable au clavier et strict sur la sécurité comme sur la vie privée. L'analyse des fichiers, le décodage vidéo et le décodage audio tournent dans des **processus confinés** (AppContainer sous Windows, Seatbelt sur macOS), **sans aucun socket réseau** ni télémétrie.

> **Statut** : en développement (pré-version `v0.7.0-rc.1`, dernière version finale `v0.6.0`, pour Windows 64 bits et macOS Apple Silicon, **non signée** ; voir les [versions GitHub](https://github.com/GabrielFotoPoto/utsushi/releases), les notices [Windows](docs/PREVERSION-WINDOWS.md) et [macOS](docs/PREVERSION-MACOS.md) pour SmartScreen et Gatekeeper, les empreintes `SHA256SUMS` et les limites connues). Windows 11 est testé ; Windows 10 n'est pas testé ; macOS 27 est testé, macOS 15 (minimum annoncé) ne l'est pas, et les sous-titres n'y sont pas encore affichés ; Linux est en préparation. L'ergonomie privilégie les bases utiles à tous (tout au clavier, contrastes lisibles, français et anglais) sans démarche de conformité RGAA ni test avec lecteur d'écran.

## Fonctionnalités

La dernière version publiée figure dans les [versions GitHub](https://github.com/GabrielFotoPoto/utsushi/releases) et dans le [CHANGELOG](CHANGELOG.md), qui détaille chaque mise à jour.

**Lecture vidéo et audio**
- **Vidéo** : MP4 en H.264 (8 bits), AVI en H.264 (8 bits) et MPEG-4 Part 2 (Xvid/DivX : `XVID`, `DIVX`, `DX50`, `MP4V`, `FMP4`, progressif sans QPel ni GMC) avec son MP3 ou AAC (brut ou ADTS), MKV et MOV en H.264 (8 bits) et HEVC (8 bits et Main 10 4:2:0 SDR BT.709 en P010 via l'extension HEVC Microsoft), rendu GPU `wgpu` et horloge audio maître.
- **Audio** : PCM, FLAC, Vorbis, MP3 (`symphonia`, Rust), AC-3 et E-AC-3 (Dolby Digital / Digital Plus dans MKV et MP4 via `oxideav-ac3`, Rust pur), et AAC-LC (mono, stéréo et 5.1 via Windows Media Foundation). Les flux 5.1 et 7.1 sont ramenés en stéréo par downmix ITU-R BS.775 ; les formats non pris en charge (Opus, ALAC, AAC 7.1, 3/4/5/7 canaux, AV1, VP9...) affichent un message explicite, jamais de silence trompeur.
- **Sous-titres** : SRT, WebVTT et ASS/SSA en fichier externe ou en piste MKV, et tx3g (`mov_text`) en piste MP4. Ils sont affichés en texte simple, sans les couleurs, positions, polices ni effets du fichier. Les sous-titres en image (PGS, VobSub) ne sont pas encore affichés, et les pistes MKV compressées (zlib) sont refusées.
- **Contrôles de lecture** : vitesse de 0,25x à 4x (le son suit de 0,5x à 2x sans changer de hauteur et est coupé en dehors), « Aller à un temps », image par image, boucles A-B, action de fin, volume mémorisé (jamais le muet), plein écran avec barre dédiée, vue minimale, instance unique (`--new-window` pour ouvrir une seconde fenêtre).
- **Liste de lecture par dossier** : ouvrir un dossier charge les vidéos prises en charge dans l'ordre naturel dans un panneau latéral (en mémoire uniquement, rien n'est enregistré sur le disque).

**Confinement et vie privée**
- **Quatre processus isolés** : processus principal (`utsushi.exe`) + trois processus fils confinés en Windows AppContainer (`utsushi-analyze-child.exe`, `utsushi-decode.exe`, `utsushi-audio.exe`), supervisés par job object et bornés en mémoire, **sans aucun accès réseau**.
- **Données locales minimales** : tout reste dans `%LOCALAPPDATA%\Utsushi\`, sans création tant qu'il n'y a rien à écrire. Reprise de lecture stockée sous empreinte HMAC du chemin (365 jours), 10 fichiers récents au plus, **mode privé**, **dossiers exclus**, effacement confirmé depuis les préférences et script de nettoyage complet `Nettoyer-Utsushi.ps1`.
- **Aucune trace Windows superflue** : le dialogue d'ouverture n'alimente jamais les « Documents récents » de Windows ; aucun chemin ni donnée personnelle dans les erreurs ou les journaux.

**Interface et distribution**
- **Thèmes et langues** : charte « Sumi Prune » en sombre, clair ou contraste élevé ; français et anglais commutables à chaud ; menu contextuel (`Clic droit`, `Menu`, `Maj+F10`) et pilotage complet au clavier.
- **Installation sans droits administrateur** : installateur Inno Setup par utilisateur (`utsushi-<version>-windows-x64-setup.exe`) ou archive zip portable (`utsushi-<version>-windows-x64.zip`), accompagnés de `SHA256SUMS` et d'attestations de provenance GitHub.

## Documentation

| Pour... | Lire |
|---|---|
| **installer**, vérifier `SHA256SUMS`, gérer SmartScreen, le confinement et les codecs | [Notice Windows](docs/PREVERSION-WINDOWS.md) |
| comprendre le **cadrage**, les choix techniques et les alternatives écartées | [Cadrage](docs/CADRAGE.md) |
| consulter le **modèle de menace**, les frontières de confiance et les mesures | [Modèle de menace](docs/MODELE-MENACE.md), [Sécurité](SECURITY.md) |
| vérifier ce qui est stocké localement et comment tout effacer | [Données locales](docs/DONNEES-LOCALES.md) |
| voir tous les **raccourcis**, thèmes, états et détails de l'interface | [Interface](docs/INTERFACE.md), [Instance unique](docs/INSTANCE-UNIQUE.md) |
| consulter la comparaison fonctionnelle avec MPC-HC | [Comparaison avec MPC-HC](docs/COMPARAISON-MPC-HC.md) |
| connaître l'architecture technique (IPC, décodage, rendu, portage macOS) | [IPC](docs/IPC.md), [Décodage](docs/DECODAGE.md), [Rendu](docs/RENDU.md), [Portage macOS](docs/LOT-MACOS.md) |
| suivre la méthode de travail et l'historique des versions | [Méthode](docs/METHODE.md), [Journal des changements](CHANGELOG.md) |

## Utiliser Utsushi

Les versions Windows sont livrées sous deux formes non signées : l'installateur Inno Setup `utsushi-<version>-windows-x64-setup.exe` (installation par utilisateur sans droits administrateur, raccourci, entrée de désinstallation et associations proposées dans « Ouvrir avec ») et l'archive zip portable `utsushi-<version>-windows-x64.zip`. Les deux contiennent les mêmes quatre exécutables et `Nettoyer-Utsushi.ps1` ; `SHA256SUMS` est publié à côté avec les empreintes du zip, de l'installateur et des quatre exe. Vérifiez l'empreinte SHA-256 de chaque fichier téléchargé avec `SHA256SUMS` ; si elle diffère, ne lancez pas le fichier et signalez-le selon `SECURITY.md`. Voir [docs/PREVERSION-WINDOWS.md](docs/PREVERSION-WINDOWS.md) pour la vérification SHA-256, l'avertissement SmartScreen, l'installation, la désinstallation et l'autorisation du dossier ; on peut aussi construire depuis les sources (voir [Développement](#développement)), puis lancer `utsushi.exe`.

Les captures de cette page proviennent de l'exécutable construit depuis `main`, avec une vidéo de synthèse (mires de couleur) et des noms fictifs (`DEMO-`) : aucun fichier ni dossier personnel n'y figure.

```text
utsushi.exe [--fullscreen] [--new-window] [--] [fichier.mp4 | dossier]
```

`--fullscreen` ouvre en plein écran (il l'emporte sur le réglage des préférences) ; `--new-window` démarre une instance indépendante ; `--` signale que ce qui suit est un chemin. Une ligne invalide affiche l'usage et sort avec le code 2, sans ouvrir de fenêtre. Sans argument, la fenêtre s'ouvre vide ; on ouvre un fichier avec « Ouvrir » (`Ctrl+O`), un dossier avec `Ctrl+Maj+O` ou le menu contextuel, ou en glissant une cible dans la fenêtre (non vérifié, voir plus bas).

### La fenêtre

| Fenêtre vide | Avec des fichiers récents |
|---|---|
| ![Fenêtre vide : Aucun fichier ouvert, bouton Ouvrir un fichier](docs/captures/lecteur-vide.png) | ![Écran vide avec la liste des fichiers récents](docs/captures/lecteur-recents.png) |

L'écran vide rappelle les formats lus (MP4 en H.264 ; AVI en H.264 et Xvid/DivX ; MKV et MOV en H.264 et HEVC) et propose « Ouvrir un fichier » ou « Ouvrir un dossier ». Les fichiers récents (4 visibles, 10 au plus ; nom du fichier sans son dossier, et date d'ouverture) sont des boutons ; « Effacer la liste » demande confirmation. Un fichier n'entre dans la liste qu'à sa première image : un fichier en échec n'y entre pas.

![Lecture d'une vidéo, barre de commandes sous l'image](docs/captures/lecteur-lecture.png)

La barre de commandes est fixe sous la vidéo :

![Barre de commandes : temps, position, Ouvrir, Pause, Préférences, Plein écran](docs/captures/lecteur-barre.png)

De gauche à droite : le temps écoulé, la position (un curseur), la durée (en cliquant dessus ou avec `Ctrl+Maj+T`, le temps restant « -mm:ss », jamais enregistré), puis « Ouvrir », « Lecture » ou « Pause », « Préférences », « Plein écran » et « Liste » (quand un dossier est ouvert). Le texte du dessous dit l'état. Un clic sur l'image met en pause puis reprend, un double clic passe en plein écran, la molette règle le volume de 5 % par cran (l'OSD affiche la valeur), `Maj+molette` ou la molette horizontale avance ou recule de 5 s par cran.

### Liste de lecture par dossier et menu contextuel

| Liste de lecture par dossier | Menu contextuel |
|---|---|
| ![Panneau latéral de liste de lecture d'un dossier vidéo fictif](docs/captures/lecteur-liste-lecture.png) | ![Menu contextuel : Ouvrir un fichier, Ouvrir un dossier, Afficher la liste de lecture](docs/captures/lecteur-menu-contextuel.png) |

- **Liste de lecture** (`Ctrl+Maj+O` pour ouvrir un dossier, `Ctrl+Maj+P` ou bouton « Liste » pour afficher/replier le panneau) : charge les vidéos prises en charge du dossier dans l'ordre naturel (sans récursion, liens symboliques et chemins réseau UNC refusés), compte les fichiers ignorés, repère l'épisode en cours et saute un fichier illisible (jusqu'à 5 échecs consécutifs). La liste reste en mémoire uniquement : rien n'est écrit sur le disque.
- **À propos** (Windows, dernière ligne du menu contextuel ou bas des Préférences) : version, licences, lien du dépôt à ouvrir ou copier et engagement « Utsushi ne se connecte pas au réseau et n'envoie aucune télémétrie. Il n'ouvre une page web que si vous cliquez sur « Ouvrir dans le navigateur ». ».
- **Menu contextuel** (`Clic droit`, touche `Menu` ou `Maj+F10`) : propose « Ouvrir un fichier... », « Ouvrir un dossier... » et « Afficher la liste de lecture » (barré avec sa raison quand aucun dossier n'est ouvert), navigable au clavier (`Haut`, `Bas`, `Début`, `Fin`, `Entrée`, `Échap`).
- **Taille de la fenêtre** (Windows) : au menu contextuel, « Taille de la fenêtre » propose 25, 50, 100 (taille d'origine), 150 et 200 % de la vidéo, comme `Alt+1` à `Alt+5`. « adapté à l'écran » signale une taille trop grande pour l'écran : la fenêtre est réduite pour y tenir et la vidéo le dit, avec le pourcentage obtenu. Une taille plus petite que la fenêtre minimale est barrée avec sa raison. Rien n'est mémorisé.
- **Passer le début des vidéos d'un dossier** (Windows) : pendant une vidéo, placez-vous après le générique puis choisissez au menu contextuel « Début des vidéos du dossier », « Commencer les vidéos de ce dossier ici (0:42) » (de 0:01 à 5:00), ou « Choisir le début... » pour saisir un temps (par exemple `2` ou `0:02`). Les autres vidéos du même dossier (pas des sous-dossiers) s'ouvrent alors à cet instant, avec un message ; la reprise l'emporte, et rien n'est passé s'il resterait moins de 30 s. La touche `Début` revient à 0:00. « Ne plus passer le début » l'annule.

### Plein écran

| L'image | La barre |
|---|---|
| ![Plein écran : la vidéo occupe tout l'écran](docs/captures/lecteur-plein-ecran.png) | ![Barre du plein écran : Pause, temps, position, Quitter le plein écran](docs/captures/lecteur-barre-plein-ecran.png) |

La barre du plein écran est une seconde fenêtre, au bas de l'écran : les deux captures sont donc prises séparément. Elle apparaît quand la souris bouge ou qu'on appuie sur une touche, et se masque après 3 s, sauf si un de ses boutons a le focus clavier. `Tab` y donne le focus ; `Échap` (ou « Quitter le plein écran ») revient à la fenêtre. Le curseur de la souris est masqué après 3 s d'immobilité.

### Erreurs

![Erreur lisible : Format non pris en charge](docs/captures/lecteur-erreur.png)

Un fichier absent, refusé, d'un autre format (WebM, WMV, AV1), abîmé, un GPU ou un décodeur qui lâche, un délai dépassé : le lecteur affiche un titre et une explication lisibles (jamais le chemin du fichier) et reste utilisable. « Ouvrir un autre fichier » rouvre le dialogue, « Fermer » (ou `Échap`) ferme le message. Quand l'erreur vient d'une action sur une vidéo déjà ouverte (dossier illisible, emplacement impossible à ouvrir), elle s'affiche par-dessus la vidéo, en pause, et `Échap` ramène à l'image.

### Raccourcis clavier

Tout se fait au clavier ; `M` (muet) est la seule lettre seule liée (les autres raccourcis utilisent un modificateur pour ne pas déclencher d'action par erreur). `Tab` et `Maj+Tab` parcourent les boutons dans l'ordre de lecture ; la zone vidéo n'est jamais un arrêt de focus.

| Touche | Action |
|---|---|
| `Ctrl+O` | ouvrir un fichier |
| `Ctrl+Maj+O` | ouvrir un dossier comme liste de lecture |
| `Ctrl+Maj+P` | afficher ou replier la liste de lecture |
| `Ctrl+Maj+C` | ouvrir ou fermer la liste des chapitres (quand le fichier en contient) |
| `Ctrl+S` / `Cmd+S` | enregistrer une capture d'image en PNG (sans sous-titres ni interface) |
| `Ctrl+C` / `Cmd+C` | copier l'image actuelle dans le presse-papiers (hors champ texte) |
| `Clic droit`, `Menu`, `Maj+F10` | menu contextuel |
| `Ctrl+Maj+E` | égaliseur 5 bandes (Windows) : préréglages et réglage par bande (`Haut` / `Bas`, `Page`, `Suppr`), la lecture continue |
| `Espace`, clic sur l'image | lecture ou pause |
| `Gauche`, `Droite`, `Maj+molette`, molette horizontale | reculer, avancer de 5 s |
| Molette (verticale), `↑` / `↓`, `Ctrl+Haut` / `Ctrl+Bas` | volume +5 % ou -5 % par cran (0 à 100 %, mémorisé après un court délai ou à la fermeture). `↑` / `↓` seuls laissent les flèches au menu, à la liste de lecture ou à un champ qui a le focus ; `Ctrl+Haut` / `Ctrl+Bas` restent liés. |
| `M` | muet : coupe le son (OSD « Muet ») ou rétablit le volume d'avant ; le muet n'est jamais conservé d'un lancement à l'autre |
| `Maj+Gauche`, `Maj+Droite` | reculer, avancer de 30 s |
| `Ctrl+Maj+Gauche`, `Ctrl+Maj+Droite` | reculer, avancer de 5 min |
| `Début`, `Fin` | début, fin de la vidéo |
| `Ctrl+Maj+Haut` / `Ctrl+Maj+Bas` | vitesse vidéo suivante ou précédente, de 0,25x à 4x (ou bouton Vitesse) |
| `Ctrl+Maj+Entrée` | retour à 1x (chaque ouverture de fichier rétablit aussi 1x) |
| `Ctrl+T` | « Aller à un temps » (`mm:ss` ou `h:mm:ss`, `Entrée` valide, `Échap` annule) ; la lecture continue |
| `Ctrl+Maj+T` | durée ou temps restant |
| `Ctrl+Page suiv.`, `Ctrl+Page préc.` | fichier suivant, précédent du même dossier (ordre naturel : 2, 3, 10 ; sans boucle) |
| `Ctrl+E` | ouvrir l'emplacement : l'Explorateur montre le fichier |
| `Ctrl+W` | fermer le fichier sans quitter le lecteur |
| `F11`, `Alt+Entrée`, double clic | plein écran |
| `Alt+1` à `Alt+5` (Windows) | fenêtre à 25, 50, 100, 150 ou 200 % de la vidéo, en pixels réels |
| `Ctrl+virgule` | préférences |
| `Ctrl+Maj+A` | « toujours au-dessus des autres fenêtres » |
| `Ctrl+Maj+V` | vue minimale : la vidéo seule, sans barre ni ligne d'état (`Échap` pour en sortir) |
| `Échap` | ferme le contexte actif (menu, « Aller à un temps », préférences, liste, erreur, plein écran, vue minimale) |

Ce tableau rassemble les raccourcis principaux ; la référence complète (y compris image par image, boucles A-B, action de fin, indicateur de débit et contextes) se trouve dans [docs/INTERFACE.md](docs/INTERFACE.md#une-action-un-chemin-c39). La vue minimale garde la barre de titre de Windows ; une erreur y reste affichée avec un bouton pour la quitter.

### Préférences

`Ctrl+virgule` ou le bouton « Préférences » ouvre un panneau à la place de l'image : la lecture est mise en pause, le plein écran est quitté ; `Échap` ou « Fermer les préférences » le referme. Chaque choix s'applique tout de suite.

| Français | English |
|---|---|
| ![Panneau des préférences en français](docs/captures/lecteur-preferences.png) | ![Preferences panel in English](docs/captures/lecteur-preferences-en.png) |

**Sous-titres** : une section en bas du panneau règle le style des sous-titres texte, avec un aperçu en direct sur une image claire et une image sombre : taille (3 à 10 % de la hauteur de l'image, donc proportionnelle à la fenêtre et au plein écran), couleur du texte, fond (aucun, semi-transparent, opaque) et sa couleur, position (haut ou bas), marge (0 à 30 %) et « Respecter le style du fichier » (sous-titres ASS). Le contraste est mesuré contre le pire fond possible et signalé s'il manque (moins de 4,5 pour 1). Pour des sous-titres en image, taille, couleurs et fond ne s'appliquent pas (le panneau le dit). **Retenir mon choix de sous-titres** (coché par défaut, Windows) : la piste choisie dans le menu, ou « Désactivés », est retenue et la piste de la même langue s'affiche seule au fichier suivant ; case décochée, la **langue préférée** ne fait que proposer une piste. Tout se règle au clavier (Tab, Espace, Entrée) ; en mode privé, rien n'est enregistré.

![Section Sous-titres du panneau des préférences : aperçu, taille, couleurs, fond, position, marge, langue préférée](docs/captures/lecteur-preferences-sous-titres.png)

- **Langue** : langue du système (français, sinon anglais), Français ou English. Le changement est immédiat, sans relancer ; le nom de chaque langue s'écrit dans cette langue.
- **Thème** : sombre ou clair (« Sumi Prune » : papier, encre et indigo), ou contraste élevé (bordures pleines, texte plus grand, focus épais). Le thème s'applique aussi à la barre du plein écran.
- **Matrice de couleur** : automatique (d'après la taille de l'image, quand le fichier n'indique rien), BT.601 ou BT.709. Elle s'applique à l'image affichée et aux suivantes.
- **Vie privée** : reprise de la lecture, liste des fichiers récents, mode privé, « Effacer l'historique... » et « Réinitialiser les réglages... » (chacun demande confirmation), et **dossiers exclus** (les fichiers de ces dossiers ne laissent aucune trace). En mode privé ou dans un dossier exclu, la barre de titre garde « Utsushi » : le nom du fichier n'apparaît ni dans la barre des tâches ni dans Alt+Tab.
- **Fenêtre** : « toujours au-dessus » et « ouvrir en plein écran au démarrage ». La position et la taille de la fenêtre sont retenues ; le zoom ne l'est pas.

| Sombre | Clair | Contraste élevé |
|---|---|---|
| ![Thème sombre](docs/captures/lecteur-lecture.png) | ![Thème clair](docs/captures/lecteur-theme-clair.png) | ![Thème contraste élevé](docs/captures/lecteur-theme-contraste-eleve.png) |

### Langues

Français et anglais, tous les textes traduits (erreurs, états, panneau, messages). Au démarrage : le réglage enregistré, sinon la langue d'affichage de Windows (français si c'est le français, anglais pour toute autre langue). Dans les deux langues, la barre de titre affiche « Utsushi - nom du fichier » pendant la lecture (nom seul, sans chemin) et reste « Utsushi » sans fichier, en mode privé ou dans un dossier exclu ; la barre du plein écran reste « Utsushi ».

### Données locales

Tout reste dans `%LOCALAPPDATA%\Utsushi\` : aucun envoi réseau. Rien n'est créé tant qu'il n'y a rien à écrire.

![Message de première utilisation](docs/captures/lecteur-premiere-utilisation.png)

À la première utilisation, un message le dit et propose « Préférences » ou « Compris ». Ce qui est gardé : les réglages (langue, thème, matrice, options, volume 0 à 100 %, le muet n'est pas gardé, style des sous-titres, langue préférée et dernier choix de sous-titres) et la position et la taille de la fenêtre ; la **reprise de lecture** (la position, sous une empreinte HMAC du chemin : ni chemin ni nom en clair, 365 jours) ; les **10 derniers fichiers** (chemin complet : c'est la seule trace en clair) ; un journal de fautes borné, sans chemin.

![Lecture reprise à 00:11](docs/captures/lecteur-reprise.png)

À la réouverture d'un fichier, la lecture reprend là où elle s'était arrêtée (si c'est à 5 s au moins du début et de la fin) et une note le dit. Pour ne rien garder : décocher la reprise ou les récents (cela **efface** leurs données), activer le **mode privé** (aucune écriture, pour la session), exclure un dossier, « Effacer l'historique... », « Réinitialiser les réglages... », ou supprimer le dossier `Utsushi`. La liste « Documents récents » de Windows n'est jamais alimentée par le dialogue d'ouverture d'Utsushi. Le début retenu par dossier suit les mêmes règles : seule une empreinte du dossier et un nombre de secondes sont écrits ; en mode privé, dans un dossier exclu ou reprise décochée, il ne vaut que jusqu'à la fermeture. « Effacer l'historique... » et « Réinitialiser les réglages... » l'effacent aussi. Détail, bornes et limites : [docs/DONNEES-LOCALES.md](docs/DONNEES-LOCALES.md).

### Nettoyer toutes les données

Pour effacer aussi les profils AppContainer et les clés HKCU restantes, le zip portable et le dossier d'installation contiennent `Nettoyer-Utsushi.ps1` ; à la fin de la désinstallation, une case **décochée par défaut** propose de le lancer. Il lit le dossier local par le dossier connu Windows (pas par la variable `LOCALAPPDATA`), affiche d'abord la liste complète des cibles existantes (les douze fichiers possédés dans `%LOCALAPPDATA%\Utsushi`, les trois profils `utsushi.analyze`, `utsushi.decode` et `utsushi.audio`, et les seules clés/valeurs `Utsushi.Media.*`, `OpenWithProgids`, `RegisteredApplications` et `Capabilities` qui lui appartiennent), puis demande de taper `o` pour confirmer ; il revalide ensuite les cibles et les liens avant toute suppression. Sans confirmation, rien n'est retiré.

Les fichiers et le dossier de données vide partent à la Corbeille quand elle est disponible sur le volume ; sinon le script dit que la suppression sera **définitive** et demande de taper `SUPPRIMER`, toute autre réponse annulant sans rien retirer. Un fichier étranger dans le dossier de données est signalé et conservé ; les clés partagées `.ext` et `UserChoice` ne sont jamais modifiées. Sans droits administrateur, sans réseau et sans journal. Le script n'étant pas signé, la commande passe `-ExecutionPolicy Bypass` pour ce seul processus :

```powershell
# Voir les cibles sans rien supprimer
powershell -NoProfile -ExecutionPolicy Bypass -File .\Nettoyer-Utsushi.ps1 -WhatIf

# Lancer le nettoyage (avec confirmation interactive)
powershell -NoProfile -ExecutionPolicy Bypass -File .\Nettoyer-Utsushi.ps1
```

### Ce qui n'est pas vérifié

Les captures viennent d'une exécution réelle sur un seul poste (Windows 11 en français, affichage à 100 %), prises par lecture de la fenêtre du processus et pilotées par des messages envoyés à ses seules fenêtres, pas par frappe réelle. Non vérifié : Windows 10, le glisser-déposer d'un fichier, `Maj+Tab` et les raccourcis avec `Ctrl` sur l'exécutable réel et un vrai clavier, le curseur masqué en plein écran, la boîte « Aller à un temps » et la vue minimale (pas de capture), plusieurs écrans, une échelle d'affichage autre que 100 %, l'interface en anglais d'un Windows en anglais, un poste Windows 11 vierge sans Visual Studio, et les lecteurs d'écran (non prioritaire). La vidéo des captures est de synthèse : fluidité et consommation ne se jugent pas dessus.

## Développement

Espace de travail Cargo (`Cargo.toml`, crates dans `crates/`, édition 2024, Rust 1.95 au moins) ; les spikes de `spikes/` et le fuzzing guidé de `fuzz/` ont leur propre espace de travail et ne font pas partie du socle livré.

| Crate | Rôle |
|---|---|
| `utsushi-ipc` | contrats IPC versionnés, bornes, classification H.264/HEVC et règle de lisibilité audio |
| `utsushi-process` | lancement, confinement AppContainer, job object, réparation ciblée des droits et supervision des fils |
| `utsushi-analyze` | processus d'analyse confiné `utsushi-analyze-child` : sonde bornée, démultiplexage, analyse SRT et boucle IPC |
| `utsushi-media` | processus de décodage vidéo confiné `utsushi-decode` (Media Foundation, NV12 et P010) |
| `utsushi-audio` | processus de décodage audio confiné `utsushi-audio` (Symphonia, MFT AAC, `oxideav-ac3`, downmix BS.775) |
| `utsushi-render` | rendu GPU `wgpu` (DX12 sous Windows, Metal sur macOS), synchronisation sur horloge audio maître, surface dédiée |
| `utsushi-ui` | interface Slint, table d'actions, ligne de commande, thèmes Sumi Prune, traductions `@tr`/`.po` FR et EN, clavier |
| `utsushi-app` | processus principal `utsushi.exe` : moteur de lecture, fenêtres, dialogue d'ouverture, liste de lecture, instance unique |
| `utsushi-store` | préférences versionnées, clé locale, reprise de lecture HMAC, fichiers récents, journal borné ([documentation](docs/DONNEES-LOCALES.md)) |
| `utsushi-fuzz` | harnais de fuzzing court en CI (non livré) |

- **Lancer depuis les sources** : `cargo build --workspace`, puis `cargo run -p utsushi-app -- [--fullscreen] [--new-window] [--] [fichier.mp4]` (les trois processus fils sont cherchés à côté de `utsushi.exe`).
- **Instance unique** ([docs/INSTANCE-UNIQUE.md](docs/INSTANCE-UNIQUE.md)) : lancer `utsushi.exe fichier.mp4` alors qu'un lecteur est ouvert l'ouvre dans ce lecteur, puis se ferme ; `--new-window` démarre une instance indépendante.
- **Contrôles locaux et CI** : `scripts/verify.ps1` (format, clippy `-D warnings`, tests, tests GPU et de bout en bout sur le vrai exécutable, contrôle des sockets et consommation, `cargo deny` si installé) ; la CI (`.github/workflows/ci.yml`) rejoue les contrôles sous Windows, `cargo deny` sous Linux, ainsi que les essais de l'installeur, du script de nettoyage et de la chaîne de release (`scripts/tests/release.essai.ps1`, opt-in local avec `UTSUSHI_ESSAI_INSTALLEUR=1`). Sur un clone neuf ou un worktree Windows, les tests de bout en bout sur `utsushi.exe` exigent l'ACE AppContainer `*S-1-15-2-1:(OI)(CI)RX` sur `target\debug` et `target\release` (`icacls target\debug /grant *S-1-15-2-1:(OI)(CI)RX` et `icacls target\release /grant *S-1-15-2-1:(OI)(CI)RX`, sans jamais toucher à `target\tmp`). Politique des dépendances : `deny.toml`. Les tests qui exigent un GPU restent locaux.
- **Portage macOS** : Sur macOS (portage, [LOT-MACOS](docs/LOT-MACOS.md)) : `scripts/verify.sh` passe tous les essais, construit `target/macos/Utsushi.app` et l'essaie ; le job `macos` de la CI, sans GPU, s'arrête aux essais portables et au paquet. Première pré-version macOS : `v0.3.0-rc.4`. Politique des dépendances : `deny.toml`. Les tests qui exigent un GPU restent locaux.

## Identité visuelle

Direction « Sumi Prune » : papier, encre, indigo, et un logo violet prune `#903fa6`.

- **Logo** : [`assets/logo/utsushi.svg`](assets/logo/utsushi.svg), sept traits papier (`#f6f0e4`) en triangle de lecture sur une tuile prune. Aplats seulement, aucun texte ni police.
- **Icône de `utsushi.exe` et de l'installeur** : [`assets/icone/utsushi.ico`](assets/icone/utsushi.ico), six tailles (16, 20, 24, 32, 48, 256), régénérée par `scripts/icone.ps1` (aucune dépendance) et intégrée à l'exécutable par `crates/utsushi-app/build.rs` ainsi qu'à l'installeur Inno Setup.
- **Aperçu de partage GitHub** : [`assets/logo/utsushi-social.png`](assets/logo/utsushi-social.png) (1280 x 640 px, à téléverser dans *Settings > General > Social preview*).
- **Thèmes** : `crates/utsushi-ui/themes/sombre.toml` et `clair.toml` (dix couleurs et cinq tailles, contrastes testés, voir [docs/INTERFACE.md](docs/INTERFACE.md)). Le violet n'est pas un jeton de thème : l'interface reste en indigo, le violet est celui du logo.
- **Police** : pas de police embarquée (le rendu garde celle du système).

## Contributions IA

![Claude](https://img.shields.io/badge/Claude-orange) ![Gemini](https://img.shields.io/badge/Gemini-blue) ![ChatGPT / Codex](https://img.shields.io/badge/ChatGPT%20%2F%20Codex-green) ![Qwen](https://img.shields.io/badge/Qwen-purple) ![DeepSeek](https://img.shields.io/badge/DeepSeek-blueviolet)

**Utsushi est conçu et dirigé par son auteur.** Conception, architecture, cadrage de chaque lot et de ses critères, choix de sécurité et de vie privée, arbitrages, validation et fusion sont des décisions humaines. L'intelligence artificielle aide à développer, mais le plus important est ce que l'auteur a en tête : c'est lui qui décide de ce qui est construit et pourquoi.

L'auteur pilote pour cela plusieurs modèles, comme une équipe outillée où chacun a un rôle :

| Famille de modèles | Rôle dans le projet |
|---|---|
| **Claude** (Anthropic : Opus, Sonnet, Fable) | développement, tests, documentation, relecture croisée |
| **Gemini** (Google) | avis de conception et propositions (cadrage, traductions, fonctionnalités audio, partage GPU), relectures croisées et second avis sur le cadrage et le modèle de menace, pré-version Windows (PR n° 182), présentation GitHub |
| **ChatGPT / Codex** | relectures de code, revues de sécurité et second avis (ChatGPT/Sol) ; relectures du portage macOS (Codex, sous-lot M.0 fusionné, PR n° 172) |
| **Qwen** (Alibaba) | relecture (revue de la PR n° 119, Qween-4-Max) |
| **IA-Locale** (bot local, Qwen 4 35B-A3B Code) | semences de fuzzing du protocole IPC v7 (`SubtitleCues`, drapeaux `TrackInfo`) |
| **DeepSeek** (4.1 Flash) | documentation (badges de la section Contributions IA, PR n° 187), diagnostic et correctif du saut audio MKV |

Tout est relu, et les fusions se font sous le contrôle de l'auteur. Chaque commit porte une ligne `Co-authored-by:` par IA qui y a contribué, avec le nom exact du modèle ; les adresses sont en liste fermée (Claude `noreply@anthropic.com`, Codex `noreply@openai.com`, Qwen Code `qwen-coder@alibabacloud.com`) ; toute autre IA utilise `<modele>@ia.invalid`, jamais une adresse `users.noreply.github.com`, inventée sur un vrai domaine ou privée. L'auteur du commit reste l'auteur humain. Les commits antérieurs à cette règle peuvent ne pas porter toutes ces mentions.

## Licence

Ce projet est distribué sous licence **GNU General Public License v3.0 ou ultérieure (`GPL-3.0-or-later`)** (voir [LICENSE](LICENSE) ; le binaire distribué inclut Slint sous `GPL-3.0-only`, voir [docs/PREVERSION-WINDOWS.md](docs/PREVERSION-WINDOWS.md)).

Copyright (C) 2026 Gabriel Chollet.

Ce programme est un logiciel libre : vous pouvez le redistribuer et/ou le modifier selon les termes de la GPLv3. Il est distribué dans l'espoir qu'il sera utile, mais SANS AUCUNE GARANTIE.

### Logo et nom

Le **code** d'Utsushi est distribué sous GPL-3.0-or-later. Le **logo Utsushi** (`assets/logo/`, `assets/icone/`) et le **nom « Utsushi »** (映し compris) ne sont **pas** couverts par cette licence : © 2026 Gabriel Chollet, tous droits réservés. Vous pouvez les utiliser, **sans modification**, pour désigner ce projet (lien, article, présentation, installation et utilisation du logiciel tel quel). Toute version modifiée ou dérivée doit utiliser un autre nom et un autre logo. Détail : [assets/logo/LICENCE.md](assets/logo/LICENCE.md).
