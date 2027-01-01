# Fenêtre du lecteur (sous-lots 1.7 et 1.8)

Code : `crates/utsushi-ui` (ce qui se décide sans fenêtre, plus les vues Slint) et `crates/utsushi-app` (moteur de lecture, fenêtres Win32, dialogue, `utsushi.exe`). Issue #46 (1.7) et #47 (1.8 : clavier et langues), [lot 1](LOT-1.md), d'après la [maquette validée](maquette/lecteur.html) du 2026-12-11. Moteur logiciel de Slint pour toute l'interface (D1, mesure C37). Captures de documentation : [`captures/`](captures/), prises sur l'exécutable construit depuis `main` avec une vidéo de synthèse (aucune donnée personnelle) ; elles illustrent le [README](../README.md#utiliser-utsushi).

## Qui tient quoi

| Pièce | Rôle | Testé sans écran |
|---|---|---|
| `actions` | **seul** endroit qui connaît une touche ou un geste : table `(entrée, contexte) -> ActionId` (C39) | oui |
| `model` | état de la fenêtre et **unique chemin d'exécution** (`Model::perform`) : clavier, souris et boutons y arrivent tous ; rend des `Effect` | oui |
| `cmdline` | grammaire `utsushi.exe [--fullscreen] [--new-window] [--] [fichier]` (C42), fonction pure ; la `Command` est aussi ce que l'instance unique transmet (2.2, `docs/INSTANCE-UNIQUE.md`) | oui |
| `seek` | fusion des seeks : au plus un en cours, le dernier demandé l'emporte (C40) | oui |
| `idle` | masquage après 3 s de la barre du plein écran (sauf focus dans la barre) et du curseur (C37, C40) | oui |
| `power` | anti-veille derrière l'interface `ExecutionState` : faux dans les tests, `SetThreadExecutionState` en vrai (C41) | oui |
| `i18n` | langue de l'interface : étiquette ou identifiant Windows vers français ou anglais (repli anglais), bascule à chaud (C23) | oui |
| `ui/texts.slint` + `translations/` | **tous** les textes (`@tr`) et leurs `.po` français et anglais (C23, D7) | oui, sur les sources et sur les vraies fenêtres sans écran |
| `theme` | trois thèmes intégrés en jetons TOML, lus et validés (schéma, bornes, contrastes) (C22, D8) | oui |
| `errors` | un genre d'erreur stable, titre et explication lisibles, jamais de chemin ni de valeur brute (C8 à C11) | oui |
| `wheel` | crans de molette à partir des déplacements bruts | oui |
| `ui/*.slint` | fenêtre du lecteur et barre du plein écran | non (voir plus bas) |
| `engine` (app) | fil qui possède les processus fils, le rendu et la séquence ouverture, lecture, pause, seek | oui, avec les vrais fils et le GPU (`#[ignore]`) |
| `map` (app) | `Failure`, `RenderError`, `io::Error` vers un genre d'erreur | oui |
| `dialog` (app) | `IFileOpenDialog` avec `FOS_DONTADDTORECENT` (D6) | options seulement |
| `app` (app) | câblage : fenêtres, fenêtre fille de la vidéo, barre possédée, minuteries | exécution réelle (voir « Vérifié ») |

## Une action, un chemin (C39)

```
clavier / souris ──> Input ──> ActionTable::resolve(contexte) ──> ActionId ──┐
bouton Slint ───────────────────────────────────────────────────────────────┴─> Model::perform ──> Effect ──> exécution
```

