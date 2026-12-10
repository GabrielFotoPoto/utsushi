# Spike S3 : interface Slint, accessibilité, thème TOML, Fluent

Code **jetable** (piste 0 du [cadrage](../../docs/CADRAGE.md)), ce n'est **pas** la maquette de l'interface finale. Question posée : Slint 1.19 tient-il pour Utsushi (accessibilité, thèmes sans code, i18n, empreinte) ? Issue de décision : [#12](https://github.com/GabrielFotoPoto/utsushi/issues/12).

![Fenêtre factice, thème sombre, liste des pistes ouverte](captures/fr-sombre-liste-pistes.png)

## Rapport (go conditionnel)

1. **Verdict : go avec réserves.** Arbre UI Automation conforme (rôles, noms, valeurs, descriptions, régions vivantes, actions), clavier seul complet, thème TOML refusé s'il est malformé, deux langues Fluent plus l'arabe. **NVDA n'est pas installé : non testé** (voir « Non vérifié »). L'issue #12 ne devrait se fermer qu'après une recette NVDA humaine (étapes plus bas).
2. **Empreinte** (Windows 11, release, moteur femtovg/OpenGL, médiane de 7 exécutions) : première image 136 ms après `main` (245 ms de lancement à sortie), mémoire résidente 74 Mo (privée 71 Mo), CPU au repos 0 % (pic à 1 % lors du tic de 1 s), 14 fils, binaire 10,4 Mo. Moteur logiciel : 21,5 Mo résidents, 4,7 Mo privés. **Variante `unstable-wgpu-30` : 847 ms, 156 Mo résidents (177 Mo privés), 31 fils, binaire 16,6 Mo** : le coût de wgpu dans Slint est réel.
3. **Accessibilité** : voir « Constats » ; le piège principal est la liste à plusieurs `FocusScope` (focus incohérent), corrigée par un seul `FocusScope` avec `accessible-delegate-focus`.
4. **Thème** : jetons TOML typés, bornés, validés (clés inconnues refusées, 16 Ko maximum, contrastes WCAG 4,5 et 3 imposés) puis appliqués à la globale `Theme` ; un thème refusé laisse l'apparence intacte et l'erreur est annoncée.
5. **i18n** : Slint `@tr` (gettext, intégré) et Fluent marchent tous deux ; `@tr` n'a aucune colle et localise les nombres, Fluent apporte des fichiers `.ftl` chargeables sans recompilation mais son `NUMBER()` est inutilisable (voir « Constats »).
6. **Licence Slint** : option GPL-3.0-only retenue, compatible avec GPL-3.0-or-later (la combinaison se distribue sous GPL-3.0), voir « Licence de Slint ».
7. `cargo deny check` (avis, bannissements, licences, sources) : ok ; `cargo clippy --all-targets -- -D warnings` : propre ; `cargo test` : 8 tests ok.

## Lancer

```
cargo run --release                       # lecteur factice (--lang fr|en|ar, --theme fichier.toml, --autoplay)
cargo run --release --example tr_compare  # traductions intégrées de Slint (@tr), sans fenêtre
cargo test
powershell -File tools/uia3-dump.ps1 -Title "Lecteur Utsushi (spike S3)"   # arbre UI Automation 3 (description, région vivante)
powershell -File tools/actions-test.ps1   # actions d'accessibilité (Invoke, SetValue, Expand, Select) sans clavier
powershell -File tools/keyboard-test.ps1  # clavier seul, observé par UI Automation
powershell -File tools/measure.ps1        # démarrage, mémoire, CPU
```

Variantes : `--no-default-features --features software` ou `--features wgpu` (la variante wgpu active `renderer-femtovg-wgpu` et `unstable-wgpu-30`).

`tools/keyboard-test.ps1` et `tools/screenshots.ps1` envoient des touches : ils vérifient avant chaque touche que le focus est dans le processus du spike et s'arrêtent sinon (voir « Incident d'outillage »).

