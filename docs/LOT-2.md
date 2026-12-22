# Lot 2 : proposition de cadrage (fonctions de lecture, superposition, instance unique)

Statut : **cadrage retenu avec les décisions D9 à D16 du 2026-12-11** ; au 2026-12-14, les sous-lots 2.0 à 2.11 et 2.16 sont fusionnés dans `main` (PR #92 à #119, dont #114 pour 2.9, #115 pour 2.11, #118 pour 2.5 et #119 pour 2.16), les sous-lots 2.12 à 2.15 (son) restent à cadrer dans le futur lot son (voir le [CHANGELOG](../CHANGELOG.md)). Les maquettes des écrans (`utsushi-lot2-maquettes.html`) restent **à valider par l'utilisateur avant tout code d'interface**. C'est **l'utilisateur qui choisit le périmètre, point par point, et peut refuser** : chaque piste ci-dessous est un bloc indépendant à accepter, reporter ou écarter. Elle découle du [cadrage initial](CADRAGE.md) (`docs/CADRAGE.md:187` range l'audio, la synchronisation et l'AppContainer dans la 2e étape de la feuille de route ; `docs/LOT-1.md:45-46` les renvoie au lot 2), de [LOT-1.md](LOT-1.md), de la [comparaison avec MPC-HC](COMPARAISON-MPC-HC.md) (issues #63 à #73) et de la [note de superposition](SUPERPOSITION.md). Document vivant : mis à jour par PR si le périmètre bouge. L'état du code a été relevé sur `main` au commit 918d5a2 (sous-lot 1.8) ; la PR #88 (1.9, interface), fusionnée depuis (a38a8ff), a modifié plusieurs fichiers cités : **les numéros de ligne de `app.rs`, `engine.rs`, `model.rs`, `actions.rs` et `texts.slint` peuvent avoir bougé** (voir « Non vérifié »).

## Intention

Passer d'un lecteur qui prouve l'architecture (lot 1 : vidéo seule, un fichier à la fois, clavier et souris de base) à un lecteur qu'on **utilise vraiment au quotidien** : naviguer dans le temps et dans le dossier, boucler, ralentir, voir un retour à l'écran (« +5 s »), ouvrir un fichier depuis l'Explorateur dans la fenêtre déjà ouverte, garder sa fenêtre en place, exclure certains dossiers de l'historique. Le son (volume, vitesse avec hauteur corrigée, pistes audio) en dépend en partie : il est traité à part (D9), dans un **futur lot son qui couvre aussi la lecture de fichiers audio seuls et les listes de lecture (playlists), la performance d'abord** ; le confinement AppContainer aussi (D10). Voir « Le son et le confinement » et « Décisions de l'utilisateur du 2026-12-11 ».

Un sous-lot = un résultat observable, petit, relu et fusionné seul. **Le but est d'en confier plusieurs à des bots en même temps** : le découpage et l'ordre ci-dessous sont faits pour cela.

## Décisions de l'utilisateur déjà prises (à respecter)

- **Pas de conformité RGAA** (2026-12-11) : on garde **tout au clavier** et des **contrastes lisibles** (couleurs des thèmes, [theme.rs:22](../crates/utsushi-ui/src/theme.rs) : couleurs opaques). Aucun travail d'accessibilité au-delà.
- **Aucune touche de raccourci à une seule lettre.** Toute action a au moins une touche (`docs/INTERFACE.md:61`) et passe par la table d'actions (`crates/utsushi-ui/src/actions.rs`, C39).
- **Aucune dépendance nouvelle sans l'accord de l'utilisateur.** Quand une piste en exige une, elle est **nommée** ici avec licence, maintenance et audit ; les pistes sans dépendance le disent. État : le futur lot son (anciens 2.12 à 2.15, dont la hauteur, D17) en demande, **bibliothèque par bibliothèque, chacune validée une à une** (D9). Le spike #73 est en GO et sa vérification visuelle est validée (2026-12-11) : 2.8 n'en demande pas (l'option A, texte dans la passe wgpu, n'est plus à l'ordre du jour).
- Aucun réseau (C18), aucun chemin dans les journaux (C29), aucun code de MPC-HC repris (GPL).
- « Les 4 points structurants + souris de base, le reste en issues lots 2 à 4 » : les issues #63 à #73 sont les candidates ; #74 à #84 restent aux lots 3 et 4.

## Lecture rapide : pistes classées

Efforts en **jours d'un développeur** (ordre de grandeur, **non mesuré**, relecture et CI comprises). « Maquette » : ce qui se voit à l'écran doit être maquetté et validé avant d'être codé (méthode, [METHODE.md](METHODE.md)).

| Classe | Sous-lot | Issue | Effort | Maquette | Dépend de |
|---|---|---|---|---|---|
| Prérequis | **2.0** Socle (fabrique de fenêtre, entrées avec modificateurs, chemin courant) | - | 1,5 j | non | PR #88 (fusionnée) |
| Gain rapide | **2.3** Navigation dans le temps | #65 | 2,5 j | oui (aller à un temps) | 2.0 |
| Gain rapide | **2.4** Fichier suivant et précédent, ouvrir l'emplacement, fermer | #67 | 3 j | non (messages seulement) | 2.0 |
| Gain rapide | **2.6** Fenêtre : au-dessus, position et taille, plein écran au démarrage, vue minimale | #71 | 3 j | oui | 2.0 |
| Gain rapide | **2.7** Filtre d'exclusion de vie privée | #72 | 3 j | oui | 2.0 |
| Gain rapide | **2.10** Touches multimédia (SMTC), sans le volume | #70 (partie 1) | 3 j | non | 2.0, 2.4 (suivant et précédent) |
| Moyen terme | **2.1** IPC version 2 | #63 | 5 j | non | lot 1 (1.2, 1.4, 1.5) |
| Moyen terme | **2.2** Instance unique | #64 | 4 j | non | lot 1 (C42) |
| Moyen terme | **2.5** Boucle A-B, boucle du fichier, action de fin | #68 | 3 j | oui | 2.3, 2.4 |
| Moyen terme | **2.8** Superposition de texte (OSD) | #73 | 4 j | oui | spike #73 (GO), 2.0 |
| Moyen terme | **2.9** Image par image vers l'avant | #66 | 2 j | non | 2.1 |
| Moyen terme | **2.11** Vitesse de lecture, partie vidéo | #69 (partie 1) | 2,5 j | oui | 2.0, 2.8 |
| Moyen terme | **2.16** Indicateur de débit | #4 | 2,5 j | oui | 2.1, 2.8 |
| Gros chantier (**lot séparé**, D9) | **Lot son** (audio seul et playlists compris) : 2.12 audio et horloge maître (#24, #7), 2.13 volume (#70 partie 2), 2.14 hauteur (#69 partie 2), 2.15 pistes (#6), fichiers audio seuls et playlists (à cadrer) | #24, #7, #70, #69, #6 | 12 à 18 j + 2 + 3,5 + 3 | oui | 2.1, 2.0, 2.8 ; 2.14 aussi 2.11 |
| Gros chantier (**lot séparé**, D10) | **Confinement AppContainer** (#9, #27) | #9, #27 | 8 à 12 j | non | 2.1 (contrat final) |

Total des fonctions de lecture sans le son (2.0 à 2.11 et 2.16) : environ **39 jours** de travail (le spike #73, une demi-journée, est à part), soit **8 à 10 jours calendaires avec jusqu'à 5 bots en parallèle** (chemin critique : 2.0 puis 2.8 puis 2.11, ou 2.1 puis 2.9). Le bloc son ajoute environ 21 à 27 jours (chemin critique : 2.1 puis 2.12 puis 2.14).

## Décisions (D9 à D17 ; D1 à D8 sont celles du lot 1)

### Décisions de l'utilisateur du 2026-12-11

- **D9, le son : tranché, lot séparé.** Les nouvelles bibliothèques sont **validées une par une**. Citation de l'utilisateur : « prendre en compte que ce lecteur pourra lire des fichiers audio et des playlists, la performance avant tout ». Le **futur lot son** doit donc couvrir : (1) la lecture de **fichiers audio seuls** ; (2) les **listes de lecture (playlists)** ; (3) la **performance comme critère prioritaire** : latence, CPU, mémoire, démarrage (mesurés, seuils à fixer au cadrage). Ces trois points s'ajoutent aux anciens 2.12 à 2.15 (décodage audio et horloge maître, volume, hauteur, pistes). Le lot est à cadrer **à part**, avec ses propres critères GIVEN/WHEN/THEN ; il n'est pas détaillé ici. **Aucun sous-lot du lot 2 ne dépend du son** (2.10, 2.11 vidéo et 2.16 n'attendent pas).
- **D10, AppContainer : tranché, lot séparé après le nouveau protocole IPC v2 (2.1).** Citation : « la performance prime ». Le cadrage futur devra **mesurer le coût du confinement sur les performances** (démarrage, latence d'ouverture et de seek, CPU, mémoire, débit d'images) et **rester sous un seuil à fixer** avant de coder ; au-delà du seuil, le confinement ne s'applique pas tel quel.
- **Spike #73 : vérification visuelle validée** par l'utilisateur, qui a vu la superposition pendant les essais (2026-12-11). Le « non vérifié » correspondant tombe ; restent un vrai changement de DPI entre deux écrans, un vrai clic de souris et le décodeur dans la mesure de CPU.
- **D11 à D16 : recommandations appliquées**, telles qu'écrites dans le tableau ci-dessous, sur instruction de l'utilisateur. **Aucune ne contredit D9 ni D10.** Deux seront **à relire par le cadrage du lot son** (aucune action ici) : D16 (aucune métadonnée publiée aux contrôles système : des fichiers audio et des playlists voudront peut-être un titre, question de vie privée à retrancher alors) et D11 (version IPC exacte, bornes de trame : à garder compatibles avec un fichier sans piste vidéo, voir plus bas). D12 à D15 ne sont pas touchées.
- **D17 (hauteur du son)** : rattachée au lot son (anciens 2.14), toujours à trancher par un micro-spike de qualité ; toute bibliothèque candidate suit la règle de D9 (validée une à une).

### Retours de l'utilisateur du 2026-12-12 (maquettes et cadrage)

Reportés tels quels ; **aucun critère existant n'est changé** (C44 à C103 gardent leur texte). Ils ajoutent C104 à C106.

- **D18, fenêtre (2.6)** : à la fermeture, la position et la taille de la fenêtre sont retenues pour la prochaine ouverture (déjà prévu : aucune case à cocher, rien d'écrit en mode privé, C87). Citation de l'utilisateur : « Toujours "ajusté à la fenêtre" à l'ouverture, seules la position et la taille sont retenues ». Donc **le zoom n'est pas retenu** (C105). Et si l'écran mémorisé n'existe plus (débranché, disposition changée) ou si la position retenue tombe hors de tout écran visible, la fenêtre s'ouvre sur l'écran principal (C106, en plus de C86).
- **D19, langues (tous les sous-lots à interface)** : tout texte nouveau passe par `@tr` avec `fr.po` et `en.po` à jour, et un test bloque si une traduction manque (**critère commun C104**, plus bas). Le socle français et anglais existe (sous-lot 1.8, PR #87 ; sélecteur de langue en 1.9) ; **le test de complétude existe aussi** (`crates/utsushi-ui/tests/traductions.rs`) : aucun second test n'est prévu, seulement son extension si un sous-lot sort du cas qu'il balaie.
- **D20, liste de lecture (lot son, pas 2.4)** : deux demandes vont au lot son (D9, issue #77), **notées ici sans être cadrées** : (1) ouvrir un **dossier comme liste de lecture** ; (2) un **panneau qui montre la liste de lecture**, avec le fichier en cours repéré et un clic pour passer à un autre fichier. **Elles ne vont pas dans 2.4** (qui ne fait que « suivant » et « précédent » dans le dossier, C81). La partie vidéo (dossier comme liste de lecture, panneau latéral à droite) est livrée dans la sous-partie S.7 vidéo (`docs/LOT-SON.md`) ; les fichiers audio seuls et M3U restent dans le reste de S.6/S.7 et l'issue #77.

**Critère commun (langues).** Chaque sous-lot qui touche l'interface le référence : 2.3 (boîte « Aller à un temps », messages), 2.5 (repères, menu de fin), 2.6 (préférences, vue minimale), 2.7 (liste d'exclusion, messages), 2.8 (OSD), 2.11 (vitesse), 2.16 (débit), et les erreurs ou titres nouveaux de 2.2, 2.4 et 2.10. Les sous-lots du futur lot son à interface (volume, pistes, panneau de la liste de lecture) le référencent aussi.

- **C104** *(erreur)* GIVEN un texte visible nouveau (libellé, message, titre d'erreur, texte de l'OSD) WHEN il est écrit dans l'interface THEN il passe par `@tr` à contexte vide dans un fichier `.slint` balayé par `crates/utsushi-ui/tests/traductions.rs`, avec son entrée dans `fr.po` (le français, langue source) et dans `en.po` (traduit) ; GIVEN une entrée absente, vide, orpheline, non traduite en anglais ou dont les `{}` diffèrent d'une langue à l'autre THEN ce test échoue et la PR ne passe pas. Les textes **produits côté Rust** (erreurs, titre générique des contrôles système de 2.10) passent par un catalogue vérifié comme `ErrorKind::texts` (même test). Si un sous-lot place des `.slint` hors de `crates/utsushi-ui/ui/` (par exemple la fenêtre de superposition de 2.8), il **étend le balayage** du test existant, il n'en écrit pas un second.

### Effets du lot son (audio seul, playlists, performance) sur ce lot : signalés, aucun critère modifié

Aucun critère C44 à C103 n'est changé ici : ce sont des points à traiter **avant** d'ouvrir le sous-lot concerné (méthode : tout travail qui dépasse le cadrage est signalé et s'arrête).

- **2.1 IPC version 2 (C47, C48, C49)** : la sonde et le pool supposent une vidéo. Un fichier **audio seul** n'a pas de piste vidéo : la sonde doit pouvoir l'annoncer (zéro piste vidéo) sans erreur, et les champs de format de pixel, SAR et rotation être optionnels. **À trancher avec D11 avant 2.1** ; sans cela le contrat serait à reprendre pour le son. La performance est aussi une contrainte du contrat : une trame audio n'a pas les mêmes bornes de taille et de fréquence qu'une image (`MAX_FRAME_LEN`, D11).
- **2.4 Fichier suivant et précédent (C81)** : la liste des extensions prises en charge (MP4 aujourd'hui) sera **élargie par le lot son** ; et le « fichier suivant du dossier » est une **liste de lecture implicite** qui doit rester cohérente avec les playlists (une playlist n'est pas un dossier : « suivant » suivra la playlist quand il y en a une, à cadrer).
- **Liste de lecture (#77)** : le document la renvoyait au **lot 3** ; avec D9 elle passe au **lot son**. **À confirmer par l'utilisateur** : cela change une répartition, pas un critère.
- **2.5 Action de fin (C60)** et **2.10 Touches multimédia (C97, C98)** : « fichier suivant » devra suivre la playlist du lot son. Aucun changement tant que la playlist n'existe pas.
- **2.7 Filtre d'exclusion et récents (C92 à C96)** : les fichiers audio laissent les mêmes traces (récents, reprise) ; le filtre s'applique à eux aussi, sans critère de plus tant que le lot son passe par `note_opened` et `save_position`. Une playlist enregistrée (fichier sur disque, chemins en clair) est une **nouvelle donnée personnelle** : les cinq questions RGPD et l'effet du filtre d'exclusion sont à traiter dans le lot son.
- **2.16 Débit (C74, C75)** : débit audio déjà prévu « après le son » : rien à changer.
- **2.2 Instance unique** : un second lancement avec un fichier audio ou une playlist ouvre dans l'instance ouverte ; la commande reste un chemin (D13), rien à changer. L'instance unique aide le démarrage rapide (critère de performance du lot son), sans le remplacer.

### Tableau d'origine (recommandations)

| # | Question | Recommandation | Bloque |
|---|---|---|---|
| D9 | Le **son** est-il dans ce lot ? Le cadrage initial l'y met, mais #24 n'a pas de critères complets et #69, #70, #6 en dépendent | Cadrer le son à part (lot 2b) et fermer le lot 2 sans son ; 2.10, 2.11 (vidéo) et 2.16 n'attendent pas le son. **Tranché le 2026-12-11 : lot séparé, audio seul et playlists compris, performance d'abord, bibliothèques validées une à une** | 2.12 à 2.15 |
| D10 | Le **confinement AppContainer** est-il dans ce lot (`docs/CADRAGE.md:187`) ? | Lot 2c séparé, **après** 2.1 (contrat IPC final) : il touche tous les processus et les tests ; le micro-spike 1.2a a fait décoder H.264 et HEVC par un fils dans un AppContainer sans capacité (`spikes/s12a-poignee/RAPPORT.md:8-9`), alors que `MODELE-MENACE.md:66` garde « hors paquet MSIX » en non vérifié : à réconcilier. **Tranché le 2026-12-11 : lot séparé après 2.1, la performance prime (coût mesuré, seuil à fixer)** | le confinement |
| D11 | **Négociation de version IPC** (`UnsupportedVersion` aujourd'hui ; **tranché le 2026-12-11**, recommandation appliquée) | Aucune négociation : version **exacte**, les trois binaires sont livrés ensemble ; une différence est une erreur typée (C44). `MAX_FRAME_LEN` relevé selon la taille réelle de `PoolInit` et des pistes (`limits.rs:5`, 256 octets aujourd'hui, `PoolInit` presque plein) | 2.1 |
| D12 | **Préférences** (tranché le 2026-12-11, recommandation appliquée) : une seule montée de version (v2) portée par 2.6, avec les clés `window_*`, `always_on_top`, `start_fullscreen` et les clés `volume` et `muted` réservées pour 2.13 ; le **filtre d'exclusion** dans un **fichier séparé** (chemins, interdits dans `preferences.toml` : `prefs.rs:21-23`, `:345`) | Oui : évite deux montées concurrentes de `CURRENT_VERSION` et ne mêle pas des chemins aux préférences | 2.6, 2.7, 2.13 |
| D13 | (tranché le 2026-12-11, recommandation appliquée) Le canal de l'instance unique ne transporte **que** la `Command` figée par C42 (ouvrir, plein écran, nouvelle fenêtre), **jamais** un pilotage (lecture, volume, quitter) | Oui. C'est une **exclusion de sécurité** à la règle « pilotable par API » : un canal local de pilotage serait une frontière de plus. Un pilotage complet est un autre chantier, à cadrer avec son propre modèle de menace | 2.2 |
| D14 | (tranché le 2026-12-11, recommandation appliquée) Sauts de temps : trois pas **fixes** (5 s, 30 s, 5 min), pas de réglage de leur valeur au lot 2 | Oui ; le réglage relève des raccourcis et gestes réglables (#78, lot 3) | 2.3 |
| D15 | (tranché le 2026-12-11, recommandation appliquée) Touches proposées (jamais une lettre seule), à valider sur la maquette : voir le tableau ci-dessous | Oui | 2.3 à 2.11, 2.13, 2.16 |
| D16 | (tranché le 2026-12-11, recommandation appliquée) Contrôles système (SMTC) : **aucune métadonnée publiée** (ni nom de fichier, ni vignette), désactivés en mode privé | Oui (vie privée) | 2.10 |
| D17 | **Dépendance de hauteur du son** (2.14) : maison, `wsola` ou autre | Micro-spike de qualité avant le choix ; voir 2.14. **Rattachée au lot son** (2026-12-11) | 2.14 |

**Touches proposées (D15).** Les liaisons existantes ne bougent pas (`actions.rs:268-287`). **Toute action nouvelle reçoit une touche** (le test existant « chaque action a une touche », `actions.rs`, doit rester vert, et `INTERFACE.md:61` le demande). Nouvelles, à valider sur les maquettes : `Maj+Droite` / `Maj+Gauche` saut de 30 s ; `Ctrl+Maj+Droite` / `Ctrl+Maj+Gauche` saut de 5 min ; `Ctrl+T` aller à un temps ; `Ctrl+Maj+T` temps restant ; `Ctrl+Droite` image suivante (usage de MPC-HC) ; `Ctrl+PageSuivante` / `Ctrl+PagePrécédente` fichier suivant et précédent ; `Ctrl+E` ouvrir l'emplacement ; `Ctrl+W` fermer ; `Ctrl+B` et `Ctrl+Maj+B` repères A et B ; `Ctrl+L` boucle du fichier ; `Ctrl+Maj+L` action de fin suivante (cycle) ; `Ctrl+Haut` / `Ctrl+Bas` volume ; `F8` muet ; `Ctrl+Maj+Haut` / `Ctrl+Maj+Bas` vitesse plus et moins, `Ctrl+Maj+Entrée` retour à 1x ; `Ctrl+Maj+D` débit ; `Ctrl+Maj+A` toujours au-dessus ; `Ctrl+Maj+V` vue minimale. Ce sont toutes des touches avec modificateur ou des touches de fonction, jamais une lettre seule.

**Pièges de la table (relevés à la relecture, à traiter dans 2.0).** (1) `KeyCode` n'a ni PageUp ni PageDown et `parse_key` n'accepte que flèches, Début, Fin, Espace, Entrée, Échap, Tab, virgule, F1 à F24 et un caractère alphanumérique (`actions.rs:68-81`, `:150-176`, `:337-373`) : 2.0 les ajoute. (2) `Display` écrit « Maj+ » et `parse` lit « Shift+ » (`:141` contre `:183`) : 2.0 fait relire à `parse` ce que `Display` écrit. (3) Sous Windows `Ctrl+I`, `Ctrl+J`, `Ctrl+M` et `Ctrl+H` arrivent comme des caractères de contrôle (Tab, Entrée, Retour arrière) et seraient lus comme ces touches (`input_from_slint` teste la liste des touches spéciales avant de convertir les caractères de contrôle, `:337-358`) : elles sont **évitées** ici (le débit n'est donc plus sur `Ctrl+I`) ; le comportement des variantes avec Maj est à tester. Le test `tests/table_unique.rs` garde qu'aucune touche n'apparaît hors de `actions.rs` ; la table refuse les doublons et `Alt+F4`, `Alt+Tab`, `Ctrl+Maj+Échap`.

## Pistes : gains rapides

### 2.0 Socle commun (prérequis, 1,5 j)

Retire les conflits entre les sous-lots suivants : un seul sous-lot touche les points partagés.

- **Fabrique de fenêtre possédée généralisée** : le crochet `window_attributes` (`crates/utsushi-app/src/app.rs:118-133`) suppose aujourd'hui une seule fenêtre possédée (la barre du plein écran) et lit deux `thread_local` ; il prend les paramètres propriétaire, rectangle, **transparente** (demandé par `SUPERPOSITION.md:29`, non fait) et position mémorisée.
- **`Input` avec modificateurs** pour les gestes (`actions.rs:109-113` : `Input::Gesture` sans modificateur), nécessaire à `Ctrl+molette`.
- **Chemin du fichier courant** dans `App` (`app.rs:314-340` ne le garde pas), nécessaire à 2.4 et 2.7, avec la règle C29 (jamais journalisé).
- **Touches** : `KeyCode`, `parse_key` et `Display` étendus comme dit sous D15.
- **C76** GIVEN les actions nouvelles de ce lot WHEN la table est construite THEN chacune a une touche et un nom stable (`ActionId::name`, `actions.rs:45`), sans doublon ni touche réservée, et `parse` relit ce que `Display` écrit.
- **C103** *(erreur)* GIVEN un échec de création d'une fenêtre possédée (transparente ou non) THEN la fabrique rend une erreur typée, le lecteur continue sans cette fenêtre et ne plante pas.

Hors périmètre : toute action nouvelle (chaque sous-lot ajoute les siennes). Alternative écartée : laisser chaque sous-lot ajouter son crochet (quatre conflits sur `app.rs` garantis).

**État (2026-12-12, branche `feat/lot2-2-0-socle`).** Fait : `PageUp` et `PageDown`, aller-retour `Display` et `parse` (« Maj » et « Shift », `Comma`, `Plus`), `Input::Gesture(geste, modificateurs)`, fabrique `utsushi_app::factory` (`WindowSpec`, `create`, `run_resilient`), chemin courant `utsushi_app::current`. Écarts au cadrage : (1) `App` gardait déjà un chemin (`current`, PR #88) mais il sert à la reprise et se vide à la fin du flux : un second champ `file` garde le fichier affiché pour 2.4 et 2.7 ; (2) la fenêtre n'envoie pas encore les modificateurs avec la molette ou le clic (ce serait changer Ctrl+molette, visible) : le premier sous-lot qui lie un geste avec modificateur le branche dans `lecteur.slint` ; (3) le comportement de `Ctrl+Maj+lettre` est vérifié sur le texte que Slint livre, pas sur un vrai clavier.

### 2.3 Navigation dans le temps (#65, 2,5 j, maquette : boîte « Aller à un temps »)

Sauts de 5 s (existant), 30 s et 5 min, début et fin (existants : `Début`, `Fin`), **aller à un temps saisi** (`mm:ss` ou `h:mm:ss`), bascule **temps écoulé / temps restant** (affichage seulement, non mémorisée).

- **C77** GIVEN la lecture WHEN `Maj+Droite` THEN la position avance de 30 s, bornée à `[0, durée - 100 ms]` (`model.rs:359-372`, `END_GUARD_US`) et aucune image antérieure à la cible n'est affichée (C3).
- **C78** GIVEN une durée de 150 s WHEN on saisit « 01:30 » THEN la lecture reprend à 90 s.
- **C79** *(erreur)* GIVEN une durée de 150 s WHEN on saisit « 99:00 », « abc » ou « 1:2:3:4 » THEN un message lisible dit que la valeur est hors bornes ou n'est pas un temps, la boîte reste ouverte avec la saisie, et la lecture continue.
- **C80** GIVEN la bascule temps restant WHEN la lecture avance THEN l'affichage est « -mm:ss » et décroît ; à la fin il vaut « -00:00 ».

Hors périmètre : réglage des valeurs de saut (D14), mémoire du mode temps restant, saut par chapitre (#76, lot 3). Alternatives écartées : sauts par pourcentage (imprécis sur les vidéos longues) ; saisie sans boîte, au clavier numérique (ambigu, demande une touche par chiffre).
Langues : **C104** (boîte et messages d'erreur de C79).
Dépend de 2.0 (pas de l'IPC v2 : le seek précis par `Open` existe, `docs/IPC.md:90` ; le mode image clé de 2.1 rendra les gros sauts plus rapides). Parallélisable avec 2.4, 2.6, 2.7, 2.10.

**État (2026-12-12, branche `feat/lot2-2-3-temps`).** Fait : C77 à C80 et C104, d'après la maquette « aller à un temps » validée (champ **dans la barre**, sous la position, la lecture continue). Sauts `Maj+Gauche` et `Maj+Droite` (30 s), `Ctrl+Maj+Gauche` et `Ctrl+Maj+Droite` (5 min) par le même chemin que les flèches ; `Ctrl+T` ouvre la boîte (module `utsushi_ui::temps` pour la lecture de `mm:ss` et `h:mm:ss`, `Model::submit_goto`, composant `GotoRow` de `ui/temps.slint`) ; `Échap` la ferme (nouveau contexte `GotoShown`, la saisie reste dans le champ : seuls Échap et les touches avec modificateur remontent à la table) ; le focus revient à la position. `Ctrl+Maj+T` ou un clic sur le temps de droite bascule durée et temps restant « -mm:ss » (souligné, non mémorisé). Nouvelles actions : `forward-medium`, `back-medium`, `forward-long`, `back-long`, `goto-time`, `close-goto`, `toggle-remaining`. Écarts au cadrage, tous sans toucher un critère : (1) les noms d'action en lettres seules (`forward-medium`, pas `forward-30s`) parce que le test de 2.0 refuse un chiffre dans un nom ; (2) **la boîte ne s'ouvre pas en plein écran** (la barre du plein écran n'a pas de champ : hors cadrage, à décider avec la maquette du plein écran) ; `Ctrl+T` y est sans effet, `Ctrl+Maj+T` et les sauts y marchent et la barre du plein écran montre le temps restant ; (3) la saisie `mm:ss` accepte plus de 59 minutes (« 99:00 » est hors bornes, pas illisible, comme C79 le demande) et un temps égal à la durée est accepté (seek à la dernière image) ; (4) le message cite une copie bornée de la saisie (32 caractères, sans contrôle ni caractère invisible ou de sens d'écriture). Tests : `crates/utsushi-ui/tests/navigation_temps.rs` (25), `src/temps.rs` (7), le test des vraies fenêtres sans écran (focus, ordre de Tab, touches, langues) et `traductions.rs` (inchangé, vert). **Non vérifié** : la frappe réelle au clavier (Ctrl+T, Ctrl+Maj+T, Maj+flèches arrivent comme Slint les livre dans les tests, pas depuis le clavier de Windows), l'aspect de la rangée à l'écran (thèmes clair et contraste élevé) et le comportement avec des vidéos longues (heures).

### 2.4 Fichier suivant et précédent, ouvrir l'emplacement, fermer sans quitter (#67, 3 j)

- **C81** GIVEN un dossier de trois fichiers `ZZ-TEST-2.mp4`, `ZZ-TEST-10.mp4`, `ZZ-TEST-3.mp4` WHEN « suivant » est répété THEN l'ordre est naturel (2, 3, 10), et l'action est sans effet ni erreur sur le dernier (pas de boucle) ; idem « précédent » sur le premier. Seules les extensions prises en charge par le lot comptent (MP4 aujourd'hui).
- **C82** *(erreur)* GIVEN un dossier devenu illisible ou un fichier supprimé entre-temps WHEN « suivant » THEN une erreur lisible est affichée (C11), le fichier courant reste et le lecteur reste utilisable.
- **C83** GIVEN « ouvrir l'emplacement » WHEN activé THEN l'Explorateur s'ouvre avec le fichier sélectionné, y compris pour un nom contenant espaces, `&`, `"` ; fichier supprimé : erreur lisible.
- **C84** GIVEN « fermer » WHEN activé THEN le fichier est fermé, le décodeur arrêté, l'anti-veille libéré (C41), la fenêtre reste sur l'écran d'accueil ; la reprise est enregistrée comme à la fermeture d'un fichier.
- **C85** *(borne)* GIVEN un dossier de 100 000 entrées THEN l'énumération est bornée (borne à fixer, par exemple 10 000) et ne gèle pas l'interface.

Sécurité et vie privée : « ouvrir l'emplacement » passe par l'API du shell (`SHOpenFolderAndSelectItems`), **jamais** par une ligne de commande construite avec le nom (injection) ; les noms de fichiers du dossier sont des entrées non fiables (caractères de contrôle, chemins réseau : même politique que `checked_path`, `cmdline.rs:91`) ; le chemin du dossier n'est jamais journalisé (C29) ; le filtre d'exclusion (2.7) s'applique.
Langues : **C104** (messages de C82 et C83).
Hors périmètre : liste de lecture (#77, passée au lot son, D9), **ouvrir un dossier comme liste de lecture et le panneau de la liste (lot son, D20)**, tri configurable, lecture récursive. Alternatives écartées : lancer `explorer.exe /select,<chemin>` (injection par le nom de fichier) ; ordre par date (instable, surprenant). Dépendance : aucune nouvelle (`std::fs::read_dir`, feature `UI_Shell` déjà active dans `utsushi-app`).

**État (2026-12-12, branche `feat/lot2-2-4-suivant`).** Fait : C81 à C85 (`utsushi_app::folder`, `utsushi_app::location`, quatre actions `next-file`, `previous-file`, `open-location`, `close-file` avec `Ctrl+PageSuivante`, `Ctrl+PagePrécédente`, `Ctrl+E`, `Ctrl+W`), `Model::report` et `Model::notice_shown`, deux genres d'erreur (`FolderUnreadable`, `LocationFailed`) traduits en français et en anglais (C104). Écarts au cadrage : (1) **C82, « le fichier courant reste »** : le gabarit d'erreur du lot 1 remplace la vidéo et la ferme ; avec une vidéo ouverte, l'erreur s'affiche donc par-dessus (lecture en pause, vidéo masquée, Échap la ferme), sans fermer le fichier ni perdre la position ; sans vidéo c'est l'erreur ordinaire. (2) **C85** : la borne de 10 000 s'applique aux **entrées lues** du dossier (tous types), pas aux seules vidéos ; au-delà, le fichier affiché est gardé dans la liste mais ses voisins au-delà de la borne ne sont pas vus. (3) **Aucun bouton** : 2.4 n'a pas de maquette et n'ajoute que des touches (D15). **Filtre d'exclusion (2.7)** : 2.4 n'en dépend pas et ne le code pas ; « suivant » et « précédent » ouvrent par `open_path`, donc par `Data::on_started` et `on_leave` : tout filtre placé dans `Data` s'y applique sans changement ici, et 2.4 n'écrit ni ne journalise aucun chemin. Non vérifié : un vrai dossier de 100 000 entrées, un vrai clavier, la liste de lecture (D20, lot son).

### 2.6 Fenêtre : toujours au-dessus, position et taille, plein écran au démarrage, vue minimale (#71, 3 j, maquette : section « Fenêtre » des préférences et vue minimale)

- **C86** *(erreur)* GIVEN une position mémorisée hors de tout écran WHEN le lecteur démarre THEN la fenêtre s'ouvre sur l'écran principal, à une taille dans les bornes (minimum 640 x 420, `lecteur.slint:25-29`).
- **C87** *(vie privée)* GIVEN le mode privé WHEN la fenêtre est déplacée puis fermée THEN rien n'est écrit (`recording_allowed`, `store.rs:155`).
- **C88** GIVEN « toujours au-dessus » WHEN activé THEN la fenêtre passe au-dessus des autres et la barre du plein écran (C37) et la superposition (2.8) restent au-dessus de la vidéo.
- **C89** GIVEN « plein écran au démarrage » THEN le lecteur s'ouvre en plein écran (comme `--fullscreen`, `app.rs:299`) ; la ligne de commande l'emporte sur la préférence.
- **C90** GIVEN la vue minimale WHEN activée THEN ni barre ni panneau, la vidéo seule, et une action au clavier la quitte ; une erreur reste affichée.
- **C105** GIVEN une image zoomée (ou déplacée) dans la fenêtre WHEN la fenêtre est fermée puis rouverte THEN l'image est **ajustée à la fenêtre** (`fit_rect`, `geometry.rs:15`) ; seules la position et la taille sont retenues, et aucune clé de zoom n'existe dans les préférences v2 (le zoom lui-même est le lot 3, #74).
- **C106** *(erreur)* GIVEN l'écran où la fenêtre a été fermée n'existe plus (débranché, ou disposition des écrans changée) WHEN le lecteur démarre THEN la fenêtre s'ouvre sur l'écran principal, entièrement visible, à une taille dans les bornes (minimum 640 x 420) et **sans erreur affichée** ; GIVEN la position retenue encore valide sur la disposition actuelle THEN elle est reprise telle quelle. Les préférences ne gardent **aucun identifiant d'écran** : le contrôle se fait sur la géométrie des écrans présents (C86 en est le cas général, celui-ci le scénario du débranchement).
- **C91** GIVEN un fichier de préférences v1 WHEN le lecteur v2 démarre THEN la migration est sans perte (`prefs.rs:194`, table de migrations aujourd'hui vide) ; un fichier v2 lu par un lecteur v1 est refusé par la règle de version existante.

Points techniques : les entiers des préférences sont non signés sur 10 chiffres (`prefs.rs:23`, `:231`, `:276`) : une position négative (écran à gauche du principal) demande un encodage signé. Le crochet de fenêtre (2.0) est l'endroit où la position est appliquée (`app.rs:119-122`).
Langues : **C104** (préférences, vue minimale, message d'erreur éventuel).
Hors périmètre : mémorisation par fichier, positions par écran, disposition de plusieurs fenêtres, **mémorisation du zoom (D18)**. Alternatives écartées : zoom retenu d'une ouverture à l'autre (écarté par l'utilisateur, D18) ; mémoriser dans le registre (hors du dossier de données effaçable, `DONNEES-LOCALES.md`) ; une montée de version par fonctionnalité (D12). Dépend de 2.0 (la PR #88, qui branche les préférences, est fusionnée).

**État (2026-12-12, branche `feat/lot2-2-6-fenetre`).** Fait : C86 à C91, C105, C106 et C104, tests en rouge puis vert. Préférences v2 (`prefs.rs`, `WindowPlacement`, entiers signés, `Store::remember_window`), `utsushi_app::placement` (`resolve`, `capture`, `monitors`), fenêtre principale créée par la fabrique (2.0) à la place retenue, `ActionId::{ToggleAlwaysOnTop, ToggleMinimal, ExitMinimal}` avec `Ctrl+Maj+A`, `Ctrl+Maj+V` et Échap (`Context::Minimal`), section « Fenêtre » des préférences, vue minimale dans `lecteur.slint`. Écarts au cadrage, à valider : (1) **les clés `volume` et `muted` de D12 ne sont pas dans le schéma** : leur valeur et leurs bornes ne sont cadrées qu'avec 2.13, une clé inventée ici serait du travail hors cadrage ; 2.13 les ajoutera dans la même version 2 tant qu'elle n'est pas publiée, sinon ce sera une version 3 ; (2) **l'annonce « Vue minimale : Ctrl+Maj+V pour quitter » de la maquette n'existe pas** : elle passe par l'OSD, qui est 2.8 (aucune fenêtre Slint ne peut se dessiner au-dessus de la fenêtre fille de la vidéo) ; (3) la position et la taille ne sont **pas écrites avant l'acquittement du message de première utilisation** (C25) : fermer la fenêtre ne doit pas créer le fichier à la place de l'utilisateur, la place est écrite à l'acquittement ou au premier réglage changé ; (4) rien n'est retenu quand la fenêtre est en plein écran, agrandie ou réduite à la fermeture (on garde la dernière place normale) ; (5) la taille retenue est celle de la zone intérieure, la position celle du coin du cadre, et une fenêtre ouverte de force sur l'écran principal est réduite d'une marge de cadre (32 x 96 pixels) ; (6) `--fullscreen` n'a pas de contraire : « la ligne de commande l'emporte » veut dire qu'elle suffit même case décochée ; (7) la mise à l'échelle (DPI) d'un écran à l'autre n'est pas traitée (les pixels retenus sont physiques). **Non vérifié** : plusieurs écrans réels et leur débranchement (le débranchement est simulé par des rectangles d'écrans, `placement.rs`), la mise à l'échelle autre que 100 %, et le plein écran de la vue minimale à la souris. Vérifié sur la fenêtre réelle, un seul écran : `crates/utsushi-app/tests/fenetre.rs` (tests `#[ignore]`, `scripts/verify.ps1`).

**Correctif (branche `fix/position-fenetre-retenue`).** La bordure invisible de Windows (16 px au plus, à gauche et à droite) ne compte plus comme « hors écran ». Une fenêtre qui dépasse est ramenée sur l'écran qui en porte le plus ; C86 et C106 valent quand elle n'est plus sur aucun écran. Fermée en plein écran, agrandie ou réduite : la dernière place normale est retenue, recentrée sur l'écran occupé si elle était sur un autre. Aucune donnée nouvelle.

### 2.7 Filtre d'exclusion de vie privée (#72, 3 j, maquette : liste dans les préférences)

Une liste de dossiers dont les fichiers ne laissent **aucune trace** : ni récent, ni reprise, ni capture (lot 3), ni entrée de journal avec chemin. Complète le mode privé global (C26).

- **C92** GIVEN un dossier exclu WHEN un fichier de ce dossier est lu THEN aucun fichier de données n'est créé ni modifié (empreinte du dossier de données avant et après, comme C26).
- **C93** *(erreur)* GIVEN un chemin d'exclusion invalide, relatif, inexistant ou trop long (plus de 1 024 caractères, comme les récents, `recent.rs:12-14`) THEN il est refusé avec un message et les préférences et la liste restent valides.
- **C94** *(droits et contournements)* GIVEN le dossier `D` exclu WHEN le fichier est atteint par un sous-dossier, un chemin avec `..`, une casse différente, une jonction ou un nom court 8.3 THEN il est exclu (comparaison sur le chemin canonique) ; un dossier voisin au préfixe commun (`D2` pour `D`) **n'est pas** exclu.
- **C95** GIVEN un dossier ajouté à la liste alors que des récents en viennent THEN ils sont retirés immédiatement ; l'interface dit que la **reprise** (identifiants hachés par HMAC, sans chemin) ne peut pas être purgée dossier par dossier et propose « Effacer la reprise » (`clear_resume`, `store.rs:342`).
- **C96** GIVEN « Effacer toutes les données » (`erase_everything`, `store.rs:358`) THEN la liste d'exclusion est effacée aussi.
- **C102** *(erreur, vie privée)* GIVEN un fichier d'exclusion illisible, corrompu, trop gros (bornes proposées : 64 entrées, 64 Kio) ou d'une version inconnue THEN, **contrairement aux autres caches qu'on jette** (`DONNEES-LOCALES.md`), rien n'est enregistré tant qu'il n'est pas réparé (comme le mode privé), l'interface le dit et le fichier n'est **jamais écrasé** : jeter la liste ferait enregistrer des dossiers que l'utilisateur voulait exclure.

Le nouveau fichier est ajouté à la liste des fichiers du lot de données (`OWNED_FILES`, `store.rs:22`) pour l'effacement (C96). Points d'entrée : `note_opened`, `save_position`, `resume_position` (`store.rs:314`, `:264`, `:253`) reçoivent le chemin ; le garde commun `recents_active` ne le connaît pas.
Hors périmètre : exclusion par motif ou par extension, exclusion de réseau, purge rétroactive de la reprise. Alternatives écartées : stocker la liste dans `preferences.toml` (format sans chemin par construction, `prefs.rs:345`, et cela forcerait une montée de version en conflit avec 2.6) ; hacher la liste (impossible : il faut comparer des préfixes de chemin).
Langues : **C104** (liste, messages de C93, C95 et C102).
Dépend de 2.0 (chemin courant) ; les préférences et la reprise sont raccordées depuis la PR #88. RGPD : voir le tableau.

**État (2026-12-12, branche `feat/lot2-2-7-exclusions`).** Fait : C92 à C96, C102 et C104 (tests : `crates/utsushi-store/tests/exclusions.rs` 40, `exclusions.rs` en interne 2 (borne en octets), `data.rs` 7, `engine.rs` 1 (Debug sans chemin), `fenetre_sans_ecran.rs`, `tests/donnees.rs` 2 de bout en bout), voir `docs/DONNEES-LOCALES.md` (« Dossiers exclus ») et la menace 15 de `MODELE-MENACE.md`. Écarts au cadrage : (1) **la comparaison regarde aussi chaque dossier parent résolu** (pas seulement le chemin canonique du fichier) : sinon un fichier atteint par une jonction placée *dans* le dossier exclu et menant à l'extérieur échappait au filtre ; (2) **partage administratif local** (`\\localhost\C$`) ramené au disque local, que `canonicalize` ne résout pas ; (3) en **mode privé**, un dossier ajouté vaut pour la session sans être écrit (règle C31 appliquée à la liste) et les récents du dossier sont tout de même retirés du disque ; (4) **« Effacer l'historique » et « Réinitialiser les réglages » gardent la liste** : C96 ne vise que « Effacer toutes les données » (`erase_everything`), qui n'a toujours **pas de bouton** (voir `DONNEES-LOCALES.md`, « Reste ») : le texte de confirmation que la maquette dit devoir mentionner la liste n'existe donc pas encore, à écrire avec ce bouton ; (5) messages de la maquette 5c : le chemin n'est plus recopié dans le message (jamais de chemin dans un texte) et « n'est pas un dossier » est ajouté à « n'existe pas ou n'est pas accessible » ; (7) **corrections du second avis (Sol)** : chemin non résolu = exclu y compris pour le fichier ou un parent introuvable (un fichier absent n'est donc plus enregistré tant qu'une exclusion existe), purge des récents avant l'écriture de la liste (rejouable), borne de 64 Kio en octets à l'écriture, `Debug` de `Command::Open` sans chemin ; (6) le fichier illisible est signalé **dans les préférences seulement** (pas de bandeau sur l'écran du lecteur) : tant qu'il l'est, la liste des récents est vide et rien n'est enregistré. Non vérifié : le dialogue de dossier de Windows (modal, non piloté : seules ses options sont testées), le lien symbolique sur un poste sans droit (ignoré en local, joué par la CI Windows), les noms courts 8.3 sur un volume qui les désactive.

### 2.10 Touches multimédia et contrôles système (#70, partie 1 : lecture, pause, suivant, précédent, 3 j)

- **C97** GIVEN la lecture WHEN la touche multimédia « pause » est pressée THEN la lecture se met en pause **comme l'action nommée** (même `ActionId`, table de C39).
- **C98** GIVEN « suivant » (action de 2.4, d'où la dépendance) sans fichier suivant THEN rien ne se passe et aucune erreur n'est affichée.
- **C99** *(droits)* GIVEN une commande de contrôle système inconnue ou qui demande d'ouvrir un fichier THEN elle est ignorée : le canal n'a que lecture, pause, suivant, précédent.
- **C100** *(vie privée)* GIVEN les contrôles système affichés (verrouillage, panneau du volume) THEN ils ne montrent ni nom de fichier ni vignette (titre générique), et sont **absents** en mode privé (D16).
- **C101** GIVEN l'échec d'initialisation des contrôles système THEN le lecteur continue sans eux et le journal le dit (sans chemin).

Langues : **C104** (titre générique des contrôles système, message de C101 s'il est affiché).
Dépendance : aucune crate (features `Media` et `Win32_System_WinRT` de `windows` 0.62.2, `ISystemMediaTransportControlsInterop` sur le `HWND` existant, `app.rs:242-244`). **Non vérifié** : l'initialisation WinRT sous winit et Slint : commencer par un essai d'une heure dans le sous-lot. Hors périmètre : volume (2.13, après le son), pochette, liste de lecture. Alternatives écartées : crochet clavier global `WH_KEYBOARD_LL` (capte toutes les frappes du poste : vie privée et antivirus) ; `RegisterHotKey` (prend la touche aux autres lecteurs) ; seulement `WM_APPCOMMAND` (ne marche que fenêtre active, pas depuis le verrouillage).

## Pistes : moyen terme

### 2.1 IPC version 2 (#63, 5 j, pas de maquette)

Fait évoluer `docs/IPC.md` : message **`Seek`** distinct d'`Open` (aujourd'hui un seek est un nouvel `Open` avec époque supérieure, `docs/IPC.md:90`, et le lecteur Media Foundation est recréé, `decoder.rs:186-205`), avec un **mode** (précis ou image clé), champ de **format de pixel** (NV12 8 bits aujourd'hui ; P010 déclaré et refusé tant que non rendu), **SAR** et **rotation** dans la sonde et le pool, **pistes et chapitres** décrits dans la sonde (aujourd'hui un compteur `tracks: u8`, `message.rs:75-82`), messages `Step`, `Rate` et `Stats` **réservés** (le décodeur répond « non pris en charge » jusqu'à 2.9, 2.14, 2.16).

- **C44** *(erreur)* GIVEN un décodeur en version 1 et un principal en version 2 WHEN la poignée de main a lieu THEN la version est refusée avec `UnsupportedVersion`, le fils est arrêté, et le lecteur affiche « composant incompatible » et reste utilisable (D11).
- **C45** GIVEN un `Seek` précis à 90 s THEN la première image livrée a un `pts` d'au moins 90 s (C3) et l'époque est incrémentée ; GIVEN un `Seek` « image clé » THEN la première image est l'image clé la plus proche **avant** la cible, plus vite que le mode précis (seuil à fixer sur mesure, base : les 1 000 seeks de 1.4).
- **C46** *(erreur)* GIVEN un `Seek` avant `Open`, une époque non croissante ou un mode inconnu THEN le message est rejeté et le fils arrêté (C15).
- **C47** *(erreur)* GIVEN une sonde qui annonce plus de pistes que `MAX_TRACKS` (64, `limits.rs:23`), des chapitres au-delà de leur borne, ou un titre de piste ou de chapitre trop long, non UTF-8 ou avec caractères de contrôle ou de sens d'écriture (BiDi) THEN il est rejeté ou assaini selon la règle fixée et le fils est arrêté si une borne est dépassée (C16).
- **C48** GIVEN un fichier avec rotation de 90 degrés et SAR 4:3 THEN la sonde et le pool les portent (valeurs bornées) et le principal les revalide ; l'**affichage** tourné reste au lot 3 (#74).
- **C49** *(erreur)* GIVEN un format de pixel P010 déclaré THEN le principal répond `UnsupportedFormat` typé, sans plantage.

Sécurité : toute valeur reçue d'un fils est bornée et revalidée (C15, C16) ; les **chaînes de pistes et de chapitres** viennent du fichier : jamais dans les journaux, jamais interprétées. Menaces 2, 3 et 13 de `MODELE-MENACE.md`. Hors périmètre : AppContainer (lot 2c), décodage audio, rotation affichée, HDR. Alternatives écartées : négociation de version par plage (aucun cas d'usage, D11) ; un message `Seek` imbriqué dans `Open` (garde le défaut actuel : relire le fichier à chaque seek) ; encodage de type `postcard` (D4 l'a écarté au lot 1).
**Écarts constatés en 2.1 (réalisation, `docs/IPC.md`)** : (1) un **seul `Open`** par session, le `Seek` ne porte pas de poignée de fichier ; (2) `MAX_FRAME_LEN` passe à 16 Kio **pour la sonde seule**, les autres messages restent à 256 octets (`MAX_CONTROL_FRAME_LEN`) ; (3) `Step`, `Rate` et `Stats` portent seulement l'époque (et la vitesse en millièmes, de 250 à 4000, pour `Rate`) : leur charge finale sera décidée par 2.9, 2.14 et 2.16, ce qui incrémenterait la version ; le décodeur répond `Error(NotSupported)` ; (4) les titres sont **refusés** par le principal et **assainis** par le producteur (règle fixée pour C47) ; (5) la sonde décrit **toutes** les pistes (nature, langue, nom du handler) et les chapitres de la boîte `chpl` ; (6) le format de pixel de la sonde reste `Unknown` (le décodeur annonce le réel) ; (7) le principal revalide le pool (`map::check_pool`) : P010 donne `Unsupported` (C49) ; (8) ajout du genre d'erreur `ErrorKind::Incompatible` (C44).

Dépend du lot 1 (1.2, 1.4, 1.5). **Bloque** 2.9, 2.14, 2.15, 2.16, le confinement. Peut commencer **tout de suite** : crates `utsushi-ipc`, `utsushi-process`, `utsushi-media`, `utsushi-analyze`, peu de conflit avec l'interface (`engine.rs` seulement).

### 2.2 Instance unique et transmission de la commande (#64, 4 j, pas de maquette)

Un second lancement (`utsushi.exe fichier`, association de fichiers plus tard) envoie sa `Command` (`cmdline.rs:20-27`, grammaire figée par C42) à l'instance ouverte, puis se ferme, sauf `--new-window` (sans effet au lot 1, `cmdline.rs:25`). Canal : **tube nommé local, sans socket réseau** (C18 : un tube nommé n'est pas un socket TCP ou UDP ; le test doit le dire).

- **C50** GIVEN une instance en cours WHEN `utsushi.exe ZZ-TEST-b.mp4` THEN l'instance ouvre le fichier, passe au premier plan, et le second processus se termine avec le code 0 en moins de 2 s.
- **C51** GIVEN `--new-window` THEN une instance indépendante démarre et le canal n'est pas utilisé.
- **C52** *(droits)* GIVEN un client d'un **autre compte**, ou de niveau d'intégrité inférieur (processus bridé) WHEN il se connecte THEN le système refuse l'accès (liste de contrôle d'accès du tube limitée au compte courant), l'instance reste vivante, rien n'est lu.
- **C53** *(erreur)* GIVEN un message malformé, **surdimensionné** (au-delà de 32 767 unités de chemin plus l'en-tête, comme `cmdline.rs:12`) ou trop lent WHEN il est reçu THEN il est rejeté, la connexion fermée, l'instance reste vivante, aucun chemin n'est journalisé (C29).
- **C54** *(instance bloquée)* GIVEN une instance qui ne prend pas la commande (interface qui ne la prend pas en 1,2 s) WHEN un second lancement a lieu THEN le serveur répond « abandonnée » en moins de 2 s et le second lancement démarre **normalement** avec sa propre fenêtre, l'événement étant journalisé sans chemin ; GIVEN un processus serveur **entièrement figé** (aucune réponse) WHEN un second lancement a lieu THEN il **n'ouvre rien** : au bout d'une garde de sécurité de **30 s** il affiche « une instance d'Utsushi est ouverte mais ne répond pas » et sort avec un code non nul (3), car il n'ouvre jamais seul sur un simple délai (un seul « ouvrir », D13 : le fichier ne s'ouvre au plus qu'une fois). La connexion et l'envoi restent bornés à 2 s. *(Écart au cadrage initial « une instance qui ne répond pas dans 2 s : il démarre normalement », aligné le 2026-12-13 sur le comportement réel : voir `docs/INSTANCE-UNIQUE.md`, écarts 9 et 10.)*
- **C55** *(pré-création)* GIVEN un tube du même nom déjà créé par un autre processus WHEN l'instance démarre THEN la création avec `FILE_FLAG_FIRST_PIPE_INSTANCE` échoue, l'instance fonctionne sans canal et le journal le dit ; aucun chemin n'est envoyé à un tube dont on n'est pas le créateur.
- **C56** *(erreur)* GIVEN un chemin reçu invalide (`checked_path`) THEN le message d'erreur est le même que celui d'un fichier ouvert au clavier (C8 à C11) et l'instance reste utilisable.

**Frontière de confiance nouvelle** : un autre processus du **même compte** parle au principal. Ce que la commande peut faire est borné par D13 (ouvrir, plein écran) ; elle reçoit un **chemin**, donc entrée non fiable. À traiter dans `MODELE-MENACE.md` dès le cadrage (menace 14 à ajouter, section « Entrées non fiables », schéma des frontières) et dans la ligne « Utilisateur vers principal » de la table de sécurité (`LOT-1.md:155`). Point de focus : le second processus autorise le premier plan (`AllowSetForegroundWindow`), sans quoi Windows refuse de remonter la fenêtre.
Hors périmètre : pilotage complet par le canal (D13), association de fichiers (#80, lot 4), plusieurs fenêtres dans un processus. Alternatives écartées : socket local (interdit, C18) ; mutex nommé avec message de fenêtre `WM_COPYDATA` (n'importe quelle fenêtre de la session peut en envoyer, pas de contrôle du compte ni d'intégrité) ; fichier verrou et sondage (latence, état à nettoyer).
Langues : **C104** si un message est affiché à l'utilisateur (le journal n'est pas une interface).
Dépendance : aucune crate (`Win32_System_Pipes` est déjà activée dans `utsushi-process` ; `utsushi-app` l'activerait, avec `Win32_Security` et sans doute `Win32_Security_Authorization` pour la liste de contrôle d'accès). Parallélisable avec tout le reste (module à part, démarrage de `main`).

### 2.5 Boucle A-B, boucle du fichier et action de fin de lecture (#68, 3 j, maquette : repères sur la barre et menu de fin)

- **C57** GIVEN A à 10 s et B à 20 s WHEN la lecture atteint B THEN elle reprend à A sans image antérieure à A (C3) ; l'écart entre l'image affichée à B et la première à A est mesuré et reste sous une borne à fixer (le seek par `Open` coûte plus que le `Seek` de 2.1 : voir la dépendance).
- **C58** *(erreur)* GIVEN B antérieur à A, ou B posé hors de la durée THEN la saisie est refusée avec un message et les repères restent inchangés.
- **C59** GIVEN « boucle du fichier » WHEN la fin est atteinte THEN la lecture reprend à 0 ; après 1 000 boucles le nombre de poignées du décodeur est stable (la fuite HEVC de `DECODAGE.md:72` ne concerne pas H.264).
- **C60** GIVEN l'action de fin « fichier suivant » WHEN la fin est atteinte et qu'un suivant existe THEN il s'ouvre ; sans suivant la lecture s'arrête sans erreur ; « fermer » et « quitter le lecteur » (fermeture normale, ressources libérées) idem.

Hors périmètre : **extinction du poste** (écartée, `COMPARAISON-MPC-HC.md`), mémorisation des repères ou de l'action de fin (aucun stockage : zéro donnée à effacer), boucle par chapitre. Alternatives écartées : repères A et B mémorisés par fichier (donnée liée à un chemin, à cadrer avec le filtre 2.7) ; boucle par le décodeur (inutile avant 2.1).
Langues : **C104** (repères, menu « à la fin de la lecture », message de C58).
Dépend de 2.3 (affichage du temps, actions) et de 2.4 (« fichier suivant »). Souple : 2.1 améliore la reprise à A.

**État (2026-12-13, branche `feat/lot2-2-5-boucles`).** Fait : C57 à C60 et C104. Logique dans le modèle (`Model::position` rend le seek de boucle A-B, `Model::ended` rend la reprise à 0 ou l'action de fin, `Effect::Quit` nouveau), dix actions nouvelles (contexte `EndChoiceShown`), `KeyCode::Backspace`, repères sur les deux barres de position (`SeekBar`), rangée de choix `ui/fin.slint`, badges et message de C58 dans la barre, câblage dans `app.rs` (fin du flux : la reprise du fichier ne passe pas par `leave_current`). Tests : `crates/utsushi-ui/tests/boucles.rs` 40, `fenetre_sans_ecran.rs` étendu (focus, Tab, langues), `crates/utsushi-app/tests/boucles_moteur.rs` 2 (`#[ignore]`, GPU hors écran) : écart B -> A mesuré **18 ms** (borne proposée **500 ms**, à valider), poignées du décodeur **702 -> 694** après 1 020 boucles (budget +12, celui de C4). Écarts au cadrage : (1) la touche d'effacement des repères n'était pas tranchée (« à choisir », maquette) : `Ctrl+Retour arrière` appliqué (recommandation de la maquette, `Ctrl+Alt` écarté car AltGr) ; sous Windows `Ctrl+H` arrive comme le caractère de Retour arrière et efface donc aussi les repères ; (2) `Ctrl+Maj+F` proposé pour ouvrir la rangée de choix (D15 ne donne pas de touche à cette ouverture, le bouton seul était maquetté) ; (3) B égal à A refusé comme B avant A (une plage vide bouclerait sans fin) ; poser A à ou après B retire B ; B seul est permis (badge symétrique) ; (4) la boucle du fichier l'emporte sur l'action de fin ; boucle et action de fin sont des réglages de session (gardés d'un fichier à l'autre), les repères sont effacés à chaque nouveau fichier ; (5) le choix de fin se pilote par gauche/droite (rangée horizontale), Entrée, Échap. Non vérifié : aspect à l'écran (maquette validée), frappe réelle au clavier de Windows, « fichier suivant » et « quitter » réels à la fin du flux dans l'exécutable (câblage couvert par les tests du modèle et par 2.4), suite GPU complète de `verify.ps1`.

### 2.8 Superposition de texte et OSD (#73, 4 j après le spike, maquette : OSD)

Mise en oeuvre de la recommandation de [SUPERPOSITION.md](SUPERPOSITION.md) : **une** fenêtre Slint possédée, transparente, sans activation, insensible à la souris, posée sur la zone vidéo (rectangle `fit_rect`, `geometry.rs:15`), pour l'OSD (« +5 s », vitesse, volume), puis l'indicateur de débit (2.16) et, au lot 3, les sous-titres texte (#5). **Le micro-spike de l'issue #73 a tranché : GO sous conditions** (voir « Résultat du spike » plus bas).

- **C61** GIVEN la fenêtre de superposition WHEN la fenêtre du lecteur est déplacée, redimensionnée ou passée en plein écran THEN elle suit sans décalage visible (seuil mesuré par le spike) et ne prend **jamais** le focus (`GetForegroundWindow` inchangé).
- **C62** *(erreur)* GIVEN un échec de création de la fenêtre transparente THEN le lecteur continue sans OSD et le dit au journal (message discret non bloquant, à maquetter).
- **C63** GIVEN l'action « avancer de 5 s » THEN l'OSD affiche « +5 s » pendant une durée courte (valeur à valider en maquette) puis disparaît ; deux changements rapides **remplacent** le texte sans empiler ; un texte trop long est borné en largeur.
- **C64** *(souris et clavier)* GIVEN la superposition THEN un clic la **traverse** jusqu'à la fenêtre du lecteur (`WS_EX_TRANSPARENT`) et elle est **absente de l'ordre de Tab** (C37 : fenêtre possédée sans activation).
- **C65** *(contraste)* GIVEN un des trois thèmes (sombre, clair, contraste élevé) THEN le texte de l'OSD est posé sur un **fond opaque** aux couleurs du thème (la transparence ne sert qu'autour du bandeau), pour que le contraste ne dépende pas de la vidéo (`theme.rs:22`).

Menaces : le texte affiché peut venir du fichier (titres de piste ou de chapitre, plus tard sous-titres) : toujours via Slint (pas de balisage interprété), jamais journalisé. **Dépendance** : aucune si l'option B tient. Si le spike conclut NO GO, option A (couche dans la passe wgpu) avec décision sur une bibliothèque de texte : candidate **`cosmic-text`** (déjà citée par S4 ; licence, maintenance et audit **à vérifier** avant de la proposer ; **non vérifié ici**).
Hors périmètre : sous-titres (#5), indicateur de débit (2.16), OSD du volume (2.13), animations. Alternatives écartées : texte dessiné par Slint dans la fenêtre principale (impossible : la fenêtre fille wgpu est toujours au-dessus, `SUPERPOSITION.md`) ; couche wgpu d'emblée (dépendance de texte et deux rendus du texte).
Langues : **C104** (textes de l'OSD ; la fenêtre de superposition a ses `.slint` dans `crates/utsushi-ui/ui/` ou le balayage du test est étendu).
Dépend de 2.0 ; le spike #73 est en GO (PR #90). Le sous-lot **débloque** 2.11, 2.13, 2.16.

**État (2026-12-12, branche `feat/lot2-2-8-osd`).** Fait : C61 à C65 et C104. Logique pure `utsushi_ui::osd` (`OsdMessage::Skip`, `Osd`, `OSD_DURATION` 1,5 s), `Effect::Osd` émis par `Model::seek_by` après le `Seek`, fenêtre `OsdWindow` (`ui/osd.slint`, bandeau borné à 62 % de la largeur, fond opaque `surface-raised`, liseré `accent`), `utsushi_app::osd::Overlay` (fenêtre possédée, transparente, clic traversant, jamais activée, masquée et montrée par `ShowWindow`, recalée par `SetWindowPos` sur le rectangle d'écran de la fenêtre fille de la vidéo), branchée dans `app.rs` (déplacement, redimensionnement, plein écran, thème, relance de la boucle après un échec de création). Mesure du coût (médiane de 3 passages en release, 1080p60 de synthèse, processus du lecteur sans les fils de décodage) : témoin 2,5 % d'un cœur, superposition visible et immobile 3,1 %, texte changé toutes les 500 ms 4,1 %, texte changé à chaque tour de 16 ms (pire cas) 5,6 % ; mémoire résidente +5 Mo en fenêtre, +21 Mo en plein écran. Écarts au cadrage : (1) l'échec de création s'écrit au journal par l'événement existant `operation-failed` avec l'opération fixe `osd-window` (pas de nouvelle variante `Event` : l'énumération reste fermée) et la fenêtre principale affiche un message non bloquant « Fermer » (C62, texte à valider) ; (2) `Effect::Osd` vit dans `model.rs` ; (3) le texte anglais dit « sec » (« +5 sec ») parce que le test de traduction exige que les deux langues diffèrent ; (4) `MAX_WIDTH_PERCENT` n'existe pas en Rust : le 62 % est dans `osd.slint` seul ; (5) le point 9 du spike (`SUPERPOSITION.md`, confié à un autre agent) n'est pas fait ici. Non vérifié : DPI réel autre que 100 %, vrai clic de souris à travers la superposition (vérifié par les styles et `WindowFromPoint`), composition visuelle réelle (déjà validée par l'utilisateur au spike), plein écran de production (mesuré seulement par le banc `superposition_cout`), frappe au clavier réel (touche postée sur la fenêtre du lecteur).

### 2.9 Image par image vers l'avant (#66, 2 j, pas de maquette)

Action « image suivante » : le décodeur livre **une** image puis le lecteur reste en pause (message `Step` de 2.1). L'arrière est un autre chantier (#79, lot 4).

- **C66** GIVEN une vidéo en pause WHEN l'action est répétée 10 fois THEN exactement 10 images consécutives sont affichées (`pts` strictement croissants), sans saut ni doublon.
- **C67** GIVEN la dernière image WHEN l'action est répétée THEN rien ne change et aucune erreur n'est affichée.
- **C68** GIVEN une lecture en cours WHEN l'action est déclenchée THEN la lecture se met en pause puis avance d'une image.
- **C69** *(erreur)* GIVEN un `Step` hors séquence (avant `Open`, en cours de seek) THEN il est rejeté et le fils arrêté (C15).

Hors périmètre : arrière. Alternatives écartées : avancer par `Seek` précis à `pts + 1 image` (coûteux, et faux avec une fréquence d'images variable). Dépend de 2.1. Parallélisable avec 2.11.

**État (2026-12-13, branche `feat/lot2-2-9-image-par-image`).** Fait : C66 à C69 et C76. Le décodeur exécute `Message::Step { epoch }` (budget d'une image puis attente, silencieux en fin de flux, `Error(Internal)` avant `Open` ou sous une autre époque) ; le chien de garde (`Watchdog`) arme 20 s à l'envoi du `Step` puis suspend le délai d'image une fois l'unique image reçue ; nouvelle action `ActionId::StepFrame` (`step-frame`, `Ctrl+Droite`, D15), `Effect::StepFrame` et `Command::StepFrame` dans le moteur (consomme d'abord les images déjà en file tout en figeant le décodeur, n'envoie jamais `Step` avant le pool ni en cours de seek, et relance la lecture libre par un `Seek` précis à `pts + 1 µs` à la reprise). Aucun texte d'interface nouveau (pas de maquette, aucun `@tr` ajouté). Non vérifié : frappe réelle `Ctrl+Droite` au clavier de Windows, flux à fréquence d'images variable réel.

### 2.11 Vitesse de lecture, partie vidéo (#69, partie 1, 2,5 j, maquette : indicateur et choix de la vitesse)

Vitesse de 0,25x à 4x. Le cadencement est dans le principal (`Pacer`, `crates/utsushi-render/src/pacer.rs:1-3`) : la partie vidéo ne demande **pas** de message IPC (**inférence**, à confirmer au sous-lot) ; `rate` de 2.1 sert à la partie son (2.14).

- **C70** GIVEN une vidéo de 10 s WHEN la vitesse est 2x THEN la lecture dure 5 s avec une tolérance fixée sur mesure (proposition : 5 %), les images jetées restant sous une borne.
- **C71** *(borne)* GIVEN une vitesse hors bornes THEN elle est ramenée à la borne et l'OSD le dit.
- **C72** *(erreur)* GIVEN une vitesse que le décodeur ne tient pas (4x en 1080p60 demande 240 i/s) THEN la vitesse effective est ramenée au maximum mesuré et l'OSD indique la vitesse réelle.
- **C73** GIVEN l'ouverture d'un autre fichier THEN la vitesse revient à 1x (non mémorisée : pas de lecture à 4x par surprise ni de donnée à stocker).

Hors périmètre : correction de hauteur (2.14), accélération au-delà de 4x. Alternatives écartées : vitesse mémorisée entre fichiers. Langues : **C104** (indicateur et choix des vitesses, texte de C71 et C72).
Dépend de 2.0 et 2.8 (OSD).

### 2.16 Indicateur continu du débit (#4, 2,5 j, maquette : bloc de débit)

Débits vidéo et (après le son) audio, à la demande, mis à jour chaque seconde, affichés par la superposition ; `Ctrl+Maj+D` (D15 ; `Ctrl+I` est évité, voir plus haut ; `INTERFACE.md:61` dit seulement que la touche du débit n'est pas liée, et `LOT-1.md:146` et `:152` la renvoient au lot 2).

- **C74** GIVEN une lecture WHEN l'indicateur est activé THEN le débit vidéo est affiché et mis à jour chaque seconde ; désactivé, il n'a **aucun coût** mesurable.
- **C75** *(erreur)* GIVEN un débit inconnu (flux sans taille d'échantillon) THEN « - » est affiché, sans erreur.

Langues : **C104** (bloc de débit, « - » de C75).
Dépend de 2.1 (message `Stats` réservé) et de 2.8. Hors périmètre : débit audio avant le son, statistiques techniques détaillées. Alternative écartée : mesurer côté principal (il ne voit pas les octets du flux).

## Gros chantiers

### Le son et le confinement (hors des fonctions MPC-HC, **lots séparés décidés le 2026-12-11** : D9 et D10)

**Le cadrage initial les place dans le lot 2** (`docs/CADRAGE.md:187`, `docs/LOT-1.md:45-46`). Ils ne sont **pas** des issues #63 à #73 et chacun est assez gros pour avoir son propre document :

- **Futur lot son (lot 2b, D9)** : il couvre en plus **la lecture de fichiers audio seuls, les listes de lecture (playlists) et la performance en critère prioritaire (latence, CPU, mémoire, démarrage)**, avec des seuils mesurés à fixer au cadrage ; ces trois points s'ajoutent aux sous-lots suivants et ne sont **pas encore chiffrés**. Sous-lots déjà identifiés : 2.12 décodage audio, sortie WASAPI, **horloge audio maître** (#24 : dérive A/V sous un seuil, proposition 40 ms ; aucune image antérieure à la cible après seek) et chaîne de sonie de #7 (downmix, voix claires, mode nuit, -18 LUFS : tout validé par S1) ; 2.13 volume et muet (`Ctrl+molette` ou `Ctrl+Haut` et `Ctrl+Bas`, volume hors bornes ramené à la borne, clés `volume` et `muted` des préférences v2) ; 2.14 vitesse avec **hauteur corrigée** ; 2.15 choix de la piste audio (#6, changement sans redémarrage, piste non décodable : message et piste courante conservée, **mémoire du choix à cadrer avec les cinq questions RGPD**, par exemple une langue préférée dans les préférences plutôt qu'un choix par fichier). Effort : 12 à 18 j pour 2.12, puis 2, 3,5 et 3 j. **Demandes de l'utilisateur du 2026-12-12 reçues par ce lot (D20), non cadrées** : ouvrir un **dossier comme liste de lecture** ; un **panneau de la liste de lecture** (fichier en cours repéré, clic pour passer à un autre fichier, maquette à faire). Ni l'une ni l'autre n'est dans 2.4. Les sous-lots à interface du lot son suivent **C104** (français et anglais).
- **Dépendances du son** : celles de S1, déjà passées au `cargo deny` du spike mais **jamais validées par l'utilisateur** : `symphonia` (MPL-2.0), `ebur128`, `rubato`, `cpal` 0.18 (WASAPI), `oxideav-ac3` 0.0.12 (MIT, très jeune : fuzzing exigé, `s1-audio/RAPPORT.md:67`) et `oxideav-core`. Licences, comptes de `unsafe` et maintenance : `spikes/s1-audio/RAPPORT.md:64-67` et `deny.toml`. **Aucune n'est ajoutée sans l'accord de l'utilisateur, et chacune est validée une par une** (D9). Hors du son : AAC plus de deux canaux, DTS, TrueHD, Opus (no-go de S1).
- **Hauteur du son (2.14, D17)** : `rubato` ne fait pas de changement de durée. Pistes : (a) algorithme maison (WSOLA, environ 300 lignes, testé par mesure de hauteur), **sans dépendance** ; (b) crate `wsola` (Rust pur, MIT d'après sa page docs.rs, très jeune) ; (c) `signalsmith-stretch` ou `ssstretch` (liaisons à une bibliothèque C++, licence de la bibliothèque amont **non vérifiée**, compilateur C++ dans la chaîne). Maintenance et audit **non vérifiés** pour (b) et (c). Recommandation : un micro-spike de qualité (voix à 0,5x, 1,5x et 2x) avant de choisir.
- **Confinement AppContainer (lot 2c, #9, #27)** : **après le protocole IPC v2 (2.1), la performance prime (D10)** : le cadrage mesure le coût du confinement (démarrage, ouverture, seek, CPU, mémoire) et fixe un seuil à ne pas dépasser. Décodeur dans un AppContainer sans capacité, liste blanche des MFT. Le micro-spike 1.2a a fait décoder par un fils dans un AppContainer sans capacité, ouverture par poignée seulement (`spikes/s12a-poignee/RAPPORT.md:8-9`) ; Media Foundation **hors paquet MSIX** reste noté « non vérifié » par `MODELE-MENACE.md:66` : à réconcilier avant le sous-lot. À faire **après** 2.1. Effort : 8 à 12 j (non mesuré).

## Dépendances entre sous-lots

```mermaid
flowchart TD
  B88[PR 88 fusionnee] --> S0[2.0 Socle]
  S0 --> S3[2.3 Navigation]
  S0 --> S4[2.4 Fichiers]
  S0 --> S6[2.6 Fenetre]
  S0 --> S7[2.7 Exclusion]
  S0 --> S10[2.10 Touches multimedia]
  S4 --> S10
  S0 --> S8[2.8 OSD]
  SP[Spike 73 GO] --> S8
  S3 --> S5[2.5 Boucle A-B]
  S4 --> S5
  S8 --> S11[2.11 Vitesse video]
  S8 --> S16[2.16 Debit]
  S1[2.1 IPC v2] --> S9[2.9 Image par image]
  S1 --> S16
  S1 --> SON[Bloc son 2.12 a 2.15]
  S8 --> SON
  S11 --> SON
  S1 --> C[Confinement AppContainer]
  S2[2.2 Instance unique]
```

2.1 et 2.2 n'ont **aucun** prédécesseur dans ce lot. Le diagramme est une vue de planification, pas un processus métier (pas de BPMN).

## Découpage en vagues parallélisables

| Vague | Sous-lots lancés ensemble | Bots | Condition de départ |
|---|---|---|---|
| 1 | **2.0**, **2.1**, **2.2** (trois domaines disjoints : socle de l'interface, crates IPC, démarrage et canal) | 3 | PR #88 fusionnée (fait) ; 2.1 et 2.2 n'en dépendent pas ; maquettes 2.3, 2.5, 2.6, 2.7, 2.8, 2.11, 2.16 validées en parallèle par l'utilisateur |
| 2 | **2.3**, **2.4**, **2.6**, **2.7**, **2.8** | 5 | 2.0 fusionné ; maquette de chacun validée (2.4 n'en a pas) ; **spike #73 en GO** pour 2.8 |
| 3 | **2.5**, **2.9**, **2.10**, **2.11**, **2.16** | 5 | 2.3 et 2.4 (pour 2.5), 2.4 (pour 2.10), 2.1 (pour 2.9, 2.16), 2.8 (pour 2.11, 2.16) fusionnés |
| 4 | Lot son (audio seul, playlists, performance ; après 2.1, 2.8 et 2.11) ; confinement (après 2.1, indépendant du son) | à cadrer, **chacun dans son propre lot** | D9 et D10 tranchés le 2026-12-11 ; cadrages à faire |

**Fichiers chauds** (touchés par presque tous les sous-lots, donc conflits textuels certains) : `crates/utsushi-ui/src/actions.rs` (table), `model.rs` (`Effect`, `Model::perform`, `match` exhaustif), `crates/utsushi-ui/ui/texts.slint` et les deux `.po` (44 entrées avant la PR #88, qui en a ajouté : 53 textes d'après sa description), `lecteur.slint`, `crates/utsushi-app/src/engine.rs` et `app.rs`, `CHANGELOG.md`. Règles : chaque sous-lot ajoute ses lignes dans **un bloc à lui** (pas de réordonnancement), **rebase avant la PR**, fusions **une à la fois** par le coordinateur, le test de cohérence des traductions (`tests/traductions.rs`) et `table_unique` servent de garde. 2.0 existe pour sortir les conflits de structure ; les conflits d'ajout restent à gérer.

## Sécurité par conception

| Frontière | Qui appelle | Données reçues | Si détourné |
|---|---|---|---|
| **Canal de l'instance unique (nouvelle)** | autre processus du même compte (2.2) | une `Command` : un chemin, deux drapeaux | accès limité au compte courant par la liste de contrôle d'accès, taille et durée bornées, validation `checked_path`, rien de plus qu'ouvrir ou passer en plein écran (D13) |
| IPC v2 (principal et fils) | décodeur ou analyseur compromis (2.1) | `Seek`, pistes, chapitres, SAR, rotation, titres | tout est borné et revalidé (C15, C16) ; chaînes de piste assainies ; le fils est arrêté |
| Contrôles système (2.10) | toute application de la session | lecture, pause, suivant, précédent | liste fermée d'actions ; aucune action d'ouverture ; aucune métadonnée publiée |
| Dossier du fichier (2.4) | le système de fichiers | noms de fichiers | entrées non fiables ; énumération bornée ; pas de ligne de commande construite |
| Superposition (2.8) | principal seul | texte à afficher | fenêtre sans focus ni souris ; texte jamais interprété ni journalisé |

Menaces touchées de `MODELE-MENACE.md` : 2, 3, 7, 12, 13 ; **une menace 14 à ajouter** (commande reçue d'un autre processus du compte). Avant de coder, à chaque sous-lot : qui peut appeler la fonction, avec quelles données, que se passe-t-il si elle est détournée.

## Les cinq questions de vie privée (RGPD)

| Traitement | Quelle donnée | Pourquoi | Qui la voit | Combien de temps | Comment l'effacer |
|---|---|---|---|---|---|
| Filtre d'exclusion (2.7) | chemins de dossiers **en clair** (donnée personnelle locale) | ne laisser aucune trace de certains dossiers | l'utilisateur, localement ; aucun journal ni réseau | jusqu'à suppression d'un dossier de la liste | suppression ligne à ligne ; « Effacer toutes les données » (C96) ; fichier dans le dossier de données |
| Fenêtre (2.6) : position, taille, « toujours au-dessus », « plein écran au démarrage » | quatre entiers et deux booléens (**pas de zoom**, D18) | retrouver la fenêtre | l'utilisateur | jusqu'à effacement des préférences | effacement des préférences ; **rien n'est écrit en mode privé** (C87) |
| Fichier suivant et précédent (2.4) | chemin du dossier, en mémoire seulement | passer au fichier voisin | le processus principal | durée du fichier ouvert | fermeture du fichier ; jamais écrit, jamais journalisé (C29) |
| Instance unique (2.2) | chemin d'ouverture **en transit** dans le tube | transmettre la commande | l'instance destinataire seulement | le temps du message | aucun stockage ; jamais journalisé |
| Contrôles système (2.10) | aucune métadonnée (D16) | commandes multimédia | le système, qui n'en reçoit pas | sans objet | sans objet ; désactivés en mode privé |
| Journal local (2.2, 2.4, 2.8, 2.10) | événements fixes **sans chemin ni titre** (`journal.rs:19-26`, énumération fermée) : instance non jointe, tube refusé, fenêtre transparente non créée, contrôles système indisponibles | diagnostiquer sans exposer d'information | l'utilisateur | rotation du journal existant (32 Kio) | effacement du journal ; **jamais écrit en mode privé** ; `DONNEES-LOCALES.md` à mettre à jour avec les nouveaux événements |
| Volume et muet (2.13, lot 2b) | deux réglages, non personnels | retrouver le réglage | l'utilisateur | jusqu'à effacement des préférences | effacement des préférences |
| Choix de piste audio (2.15, lot 2b) | à cadrer (langue préférée plutôt que choix par fichier) | piste retrouvée | l'utilisateur | à cadrer | à cadrer |

Boucle A-B, action de fin, vitesse, mode temps restant : **aucun stockage** (volontairement, voir 2.5, 2.11, 2.3).

## Maquettes à produire (tout ce qui se voit à l'écran)

À maquetter et faire valider **avant** de coder, en HTML comme le sous-lot 1.0 (`docs/maquette/`) :

1. **OSD** : « +5 s », vitesse, volume, bloc de débit, message de défaut non bloquant, dans les trois thèmes et en plein écran (2.8, 2.11, 2.16, 2.13).
2. **Aller à un temps** : boîte de saisie, message d'erreur, affichage du temps restant (2.3).
3. **Repères A et B** sur la barre de position, menu « à la fin de la lecture » (2.5).
4. **Préférences** : section « Fenêtre » (au-dessus, plein écran au démarrage) et liste d'exclusion (ajouter par le dialogue de dossier natif, supprimer, message d'erreur) ; **vue minimale** (2.6, 2.7).
5. **Vitesse** : indicateur et choix des vitesses (2.11).
6. **Erreurs nouvelles** : dossier illisible, instance non jointe, contrôles système indisponibles (2.4, 2.2, 2.10).

Chaque maquette est à montrer **en français et en anglais** (C104, D19). La section « Fenêtre » dit que la position et la taille sont retenues, que l'image s'ouvre toujours ajustée à la fenêtre et que rien n'est écrit en mode privé, avec le repli sur l'écran principal (C105, C106). Le panneau de la liste de lecture sera maquetté au cadrage du lot son (D20).

Sans maquette : 2.0, 2.1, 2.2, 2.4 (hors messages), 2.9, 2.10. Contrainte déjà connue : rien d'autre que la fenêtre de superposition ne peut se dessiner sur la vidéo (`SUPERPOSITION.md`), donc toute maquette de texte sur l'image passe par 2.8.

## Hors périmètre du lot 2

- **Le son, dans un lot séparé (D9, 2026-12-11)** : décodage audio, horloge maître, volume, hauteur, pistes audio, **fichiers audio seuls, listes de lecture (playlists)**, performance comme critère prioritaire (latence, CPU, mémoire, démarrage). **Annonce : un futur lot son, qui inclut audio et playlists, sera cadré à part** ; chaque nouvelle bibliothèque y est validée une à une.
- **Le confinement AppContainer, dans un lot séparé (D10, 2026-12-11)**, après le protocole IPC v2 (2.1) : la performance prime, le coût du confinement est mesuré et doit rester sous un seuil à fixer.
- **Lot 3** : sous-titres (#5, l'OSD 2.8 en est la brique), rotation, miroir et zoom (#74), capture d'image (#75), chapitres affichés (#76), raccourcis réglables (#78). La liste de lecture (#77), qui était ici, passe au **lot son** (D9, à confirmer), avec l'ouverture d'un dossier comme liste de lecture et le panneau de la liste (D20).
- **Lot 4** : image par image arrière (#79), associations de fichiers (#80), aperçu miniature (#81), réglages d'image (#82), HDR et profils ICC (#83), favoris (#84).
- Colorimétrie (#25), mise à jour (#31, réseau écarté), licence de rav1d (#33), AV1.
- Tout ce qui est écarté dans [COMPARAISON-MPC-HC.md](COMPARAISON-MPC-HC.md) (réseau, plugins, DVD, extinction du poste).
- macOS et Linux.

## Résultat du spike #73

Spike de l'issue #73 (PR #90, branche `spike/73-superposition`, `spikes/s73-superposition-transparente/RAPPORT.md`, non fusionné) : **GO pour l'option B de [SUPERPOSITION.md](SUPERPOSITION.md), sous six conditions**. Poste partagé, un seul poste, 1080p60 de synthèse (sans le décodeur Media Foundation).

- **Rendu** : alpha par pixel correct avec le moteur logiciel (texte anticrénelé, fond semi-transparent, centre à alpha 0), vérifié sans capturer le bureau (capture d'une seule fenêtre par Windows.Graphics.Capture, composition avec la vidéo hors ligne). Condition : `with_transparent(true)` dans le hook d'attributs winit ; Slint ne le demande pas sous Windows (sans cela, fond noir opaque).
- **Souris et focus** : clic traversant par `set_cursor_hittest(false)` (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) posé après la création ; premier plan jamais pris (0 fois sur 696 contrôles).
- **Coût** : CPU non distinguable du témoin pour une superposition masquée, statique ou changeant toutes les 500 ms ; **+2,3 à +3,1 points d'un cœur** au pire cas (redessin à chaque image) ; **+5 Mo** résidents en fenêtre, **+19 Mo en plein écran** ; 60 i/s, 0 image jetée.
- **Suivi** : superposition rejointe à 0 µs au déplacement, à 2,5 ms au plus au redimensionnement (un quart de période de DWM), 0 fond opaque sur 600 images composées ; plein écran fenêtré sans bordure et second écran suivis ; le plein écran **exclusif** rendrait la superposition invisible : à ne pas introduire.
- **Piège pour 2.8** : masquer et remontrer par `ShowWindow` (`SW_SHOWNOACTIVATE`), pas par `hide()` et `show()` de Slint (styles perdus). **Échec de création** : `show()` rend `Ok`, l'erreur arrive dans la boucle d'événements qui s'arrête avec `Err` : le lecteur **ne continue pas seul** ; reprise validée en relançant `slint::run_event_loop()` ; le critère C62 et le test de 2.0 (C103) doivent le couvrir.
- **Non vérifié par le spike** : un vrai changement de DPI entre deux écrans, un vrai clic de souris, le décodeur dans la mesure de CPU. **La vue finale de la vidéo avec le texte à l'écran a été vue et validée par l'utilisateur pendant les essais (2026-12-11)** ; aucune capture ne l'atteste dans le dépôt.

Conséquence : 2.8 peut partir en vague 2 sans dépendance de texte ; la vérification visuelle est validée : l'option A et `cosmic-text` ne servent plus (sauf défaut constaté plus tard).

## Non vérifié

- **Aucun effort n'est mesuré** : ce sont des ordres de grandeur d'après la taille des sous-lots du lot 1 ; le total et le calendrier avec des bots en parallèle supposent qu'un sous-lot ne bloque pas un autre au-delà des dépendances du diagramme.
- L'état du code a été relevé au commit 918d5a2 ; la PR #88 (fusionnée ensuite) l'a changé (53 textes, panneau, récents, reprise, `engine.rs`, `actions.rs`, `model.rs`) : les **numéros de ligne cités sont à revérifier** au démarrage de chaque sous-lot, et le tableau des préférences (clés, version) est à relire.
- Les **candidats de dépendance** (hauteur du son, `cosmic-text`) : licence, maintenance et audit ne sont **pas vérifiés** ici, sauf ce que les rapports de S1 et la page `docs.rs` de `wsola` en disent.
- Que le **tube nommé**, les **contrôles système (SMTC)** et `SHOpenFolderAndSelectItems` s'initialisent sous winit et Slint, et que la liste de contrôle d'accès du tube refuse bien un processus de niveau d'intégrité inférieur : à essayer au début de 2.2 et 2.10.
- Que les variantes `Ctrl+Maj+lettre` arrivent correctement de Slint sous Windows (seules `Ctrl+I`, `Ctrl+J`, `Ctrl+M` et `Ctrl+H` sont connues pour entrer en conflit avec Tab, Entrée et Retour arrière ; à tester dans 2.0).
- Issues à **mettre à jour après le choix** : #65 (D14 réduit « sauts réglables » à trois pas fixes ; `COMPARAISON-MPC-HC.md` dit aussi « sauts réglables »), #70 et #69 (scindées en deux parties par D9).
- Que la partie vidéo de la vitesse n'exige aucun message IPC (inférence d'après `pacer.rs`).
- Que `Ctrl+Maj+<` et `Ctrl+Maj+>` existent sur toutes les dispositions de clavier (D15) : à vérifier avec la table d'actions.
- **C104 à C106 non éprouvés** (cadrage seulement) : le balayage de `traductions.rs` ne lit que `crates/utsushi-ui/ui/*.slint` (relevé sur `main`, pas exécuté ici) ; le repli sur l'écran principal (C106) suppose de lire la liste des écrans présents au démarrage (API Windows ou winit), **non essayé**, y compris le cas d'un écran débranché en cours de session ; que le journal local reste hors du critère de langues (événements fixes sans interface) est une lecture du cadrage, à confirmer.
- Le comportement de MPC-HC n'a pas été relu dans son code (comme les trois rapports de comparaison).
