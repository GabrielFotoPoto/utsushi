# Lot sous-titres : cadrage (issue #5)

Statut : **cadrage validé par l'utilisateur le 16/12/2026** (maquette et six décisions, voir « Décisions validées le 16/12/2026 »), **aucun code** avant la fusion de ce document. Document vivant, mis à jour par pull request.

Maquette : [`docs/maquettes/sous-titres/sous-titres.html`](maquettes/sous-titres/sous-titres.html) (fichier autonome, FR et EN, trois thèmes, aperçu du style en direct, données fictives), **validée le 16/12/2026**.

## Intention

Issue #5 : « sous-titres externes et intégrés, style lisible et réglable ». Critère de l'issue : GIVEN un fichier avec sous-titres intégrés et un fichier externe WHEN l'utilisateur en choisit un THEN il s'affiche avec le style réglé ; GIVEN un fichier de sous-titres invalide THEN message clair et lecture non interrompue.

Décisions déjà prises et reprises telles quelles : sous-titres en Rust, analysés dans le processus **sans aucun droit** (`docs/CADRAGE.md:101`, `docs/MODELE-MENACE.md:38`) ; dessin par la **fenêtre de superposition transparente** de l'OSD, option B de `docs/SUPERPOSITION.md` (GO du spike #73, PR #90) ; zéro réseau (C18) ; aucun chemin ni texte de fichier dans les journaux (C29) ; textes FR et EN (C104).

## Hors périmètre

- **Choix de piste audio** : issue **#6**, cadrée en parallèle (`docs/LOT-SON.md`, sous-lot S.5). Ce lot ne touche pas à l'audio. Ce lot **s'aligne sur la section 8 de `docs/LOT-PISTES-AUDIO.md` (PR #157)** : voir « Alignement avec #6 ».
- **Vitesse** : issue **#69** (`docs/LOT-2.md`).
- Délai réglable, sous-titres forcés, double sous-titre : issues existantes (`docs/COMPARAISON-MPC-HC.md:51`).
- Téléchargement de sous-titres et toute fonction réseau (écartés, `docs/COMPARAISON-MPC-HC.md:55`).
- Sous-titres **en images** (PGS, VobSub) en v1 : repoussés (voir « Formats »).
- Polices embarquées, images embarquées, dessins vectoriels et animations ASS : jamais chargés ni exécutés.
- **Contour du texte** et encodages au-delà d'UTF-8, UTF-16 et Windows-1252 en v1 (décisions 3 et 4).
- Édition, enregistrement ou conversion de sous-titres.
- Mémorisation d'une piste de sous-titres **par fichier** (pas de trace par fichier, cohérent avec la décision Q4 de `docs/LOT-SON.md`).

## Ce qui existe (vérifié dans le code sur `main` `7e0b191`)