## Constats (mesurés, sauf mention)

**Arbre d'accessibilité** (UI Automation 3, `tools/uia3-dump.ps1`, 9 nœuds, identiques avec les trois moteurs de rendu) : le titre est un texte ; le débit un texte en région vivante polie (`LiveSetting=1`) ; la position et le volume des curseurs (`Slider`, motif `RangeValue`, bornes 0..240 et 0..100, pas 5) ; le bouton de lecture un `Button` (`Invoke`) dont le nom alterne Lecture et Pause ; le bouton des pistes un `Button` avec `ExpandCollapse` ; la liste ouverte une `List` d'options `ListItem` (`SelectionItem`) ; l'état un texte en région vivante polie. `FullDescription` porte la description (« 00:03 sur 04:00 »), `AriaRole` vaut `slider` ou `button`.

**Actions d'accessibilité** (`tools/actions-test.ps1`, sans clavier, comme le ferait un lecteur d'écran) : `Invoke` bascule lecture et pause ; `RangeValue.SetValue(120)` place la position, `SetValue(35)` le volume ; `ExpandCollapse.Expand` ouvre la liste ; `SelectionItem.Select` choisit la piste et ferme la liste. **Il faut déclarer les rappels `accessible-action-set-value` et `accessible-action-expand`** : sans eux, `SetValue` et `Expand` n'ont aucun effet (constaté, puis corrigé).

**Clavier seul** (`tools/keyboard-test.ps1`) : Tab et Maj+Tab font le tour des 6 contrôles sans sortir de la fenêtre ; flèches, Début et Fin sur les curseurs (pas de 5 s ou de 5 %) ; Espace et Entrée sur les boutons ; liste des pistes : Entrée ouvre et place le focus sur l'option active, Haut et Bas déplacent, Entrée choisit et rend le focus au bouton, Échap ferme.

**Pièges d'accessibilité de Slint 1.19.1** :
- `accessible-value` : Slint l'envoie comme valeur **numérique** seulement quand la chaîne se lit comme un nombre (`i-slint-backend-winit`, `accesskit.rs`). Un curseur de temps annonce donc « 120 » (secondes), pas « 02:00 » ; le texte formaté passe par `accessible-description`.
- Les `Text` à l'intérieur d'un bouton sont exposés en double : `accessible-role: none` sur le texte décoratif règle le problème.
- Liste avec un `FocusScope` par option créée à l'ouverture : focus incohérent (une option ou la fenêtre annoncée à la place). Un seul `FocusScope` avec `accessible-delegate-focus` (comme le `ListView` de Slint) est stable.
- Un identifiant d'élément `list` entre en conflit avec l'énumération `AccessibleRole.list` (erreur de compilation).
- Une région vivante qui change chaque seconde (débit) risque d'être lue en boucle : à ne rendre vivante qu'à la demande (non mesuré avec NVDA).

**Thème TOML** (`src/theme.rs`, 4 tests) : refus, sans application partielle, pour syntaxe malformée, clé inconnue (une ligne `on_start = "..."` est refusée par `deny_unknown_fields`), couleur qui n'est pas `#RRGGBB`, valeur hors bornes ou `nan`, schéma inconnu, fichier de plus de 16 Ko, contraste texte/fond sous 4,5 ou accent et focus sous 3. Aucun fichier `.slint` n'est chargé à l'exécution. Le thème « contraste élevé » montre un manque : pas de jeton de bordure (voir recommandations).

**Écriture de droite à gauche** (`captures/ar-droite-a-gauche.png`) : le texte arabe est correctement formé et ordonné (mots, chiffres, parenthèses) et l'alignement à droite se règle à la main ; **la mise en page n'est pas inversée** (le bouton de lecture reste à gauche). Aucune propriété de direction de mise en page trouvée dans le compilateur 1.19.1 (recherche de `layout-direction` et `mirror`) ; piste : `FlexboxLayout` avec `row-reverse`, non essayée.