Actions : `open`, `play-pause`, `back`, `forward`, `start`, `end`, `toggle-fullscreen`, `exit-fullscreen`, `preferences`, `close-preferences` (1.9), `dismiss-error`, `focus-bar` (écart : C37 exige que la barre soit atteignable au clavier, la liste de C39 n'avait pas cette action), `toggle-always-on-top`, `toggle-minimal`, `exit-minimal` (2.6), `next-file`, `previous-file`, `next-chapter`, `previous-chapter` (chapitres, #76), `open-location`, `close-file` (2.4), `faster`, `slower`, `normal-rate` (2.11), `forward-medium`, `back-medium`, `forward-long`, `back-long`, `goto-time`, `close-goto`, `toggle-remaining` (2.3), `step-frame` (2.9), `set-marker-a`, `set-marker-b`, `clear-markers`, `toggle-file-loop`, `cycle-end-action`, `open-end-choice`, `end-choice-left`, `end-choice-right`, `end-choice-confirm`, `close-end-choice` (2.5), `toggle-bitrate` (2.16), `volume-up`, `volume-down`, `toggle-mute` (2.13), `open-folder`, `toggle-playlist`, `toggle-playlist-shuffle`, `close-playlist`, `playlist-up`, `playlist-down`, `playlist-first`, `playlist-last`, `playlist-play` (liste de lecture, S.7 vidéo), `context-menu` (lot M.0), `next-audio-track` (lot M.1), `open-subtitles` (lot T.2b), `shortcuts`, `close-shortcuts` (raccourcis clavier, lot T1), `properties`, `close-properties` (Propriétés, lot T2), `window-scale-quarter`, `window-scale-half`, `window-scale-original`, `window-scale-larger`, `window-scale-double` (lot Z), `equalizer`, `close-equalizer`, `eq-band-up`, `eq-band-down`, `eq-band-up-more`, `eq-band-down-more`, `eq-band-zero` (égaliseur, lot E3, Windows). Liaisons par défaut (seule lettre seule : `M` pour muet, issue #70) :

| Entrée | Action | Contexte |
|---|---|---|
| Ctrl+O | ouvrir | toujours |
| Ctrl+P | ouvre la fenêtre Propriétés du fichier (`properties`, lot T2) | toujours |
| Ctrl+Maj+O | ouvrir un dossier comme liste de lecture (S.7 vidéo) ; active d'office « Fin : Fichier suivant » | toujours |
| Ctrl+Maj+P | ouvrir ou replier le panneau de liste de lecture (focus sur l'épisode en cours) | toujours |
| Ctrl+Maj+S | activer ou désactiver le mode aléatoire de la liste de lecture (`toggle-playlist-shuffle`, permutation sans remise, sans couper la lecture, OSD 1,5 s) | toujours |
| Clic droit, Menu, Maj+F10 | ouvrir le menu contextuel (`context-menu`, lot M.0) | toujours, y compris à l'accueil, pendant l'ouverture et sur une erreur |
| Haut, Bas, Début, Fin | parcourir la liste de lecture sans changer la lecture | focus dans la liste |
| Entrée | lire l'épisode focalisé dans la liste de lecture | focus dans la liste |
| Échap | fermer le panneau de liste de lecture et rendre le focus à la fenêtre | panneau liste ouvert |
| Espace, clic sur la vidéo | lecture ou pause | toujours |
| Gauche, Maj+cran de molette arrière, cran de molette horizontale vers la gauche | reculer de 5 s | toujours |
| Droite, Maj+cran de molette avant, cran de molette horizontale vers la droite | avancer de 5 s | toujours |
| Cran de molette vertical vers le bas, flèche Bas, Ctrl+Bas | volume -5 % | toujours ; la flèche seule est laissée au menu, à la liste ou au champ de saisie qui a le focus |
| Cran de molette vertical vers le haut, flèche Haut, Ctrl+Haut | volume +5 % | toujours ; la flèche seule est laissée au menu, à la liste ou au champ de saisie qui a le focus |
| M | muet (coupe le son ou rétablit le volume précédent) | toujours |
| Début, Fin | début, fin | toujours |
| F11, Alt+Entrée, double clic | plein écran | toujours |
| Alt+1 à Alt+5 | Windows : fenêtre à 25, 50, 100, 150 ou 200 % de la vidéo, en pixels réels (lot Z) ; depuis le plein écran ou une fenêtre agrandie, retour en fenêtre normale ; réduite à l'écran si besoin, ignorée sous la taille minimale ; rien n'est retenu dans les préférences | avec une vidéo |
| Ctrl+PageSuivante, Ctrl+PagePrécédente | fichier suivant, précédent du dossier (ordre naturel, sans boucle ; au bout de la liste rien ne se passe) | toujours |
| PageSuivante, Alt+Droite | chapitre suivant : saute au début du chapitre suivant (rien au dernier chapitre ou sans chapitre) | toujours |
| PagePrécédente, Alt+Gauche | chapitre précédent, ou début du chapitre courant s'il est commencé depuis plus de 3 s (rien avant le premier chapitre) | toujours |
| Ctrl+E | ouvrir l'emplacement : l'Explorateur montre le fichier sélectionné | toujours |
| Ctrl+W | fermer le fichier sans quitter le lecteur | toujours |
| Ctrl+virgule | ouvre le panneau des préférences (pause, plein écran quitté) | toujours |
| Maj+Gauche, Maj+Droite | reculer, avancer de 30 s (sous-lot 2.3) | toujours |
| Ctrl+Maj+Gauche, Ctrl+Maj+Droite | reculer, avancer de 5 min (2.3) | toujours |
| Ctrl+Maj+Haut, Ctrl+Maj+Bas | vitesse vidéo suivante ou précédente, de 0,25x à 4x (sous-lot 2.11) | toujours |
| Ctrl+Maj+Entrée | rétablit la vitesse 1x (2.11) | toujours |
| Ctrl+T | ouvre la boîte « Aller à un temps » dans la barre (2.3) : la lecture continue ; sans effet sans vidéo, avec les préférences ou en plein écran | toujours |
| Ctrl+Maj+T, clic sur le temps de droite | bascule durée et temps restant « -mm:ss » (2.3, affichage seulement, non mémorisé) | toujours |
| Ctrl+Droite | image suivante : met en pause si besoin, avance d'une image et reste en pause (sous-lot 2.9) ; sans effet sur la dernière image | toujours |
| Ctrl+B, Ctrl+Maj+B | pose le repère A, le repère B à la position courante (2.5) ; B refusé avec message s'il n'est pas strictement après A ou s'il dépasse la durée ; poser A à ou après B retire B | toujours |
| Ctrl+Retour arrière | efface les repères A et B (2.5 ; touche hors D15, recommandation de la maquette, Ctrl+Alt écarté car AltGr ; sous Windows Ctrl+H arrive comme le caractère de Retour arrière et efface donc aussi les repères) | toujours |
| Ctrl+L | boucle du fichier (2.5) : la fin du flux reprend à 0, badge dans la ligne d'état | toujours |
| Ctrl+Maj+L | action de fin suivante en cycle (2.5) : Rien, Fichier suivant, Fermer le fichier, Quitter le lecteur | toujours |
| Ctrl+Maj+F, bouton « Fin : ... » | ouvre le choix de l'action de fin en ligne sous la barre (2.5 ; touche proposée, non fixée par D15) ; sans effet sans vidéo, avec les préférences ou en plein écran | toujours |
| Gauche, Droite | déplace la sélection du choix de fin (la rangée est horizontale) | choix de fin ouvert |
| Entrée | applique la sélection du choix de fin et ferme la rangée | choix de fin ouvert |
| Échap | ferme le choix de fin sans changer l'action | choix de fin ouvert |
| Échap | ferme la boîte « Aller à un temps » sans seek (2.3) | boîte ouverte |
| Échap | ferme le panneau des préférences | panneau ouvert (prioritaire) |
| Échap | ferme l'erreur | erreur affichée |
| Échap | quitte le plein écran | plein écran |
| Ctrl+Maj+A | « toujours au-dessus » (réglage enregistré, voir `DONNEES-LOCALES.md`) | toujours |
| Ctrl+Maj+V | entre dans la vue minimale (ni barre ni ligne d'état, la vidéo seule) ou en sort | une vidéo est ouverte, hors panneau |
| Ctrl+Maj+D | affiche ou masque l'indicateur continu de débit vidéo en superposition (sous-lot 2.16) | toujours |
| Ctrl+Maj+N | piste de sous-titres suivante, en cycle (lot ST.11) : Désactivés, pistes activables, piste externe ; la piste sur laquelle on s'arrête est retenue pour le fichier suivant (lot S-b) ; retour à l'écran « Sous-titres : ... » ; « Aucun sous-titre dans ce fichier » s'il n'y en a pas ; sans effet sans vidéo | toujours |
| Ctrl+Maj+U | piste audio lisible suivante, en cycle (lot M.1) : retour à l'écran « Audio : langue - titre (2/3) », mention dans la ligne d'état ; « Une seule piste audio lisible » s'il n'y en a pas d'autre ; sans effet sans vidéo ni piste audio | toujours |
| F1, Maj+? | affiche ou referme l'écran « Raccourcis clavier » (`shortcuts`, la lecture continue) | toujours |
| Échap, F1 | ferme l'écran « Raccourcis clavier » | écran des raccourcis ouvert |
| Ctrl+Maj+E | ouvre ou referme la fenêtre « Égaliseur » (`equalizer`, la lecture continue) | toujours |
| Échap | ferme la fenêtre Égaliseur | fenêtre Égaliseur ouverte |
| Haut, Bas, Page préc., Page suiv., Suppr | règlent la bande qui a le focus : +1, -1, +3, -3 dB, 0 | bande de l'égaliseur focalisée |
| Échap | ferme la fenêtre Propriétés | fenêtre Propriétés ouverte |
| Échap | quitte la vue minimale | vue minimale (quand aucun autre écran prioritaire n'est ouvert) |
| Tab | entre dans la barre | plein écran, focus hors de la barre |

Ces quatre actions agissent sur le fichier affiché (champ `file` d'`App`, qui survit à la fin du flux) et ne font rien sans vidéo ou sous un panneau. Une erreur de dossier illisible ou d'emplacement impossible s'affiche **par-dessus** la vidéo ouverte (`Model::report`) : lecture en pause, Échap revient à la vidéo. Vérification manuelle de l'Explorateur (elle ouvre une fenêtre) : `cargo test -p utsushi-app --lib -- --ignored explorer_shows`, puis lire `FocusedItem` de la fenêtre par `Shell.Application`.

La table est refusée à la construction pour une liaison en double, un identifiant inconnu, une entrée illisible ou une touche réservée au système (Alt+F4, Alt+Tab, Ctrl+Maj+Échap). Exception connue au « aucun code de touche ailleurs » : l'activation d'un bouton par Espace ou Entrée, dans `ui/controles.slint` (le contrôle qui a le focus ; un test le verrouille à ces deux touches). Les fichiers Slint transmettent tout autre événement de touche à `key-event`, qui passe par la table.

## Clavier et ordre de focus (1.8, C21)

Tab et Maj+Tab suivent l'**ordre de lecture** (haut vers bas, gauche vers droite) ; un contrôle désactivé n'est pas un arrêt. La zone vidéo n'est **jamais** un arrêt : ce n'est pas un contrôle, et sa fenêtre fille (`STATIC`, `HTTRANSPARENT`) ne prend pas le focus (vérifié sur l'exécutable : le focus du fil est toujours la fenêtre du lecteur).

| État | Ordre de Tab |
|---|---|
| Aucun fichier | Ouvrir un fichier, Ouvrir un dossier (centre), Ouvrir, Préférences (barre du bas) |
| Vidéo | Position, Ouvrir, Lecture ou Pause, Préférences, Plein écran, A, B, Boucle, Fin (2.5) |
| Vidéo, choix de fin ouvert | ... Fin, puis les quatre options (Rien, Fichier suivant, Fermer le fichier, Quitter le lecteur) ; le focus suit la sélection, la fermeture le rend à la position |
| Erreur | Ouvrir un autre fichier, Fermer, Ouvrir, Préférences (barre du bas) |
| Plein écran, barre | Lecture ou Pause, Position, Quitter le plein écran |

Les touches de la table restent actives quel que soit l'arrêt : Espace (lecture ou pause, ou activation si un bouton a le focus), flèches Gauche/Droite et Début/Fin (seek de 5 s, début, fin), flèches Haut/Bas (volume, sauf dans un menu, une liste ou un champ de saisie qui a le focus ; Ctrl+Haut/Bas reste lié), Entrée (active le bouton), Échap (ferme l'erreur, sinon quitte le plein écran), F11 et Alt+Entrée, Ctrl+O, Ctrl+virgule. Chaque action de la table a au moins une touche (test). **Ctrl+I (débit) de la maquette n'est pas lié** : l'indicateur continu de débit a été livré en 2.16 sur `Ctrl+Maj+D` (`toggle-bitrate`).

Deux pièges corrigés :

- **Tab dans la barre du plein écran** : la table liait Tab à `focus-bar` quel que soit le focus, donc Tab ramenait toujours au premier contrôle et la position et « Quitter » étaient hors d'atteinte. La liaison vaut maintenant pour le contexte `FullscreenOutsideBar` (plein écran, touche venue de la fenêtre du lecteur) ; une touche venue de la barre laisse Tab à Slint. Échap reste lié dans les deux cas.
- **Focus perdu** : un contrôle qui avait le focus pouvait disparaître (Fermer sur l'erreur, bouton « Plein écran » quand la barre du bas se masque) et plus aucune touche n'arrivait à la table. Un changement d'écran ou de plein écran remet le focus sur la fenêtre (`changed screen`, `changed fullscreen`). Quitter le plein écran depuis la barre rend aussi le premier plan à la fenêtre du lecteur.

Le focus est visible partout (anneau de `Theme.focus`, épaisseur du thème ; contrastes testés sur les fichiers de thème, C22).

## Langues (1.8, C23, D7)

Langue source : le français. Tous les textes sont dans `ui/texts.slint` (`@tr("" => "...")`, **contexte vide** : sinon Slint prend le nom du composant) et les traductions dans `translations/{fr,en}/LC_MESSAGES/utsushi-ui.po`, **embarquées à la compilation** (aucune lecture de fichier à l'exécution, aucune dépendance de plus). Le programme principal ne transmet aucun texte : seulement des identifiants (`ErrorKind::id`, code d'état `Status::code`, nom et hauteur de la matrice devinée), que `Texts` met en phrase ; les filtres du dialogue d'ouverture sont lus dans `Texts` à chaque ouverture.

- **Au démarrage** : le réglage enregistré (`app::language_of` : « langue du système » = `None`, branché par 1.9), sinon la langue d'affichage de Windows (`GetUserDefaultUILanguage`) : français si sa langue primaire est le français, **anglais pour toute autre**.
- **À chaud** : `Language::apply()` (fil de l'interface) change le texte de toutes les fenêtres, barre comprise, sans les recréer ; les erreurs, l'état, la note de matrice et le dialogue suivent.
- **Identifiant sans traduction** : Slint affiche le texte source français, jamais un texte vide (vérifié, voir plus bas). Un genre d'erreur inconnu retombe sur l'erreur interne, un état inconnu sur « Erreur ».
- **Ajouter un texte** : l'écrire dans `texts.slint`, ajouter le même `msgid` dans les deux `.po` ; les tests de `tests/traductions.rs` échouent sinon (texte sans traduction, traduction orpheline, `@tr` sans contexte vide, nombre de `{}` différent, texte français écrit en dur dans un `.slint`, texte d'erreur de `ErrorKind::texts` absent du catalogue).
- Les textes de `ErrorKind::texts` (français) restent dans Rust pour `Display` et les journaux : un test les compare au catalogue.

## Menu contextuel (lot M.0)

Le menu compte aussi « Égaliseur... » (`equalizer`, lot E3), « Propriétés... » et « Raccourcis clavier ».

Clic droit n'importe où dans la fenêtre du lecteur, touche Menu ou Maj+F10 : trois entrées, « Ouvrir un fichier... » (`open`), « Ouvrir un dossier... » (`open-folder`) et la case « Afficher la liste de lecture » (`toggle-playlist`, cochée quand le panneau est ouvert ; barrée avec « aucune liste : ouvrez un dossier » sans liste, atteignable au clavier, Entrée ne fait rien). Les touches affichées viennent de `ActionTable::inputs_of`, jamais d'un texte écrit à la main ; chaque entrée passe par `Model::perform`, donc aucun comportement d'ouverture n'est dupliqué.

Section Audio (lot M.2) : quand le fichier a des pistes audio, une quatrième ligne « Audio » (avec la touche de `next-audio-track`) ouvre un sous-menu de ses pistes. Droite ou Entrée sur « Audio » l'ouvre, Gauche ou Échap revient d'un niveau (Échap au premier niveau ferme et rend le clavier au lecteur) ; Haut et Bas parcourent toutes les lignes en cycle. Chaque ligne montre « langue - titre » en texte brut (déjà assaini, tronqué) ; la piste jouée est cochée. Une piste illisible est barrée, atteignable au clavier, Entrée ne fait rien et sa raison est écrite et annoncée sous la ligne (« format non pris en charge (Opus) », « disposition des canaux non prise en charge », « fréquence non prise en charge », « refusée par le décodeur », « piste non désignable »). Entrée sur une piste lisible ferme le menu et la sélectionne (même chemin que `Ctrl+Maj+U`) ; sur la piste jouée, ferme sans rien demander.

- **Contenu et clavier** : `crates/utsushi-ui/src/menu.rs` (`ContextMenu`, `MenuPress`, `MenuStep`), sans fenêtre : Haut, Bas (qui bouclent), Début, Fin, Entrée ou Espace, Échap ; Menu et Maj+F10 referment. Un clic ou Entrée ferme le menu **avant** l'action, donc avant un sélecteur modal.
- **Fenêtre** : `crates/utsushi-ui/ui/menu.slint` et `crates/utsushi-app/src/menu_window.rs`. Le menu est une fenêtre possédée par le lecteur (voie A, `docs/SUPERPOSITION.md`) : la vidéo est une fenêtre fille au-dessus de la scène Slint, un menu dessiné dans la fenêtre du lecteur passerait derrière. Elle est créée sans activation par la fabrique commune, posée et montrée par Win32, puis prend le premier plan pour recevoir le clavier. Elle se pose au pointeur (bascule de l'autre côté si elle déborde) ou au centre de la zone vidéo ou de l'accueil (touche), toujours dans la zone de travail de l'écran. Cibles de `control-height` (44 px, 56 px en contraste élevé), couleurs du thème ; si l'écran est trop bas, les lignes se serrent pour y tenir, jamais sous 44 px. Le menu se ferme quand le fichier affiché change (suivant, fermeture, échec) : ses pistes et son état ne sont plus les bons.
- **Fermeture** : Échap, un choix, un clic ailleurs ou la perte du premier plan, un déplacement ou un redimensionnement du lecteur. Le clic gauche qui ferme le menu (au plus 400 ms après la perte du premier plan) ne déclenche ni pause ni plein écran.
- Le clic droit est lu sur la fenêtre système (`WindowEvent::MouseInput`) et résolu par la table (`RightClick`) : il agit sur tout écran, sans la règle C40 des autres gestes.

## Égaliseur (lot E3, Windows)

`Ctrl+Maj+E` ou la ligne « Égaliseur... » du menu contextuel ouvre une fenêtre flottante possédée par le lecteur (comme « Raccourcis clavier ») : la lecture continue, pour entendre le réglage. Cinq préréglages (Plat, Voix, Graves, Aigus doux, Petits haut-parleurs), cinq bandes de -12 à +12 dB (60 Hz à 12 kHz), « Remettre à plat ». Une bande se règle au clavier, au clic ou en glissant à la souris (le défilement à la souris de la fenêtre est suspendu sur un curseur). Toucher une bande passe en « Personnalisé », bouton qui rappelle ensuite ce réglage. Le clavier s'ouvre sur le préréglage actif ; Gauche et Droite restent le saut dans la vidéo. La marge automatique (baisse du plus fort gain positif) est écrite sous les bandes. Sans son, un message dit que le réglage servira au prochain fichier qui en a. Le réglage s'entend tout de suite et il est mémorisé pour tous les fichiers, écrit après 500 ms sans changement ou à la fermeture du lecteur (rien en mode privé, voir [`DONNEES-LOCALES.md`](DONNEES-LOCALES.md)). Sur un petit lecteur, la fenêtre tient dedans et défile en gardant le focus visible. Code : `ui/egaliseur.slint`, `crates/utsushi-app/src/app/equalizer.rs`.

![Fenêtre Égaliseur : préréglages, cinq bandes, remise à plat](captures/lecteur-egaliseur.png)

## Taille de la fenêtre (lot Z)

Dernière ligne « Taille de la fenêtre » (Windows) : sans vidéo (accueil, erreur, préférences), barrée avec « ouvrez d'abord une vidéo », atteignable au clavier, Entrée et Droite n'ouvrent rien. Sur une vidéo, elle ouvre un sous-menu : 25, 50, 100 % (taille d'origine), 150 et 200 %, avec `Alt+1` à `Alt+5` (touches non montrées sur macOS), sans coche.

Le menu et le redimensionnement lisent le même calcul (`window_scale::step`) :
- la taille dépasse l'écran : « adapté à l'écran », ligne active (aucune mention en plein écran ou fenêtre agrandie) ;
- la taille est refusée : ligne barrée, « plus petit que la fenêtre minimale » ; sa touche affiche cette raison sur la vidéo pendant 3 s.

Après une adaptation (menu ou clavier), la vidéo affiche 3 s « 200 % dépasse l'écran » puis « Taille adaptée automatiquement : N % » (pourcentage réel, arrondi à l'entier inférieur), sur 90 % de la largeur au plus et à la ligne si besoin. Ces messages sont aussi annoncés au lecteur d'écran, sans déplacer le focus.

## À propos (lot A1)

Toute dernière ligne du menu contextuel, « À propos d'Utsushi » (avec ou sans vidéo), et bouton du même nom au bas des Préférences ; Windows seulement (macOS a son panneau système standard). Aucun raccourci. Fenêtre flottante de 600 × 520 possédée par le lecteur, qui continue de lire derrière ; Échap ou « Fermer » la ferme et rend le clavier au lecteur.

Elle montre la version (`CARGO_PKG_VERSION`, lue à la compilation), la licence, l'engagement « Utsushi ne se connecte pas au réseau et n'envoie aucune télémétrie. Il n'ouvre une page web que si vous cliquez sur « Ouvrir dans le navigateur ». », l'adresse fixe du dépôt avec « Ouvrir dans le navigateur » et « Copier le lien », les composants principaux (repliés ; versions lues dans le `Cargo.lock` embarqué) et « Ouvrir toutes les licences » (fichier `THIRD-PARTY-LICENSES` à côté d'`utsushi.exe`, aucun autre emplacement essayé ; message s'il manque, ou si ce n'est pas un fichier ordinaire : lien ou point de réanalyse refusé). Ouvrir la fenêtre ne lance aucun programme, n'écrit rien sur le disque et n'ouvre aucune connexion (`utsushi_ui::about`).

Les deux ouvertures n'ont lieu que sur clic, par `ShellExecuteExW` sans ligne de commande (`utsushi-app`, `about_window.rs`) : l'adresse du dépôt est une constante du code, seule acceptée ; le fichier des licences, sans extension, est ouvert comme un texte (classe `.txt`), donc par l'éditeur de texte de l'utilisateur et jamais exécuté. Si le système ne peut pas ouvrir, la fenêtre le dit.

![Fenêtre À propos, composants dépliés](captures/lecteur-a-propos.png)

## Début des vidéos du dossier (lot D-b)

Une dernière ligne « Début des vidéos du dossier » (Windows) : sans vidéo, barrée avec « ouvrez d'abord une vidéo », atteignable au clavier, Entrée et Droite n'ouvrent rien. Sur une vidéo, elle ouvre un sous-menu de trois lignes, sans touche dédiée :

1. **« Commencer les vidéos de ce dossier ici (m:ss) »** : la position à l'ouverture du menu. Hors de 0:01 à 5:00, la ligne est barrée avec « placez-vous entre 0:01 et 5:00 », atteignable au clavier, Entrée ne fait rien. La vidéo en cours ne bouge pas ; un message confirme (« Vidéos de ce dossier : début à 0:42 », ou « Début à 0:42 / Pour cette session seulement » quand rien n'est écrit).
2. **« Choisir le début... »** : ouvre une boîte de saisie dans la barre, sur le composant de « Aller à un temps » (`temps.slint`). En plein écran, le plein écran est d'abord quitté puis la boîte s'ouvre, sans mettre la lecture en pause. Titre « Début des vidéos du dossier », champ prérempli avec le début retenu s'il y en a un, aide « de 0:01 à 5:00 », boutons « Valider » et « Annuler » ; le champ a le focus à l'ouverture. Mêmes formes acceptées que « Aller à un temps » (`mm:ss` ou `h:mm:ss`), et des chiffres seuls valent des secondes (« 2 » vaut 2 s). Une saisie hors de 0:01 à 5:00 ou illisible laisse la boîte ouverte avec un message et ne retient rien. Entrée valide, Échap ferme sans rien changer et rend le focus à la vidéo ; la saisie ne déclenche aucun raccourci de lecture. Valider passe par le même enregistrement et le même message que la ligne « ici » (session seule en mode privé ou dossier exclu), et la vidéo en cours ne bouge pas. Un autre fichier ouvert pendant la saisie ferme la boîte sans rien enregistrer.
3. **« Ne plus passer le début (m:ss) »** : barrée avec « aucun début retenu pour ce dossier » quand aucun ne s'applique. En mode privé ou dossier exclu, seule la valeur de la session est montrée et retirée ; celle du disque reste (voir `DONNEES-LOCALES.md`).

À l'ouverture d'une autre vidéo du dossier (hors reprise, et s'il reste 30 s au moins), la lecture commence à cet instant, sans image ni son d'avant ; « Début passé : m:ss / Touche Début : revenir à 0:00 » reste 3 s et est annoncé au lecteur d'écran.

## Sous-titres externes (lot T.2b)

« Ouvrir un fichier de sous-titres... » (action `open-subtitles`, sans touche propre : elle se choisit dans le menu contextuel, Menu ou Maj+F10, flèches, Entrée) ouvre un sélecteur de fichier (`dialog::pick_subtitle_file`). Chaîne : `subtitles::open_subtitle_file` (local, ordinaire, 8 Mio au plus, UNC refusé) puis `subtitles::analyse_file` sur un fil de travail (jamais celui de l'interface) : le fils `utsushi-analyze-child --subtitles` (confiné, `utsushi_analyze::serve_subtitles`) reçoit la poignée en lecture seule dans `Open`, lit au plus 8 Mio, analyse et renvoie `SubtitleCues` ; le principal revalide (`utsushi_ipc::subtitle::revalidate_cues`), joint les lignes (`subtitles::timed_text`) et `utsushi_ui::subtitles::SubtitleTrack::text_at(position)` rend le texte de la cue courante (début inclus, fin exclue ; toutes les cues actives, 16 au plus). Le texte s'affiche dans `OsdWindow` (propriété `subtitle`), la même fenêtre de superposition que les retours à l'écran, cachée seulement quand ni sous-titre ni retour n'est à montrer.

- **Erreurs** : `SubtitleError` (illisible, réseau, trop grand, invalide, interrompu) devient un avis traduit (`ErrorKind::Subtitles*`), sans chemin ni texte du fichier ; la lecture continue. Le fils tué ou bloqué est tranché par le chien de garde (délai de la sonde, 10 s, pour toute l'analyse).
- **Rien n'est gardé** : un seul fichier externe à la fois, oublié à l'ouverture ou à la fermeture d'un fichier vidéo ; aucun chemin, texte ou choix n'est écrit sur le disque.
- **Hors lot** : style réglable (T.3), pistes intégrées (T.4), autres formats, touche de piste suivante.

## Section Sous-titres du menu (lot ST.11)

Sur une vidéo, une dernière ligne « Sous-titres > » (après « Audio ») ouvre un sous-menu ; Droite ou Entrée l'ouvre, Gauche ou Échap revient d'un niveau. Lignes, dans l'ordre :

1. **Désactivés** : cochée quand rien ne s'affiche (c'est l'état à l'ouverture d'un fichier). Entrée dessus ne montre plus aucun sous-titre.
2. **Une ligne par piste du fichier** (`SubtitleTracks::menu_entries`) : « langue - titre » en texte brut assaini et tronqué à 40 caractères (`display_label`), cochée si elle s'affiche, pastilles « Défaut », « Forcés », « SDH » (informations du conteneur, elles n'activent rien) et « Langue préférée ». Entrée sur une piste lisible ferme le menu et la choisit (`MenuStep::SelectSubtitleTrack`, même chemin que `Effect::SelectSubtitleTrack`).
3. **La piste externe** choisie (« nom du fichier (externe) »), cochée quand elle s'affiche ; Entrée la montre ou la cache. Un seul fichier externe à la fois ; il remplace la piste du fichier vidéo et disparaît avec la vidéo.
4. **Ouvrir un fichier de sous-titres...** : ferme le menu et ouvre le sélecteur (action `open-subtitles`, sans touche). Il n'y a plus de ligne d'ouverture au premier niveau ni de section sans vidéo (maquette 8.1b).

Une piste **illisible** (format inconnu, sans identifiant), **refusée par le fils** ou **en images** (PGS, VobSub : dessin au lot ST.14) est barrée, atteignable au clavier, Entrée ne fait rien ; sa raison est écrite sous la ligne (« format non pris en charge », « piste non désignable », « refusée à l'ouverture », « sous-titre en images : pas encore pris en charge »).

**Langue préférée** (réglage ST.12) : elle **propose seulement**. Les pistes de cette langue passent en tête (ordre du fichier gardé dans chaque groupe) avec la pastille « Langue préférée » ; aucune n'est cochée ni activée. Garde de source : `subtitle_menu` et `open_context_menu` n'appellent ni `select_subtitle_track` ni `set_subtitles_enabled`.

**Piste suivante** (`next-subtitle-track`, « Piste de sous-titres suivante ») : cycle Désactivés, pistes activables dans l'ordre du fichier, piste externe, Désactivés ; les pistes barrées sont sautées (`SubtitleTracks::next_choice`). Retour à l'écran « Sous-titres : fra - ... » une fois la piste chargée, « Sous-titres : désactivés », ou « Aucun sous-titre dans ce fichier » quand il n'y a rien à proposer. Touche **Ctrl+Maj+N** (Ctrl+Maj+S reste l'ordre aléatoire de la liste de lecture, Ctrl+Maj+T le temps restant). Le décalage (Alt+Haut, Alt+Bas) est le lot ST.13.

**Panneau des préférences, section Sous-titres** : quand la piste active a une langue de la liste fermée (fra, eng, jpn, deu, spa, ita), le bouton « Utiliser X par défaut » l'enregistre comme langue préférée (inactif si c'est déjà elle), avec « La piste active est X. » et le rappel que choisir une piste dans le menu n'enregistre rien. Une langue inconnue ou hors liste : pas de bouton.

## Sous-titres intégrés (lot ST.10)

La sonde donne la liste des pistes de sous-titres (`piste_soustitres::SubtitleTracks::from_probe`) : intitulé assaini et tronqué, codec, marques « défaut », « forcés » et « SDH ». **Aucune n'est activée à l'ouverture**, même forcée et par défaut (décision du 19/12) ; c'est l'utilisateur qui choisit, par `Effect::SelectSubtitleTrack(track_id)` (produit par le menu, voir « Section Sous-titres » ci-dessous).

- **Règle « lisible »** : un codec de sous-titres connu (SRT, ASS, WebVTT, tx3g, PGS, VobSub) et un identifiant de conteneur. Sinon la piste porte sa raison (`SubtitleReason`) et `check` la refuse : avis « Piste de sous-titres non prise en charge », la piste précédente reste affichée.
- **Ouverture** : fichier vidéo ouvert en lecture seule par le principal, poignée transmise au fils confiné par `OpenSubtitles` (jamais un chemin) ; travail sur un fil de travail, annulable (`subtitle_cancel`).
- **Refus du fils** : `UnsupportedSubtitle` (conteneur pas encore lu, ST.7 et ST.8) ou piste abîmée : la piste est marquée refusée pour ce fichier (`mark_refused`), un avis, la précédente reste.
- **Vie des pistes** : liste et piste active remises à zéro à l'ouverture d'un autre fichier, à sa fermeture et à une erreur fatale ; le fils en cours est alors arrêté (10.4).
- **Plafond mémoire** : le fils de sous-titres tourne sous un Job Object à 256 Mio (`utsushi_process::SUBTITLE_MEMORY_LIMIT_BYTES`, mesuré : 81 Mio de pic pour 49 000 cues, 34 Mio pour un `.sup` proche du budget PGS).
- **Horloge** : le texte de la cue courante ne dépend que de la position (`SubtitleTrack::text_at`) ; l'affichage des pistes **images** (fenêtres de 30 s) viendra avec leur dessin (ST.14).

## Souris (C40)

Clic sur la zone vidéo : pause puis reprise. Double clic : plein écran, avec l'état lecture ou pause d'avant le premier clic de la paire (le modèle le mémorise et le rétablit). Molette verticale, flèches `Haut` / `Bas` ou `Ctrl+Haut` / `Ctrl+Bas` : volume de 5 points par passe (0 à 100 %, l'OSD et la barre affichent la valeur retenue, y compris à la borne), appliqué avant la sortie, après le rééchantillonnage et l'adaptation des canaux ; les flèches seules s'effacent devant un menu, une liste ou un champ de saisie qui a le focus ; le volume est conservé d'une ouverture à l'autre (préférences, écrit après un court délai ou à la fermeture) et restauré au démarrage avec son OSD et la barre ; sans valeur valable il vaut 100 %. `Maj+molette` (verticale ou convertie en défilement horizontal par Windows) ou molette horizontale (molette inclinée, glissement latéral d'un pavé tactile) : 5 s par cran, comme l'ancienne molette seule (déplacements accumulés, une molette à crans livre 60, un pavé tactile de petites valeurs), borné à `[0, durée - 100 ms]` (une cible à la durée exacte donnerait `Eos` sans image). Rafale de crans : les cibles s'additionnent dans le modèle, le moteur n'envoie qu'un seek à la fois et le dernier l'emporte (`SeekGate`) ; le volume, lui, s'additionne par pas de 5 % bornés. Aucun fichier, erreur affichée ou panneau des préférences ouvert : aucun effet. Une vidéo sans piste audio suit le même chemin : l'OSD affiche la valeur, aucun processus son n'est lancé (le moteur ne crée `utsushi-audio.exe` que pour une piste audio). Un bouton ne déclenche que son action (il ne passe pas par la zone vidéo). La touche `M` coupe le son en envoyant un volume à 0 au moteur (`OsdMessage::Muted`, affiché « Muet » / « Muted ») et rétablit le volume mémorisé au second appui ; un cran de molette (ou les flèches `Haut` / `Bas`, `Ctrl+Haut` / `Ctrl+Bas`) rétablit aussi le son au volume demandé ; un saut ou une pause conserve l'état muet ; l'état muet n'est pas enregistré entre deux lancements, le volume mémorisé reste celui d'avant la coupure.

## Lecture : le moteur

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Analyzing: Open (fichier ouvert par le principal)
    Analyzing --> Playing: Probe revalidée (H.264, une piste vidéo) puis fin normale du fils (Exited 0)
    Analyzing --> Idle: erreur lisible (absent, refusé, format, délai...)
    Playing --> Playing: images présentées selon pts, Pause, Resume, Seek
    Playing --> Idle: erreur lisible (fils tué, trame invalide, fence, GPU) ou Close
```

- Le fichier est ouvert **par le principal** ; seul un descripteur en lecture seule part aux fils (C14). Le chemin n'apparaît dans aucun message ni journal.
- **Analyse** : `Hello` du fils, puis `Open`, puis `Probe` suivi de `Failed(Exited(0))` (fin normale, `docs/PROCESSUS.md`). Le principal revalide la sonde (C19) : MP4 et AVI en H.264, MOV et MKV en H.264 ou HEVC sont acceptés ; tout autre conteneur/codec, aucune piste vidéo ou des dimensions nulles donnent « format non pris en charge » (`crates/utsushi-app/src/map.rs`).
- **Décodage** : `PoolInit` importé par le rendu (LUID, description réelle des textures), images montrées selon leur horodatage (`Pacer`). Pause : les images arrivées attendent dans une file, l'image affichée ne change pas ; la reprise recale l'horloge.
- **Fences** : le superviseur arme 2 s à l'arrivée de chaque `FrameReady` (C13). Le moteur lui donne la dernière valeur atteinte par le GPU à chaque tour (`Renderer::fence_completed`, ajout de ce sous-lot à `utsushi-render`) : sans cela une image qui attend en pause tuait le fils au bout de 2 s.
- **Seek** : `quiesce_for_seek`, `Seek` précis d'époque supérieure (IPC version 2), file d'images vidée, première image de la nouvelle époque affichée même en pause.
- **Fin du flux** : `Ended` quand la dernière image a été montrée ; Espace relit depuis le début, une flèche ou un seek relancent la lecture.
- **Erreurs** : une seule `Failed` lisible, le moteur reste prêt pour un autre fichier (C8). Perte du GPU : le rendu est recréé et la lecture reprend au même endroit, au plus 2 fois par minute ; ensuite `Failed`, et le rendu est recréé au fichier suivant (#26).

## Plein écran et barre (C37)

Une seconde fenêtre Slint **possédée** par celle du lecteur, créée **sans activation** (`with_owner_window`, `with_active(false)`, comme l'essai C37), **une seule fois** au premier passage en plein écran puis masquée (`SW_HIDE`) et remontrée (`SW_SHOWNOACTIVATE`), jamais recréée. Placée au bas de l'écran par `SetWindowPos` après le premier tour de la boucle (Slint la dimensionne d'abord à la taille préférée de son contenu). Le paramètre « transparente » de [SUPERPOSITION.md](SUPERPOSITION.md) **n'est pas ajouté** : une fabrique à un seul usage n'existe pas encore (voir « Écarts »). Elle apparaît au mouvement de souris ou à une touche, se masque après 3 s d'inactivité sauf si un de ses contrôles a le focus clavier, Tab (en plein écran) lui donne le focus, Échap quitte le plein écran. Le curseur est masqué après 3 s d'immobilité sur la zone vidéo.

## Préférences, récents, reprise (sous-lot 1.9)

Le stockage est la crate `utsushi-store` ; ses règles côté interface sont dans `utsushi-app::data` (testées sans fenêtre) ; le raccordement est dans `app.rs` (`open_data`, `run(command, data)`, `sync_data`, `apply_preferences`, `on_file_started`, `leave_current`) ; les vues sont dans `ui/preferences.slint` (panneau, liste des récents, messages, zone défilante dont le focus clavier ramène le contrôle à l'écran). Le modèle gère l'ouverture du panneau (`Model::perform(Preferences)` : plein écran quitté, pause si la lecture avançait, effets `SetFullscreen(false)`, `Pause`, `OpenPreferences`) et sa fermeture (`ClosePreferences`, contexte « panneau ouvert » de la table d'actions) ; tant qu'il est ouvert, la souris, la lecture, les flèches et le plein écran n'ont aucun effet, et ouvrir un fichier le ferme. La fenêtre vidéo est masquée pendant le panneau et redessinée à sa fermeture (`Command::Resize`). `EngineConfig::color` donne la matrice de départ et `Command::SetColor` la change à chaud. Détail, comportements et ce qui reste : [DONNEES-LOCALES.md](DONNEES-LOCALES.md).

## Thèmes (C22)

`crates/utsushi-ui/themes/*.toml` : sombre et clair (direction artistique « Sumi Prune » du 2026-12-11 : papier, encre, indigo ; rayon de 2 px ; l'ancien thème bleu n'est plus livré), contraste élevé (bordure pleine, focus de 5 px, texte de 20 px, inchangé). Le sombre est aussi la valeur par défaut de `ui/theme.slint` (un test compare les deux). Le violet prune du logo n'est pas un jeton : l'accent de l'interface est l'indigo (`#9db4ff` en sombre, `#2a4796` en clair). L'icône de l'application (`assets/icone/utsushi.ico`) est une ressource de `utsushi.exe` (`crates/utsushi-app/build.rs`) lue par la fabrique de fenêtres (`factory.rs`) pour la barre de titre et la barre des tâches. Sous-ensemble strict de TOML lu à la main (zéro dépendance de plus) : table `[colors]`, table `[sizes]`, clés `nom = "#rrggbb"` ou entier, refus de toute clé inconnue, répétée ou hors bornes, taille de 16 Ko au plus. Contrastes testés sur le fichier : 4,5 pour 1 pour le texte, 3 pour 1 pour le focus, l'accent et la bordure, jeton de focus distinct. `app::run` refuse de démarrer si un des trois thèmes intégrés est invalide.

## Tests

- `cargo test -p utsushi-ui` : modèle (clavier, souris, plein écran, erreurs, cycle de vie), table d'actions, ligne de commande, thèmes, anti-veille avec faux, fusion des seeks, masquage, molette ; `tests/table_unique.rs` lit les sources et échoue si un code de touche apparaît hors de `actions.rs` (hors l'activation d'un bouton).
- `cargo test -p utsushi-ui --test fenetre_sans_ecran` : **les vraies fenêtres** (`MainWindow`, `BarWindow`) sur une plateforme Slint logicielle sans fenêtre système : ordre de Tab et de Maj+Tab dans chaque état, touches de la table à chaque arrêt, focus rendu à la fenêtre après la disparition d'un contrôle, Tab dans la barre, langues (fr, en, repli, bascule à chaud, retour au français, aucun texte vide, genre inconnu). `tests/traductions.rs` : catalogues contre sources.
- `cargo test -p utsushi-app` : correspondances d'erreurs, options du dialogue, `tests/ligne_de_commande.rs` sur le vrai exécutable (code 2, usage, chemin jamais affiché).
- `cargo test -p utsushi-app --test moteur -- --ignored` (vrais fils, GPU, `scripts/verify.ps1`) : 25 tests (lecture en cadence réelle, pause et reprise, seek sans image antérieure, seek en pause, rafale de 20 seeks, seek après la fin, décodeur tué, fichier tronqué, fichiers abîmés, absent, refusé, dossier, MKV, HEVC, fermeture, matrice de couleur choisie).
- `cargo test -p utsushi-app --test donnees -- --ignored --test-threads=1` (le vrai `utsushi.exe`, `%LOCALAPPDATA%` redirigé, `scripts/verify.ps1`) : 4 tests de bout en bout du sous-lot 1.9 (reprise retrouvée, fonctions coupées, mode privé, préférences illisibles) ; `--test dialogue_recent -- --ignored` : C26 avec le dialogue et le dossier `Recent` de Windows (voir [DONNEES-LOCALES.md](DONNEES-LOCALES.md)). `cargo test -p utsushi-app --lib` : `data` (26 tests, sans fenêtre) et `clock`.

## Vérifié à la main sur le poste de développement

Exécution réelle de `utsushi.exe` avec une vidéo de synthèse, pilotée par messages postés sur ses seules fenêtres (jamais d'entrée globale) et lue par PrintWindow, UI Automation et `CallNtPowerInformation` : espace, flèches, Début et Fin, clic, double clic, molette (un cran, puis 20 en 100 ms), F11, barre au bas de l'écran (jamais au premier plan sans Tab, masquée après 3 s, réapparue au mouvement), Tab donne le premier plan à la barre qui reste alors affichée, Échap la ferme, anti-veille (état d'exécution du système : écran et poste demandés en lecture (état 3), rendu en pause, à la fin du flux, à la fermeture et sur fenêtre vide), dialogue d'ouverture natif affiché, erreur de format affichée.

Ajouts de 1.8 : sur l'exécutable réel (même méthode), Tab de la fenêtre (position, Ouvrir, Pause visibles dans l'ordre, anneau de focus), `GetGUIThreadInfo` (le focus est toujours la fenêtre du lecteur, jamais la fenêtre fille de la vidéo), F11, Tab dans la barre (Lecture, Position, Quitter), Échap (premier plan et focus rendus à la fenêtre du lecteur), interface en français sur un Windows en français. Identifiant manquant : retrait d'une entrée de `en.po` à la main, puis texte français affiché en anglais (essai non conservé : le comportement est celui de Slint).

## Non vérifié

- Glisser-déposer d'un fichier (gestionnaire `DroppedFile` de winit) : le chemin d'ouverture est le même que celui de la ligne de commande, mais aucun glisser réel n'a été simulé.
- Choix d'un fichier dans le dialogue d'ouverture : pilotable depuis 1.9 (`tests/dialogue_recent.rs`, messages à la fenêtre du dialogue) ; la liste « Documents récents » de Windows inchangée (C26) reste **à éprouver** sur un poste dont le suivi des documents récents est actif (voir DONNEES-LOCALES.md).
- `powercfg /requests` (droits administrateur) : remplacé par la lecture de l'état d'exécution du système, qui dépend des autres applications du poste.
- Curseur effectivement masqué en plein écran (la logique de délai est testée, pas le pointeur système), plusieurs écrans, échelle d'affichage autre que 100 %, fluidité du redimensionnement à la souris.
- Règle de bascule de D1 (interface animée en plein écran au-dessus de 15 % d'un cœur) : non mesurée ; consommation de C30 : sous-lot 1.10.
- Anglais et bascule à chaud **dans l'exécutable réel** : vérifiés en 1.9 avec le sélecteur du panneau (fichier de préférences en anglais, clic sur « Français » : textes et fichier changent) ; l'anglais **d'un Windows en anglais** (langue du système) reste couvert seulement par le test des vraies fenêtres sans écran. Une langue de Windows autre que le français ou l'anglais : seulement par `Language::from_langid` (test).
- Maj+Tab dans l'exécutable réel (la touche Maj enfoncée ne se simule pas par message posté ; testé sur les fenêtres sans écran avec `Key::Backtab`), plusieurs claviers ou dispositions, saisie par méthode de saisie (IME).
- Lecteurs d'écran (non prioritaire).
- Diagramme BPMN 2.0 du moteur : seul le Mermaid ci-dessus est fourni.

## Écarts au cadrage

1. Action `focus-bar` en plus de la liste de C39 (C37 : barre atteignable au clavier).
2. Le paramètre « transparente » de la fabrique de fenêtre possédée (SUPERPOSITION.md) n'est pas codé : il n'y a qu'une fenêtre possédée, la barre ; il s'ajoute avec la superposition du lot 2.
3. `utsushi-render` : ajout de `Renderer::fence_completed` (lecture non bloquante de la fence) pour le contrat de `Child::fence_signaled`.
4. Pas de bouton de débit (lot 2). Le bouton « Préférences », les récents et le message de première utilisation sont livrés avec 1.9.
5. `--fullscreen` sans fichier : fenêtre vide, sans plein écran (le plein écran exige une vidéo, comme le bouton). Idem avec un fichier en échec.
6. C41 : `ES_SYSTEM_REQUIRED` en plus de `ES_DISPLAY_REQUIRED` (état d'exécution lu : 3 en lecture, 0 sinon) ; l'effet sur une vraie mise en veille du poste n'est pas éprouvé.
7. Glisser-déposer et dialogue passent par `cmdline::checked_path` comme la ligne de commande (C42).
8. Les 25 tests du moteur sont `#[ignore]` (local, `scripts/verify.ps1`) ; C37 n'a pas de test automatique.
9. 1.8 : le `Texts` d'`ui/texts.slint` remplace les textes en dur de `lecteur.slint` et de `app.rs` ; `UserError::title` et `detail` restent le texte français source (journal, `Display`), l'affichage passe par `ErrorKind::id`. Le contexte `Context::FullscreenOutsideBar` est ajouté à la table (écart à C39 : un contexte de plus, Tab dans la barre).
10. 1.8 : pas de Ctrl+I (débit, lot 2) ; le sélecteur de langue est livré en 1.9 (panneau des préférences : `app::language_of`, `Language::apply`, bascule à chaud ; les textes du panneau, des récents et des messages de données sont dans `ui/texts.slint` et les deux `.po`).