| Élément | Où | Constat |
|---|---|---|
| Fenêtre de superposition transparente | `crates/utsushi-app/src/osd.rs:1-14` | Fenêtre Slint possédée, transparente, sans activation, clic traversant, recalée sur la vidéo ; sert à l'OSD (volume, saut, débit). Réutilisable pour le sous-titre sans seconde fenêtre. |
| Fabrique de fenêtre | `crates/utsushi-app/src/factory.rs:32` (`WindowSpec`, champ `transparent`) | Le paramètre « transparente » existe déjà. |
| Composant OSD | `crates/utsushi-ui/ui/osd.slint:1-30` | Fond transparent, bandeau opaque aux couleurs du thème (C65). Un sous-titre est un second composant dans la même fenêtre. |
| Logique d'OSD | `crates/utsushi-ui/src/osd.rs:69` (`Osd`) | Message courant et expiration ; le programme ne fournit jamais de texte interprété. |
| Pistes dans la sonde | `crates/utsushi-ipc/src/message.rs:154` (`TrackKind::Subtitle`), `:247-260` (`TrackInfo` : langue, titre assaini, codec, défaut) | Une piste de sous-titres est déjà **listée** (jusqu'à `MAX_TRACKS` = 64, `limits.rs:28` ; titres de 64 octets, `limits.rs:38`). |
| Codecs connus de la sonde | `crates/utsushi-ipc/src/message.rs:79-96` (`Codec`) | **Aucun codec de sous-titres** (`Unknown` à `Eac3`) : à étendre (SRT, ASS, WebVTT, tx3g, PGS). |
| Sous-titres MKV | `crates/utsushi-analyze/src/demux/mkv.rs:1271` (type 17 = `Subtitle`), `:1275` (piste non vidéo : pas de codec lu), `:725` (`track_num != video_track_number` : les blocs d'autres pistes sont **ignorés**) | La piste est vue, mais **aucun paquet de sous-titres n'est livré** aujourd'hui. |
| Sous-titres MP4 | `crates/utsushi-analyze/src/probe.rs:1142` (`sbtl`, `subt`, `text`, `clcp` : `Subtitle`) | Idem : reconnus, non lus. |
| Pièces jointes MKV | `docs/LOT-FORMATS.md:198` (CF2c-3) ; `crates/utsushi-analyze/src/corpus_mkv.rs:368` (piste `S_TEXT/ASS`) | Pièces jointes (polices) **sautées sans lecture** : à conserver. |
| Analyse confinée | `crates/utsushi-analyze/src/lib.rs:24` (`forbid(unsafe_code)`), `docs/MODELE-MENACE.md:49` (menace 4) | Processus AppContainer sans capacité, fichier transmis par poignée en lecture seule (C14). |
| Sélecteur de fichier | `crates/utsushi-app/src/dialog.rs:55-75` | Dialogue système avec filtres ; un second filtre « sous-titres » serait ajouté. |
| Lecture du dossier | `crates/utsushi-app/src/folder.rs:15-40` (`MAX_ENTRIES` = 10 000) | Borne déjà appliquée au parcours d'un dossier. |
| Préférences | `crates/utsushi-store/src/prefs.rs:79` (`Preferences`), `docs/DONNEES-LOCALES.md` | Réglages globaux, sans chemin (C31) ; le mode privé n'écrit rien. |
| Menus de l'interface | `crates/utsushi-ui/ui/lecteur.slint:68,448` (choix de vitesse) | Modèle de menu à réutiliser. |
| Commande de piste audio | `crates/utsushi-ipc/src/message.rs:475` (`SelectAudioTrack`) | Prépare le lot son ; pas d'équivalent pour les sous-titres. |

**Non présent** : aucune bibliothèque d'analyse de sous-titres, aucun rendu de texte de sous-titre, aucun réglage de style, aucune ligne « sous-titres » dans l'interface. FFmpeg et libmpv ne sont pas embarqués (`docs/CADRAGE.md:57`) : il n'y a donc pas de moteur tiers à piloter.

## Alignement avec #6 (PR #157, section 8)

Repris de la proposition de Sonnet-1 et **validé par l'utilisateur le 16/12/2026** (décision 5) :
- **Un seul bouton et un seul menu « Pistes »**, deux sections « Audio » et « Sous-titres », ouverts par le même raccourci (`Ctrl+Maj+A` proposé, aucune touche seule, D15). La section Sous-titres commence par une ligne « Désactivés ».
- **Même présentation des lignes** que la maquette `docs/maquettes/pistes/pistes-fr.html` : indice, langue, titre assaini (C47), pastilles « Active », « Défaut », « Non prise en charge », ligne de métadonnées (format, origine). Menu ouvert **au-dessus de la barre** et lecture continue.
- **Un seul modèle de liste de pistes** côté interface (`TrackInfo` est déjà commun, `message.rs:247`) et le composant de menu partagé (sous-lot P.3 de #6 ; T.4 le réutilise au lieu d'en écrire un second).
- **Préférences** : la **langue de sous-titres préférée** (décision de l'utilisateur du 16/12/2026 : globale, jamais par fichier) est une clé `subtitle_language`, distincte de `audio_language` ; **même schéma de préférences en version 3** si les deux sont livrés ensemble (une seule incrémentation). Les réglages de style s'ajoutent à ce même schéma.

**Pistes grisées** : comme P5 de #157, une piste « grisée » (PGS, codec inconnu, MKV compressé) reste **sélectionnable** ; la raison est dite par du texte (pas seulement par la couleur), le choix produit un avis traduit et la piste précédente reste active (CT19).

**Langue de sous-titres préférée** : **dans ce lot** (décision de l'utilisateur du 16/12/2026 : « globale, pas par fichier »), alignée sur la langue audio préférée de #157 (P3, P9, P12) :
1. **Mémorisée** : une seule langue globale, clé `subtitle_language` des préférences v3 ; le choix de piste fichier par fichier n'est **pas** mémorisé.
2. **Enregistrée par une action explicite seulement** : un bouton « Utiliser <langue de la piste active> par défaut » dans la section Sous-titres du menu, comme P9a de #157 ; choisir une piste dans la liste n'écrit rien.
3. **À l'ouverture d'un fichier**, si une piste de sous-titres dans cette langue existe, elle est **proposée sans être activée** (comme le sous-titre du dossier, décision 2) : elle est placée **en tête de la section Sous-titres** du menu Pistes, avant la ligne « Désactivés », avec la mention « Langue préférée » ; aucun texte n'est affiché tant que l'utilisateur ne l'a pas choisie.

**Décision prise le 17/12/2026 (proposition seule)** : la langue préférée des sous-titres ne déclenche **rien d'automatique**, contrairement à l'audio de #157 où la piste dans la langue préférée est jouée d'office à l'ouverture (P3). Raison : un sous-titre affiché sans demande est une surprise, et la proposition en tête du menu garde le choix en un geste. Les variantes « activation d'office » et « avis avec bouton Activer » sont écartées.

**Remplacé par le lot S-b (maquette validée le 22/12/2026)** : les points 1 à 3 et la décision « proposition seule » ci-dessus, ainsi que les critères CT25 et CT26, ne s'appliquent plus quand la case « Retenir mon choix de sous-titres » est cochée (défaut). Voir « Sous-titres retenus (lot S-b) ».

Écarts : aucun sur le menu. La maquette de ce lot montre la section Audio en lecture seule, uniquement pour la composition ; son contenu relève de #6.

## Architecture retenue

1. **Analyse** dans `utsushi-analyze` (processus confiné) : lit le fichier externe (poignée en lecture seule) ou les blocs de la piste choisie, produit une liste de **cues** déjà assainies : début, fin, lignes de texte brut, attributs minimaux (gras, italique, souligné, position éventuelle). Le principal ne reçoit **jamais** de balisage.
2. **Transport** : nouveau message IPC borné ; le principal revalide tout (menace 2). **Ordre des versions du contrat** : `PROTOCOL_VERSION` passe de 5 à **6** par #6 (P.2b, `track_id`, fusionnée) puis à **7** par ce lot (message de cues et drapeaux de piste, T.2a) ; voir `docs/IPC.md`, historique. Ce lot ne livre donc pas avant P.2 ; si l'ordre s'inverse, les numéros sont échangés dans les deux documents, jamais deux incrémentations vers la même version. Chaque incrémentation a ses tests de contrat et sa revue.
3. **Rendu** par la fenêtre de superposition existante : un composant Slint de sous-titre dans `osd.slint`, texte brut, styles pilotés par les réglages de l'utilisateur ; aucune dépendance de plus si l'option B tient (verdict S73).
4. **Horloge** : le sous-titre affiché suit l'horloge de lecture (audio ou vidéo) ; un saut, une pause ou une reprise recalculent la cue courante.

## Critères (GIVEN / WHEN / THEN, données fictives)

Chaque critère devient un test. Les noms de fichiers sont fictifs (`ZZ-TEST-*`, `DEMO-*`).

**Choix et affichage**

- **CT1** *(piste intégrée)* GIVEN `ZZ-TEST-sous-titres.mkv` avec deux pistes de sous-titres texte (FR en SRT, EN en ASS) WHEN l'utilisateur choisit la piste FR THEN le texte de la cue courante s'affiche pendant son intervalle exactement (début inclus, fin exclue) et rien en dehors, sans interrompre la lecture.
- **CT2** *(fichier externe)* GIVEN `ZZ-TEST-film.mp4` et `ZZ-TEST-film.fr.srt` choisi par le sélecteur WHEN la lecture est en cours THEN les cues s'affichent au bon instant et la piste figure dans le menu comme « externe ».
- **CT3** *(changement à la volée)* GIVEN une piste active WHEN l'utilisateur en choisit une autre THEN l'affichage bascule en 150 ms au plus, sans redémarrer la vidéo ni perdre la position.
- **CT4** *(désactivation)* GIVEN une piste active WHEN l'utilisateur choisit « Désactivés » THEN plus aucun texte ne s'affiche, la fenêtre de superposition est masquée si l'OSD n'a rien à montrer, et la lecture continue.
- **CT5** *(saut et pause)* GIVEN une cue affichée WHEN l'utilisateur saute, met en pause ou reprend THEN la cue affichée correspond toujours à la position courante (aucune cue périmée ni manquante).

**Style lisible et réglable**

- **CT6** *(réglages)* GIVEN le panneau de style WHEN l'utilisateur change la taille (3 à 10 % de la hauteur de l'image), la couleur du texte, le fond (aucun, semi-transparent, opaque) et sa couleur, la position (haut ou bas) et la marge (0 à 30 %) THEN l'aperçu et le sous-titre réel changent immédiatement avec ces valeurs.
- **CT7** *(lisibilité)* GIVEN les valeurs par défaut et chacun des trois thèmes WHEN un sous-titre s'affiche sur une image claire ou sombre THEN le contraste texte / fond est d'au moins 4,5 pour 1 (fond semi-transparent par défaut), **mesuré contre le pire fond possible** : l'image derrière est supposée tour à tour toute blanche et toute noire, la couleur du fond du sous-titre étant composée avec son alpha sur chacune (luminance relative WCAG), et la plus faible des deux mesures compte ; GIVEN un choix à contraste inférieur WHEN l'utilisateur l'applique THEN le panneau affiche le rapport mesuré avec un avertissement (le choix reste permis).
- **CT8** *(style du fichier)* GIVEN un fichier ASS avec couleurs et positions WHEN « Respecter le style du fichier » est désactivé (défaut) THEN le style de l'utilisateur s'applique ; WHEN il est activé THEN seules les couleurs, le gras, l'italique et l'alignement du sous-ensemble retenu sont repris, bornés par les limites de l'écran.
- **CT9** *(plein écran et redimensionnement)* GIVEN un sous-titre affiché WHEN la fenêtre change de taille ou passe en plein écran THEN le texte suit le rectangle de la vidéo et sa taille reste proportionnelle à la hauteur de l'image (suivi de C61).
- **CT10** *(mémorisation)* GIVEN un style réglé WHEN le lecteur est relancé THEN le même style s'applique (réglage global) ; GIVEN le mode privé WHEN le style est changé THEN rien n'est écrit.

**Erreurs, sécurité, droits et chemins**

- **CT11** *(fichier invalide)* GIVEN `ZZ-TEST-invalide.srt` (binaire, ou aucune cue valide) WHEN il est choisi THEN un message clair, sans chemin ni extrait du fichier, s'affiche ; la lecture continue et la piste précédente (ou « Désactivés ») reste active ; aucun plantage ni panique.
- **CT12** *(fichier hostile, bornes)* GIVEN des fichiers synthétiques : 10 millions de cues, une cue de 1 Mio, des minutages hors bornes (négatifs, au-delà de 7 jours, fin avant début), 100 000 lignes dans une cue, des balises ASS imbriquées à 10 000 niveaux WHEN ils sont analysés THEN chacun renvoie une erreur typée ou une version tronquée aux bornes (« partiellement lus »), en **moins de 2 s** et **64 Mio de mémoire de pointe** au plus (valeurs proposées, à confirmer par mesure), processus d'analyse relancé si besoin, principal vivant, 0 fuite de poignée.
- **CT13** *(taille excessive)* GIVEN un fichier de sous-titres de plus de 8 Mio WHEN il est choisi THEN il est refusé sans être lu en entier (« trop volumineux »), la lecture continue.
- **CT14** *(encodage)* GIVEN des fichiers en UTF-8 (avec ou sans BOM), UTF-16 (avec BOM) et Windows-1252 WHEN ils sont ouverts THEN le texte est correct ; GIVEN un fichier sans BOM dont les octets ne sont pas de l'UTF-8 valide THEN il est relu **en entier** en Windows-1252 (repli décidé sur le fichier, pas ligne par ligne) ; GIVEN un UTF-16 ou un UTF-8 avec BOM contenant une suite invalide, ou un octet non défini en Windows-1252 (0x81, 0x8D, 0x8F, 0x90, 0x9D) THEN les caractères fautifs sont remplacés par U+FFFD, sans refus du fichier entier ni plantage ; U+FFFD est conservé tel quel dans la cue (affiché, jamais retiré par l'assainissement) et le texte n'est pas journalisé.
- **CT15** *(contenu actif ignoré)* GIVEN un ASS contenant des sections `[Fonts]` et `[Graphics]`, des dessins vectoriels (`\p`), des polices demandées (`\fn`), des effets (`\move`, `\t`, `\clip`, `Banner`, `Scroll`) ou un SRT contenant `<script>`, des liens ou des URL WHEN il est analysé THEN ces éléments sont ignorés ou retirés, aucune police n'est chargée ni installée, aucune image décodée, aucun accès réseau (zéro socket, test C18), le texte restant s'affiche en texte brut.
- **CT16** *(texte sans effet de bord)* GIVEN une cue contenant des caractères de contrôle, des surcharges de sens d'écriture (U+202A à U+202E) ou invisibles WHEN elle est affichée THEN ils sont retirés (les marques U+200E, U+200F et U+061C, utiles à l'arabe et à l'hébreu, sont conservées) et le texte n'est jamais journalisé (C29). **Règle de revalidation du texte des cues par le principal** (nommée `revalider_texte_cue`, distincte de `Title::new` qui retire aussi ces marques) : retire les contrôles C0 et C1 sauf saut de ligne, U+202A à U+202E, U+2066 à U+2069 et les invisibles (U+200B à U+200D, U+2060, U+FEFF) ; **GARDE U+200E, U+200F et U+061C** ; borne le texte (10 lignes, 2 048 octets) ; testée avec un texte arabe ou hébreu contenant ces trois marques (elles sortent intactes).
- **CT17** *(chemin et droits)* GIVEN un fichier choisi par le sélecteur WHEN il est transmis THEN il l'est par **poignée en lecture seule** et **le chemin n'entre jamais dans le processus d'analyse** ; GIVEN un chemin qui n'est pas un fichier disque ordinaire (périphérique, tube, `\\.\` ou `\\?\GLOBALROOT`) THEN il est refusé avec le message « fichier invalide ».
- **CT18** *(détection dans le dossier, sécurité)* GIVEN `ZZ-TEST-film.mp4` avec `ZZ-TEST-film.fr.srt` à côté, un lien symbolique ou une jonction vers un fichier **hors du dossier** et un chemin réseau (`\\hote\partage`) WHEN le menu s'ouvre THEN seuls les fichiers réguliers du **même dossier** et de même nom de base sont proposés (liens, jonctions et chemins réseau ignorés), jamais activés sans choix de l'utilisateur, au plus 16 propositions. **Vérification sur la poignée, pas sur le chemin** : le fichier est d'abord **ouvert** (sans suivre un lien en fin de chemin), puis le type (fichier disque ordinaire), le lien ou la jonction (`FILE_ATTRIBUTE_REPARSE_POINT`), le chemin final (`GetFinalPathNameByHandle`, qui doit rester dans le même dossier et ne pas être réseau) et la taille sont lus **sur cette poignée** ; la poignée vérifiée est celle qui est transmise ensuite, jamais rouverte par chemin (pas de course entre vérification et ouverture). Test : un fichier remplacé par un lien entre le listage et l'ouverture est refusé ; un lien ou une jonction vers l'extérieur est refusé par la vérification de la poignée même sans passer par le listage.
- **CT19** *(piste non prise en charge)* GIVEN une piste PGS ou une piste texte au codec inconnu WHEN le menu est ouvert THEN elle est visible, **grisée et toujours sélectionnable**, avec la raison dite par du texte (« Non prise en charge », lue par le lecteur d'écran, pas seulement par la couleur, comme P5 de #157) ; WHEN elle est choisie, ou forcée par l'API ou la ligne de commande THEN un avis traduit FR/EN, sans chemin (C29), s'affiche et la piste précédente reste active.
- **CT20** *(titres assainis)* GIVEN une piste dont le titre dépasse 64 octets ou contient des caractères de contrôle ou BiDi WHEN le menu s'affiche THEN le titre est assaini côté analyse, revalidé côté principal (C47) et rendu en texte brut.
- **CT21** *(échec de superposition)* GIVEN un échec de création de la fenêtre transparente (C62) WHEN un sous-titre devrait s'afficher THEN le lecteur continue sans sous-titre et le dit une fois (message discret).
- **CT22** *(accessibilité)* GIVEN le menu et le panneau de style WHEN l'utilisateur navigue au clavier ou au lecteur d'écran THEN tout est atteignable, annoncé (rôle, état) et fermé par Échap, cibles d'au moins 44 px (56 px en contraste élevé), thèmes sombre, clair et contraste élevé.
- **CT23** *(MKV : compression de piste, bornes de lecture)* GIVEN `ZZ-TEST-compresse.mkv` dont la piste de sous-titres déclare `ContentCompression` (zlib) WHEN elle est choisie THEN elle est **refusée** avec un avis traduit « piste compressée non prise en charge », sans décompression, la piste précédente reste active ; GIVEN une piste intégrée **tronquée** (fichier coupé au milieu d'un bloc) THEN les cues complètes déjà lues sont gardées, le reste est signalé « partiellement lu », sans panique ; GIVEN un bloc de sous-titres de **1 Mio** THEN il est ignoré (borne de 64 Kio par bloc dépassée), la lecture des blocs suivants continue et le total d'octets lus reste borné.
- **CT24** *(piste intégrée corrompue)* GIVEN `ZZ-TEST-corrompu.mkv` dont la piste choisie contient des blocs aux tailles, durées ou horodatages incohérents, ou du texte invalide WHEN elle est choisie THEN une erreur typée ou une version « partiellement lue » (les blocs valides sont gardés), un message sans chemin ni extrait, la lecture continue, la piste précédente reste active, aucun plantage ; ce critère complète CT11, qui ne couvre que le fichier externe.

**Langue de sous-titres préférée**

- **CT25** *(enregistrement explicite)* GIVEN la piste de sous-titres active est l'anglaise (`eng`) et le mode privé inactif WHEN l'utilisateur clique « Utiliser English par défaut » THEN `preferences.toml` reçoit uniquement `subtitle_language = "eng"` (aucun autre champ modifié, ni nom, ni chemin, ni indice de piste) ; GIVEN qu'il choisit simplement une autre piste dans la liste THEN rien n'est écrit ; GIVEN le mode privé WHEN il clique THEN rien n'est écrit ; GIVEN une piste sans langue connue THEN le bouton n'est pas proposé.
- **CT26** *(proposition à l'ouverture)* GIVEN `subtitle_language = "fra"` et `ZZ-TEST-sous-titres.mkv` avec pistes FR et EN WHEN le fichier s'ouvre THEN la piste FR est **proposée** (mention « Langue préférée », ligne en tête de la section Sous-titres du menu Pistes) et **aucun sous-titre n'est affiché** tant qu'elle n'est pas choisie ; GIVEN un fichier sans piste dans cette langue THEN aucune proposition, aucun avis ; GIVEN deux pistes FR THEN seule la première est proposée. (Décision du 17/12/2026 : proposition seule, piste préférée en tête de la section.)
- **CT27** *(erreurs : langue absente, préférence corrompue, étiquette invalide)* GIVEN `subtitle_language` dont la valeur est mal formée, inconnue ou différente de trois lettres a-z (par exemple `FR`, `fr-FR`, `"\u202e"`, 4 000 caractères) WHEN le lecteur démarre THEN la valeur « aucune préférence » s'applique, rien n'est proposé, le fichier n'est pas réécrit et aucun plantage ; GIVEN une piste dont l'étiquette de langue du conteneur est invalide ou vide (`und`, octets non ASCII) THEN elle n'est jamais proposée comme langue préférée et le bouton n'est pas offert pour elle ; GIVEN une préférence « fra » sans aucune piste FR THEN aucune proposition ni avis (CT26).

## Formats retenus (v1) et sécurité de l'analyse

| Format | v1 | Voie | Remarques |
|---|---|---|---|
| **SRT** (`.srt`, `S_TEXT/UTF8`) | **Oui, d'abord** | Analyseur Rust maison | Balises limitées à `b`, `i`, `u` ; tout le reste retiré. |
| **WebVTT** (`.vtt`, `S_TEXT/WEBVTT`) | Oui, en second | Rust maison | Blocs `NOTE`, `STYLE`, `REGION` ignorés ; balises de voix et de classe retirées ; positions limitées à haut / bas. |
| **ASS / SSA** (`.ass`, `.ssa`, `S_TEXT/ASS`) | Oui, **sous-ensemble** (troisième) | Rust maison | Retenu : `Dialogue`, texte, saut de ligne, gras, italique, souligné, couleur primaire, alignement `\an`. Ignorés : `[Fonts]`, `[Graphics]`, polices (`\fn`), dessins (`\p`), animations et effets (`\t`, `\move`, `\fad`, `\clip`, `Effect`). Hérité de `docs/CADRAGE.md:112` et `docs/MODELE-MENACE.md:49`. |
| **tx3g / mov_text** (MP4) | Oui avec les pistes intégrées MP4 | Rust maison | Texte et durées seulement ; style d'échantillon ignoré. |
| **PGS** (`.sup`) et **VobSub** (`.idx` + `.sub`) | **Non en v1** | Plus tard (lot 4) | Images : relèvent de l'option A (couche dans la passe wgpu, `docs/SUPERPOSITION.md`) ; nécessitent le décodage d'images et une borne de surface ; pistes **listées et grisées** en v1. |
| MicroDVD, SAMI, TTML, autres | Non | - | À rouvrir sur demande. |

**Analyse sûre (communes à tous les formats, dans le processus sans droit, `forbid(unsafe_code)`)** :

- **Bornes** (valeurs proposées, à confirmer par mesure) : fichier externe 8 Mio ; **piste intégrée : 8 Mio d'octets de blocs lus au plus pour la piste choisie** (les 8 Mio du fichier externe ne la couvrent pas), 64 Kio par bloc, lecture arrêtée au dépassement avec « partiellement lu » ; 50 000 cues, 10 lignes et 2 048 octets de texte par cue, durée de cue d'une heure au plus, minutages de 0 à 7 jours (comme l'IPC), 16 niveaux de balises, 100 000 éléments de balisage par fichier, durée d'analyse plafonnée par chien de garde (menace 3). Au-delà : troncature signalée ou refus typé.
- **Encodage** : détection par BOM (UTF-8, UTF-16 LE et BE), UTF-8 strict sinon, repli Windows-1252 écrit à la main (table de 32 entrées) ; caractères invalides remplacés par U+FFFD. Autres encodages (Shift-JIS, GBK) : hors v1 sans dépendance (voir « Dépendances »).
- **Aucune exécution, aucune résolution** : pas de chargement de police ou d'image, pas d'URL suivie, pas de commande, pas d'`include` ; aucun accès réseau (C18).
- **Pas de ReDoS** : analyse ligne à ligne par automate simple, sans expression régulière à retour arrière.
- **Texte en sortie** : texte brut assaini (contrôles et surcharges BiDi retirés), jamais de balisage ; affiché par Slint (aucune interprétation).
- **Fuzzing** : une cible `fuzz/fuzz_targets/subtitles.rs` par format et un corpus de régression d'au moins 50 fichiers mutés synthétiques en CI (modèle de CF2c-4).
- **Pièces jointes MKV** : toujours sautées par `seek` (CF2c-3).
- **MKV `ContentCompression` (zlib)** : **refus en v1**, sans dépendance. Raison : décompresser demande soit `flate2` (nouvelle dépendance, interdite sans accord), soit un inflate écrit à la main (surface d'attaque et bombe de décompression à borner), pour un cas rare ; à rouvrir sur demande.

## Alternatives écartées

- **Sous-titres intégrés dans l'image par le décodeur ou fusion en GPU** : demande une couche wgpu et une bibliothèque de texte (nouvelle dépendance) ; l'option B de `docs/SUPERPOSITION.md` suffit pour le texte (verdict GO du spike S73).
- **FFmpeg, libmpv ou libass embarqués** : surface d'attaque en C et rendu de polices, contraires à `docs/CADRAGE.md:57` et à la menace 4.
- **Rendu du texte avec `cosmic-text`** : nouvelle dépendance sans besoin démontré tant que Slint fait le texte et les langues dans la fenêtre de superposition.
- **Analyse dans le processus principal** : le fichier vient d'un tiers ; le processus d'analyse est justement confiné pour cela (menaces 1 et 4).
- **Détection automatique et activation d'office du sous-titre du dossier** : lit le dossier à l'insu de l'utilisateur et surprend ; remplacée par une proposition dans le menu, sans activation (décision 2).
- **Contour du texte en v1** : rendu non vérifié dans le moteur logiciel de Slint ; un fond et une ombre le remplacent (décision 4).
- **Dépendance `encoding_rs` pour d'autres encodages** (Shift-JIS, GBK, ISO-8859-x) : écartée en v1, UTF-8, UTF-16 et Windows-1252 suffisent sans dépendance (décision 3).
- **ASS avant WebVTT et tx3g** : écarté, ordre SRT, puis WebVTT et tx3g, puis ASS (décision 6).
- **Mémoriser la piste de sous-titres par fichier** : nouvelle trace de vie privée sans nécessité (réglage global seulement).
- **Seconde fenêtre dédiée au sous-titre** : une fenêtre de superposition suffit et reste unique.
- **Prendre en charge PGS et VobSub dès la v1** : décodage d'images et deuxième chemin de rendu ; trop gros pour un premier lot.

## Découpage en sous-lots

Chaque sous-lot est petit, vérifié (build, tests, exécution réelle), puis commité après un « oui ». Le sous-lot T.0 (ce document et la maquette) précède tout code.

| Sous-lot | Résultat observable | Critères | Dépend de |
|---|---|---|---|
| **T.0** | Cadrage et maquette, **validés le 16/12/2026** | - | fusion de cette PR |
| **T.1** | Analyseur **SRT** pur (texte, minutage, assainissement, bornes) et sa cible de fuzzing, sans interface | CT11 à CT16 (partie SRT) | T.0 |
| **T.2a** | **Transport** des cues : message IPC en **v7** (trames de plus de 256 octets ou canal en bloc, **non vérifié**), tests de contrat, revalidation par le principal (`revalider_texte_cue`), sans interface | CT12 (bornes de transport), CT16 | T.1 ; **P.2 de #6 (v6)** |
| **T.2b** | **SRT externe** affiché : choix par le sélecteur, composant dans la superposition, désactivation | CT2, CT4, CT5, CT11, CT13, CT17, CT21 | T.2a ; superposition de 2.8 |
| **T.3** | **Style** réglable avec aperçu, mémorisé (réglage global) | CT6, CT7, CT9, CT10, CT22 | T.2b ; maquette validée le 16/12/2026 |
| **T.4** | **Pistes intégrées** MKV (`S_TEXT/UTF8`) : section Sous-titres du menu « Pistes » commun avec #6 (grisées pour PGS), détection dans le dossier proposée | CT1, CT3, CT18, CT19, CT20, CT23, CT24 | T.2b ; livraison des paquets non vidéo par le démultiplexeur ; composant de menu de #6 (P.3) |
| **T.4b** | **Langue de sous-titres préférée** : clé `subtitle_language` (schéma v3 commun avec #6), bouton explicite, proposition à l'ouverture (sans activation) | CT25, CT26, CT27 | T.4 ; schéma v3 de #6 (P.4) |
| **T.5** | **WebVTT** et **tx3g** (MP4) | CT1, CT12 à CT16 (WebVTT, tx3g) | T.4 |
| **T.6** | **ASS / SSA** sous-ensemble et « Respecter le style du fichier » | CT8, CT12 à CT16 (ASS) | T.4 |
| **T.7 (plus tard)** | PGS / VobSub (option A) | cadrage séparé | validation de la couche wgpu |

## Vie privée (cinq questions)

Une donnée est stockée : les **réglages de style** (taille, couleur du texte, fond, couleur du fond, position, marge, case « respecter le style ») dans `preferences.toml`.

1. **Quelle donnée** : six valeurs de confort, sans chemin ni nom de fichier ni contenu de sous-titre.
2. **Pourquoi** : retrouver son style au lancement suivant.
3. **Qui la voit** : l'utilisateur seul, en local ; rien n'est envoyé (C18).
4. **Combien de temps** : jusqu'à la réinitialisation ou la suppression du dossier de données.
5. **Comment l'effacer** : bouton « Réinitialiser » du panneau, effacement des données locales existant (`docs/DONNEES-LOCALES.md`) ; rien n'est écrit en mode privé.

Ne sont **pas** stockés : le chemin du fichier de sous-titres, la piste choisie par fichier, le texte des cues. La **langue de sous-titres préférée** (clé `subtitle_language`, ajoutée au schéma v3 commun avec #6) est une deuxième donnée stockée par ce lot ; ses cinq questions :

1. **Quelle donnée** : un code de langue ISO 639-2 en trois lettres minuscules (par exemple `fra`) ou « aucune ». Pas d'indice de piste, pas de nom ni de chemin de fichier, pas d'empreinte de fichier.
2. **Pourquoi** : retrouver la langue voulue d'un fichier à l'autre (finalité unique : proposer la piste à l'ouverture).
3. **Qui la voit** : l'utilisateur local. Jamais envoyée sur le réseau (C18), jamais journalisée, jamais transmise aux processus confinés.
4. **Combien de temps** : jusqu'à la réinitialisation, un nouvel enregistrement explicite ou la suppression du dossier de données.
5. **Comment l'effacer** : « Réinitialiser les réglages » (supprime `preferences.toml`, `docs/DONNEES-LOCALES.md`) ou suppression du fichier. Écrite uniquement hors mode privé et par le seul bouton explicite (CT25) ; valeur contrôlée (trois lettres a-z ou absente), aucun texte libre.

## Sous-titres retenus (lot S-b)

Le dernier choix fait sur un fichier (piste, type complet, « Forcés » ou SDH, ou « Désactivés ») est écrit quand on le quitte. Au fichier suivant, la piste de la même langue et du même type s'affiche seule, sans rien réécrire. « Complète » et « SDH » se remplacent l'une l'autre, jamais « Forcés ». Une piste sans langue, un fichier externe ou une piste refusée au chargement ne modifient rien, pas plus qu'une piste encore en chargement quand on quitte le fichier. En mode privé, dans un dossier exclu, avec des préférences refusées ou une liste d'exclusion illisible (C102), le choix vaut jusqu'à la fermeture du lecteur, sans écriture, même si cet état cesse avant qu'on quitte le fichier. Réinitialiser les réglages, ou changer la langue des sous-titres ou la case dans le panneau, abandonne le choix pas encore écrit. Case décochée : la langue préférée est seulement proposée (CT25, CT26). Critères S1 à S16 : tests de `piste_soustitres.rs`, `data.rs` et `utsushi-store/tests/sous_titres.rs`.

Vie privée : **donnée** : code de langue, type de piste, « affichés » ou non, état de la case ; **pourquoi** : ne pas rechoisir à chaque épisode ; **qui la voit** : le compte Windows local, rien n'est envoyé ni journalisé ; **durée** : jusqu'au prochain choix ; **effacement** : « Réinitialiser » ou suppression de `preferences.toml` ; décocher la case retire le type et « affichés », « Aucune préférence » retire la langue affichée d'office. Ni nom, ni chemin, ni titre de piste.

## Gros fichiers et pistes chargées

- **Appels système** : le balayage d'un MKV groupe la lecture des en-têtes, sans lire un octet de plus. Mesure sur un MKV fabriqué de 3,1 Go et 785 000 blocs : 9,8 millions d'appels et 11,3 s en cache avant, 2,6 millions et 2,7 s après ; environ 15 s à froid dans les deux cas (débit du disque).
- **Échéance d'une piste intégrée** : 10 s plus la taille du fichier à 20 Mo/s (débit lent supposé, non mesuré), 600 s au plus ; le fils garde 5 s de plus. Dépassée : avis « trop longue », la piste peut être choisie de nouveau. Un fichier externe (8 Mio au plus) garde 10 s.
- **ASS intégré** : 50 000 événements (les cues du contrat) et 1 000 000 de balises ; les 8 Mio de texte bornent le temps (65 ms mesurées sur des blocs hostiles). Fils réel au plafond : 57 Mio sur 256. Un ASS externe reste à 20 000 événements et 100 000 balises.
- **Éléments parcourus** : 32 millions au plus (2 millions avant, qu'un film long avec une piste TrueHD dépasse : calcul). Mesure sur 10 millions de blocs fabriqués (1,1 Go) : 22,8 s et environ 1 Mio pour le fils.
- **Attente** : après une seconde de lecture, « Chargement des sous-titres... » reste à l'écran jusqu'au résultat (un autre retour à l'écran le remplace). Une lecture abandonnée s'arrête en moins d'une seconde.
- **Journal** : `subtitle-limit` suivi de `events`, `tags`, `elements`, `size` ou `time`, sans nom de fichier ni texte ; rien en mode privé.

## Latence au changement de piste (lot S-a)

- Le balayage des pistes MKV lit sans tampon (un tampon de 256 Kio relisait 1,7 à 1,9 fois le fichier, au risque de dépasser les 10 s sur un disque lent) et lit **en un passage** la piste choisie puis les autres pistes texte (`docs/IPC.md`, v10). Le principal les garde en mémoire jusqu'à la fermeture du fichier : un changement suivant ne relance aucun fils.
- Bornes : 32 autres pistes, 100 000 cues et 16 Mio de texte pour l'ensemble ; au-delà, lecture à la demande.
- Vie privée : **donnée** texte des sous-titres du fichier ouvert ; **pourquoi** l'afficher sans relecture ; **qui la voit** le processus du lecteur seul ; **durée** jusqu'à la fermeture ou au changement de fichier ; **effacement** automatique, rien n'est écrit ni journalisé.

## Dépendances

**Aucune nouvelle dépendance Cargo** : analyseurs SRT, WebVTT et ASS écrits en Rust dans `utsushi-analyze`, rendu par Slint. `encoding_rs` est **écartée en v1** (décision 3). Une candidate reste, **à ne proposer qu'en cas de décision** (licence et maintenance non vérifiées ici) :

- `cosmic-text` : seulement si le texte de la fenêtre de superposition se révèle insuffisant (option A).

## Décisions validées le 16/12/2026

L'utilisateur a tranché les six points :

1. **Maquette** : validée (menu des sous-titres et panneau de style). Les sous-lots d'interface peuvent être codés après la fusion de ce document.
2. **Sous-titre du dossier** : **proposé dans le menu, sans être activé** (CT18).
3. **Encodages en v1** : UTF-8, UTF-16 et Windows-1252 seulement, **sans dépendance** (pas d'`encoding_rs`).
4. **Contour du texte** : **pas de contour en v1** ; un fond et une ombre à la place. À rouvrir quand le rendu Slint aura été vérifié.
5. **Menu « Pistes »** : **commun avec #6**, aligné sur la PR #157 (un bouton, deux sections).
6. **Ordre des formats** : SRT, puis WebVTT et tx3g, puis ASS.

## Non vérifié

- L'**ombre** (et un éventuel contour futur, hors v1) dans le moteur logiciel de Slint de la fenêtre de superposition : non essayée.
- La **latence d'affichage** d'un sous-titre dans la fenêtre transparente (un sous-titre peut paraître une image en retard, `docs/SUPERPOSITION.md`) : non mesurée.
- La **livraison de paquets non vidéo** par le démultiplexeur MKV et MP4 et son effet sur le budget de pas (`crates/utsushi-analyze/src/demux/mkv.rs:573`) : non essayée.
- Le **transport des cues** : les trames IPC autres que la sonde sont limitées à 256 octets (`docs/IPC.md`) ; une borne de trame plus grande ou un canal en bloc est à concevoir en **T.2a** (non vérifié).
- Les **valeurs de bornes** (8 Mio, 50 000 cues, etc.) sont des propositions, sans mesure sur des fichiers réels.
- Le **menu commun** (validé le 16/12/2026) a été aligné sur la maquette de #6 par lecture de son HTML, sans essai côté code ; sa section Audio n'est qu'illustrée ici.
- La **maquette**, validée par l'utilisateur le 16/12/2026 : syntaxe JavaScript vérifiée (`node --check`), non vérifiée avec un lecteur d'écran ; la composition réelle (fenêtre transparente, mise à l'échelle, plusieurs densités d'écran) reste à voir en T.2b.
- Le **refus de `ContentCompression`** : fréquence réelle de ce cas dans des fichiers MKV du monde réel non mesurée.
- La **vérification sur la poignée** (CT18) : comportement de `GetFinalPathNameByHandle` sur jonctions et partages réseau non essayé.
- Les bornes **2 s, 64 Mio, 64 Kio par bloc** et le calcul de contraste contre le pire fond : propositions, non mesurées.
- La **numérotation v6 puis v7** dépend de l'ordre de fusion réel de #157 et de ce lot.
- La **proposition sans activation** de la langue préférée : jamais essayée ; décision du 17/12/2026 : proposition seule, sans activation d'office (voir « Alignement avec #6 »).
- Aucun test, build ni CI n'a été exécuté : cette PR ne contient que de la documentation.
