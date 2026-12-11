# Fenêtre du lecteur (sous-lot 1.7)

Code : `crates/utsushi-ui` (ce qui se décide sans fenêtre, plus les vues Slint) et `crates/utsushi-app` (moteur de lecture, fenêtres Win32, dialogue, `utsushi.exe`). Issue #46, [lot 1](LOT-1.md), d'après la [maquette validée](maquette/lecteur.html) du 2026-12-11. Moteur logiciel de Slint pour toute l'interface (D1, mesure C37). Captures de documentation : [`captures/`](captures/) (vidéo de synthèse, aucune donnée personnelle).

## Qui tient quoi

| Pièce | Rôle | Testé sans écran |
|---|---|---|
| `actions` | **seul** endroit qui connaît une touche ou un geste : table `(entrée, contexte) -> ActionId` (C39) | oui |
| `model` | état de la fenêtre et **unique chemin d'exécution** (`Model::perform`) : clavier, souris et boutons y arrivent tous ; rend des `Effect` | oui |
| `cmdline` | grammaire `utsushi.exe [--fullscreen] [--new-window] [--] [fichier]` (C42), fonction pure | oui |
| `seek` | fusion des seeks : au plus un en cours, le dernier demandé l'emporte (C40) | oui |
| `idle` | masquage après 3 s de la barre du plein écran (sauf focus dans la barre) et du curseur (C37, C40) | oui |
| `power` | anti-veille derrière l'interface `ExecutionState` : faux dans les tests, `SetThreadExecutionState` en vrai (C41) | oui |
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