**Fluent** (`src/i18n.rs`, 4 tests) : pluriels corrects en français, anglais et arabe (6 formes) ; mêmes identifiants dans les trois langues (test) ; identifiant manquant visible plutôt que vide. **`NUMBER()` de fluent-bundle 0.16 n'a aucun effet sur la mise en forme** : `maximumFractionDigits` est ignoré et le séparateur reste le point (test `number_fluent_ne_localise_pas`) ; le séparateur est donc géré en Rust (`decimal()`). `add_builtins()` est nécessaire pour que `NUMBER` existe. La colle Fluent coûte une globale `Strings` à 13 propriétés et environ 25 lignes de Rust.

**Slint `@tr`** (`examples/tr_compare.rs`, `translations/`) : traductions gettext (.po) intégrées à la compilation ; pluriels corrects (arabe en 6 formes), **nombres localisés selon la langue** (4,25 devient « 4,25 » en français ; l'arabe garde le point, séparateur arabe non vérifié), changement de langue à chaud par `select_bundled_translation`. Piège : le contexte par défaut est le nom du composant ; un `.po` sans `msgctxt` ne correspond à rien (traduction muette) : écrire `@tr("" => "...")`. Les fichiers ne se chargent pas à l'exécution (le chargement dynamique passe par la fonctionnalité `gettext`, bibliothèque C, non essayée).

**Dépendances** (`cargo tree`, hors dépendances de compilation) : 336 crates au total, 319 pour Slint seul ; Fluent ajoute `fluent-bundle` 0.16 et `unic-langid` 0.9 (34 crates dans le sous-arbre de `fluent-bundle`, dont une partie déjà tirée par ailleurs). `unic-langid` est une dépendance directe nécessaire pour nommer les langues : à valider (elle fait partie de la famille Fluent, mais n'est pas nommée telle quelle au cadrage).

## Mesures

Windows 11, rustc 1.100.1 MSVC, release (`lto = "thin"`, `strip`), fenêtre de 800 x 450, lecture arrêtée, 7 exécutions (5 pour wgpu), `tools/measure.ps1`. Mesurées **pendant qu'un autre spike (S2) tournait sur la même machine** : bruit possible. Les variantes logicielle et wgpu ont été mesurées avant la dernière retouche de l'interface (la liste des pistes), sans effet attendu sur ces ordres de grandeur.

| Moteur | Première image (depuis `main`) | Résidente / privée | Fils | Binaire |
|---|---|---|---|---|
| femtovg (OpenGL), défaut | 136 ms (134 à 139) | 73,6 Mo / 71,0 Mo | 14 | 10,4 Mo |
| logiciel | non comparable (mesuré à la première itération de la boucle d'événements : 5 ms) | 21,5 Mo / 4,7 Mo | 10 | 10,8 Mo |
| femtovg-wgpu + `unstable-wgpu-30` | 847 ms (801 à 1352) | 155,9 Mo / 177,3 Mo | 31 | 16,6 Mo |

Lancement du processus jusqu'à la sortie : 245 ms (femtovg), 1030 ms (wgpu). Le chiffre du moteur logiciel est à prendre avec prudence (mémoire privée faible : seul l'arbre d'accessibilité a été contrôlé, pas l'aspect de la fenêtre).

## Licence de Slint

Toutes les crates Slint de l'arbre (13 : `slint`, `slint-build`, `i-slint-*`) déclarent `GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0` (champ `license` de `cargo metadata`). Utsushi choisit l'option **GPL-3.0-only**. Le projet étant GPL-3.0-or-later, la combinaison (le binaire) se distribue sous GPL-3.0 : **compatible**. Le code d'Utsushi pris seul reste « ou version ultérieure », mais le programme lié à Slint ne peut pas passer à une GPL ultérieure sans que Slint le permette. `deny.toml` n'autorise que `GPL-3.0-only` et refuse les `LicenseRef-Slint-*` : le choix de l'option GPL est ainsi contrôlé par `cargo deny`. Sources : métadonnées des crates et sortie de `cargo deny list`. **Non relus** : le texte des licences Slint (Royalty-free, Software) et un avis juridique (le raisonnement sur la combinaison de GPL-3.0-only et GPL-3.0-or-later vient de la lettre de la GPL, pas d'un avis).

## Recette NVDA (humaine, à faire avant de clore #12)

Installer NVDA (absent ici, non installé par ce spike), lancer `cargo run --release`, puis vérifier :

1. à l'ouverture, le titre est annoncé ;
2. Tab annonce « Position de lecture, curseur, 0 », puis « Lecture, bouton », « Volume, curseur, 80 », « Pistes audio, bouton, réduit » ;
3. flèches sur un curseur : la valeur est annoncée ;
4. Espace sur Lecture : « Pause » ;
5. Entrée sur Pistes : « liste », option active annoncée ; flèches, Entrée, retour au bouton ;
6. le débit (région vivante, toutes les secondes) est-il lu en boucle ?
7. bouton Thème : le statut (refus d'un thème malformé) est-il annoncé ?
8. bouton Langue : la voix change-t-elle de langue (arabe) ?

Noter chaque écart ici.

## Recommandations pour le lot 1

1. Garder Slint 1.19 avec `accessibility` et le moteur femtovg ; **ne pas activer `unstable-wgpu-30` avant le résultat de S2** (coût mesuré : environ +80 Mo et +700 ms).
2. Thèmes : reprendre le schéma de `src/theme.rs` (jetons typés, bornes, contrastes, taille maximale) et ajouter des jetons de bordure et de focus ; lire le mode contraste élevé de Windows (non essayé).
3. i18n : préférer `@tr` avec des `.po` pour l'interface du lot 1 (aucune colle, pluriels et nombres localisés) ; Fluent n'est préférable que si des traductions doivent se charger sans recompiler (à décider avec l'utilisateur) ; dans tous les cas écrire `@tr("" => ...)` ou prévoir `msgctxt`.
4. Motifs à reprendre : un seul `FocusScope` par liste avec `accessible-delegate-focus` ; déclarer `accessible-action-*` pour tout ce que NVDA peut déclencher ; `accessible-role: none` sur le texte décoratif ; valeurs de curseur numériques et description pour le texte formaté ; régions vivantes seulement à la demande.
5. Intégration continue : automatiser un contrôle de l'arbre UI Automation (`tools/uia3-dump.ps1`) sur un exécuteur Windows, avec recette NVDA humaine aux jalons.
6. Droite à gauche : prévoir une mise en page inversée à la main (essayer `FlexboxLayout` `row-reverse`) avant de promettre l'arabe ou l'hébreu.

## Non vérifié

NVDA (absent), VoiceOver et Orca (étapes macOS et Linux) ; Narrator ; l'annonce réelle des régions vivantes ; le mode contraste élevé de Windows ; la mise à l'échelle DPI ; la saisie IME ; le rendu Skia ; `gettext` à l'exécution ; l'aspect visuel du moteur logiciel ; les textes des licences Slint ; une vraie vidéo (hors spike) ; la compilation sur macOS et Linux. L'arabe d'essai (`i18n/ar.ftl`, `translations/ar`) n'a pas été relu par un locuteur.

## Incident d'outillage

Pendant un premier essai du test clavier, le focus a quitté la fenêtre du spike (cause non établie : une autre fenêtre est passée au premier plan) et des touches (Tab, flèches, Début, Fin, Espace, Entrée, Échap) ont été envoyées à une page de navigateur avant que la garde actuelle n'existe. Effets possibles : un modèle choisi ou épinglé dans cette page ; rien n'a été soumis à ma connaissance. Les scripts ont ensuite reçu la garde décrite plus haut, et `actions-test.ps1` ne dépend plus du focus.