Actions : `open`, `play-pause`, `back`, `forward`, `start`, `end`, `toggle-fullscreen`, `exit-fullscreen`, `preferences`, `close-preferences` (1.9), `dismiss-error`, plus `focus-bar` (écart : C37 exige que la barre soit atteignable au clavier, la liste de C39 n'avait pas cette action). Liaisons par défaut, sans lettre seule :

| Entrée | Action | Contexte |
|---|---|---|
| Ctrl+O | ouvrir | toujours |
| Espace, clic sur la vidéo | lecture ou pause | toujours |
| Gauche, cran de molette arrière | reculer de 5 s | toujours |
| Droite, cran de molette avant | avancer de 5 s | toujours |
| Début, Fin | début, fin | toujours |
| F11, Alt+Entrée, double clic | plein écran | toujours |
| Ctrl+virgule | ouvre le panneau des préférences (pause, plein écran quitté) | toujours |
| Échap | ferme le panneau des préférences | panneau ouvert (prioritaire) |
| Échap | ferme l'erreur | erreur affichée |
| Échap | quitte le plein écran | plein écran |
| Tab | entre dans la barre | plein écran |

La table est refusée à la construction pour une liaison en double, un identifiant inconnu, une entrée illisible ou une touche réservée au système (Alt+F4, Alt+Tab, Ctrl+Maj+Échap). Exception connue au « aucun code de touche ailleurs » : l'activation d'un bouton par Espace ou Entrée, dans `ui/controles.slint` (le contrôle qui a le focus ; un test le verrouille à ces deux touches). Les fichiers Slint transmettent tout autre événement de touche à `key-event`, qui passe par la table.

## Souris (C40)

Clic sur la zone vidéo : pause puis reprise. Double clic : plein écran, avec l'état lecture ou pause d'avant le premier clic de la paire (le modèle le mémorise et le rétablit). Molette : 5 s par cran (déplacements accumulés : une molette à crans livre 60, un pavé tactile de petites valeurs), bornée à `[0, durée - 100 ms]` (une cible à la durée exacte donnerait `Eos` sans image). Rafale de crans : les cibles s'additionnent dans le modèle, le moteur n'envoie qu'un seek à la fois et le dernier l'emporte (`SeekGate`). Aucun fichier, erreur affichée ou panneau des préférences ouvert : aucun effet. Un bouton ne déclenche que son action (il ne passe pas par la zone vidéo).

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
- **Analyse** : `Hello` du fils, puis `Open`, puis `Probe` suivi de `Failed(Exited(0))` (fin normale, `docs/PROCESSUS.md`). Le principal revalide la sonde (C19) : codec autre que H.264, aucune piste vidéo ou dimensions nulles donnent « format non pris en charge » (C11 : MKV, HEVC).
- **Décodage** : `PoolInit` importé par le rendu (LUID, description réelle des textures), images montrées selon leur horodatage (`Pacer`). Pause : les images arrivées attendent dans une file, l'image affichée ne change pas ; la reprise recale l'horloge.
- **Fences** : le superviseur arme 2 s à l'arrivée de chaque `FrameReady` (C13). Le moteur lui donne la dernière valeur atteinte par le GPU à chaque tour (`Renderer::fence_completed`, ajout de ce sous-lot à `utsushi-render`) : sans cela une image qui attend en pause tuait le fils au bout de 2 s.
- **Seek** : `quiesce_for_seek`, `Open` d'époque supérieure, file d'images vidée, première image de la nouvelle époque affichée même en pause.
- **Fin du flux** : `Ended` quand la dernière image a été montrée ; Espace relit depuis le début, une flèche ou un seek relancent la lecture.
- **Erreurs** : une seule `Failed` lisible, le moteur reste prêt pour un autre fichier (C8). Perte du GPU : le rendu est recréé au fichier suivant.

## Plein écran et barre (C37)

Une seconde fenêtre Slint **possédée** par celle du lecteur, créée **sans activation** (`with_owner_window`, `with_active(false)`, comme l'essai C37), **une seule fois** au premier passage en plein écran puis masquée (`SW_HIDE`) et remontrée (`SW_SHOWNOACTIVATE`), jamais recréée. Placée au bas de l'écran par `SetWindowPos` après le premier tour de la boucle (Slint la dimensionne d'abord à la taille préférée de son contenu). Le paramètre « transparente » de [SUPERPOSITION.md](SUPERPOSITION.md) **n'est pas ajouté** : une fabrique à un seul usage n'existe pas encore (voir « Écarts »). Elle apparaît au mouvement de souris ou à une touche, se masque après 3 s d'inactivité sauf si un de ses contrôles a le focus clavier, Tab (en plein écran) lui donne le focus, Échap quitte le plein écran. Le curseur est masqué après 3 s d'immobilité sur la zone vidéo.

## Préférences, récents, reprise (sous-lot 1.9)

Le stockage est la crate `utsushi-store` ; ses règles côté interface sont dans `utsushi-app::data` (testées sans fenêtre) ; le raccordement est dans `app.rs` (`open_data`, `run(command, data)`, `sync_data`, `apply_preferences`, `on_file_started`, `leave_current`) ; les vues sont dans `ui/preferences.slint` (panneau, liste des récents, messages, zone défilante dont le focus clavier ramène le contrôle à l'écran). Le modèle gère l'ouverture du panneau (`Model::perform(Preferences)` : plein écran quitté, pause si la lecture avançait, effets `SetFullscreen(false)`, `Pause`, `OpenPreferences`) et sa fermeture (`ClosePreferences`, contexte « panneau ouvert » de la table d'actions) ; tant qu'il est ouvert, la souris, la lecture, les flèches et le plein écran n'ont aucun effet, et ouvrir un fichier le ferme. La fenêtre vidéo est masquée pendant le panneau et redessinée à sa fermeture (`Command::Resize`). `EngineConfig::color` donne la matrice de départ et `Command::SetColor` la change à chaud. Détail, comportements et ce qui reste : [DONNEES-LOCALES.md](DONNEES-LOCALES.md).

## Thèmes (C22)

`crates/utsushi-ui/themes/*.toml` : sombre, clair, contraste élevé (bordure pleine, focus de 5 px, texte de 20 px). Sous-ensemble strict de TOML lu à la main (zéro dépendance de plus) : table `[colors]`, table `[sizes]`, clés `nom = "#rrggbb"` ou entier, refus de toute clé inconnue, répétée ou hors bornes, taille de 16 Ko au plus. Contrastes testés sur le fichier : 4,5 pour 1 pour le texte, 3 pour 1 pour le focus, l'accent et la bordure, jeton de focus distinct. `app::run` refuse de démarrer si un des trois thèmes intégrés est invalide.

## Tests

- `cargo test -p utsushi-ui` : modèle (clavier, souris, plein écran, erreurs, cycle de vie), table d'actions, ligne de commande, thèmes, anti-veille avec faux, fusion des seeks, masquage, molette ; `tests/table_unique.rs` lit les sources et échoue si un code de touche apparaît hors de `actions.rs` (hors l'activation d'un bouton).
- `cargo test -p utsushi-app` : correspondances d'erreurs, options du dialogue, `tests/ligne_de_commande.rs` sur le vrai exécutable (code 2, usage, chemin jamais affiché).
- `cargo test -p utsushi-app --test moteur -- --ignored` (vrais fils, GPU, `scripts/verify.ps1`) : 17 tests (lecture en cadence réelle, pause et reprise, seek sans image antérieure, seek en pause, rafale de 20 seeks, seek après la fin, décodeur tué, fichier tronqué, fichiers abîmés, absent, refusé, dossier, MKV, HEVC, fermeture, matrice de couleur choisie).
- `cargo test -p utsushi-app --test donnees -- --ignored --test-threads=1` (le vrai `utsushi.exe`, `%LOCALAPPDATA%` redirigé, `scripts/verify.ps1`) : 4 tests de bout en bout du sous-lot 1.9 (reprise retrouvée, fonctions coupées, mode privé, préférences illisibles) ; `--test dialogue_recent -- --ignored` : C26 avec le dialogue et le dossier `Recent` de Windows (voir [DONNEES-LOCALES.md](DONNEES-LOCALES.md)). `cargo test -p utsushi-app --lib` : `data` (26 tests, sans fenêtre) et `clock`.

## Vérifié à la main sur le poste de développement

Exécution réelle de `utsushi.exe` avec une vidéo de synthèse, pilotée par messages postés sur ses seules fenêtres (jamais d'entrée globale) et lue par PrintWindow, UI Automation et `CallNtPowerInformation` : espace, flèches, Début et Fin, clic, double clic, molette (un cran, puis 20 en 100 ms), F11, barre au bas de l'écran (jamais au premier plan sans Tab, masquée après 3 s, réapparue au mouvement), Tab donne le premier plan à la barre qui reste alors affichée, Échap la ferme, anti-veille (état d'exécution du système : écran et poste demandés en lecture (état 3), rendu en pause, à la fin du flux, à la fermeture et sur fenêtre vide), dialogue d'ouverture natif affiché, erreur de format affichée.

## Non vérifié

- Glisser-déposer d'un fichier (gestionnaire `DroppedFile` de winit) : le chemin d'ouverture est le même que celui de la ligne de commande, mais aucun glisser réel n'a été simulé.
- Choix d'un fichier dans le dialogue d'ouverture : pilotable depuis 1.9 (`tests/dialogue_recent.rs`, messages à la fenêtre du dialogue) ; la liste « Documents récents » de Windows inchangée (C26) reste **à éprouver** sur un poste dont le suivi des documents récents est actif (voir DONNEES-LOCALES.md).
- `powercfg /requests` (droits administrateur) : remplacé par la lecture de l'état d'exécution du système, qui dépend des autres applications du poste.
- Curseur effectivement masqué en plein écran (la logique de délai est testée, pas le pointeur système), plusieurs écrans, échelle d'affichage autre que 100 %, fluidité du redimensionnement à la souris.
- Règle de bascule de D1 (interface animée en plein écran au-dessus de 15 % d'un cœur) : non mesurée ; consommation de C30 : sous-lot 1.10.
- Langues (`@tr` est en place, aucune traduction : sous-lot 1.8), lecteurs d'écran (non prioritaire).
- Diagramme BPMN 2.0 du moteur : seul le Mermaid ci-dessus est fourni.

## Écarts au cadrage

1. Action `focus-bar` en plus de la liste de C39 (C37 : barre atteignable au clavier).
2. Le paramètre « transparente » de la fabrique de fenêtre possédée (SUPERPOSITION.md) n'est pas codé : il n'y a qu'une fenêtre possédée, la barre ; il s'ajoute avec la superposition du lot 2.
3. `utsushi-render` : ajout de `Renderer::fence_completed` (lecture non bloquante de la fence) pour le contrat de `Child::fence_signaled`.
4. Pas de bouton de débit (lot 2). Le bouton « Préférences », les récents et le message de première utilisation sont livrés avec 1.9.
5. `--fullscreen` sans fichier : fenêtre vide, sans plein écran (le plein écran exige une vidéo, comme le bouton). Idem avec un fichier en échec.
6. C41 : `ES_SYSTEM_REQUIRED` en plus de `ES_DISPLAY_REQUIRED` (état d'exécution lu : 3 en lecture, 0 sinon) ; l'effet sur une vraie mise en veille du poste n'est pas éprouvé.
7. Glisser-déposer et dialogue passent par `cmdline::checked_path` comme la ligne de commande (C42).
8. Les 16 tests du moteur sont `#[ignore]` (local, `scripts/verify.ps1`) ; C37 n'a pas de test automatique.
