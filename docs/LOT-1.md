# Lot 1 : premier lecteur vidéo sous Windows (vidéo seule)

Statut : **cadrage, aucun code de lot** (2026-12-11). Il découle du [cadrage initial](CADRAGE.md) (lot petit, vidéo seule : `docs/CADRAGE.md:71` et `:200-213`) et des trois spikes de la piste 0 : [S1 audio](../spikes/s1-audio/RAPPORT.md) (hors lot 1), [S2 GPU](../spikes/s2-gpu/RAPPORT.md), [S3 interface](../spikes/s3-ui/README.md), plus la mesure [S4 composition](../spikes/s4-composition/README.md) qui tranche le point laissé ouvert par S2 et S3. Document vivant : mis à jour par PR si le périmètre bouge (même intention : on met à jour ; intention changée : nouveau lot).

## Intention

Un premier lecteur qui **ouvre un fichier MP4 H.264 et l'affiche sans son**, avec une fenêtre accessible au clavier et aux lecteurs d'écran, en français et en anglais, en trois processus (principal, analyse, décodage) reliés par des contrats IPC versionnés, **sans aucun réseau**. Les images arrivent du décodeur du système (Media Foundation, DXVA) au GPU du principal **sans copie par le processeur** (S2 : go). Le lot prouve l'architecture et les frontières de confiance avant d'y ajouter l'audio (lot 2), pas un lecteur complet.

Un lot = un résultat observable : `utsushi.exe fichier.mp4` lit 10 secondes de vidéo et un fichier cassé donne une erreur lisible, pas un plantage.

## Décisions à valider avant le sous-lot concerné

Chacune a une recommandation ; aucune n'est prise sans l'accord de l'utilisateur. Les cinq premières bloquent un sous-lot, les autres peuvent suivre.

| # | Question | Recommandation | Bloque |
|---|---|---|---|
| D1 | Où porter wgpu pour la vidéo ? (S4) | **(b)** surface wgpu dédiée dans une fenêtre fille, Slint en femtovg : CPU en lecture 1080p60 de 5,8 % contre 11,1 % d'un cœur, fenêtre en 150 ms contre 727 ms, wgpu libéré de la version de Slint (`spikes/s4-composition/README.md`, tableau « Verdict »). Contrainte : aucun élément Slint ne peut se superposer à la vidéo (plein écran à valider sur la maquette). Retour à (a) estimé à 2 ou 3 jours. | 1.0, 1.6 |
| D2 | Transport des images : le cadrage prévoyait la mémoire partagée au lot 1 (`docs/CADRAGE.md:202`) | **Zéro-copie par défaut, pas de repli mémoire partagée dans le lot 1** : S2 est un go (`spikes/s2-gpu/RAPPORT.md:7-13`), le repli est du travail en plus (hors périmètre, lot 2 ou plus tard) ; si le GPU ne convient pas (LUID, pilote), erreur lisible. C'est un écart au cadrage, à valider. | 1.2, 1.4 |
| D3 | Où est le démultiplexage MP4 au lot 1 ? (question ouverte, `docs/CADRAGE.md:213`) | Media Foundation démultiplexe **dans le processus de décodage** (c'est son lecteur de source, `spikes/s2-gpu/src/decode.rs:77`). Le processus d'analyse sans droits ne fait au lot 1 qu'une **sonde bornée** (durée, dimensions, codec, nombre de pistes) pour que la frontière existe et soit testée. | 1.4, 1.5 |
| D4 | Format des messages IPC | **Format binaire à longueur préfixée de S2** (`spikes/s2-gpu/src/ipc.rs`, 3 messages + `Eos`, 25 octets par image, testé) étendu, **sans postcard** (cité dans `docs/CADRAGE.md:306`) : zéro dépendance de plus, surface de désérialisation minimale. | 1.2 |
| D5 | Hachage des identifiants du cache de reprise (#32) | **SHA-256 par Windows CNG** (`BCryptHash`, déjà dans la crate `windows`) avec un sel aléatoire local, **sans BLAKE3** (nouvelle dépendance à valider, #32). Si l'utilisateur préfère BLAKE3 : dépendance à approuver (nom, licence, maintenance, audit). | 1.9 |
| D6 | Ouvrir un fichier | Dialogue Windows natif (`IFileOpenDialog`, crate `windows`), glisser-déposer sur la fenêtre, argument de ligne de commande. Pas de crate de dialogue. | 1.7 |
| D7 | Langues | `@tr` de Slint et fichiers `.po` français et anglais (reco de S3, `spikes/s3-ui/README.md:93`) : pas de colle, pluriels et nombres localisés ; Fluent écarté tant qu'aucune traduction chargée sans recompilation n'est exigée. | 1.8 |
| D8 | Thèmes | Au lot 1 : trois thèmes **intégrés** en jetons TOML (sombre, clair, contraste élevé avec jetons de bordure et de focus, recommandations de S3 `:91-92`). Le chargement d'un thème fourni par l'utilisateur (`src/theme.rs` de S3) est hors lot 1. | 1.7 |

## Hors périmètre

- **Audio** et synchronisation audio/vidéo (lot 2) ; l'horloge est donc le temps système, **sans prétention de dérive** (issue #24 reste ouverte). Le `epoch_id` existe dans les messages et sert à purger après un seek.
- **Confinement AppContainer** (lot 2) : jusqu'à lui, les trois processus sont séparés mais **non confinés par le système** (`docs/MODELE-MENACE.md:33`) ; le lot ne le présente pas comme une protection réalisée.
- Sous-titres, indicateur de débit, choix de pistes, chapitres, AV1, HEVC et MKV (le décodeur de S2 sait lire l'HEVC, mais le lot ne le promet pas : le message d'erreur dit « format non pris en charge »), HDR, 10 bits, entrelacé, fréquence variable.
- Plein écran avec barre superposée (contrainte de D1), thèmes fournis par l'utilisateur, templates.
- Repli par mémoire partagée (D2), récupération après perte du périphérique GPU (#26 : au lot 1 la perte donne une erreur lisible et la possibilité de rouvrir le fichier), liste blanche des transformations Media Foundation (#27 : le lot ne fait que restreindre le chargement de DLL), vérification de mise à jour (#31), macOS et Linux, signature du code, installeur.
- Données réelles dans les tests : uniquement des vidéos de synthèse générées par le code.

## Critères

Chaque critère devient un test (TDD). Les tests qui exigent un GPU, Media Foundation ou une session interactive tournent en local (`scripts/verify.ps1`, sous-lot 1.1), le reste en CI (le runner GitHub n'a pas de GPU : `.github/workflows/spike-s2.yml:2-3`). Fichiers et noms de test : fictifs (`ZZ-TEST-*`, `DEMO-*`).

### Lecture

- **C1** GIVEN un fichier MP4 H.264 de synthèse de 10 s à 60 i/s WHEN il est lu en cadence réelle THEN au moins 240 images sont affichées (`docs/CADRAGE.md:204`) et aucune image fausse n'est relue (contrôle de couleurs et de numéro d'image de S2, `--verify`).
- **C2** GIVEN une lecture en cours WHEN on la met en pause, puis on reprend THEN l'image affichée ne change pas pendant la pause et la lecture reprend à la même position.
- **C3** GIVEN un seek WHEN la lecture reprend THEN aucune image antérieure à la cible n'est affichée (`epoch_id`, `docs/MODELE-MENACE.md:56`).
- **C4** GIVEN 1000 seeks consécutifs sur un H.264 de synthèse WHEN la mémoire privée du processus de décodage est mesurée THEN la croissance reste sous un seuil fixé au sous-lot 1.4 (S2 : 18 à 25 Mo sur 100 boucles en H.264, `spikes/s2-gpu/RAPPORT.md:58-61`) et le nombre de poignées n'augmente pas.
- **C5** GIVEN deux fichiers de synthèse, l'un BT.601 et l'autre BT.709 WHEN ils sont affichés THEN les couleurs de référence sont reproduites (tolérance de S2 : 14 niveaux) ; GIVEN un H.264 sans matrice (cas général, `spikes/s2-gpu/RAPPORT.md:27`) WHEN il est lu THEN une heuristique par hauteur est appliquée, **signalée à l'utilisateur** et réglable (#25).
- **C6** GIVEN un H.264 dont l'image codée fait 1088 lignes avec rognage à 1080 WHEN il est affiché THEN la zone affichée fait 1080 lignes (taille d'affichage lue et appliquée, `spikes/s2-gpu/RAPPORT.md:62-64`).
- **C7** GIVEN une fenêtre redimensionnée ou agrandie WHEN la lecture continue THEN la vidéo suit la zone prévue sans déformation (rapport d'aspect conservé) et sans image blanche au démarrage (piège 1 de S4).

### Erreurs (au moins un cas d'erreur par risque)

- **C8** GIVEN un processus de décodage tué en cours de lecture WHEN le principal le détecte THEN une erreur lisible est affichée et le principal accepte une nouvelle commande (ouvrir un autre fichier) (`docs/CADRAGE.md:205`).
- **C9** GIVEN un fichier MP4 tronqué WHEN on l'ouvre THEN le décodage échoue, une erreur est affichée et l'interface reste vivante (`docs/CADRAGE.md:206`).
- **C10** GIVEN un fichier MP4 corrompu (en-tête abîmé, tailles de boîtes mensongères, octets aléatoires) WHEN on l'ouvre THEN **le processus de décodage ou d'analyse s'arrête seul**, le principal affiche une erreur lisible (sans chemin complet ni code brut) et ne plante pas ; un jeu fixe d'au moins 50 fichiers corrompus générés est rejoué dans la suite de tests.
- **C11** GIVEN un fichier inexistant, un fichier sans droit de lecture, un MKV ou un HEVC WHEN on l'ouvre THEN un message distinct et lisible dit pourquoi et le lecteur reste utilisable.
- **C12** GIVEN un poste dont le GPU du principal et celui du décodeur diffèrent (LUID forcé) WHEN le pool est annoncé THEN le partage est **refusé avant l'ouverture** avec une erreur claire (#29, `spikes/s2-gpu/src/play.rs:271-277`).
- **C13** GIVEN un décodage qui ne produit aucune image pendant 20 s WHEN le délai est dépassé THEN le principal tue le fils et affiche une erreur (menace 3, `docs/MODELE-MENACE.md:46`).

### Sécurité (droits et frontières)

- **C14** GIVEN un fichier ouvert par le principal WHEN il est transmis aux fils THEN c'est une **poignée en lecture seule** (jamais un chemin : aucun message IPC ne contient le chemin, vérifié par test sur les trames), et une tentative d'écriture par le fils échoue.
- **C15** GIVEN un fils compromis qui envoie un message de longueur supérieure à la borne, un type inconnu, une version inconnue ou une trame tronquée WHEN le principal le lit THEN le message est rejeté, le fils est arrêté, le principal reste vivant (menace 2, `docs/MODELE-MENACE.md:45`).
- **C16** GIVEN un fils compromis qui annonce un `slot` hors du pool, un `fence_val` régressif, une taille d'image démesurée ou un nombre de poignées excessif WHEN le principal le reçoit THEN il le refuse sans utiliser la valeur (menaces 8 et 13, `docs/MODELE-MENACE.md:51` et `:56`).
- **C17** GIVEN une DLL piégée placée dans le dossier de travail ou à côté du fichier WHEN le décodage démarre THEN elle n'est pas chargée (`SetDefaultDllDirectories`, première moitié du critère de #27).
- **C18** GIVEN une exécution du lot (lecture de 10 s, erreur, seek) WHEN on liste les sockets de **chacun des trois processus** THEN aucun socket TCP ou UDP n'est ouvert (`docs/CADRAGE.md:207`).
- **C19** GIVEN une analyse (sonde) qui reçoit un fichier WHEN elle s'exécute THEN elle ne produit que les champs bornés du contrat (durée, dimensions, codec, nombre de pistes) et le principal **revalide** chacun avant de l'afficher.

### Interface et accessibilité

- **C20** GIVEN la fenêtre du lecteur WHEN l'arbre UI Automation est lu THEN chaque contrôle a un rôle, un nom et, si utile, une valeur numérique et une description (curseurs : valeur en secondes, texte dans la description), aucun nœud muet ne reste (`accessible-role: none` sur le décoratif, y compris la zone vidéo), et les actions `Invoke`, `SetValue` et `Select` déclarées fonctionnent sans clavier (S3 `:35-46`) ; **vérifié à chaque PR par un script en CI** (`tools/uia3-dump.ps1` adapté) ; la recette NVDA reste humaine, aux jalons (#12).
- **C21** GIVEN le clavier seul WHEN on utilise Tab, Maj+Tab, flèches, Début, Fin, Espace, Entrée et Échap THEN toutes les fonctions du lot sont atteignables (ouvrir, lecture et pause, seek de 5 s, fermer une erreur) dans un ordre de focus stable, et le focus ne reste jamais pris par la zone vidéo.
- **C22** GIVEN le thème « contraste élevé » WHEN la fenêtre est affichée THEN chaque contrôle a une bordure visible et les contrastes de texte atteignent 4,5 pour 1 (3 pour 1 pour le focus) ; GIVEN un thème intégré invalide WHEN le programme démarre THEN il refuse de démarrer avec un message (test sur le fichier, pas sur l'interface).
- **C23** GIVEN la langue du système en français ou en anglais WHEN le lecteur démarre THEN l'interface est dans cette langue ; GIVEN une autre langue THEN l'anglais ; GIVEN un identifiant de traduction manquant THEN le texte est visible (jamais vide) ; changement de langue à chaud sans redémarrage (S3 `:54`).
- **C24** GIVEN une erreur affichée WHEN un lecteur d'écran est actif THEN le message est annoncé poliment (région vivante) sans voler le focus ; la région du statut n'est vivante qu'à l'apparition d'une erreur (jamais une valeur qui change chaque seconde, S3 `:46`).

### Vie privée

- **C25** GIVEN une installation par défaut WHEN un fichier est lu jusqu'à la fermeture THEN la reprise de lecture et le fichier récent sont enregistrés (valeurs par défaut décidées le 2026-12-10, `docs/CADRAGE.md:68`) et un message à la première utilisation les annonce avec le moyen de les désactiver.
- **C26** GIVEN la reprise de lecture ou les fichiers récents désactivés (ou le mode privé) WHEN un fichier est lu THEN aucun fichier de données n'est créé ni modifié et la liste système « Documents récents » de Windows n'est jamais alimentée.
- **C27** GIVEN le fichier de reprise WHEN on l'inspecte THEN aucun chemin, nom ni titre n'y apparaît en clair (identifiant haché avec sel local, #32) ; GIVEN l'effacement demandé THEN les entrées, la liste et le sel sont supprimés.
- **C28** GIVEN des entrées plus anciennes que 365 jours (reprise) ou au-delà de 10 entrées (récents) WHEN le lecteur démarre THEN elles sont purgées.
- **C29** GIVEN les journaux du lecteur WHEN une erreur se produit THEN ils ne contiennent ni chemin ni nom de fichier ni titre (menace 7), et leur taille est bornée.

### Consommation (#30)

- **C30** GIVEN un H.264 1080p60 de synthèse WHEN il est lu 20 s en décodage matériel THEN le CPU total (principal et fils) reste sous le seuil, la mémoire résidente du principal reste sous le seuil et la première image vidéo arrive sous le seuil ; GIVEN le lecteur au repos 60 s THEN le CPU reste sous le seuil ; GIVEN un dépassement THEN le test échoue. **Seuils proposés d'après S4 (machine partagée, à confirmer sur machine au repos)** : CPU lecture 1080p60 <= 12 % d'un cœur (mesuré : médiane 5,8, maximum 8,1), CPU au repos <= 1 %, mémoire résidente du principal en lecture <= 180 Mo (mesuré 139), fenêtre <= 300 ms et première vidéo <= 800 ms (mesurés : 150 et 682).

## Alternatives écartées

- **(a) Moteur wgpu de Slint pour la vidéo** : +5 points de CPU en lecture 1080p60, +577 ms au démarrage, dépendance à une fonctionnalité instable de Slint qui impose la version de wgpu (#28) ; gardé comme repli (D1).
- **Mémoire partagée comme transport par défaut** (cadrage initial) : le zéro-copie est prouvé, le repli coûte 8 à 12 points de CPU de plus (`spikes/s2-gpu/RAPPORT.md:76-77`) et du travail (D2).
- **Démultiplexeur MP4 écrit en Rust dans le processus d'analyse dès le lot 1** : un parseur complet est un lot à lui seul et ferait du lot 1 un lot gros ; la sonde bornée suffit à éprouver la frontière (D3).
- **postcard ou serde pour l'IPC** : dépendance et désérialisation générique de plus, alors que six messages se codent à la main et se testent (D4).
- **BLAKE3** pour le cache : nouvelle dépendance ; CNG est déjà dans l'arbre (D5).
- **Fluent (`.ftl`)** : colle de 25 lignes, `NUMBER()` inutilisable (S3 `:52`) (D7).
- **Crate de dialogue de fichier** (rfd) : dépendance de plus pour ce que `IFileOpenDialog` fait déjà (D6).
- **Deux processus au lieu de trois** : écarté par l'utilisateur le 2026-12-10, une frontière ajoutée plus tard oblige à réécrire les interfaces (`docs/CADRAGE.md:211`).
- **Lot gros (audio 5.1, synchronisation)** : écarté par l'utilisateur (`docs/CADRAGE.md:211`).

## Sécurité par conception

Avant de coder : **qui peut appeler quoi, avec quelles données, que se passe-t-il si c'est détourné ?**

| Frontière | Qui appelle | Données reçues | Si détourné |
|---|---|---|---|
| Principal vers analyse | le principal seul (il lance le fils et lui donne une poignée en lecture seule) | une poignée de fichier, des commandes bornées | le fils est tué, le principal affiche une erreur (C10, C15) |
| Analyse vers principal | un fils **compromettable** | une sonde de champs numériques bornés | revalidée champ par champ (C19) |
| Principal vers décodage | le principal seul | poignée en lecture seule, LUID, taille de pool | refus si le LUID diffère (C12) |
| Décodage vers principal | un fils **compromettable** | `PoolInit`, `FrameReady`, `Eos` (poignées, entiers) | `slot`, `fence_val`, tailles et nombre de poignées revérifiés (C16) |
| Utilisateur vers principal | fichiers, glisser-déposer, ligne de commande | chemins, noms | jamais transmis aux fils (C14), jamais journalisés (C29) |

Menaces du [modèle de menace](MODELE-MENACE.md) touchées : 1, 2, 3, 7, 8, 11, 13 et 12 (cache haché, sous-lot 1.9). La version du modèle est à relire à la fin du lot (une entrée non fiable de plus : le fichier ouvert ; aucune frontière nouvelle).

## Les cinq questions de vie privée (RGPD)

Le lot ajoute **trois** traitements de données personnelles locales. Aucune donnée ne quitte le poste (C18).

| Traitement | Quelle donnée | Pourquoi | Qui la voit | Combien de temps | Comment l'effacer |
|---|---|---|---|---|---|
| **Fichiers récents** | chemin complet et nom des 10 derniers fichiers ouverts, date d'ouverture | rouvrir un fichier en un clic | l'utilisateur, en local ; fichier dans `%LOCALAPPDATA%\Utsushi\` lisible par les processus du même compte (pas de chiffrement au lot 1 : DPAPI évalué, écarté pour garder le lot petit) | 10 entrées au plus, ancien remplacé ; effacé au démarrage s'il est désactivé | bouton « Effacer les fichiers récents » ; option de désactivation (activé par défaut, décision du 2026-12-10) ; mode privé : aucune écriture ; la liste « Documents récents » de Windows n'est jamais utilisée |
| **Reprise de lecture** | identifiant haché du fichier (SHA-256 avec sel local), position en secondes, date | reprendre là où on s'était arrêté | l'utilisateur, en local ; **aucun chemin ni nom en clair** (C27) | 365 jours, purge au démarrage (`docs/CADRAGE.md:173`) | « Effacer la reprise » : entrées et sel supprimés (le cache devient illisible) ; désactivable ; mode privé : aucune écriture |
| **Préférences** | langue, thème, matrice de couleur choisie, état des deux options ci-dessus | retrouver ses réglages | l'utilisateur, en local | jusqu'à suppression du dossier | « Réinitialiser les réglages » ; supprimer `%LOCALAPPDATA%\Utsushi\` |

Journaux : ni chemin, ni nom, ni titre ; taille bornée ; effaçables avec le dossier (C29). Les captures de documentation et les tests n'utilisent que des fichiers de synthèse.

## Découpage en sous-lots

Tailles en **jours d'un développeur, ordre de grandeur non mesuré** (la durée réelle d'un agent diffère ; les tailles servent à découper et à ordonner, pas à planifier). Chaque sous-lot est construit, testé et exécuté pour de vrai avant son commit, avec un « oui » de l'utilisateur ; chaque issue porte le milestone « Lot 1 ».

| Sous-lot | Contenu | Taille | Résultat observable | Critères | Dépend de |
|---|---|---|---|---|---|
| **1.0** Maquette | **Maquette HTML autonome** de la fenêtre du lecteur : états (aucun fichier, lecture, pause, erreur, récents), 3 thèmes, français et anglais, navigation au clavier simulée, plein écran sans barre superposée (D1) ; aucune ligne de code d'interface avant sa validation | 1 | un fichier `docs/maquette/lecteur.html` que l'utilisateur ouvre dans un navigateur et **valide** (porte d'entrée de 1.7 et 1.8) | C21 à C24 (spécification), D1, D6, D8 | D1 |
| **1.1** Socle | espace de travail Cargo (briques `utsushi-ipc`, `utsushi-media`, `utsushi-analyze`, `utsushi-render`, `utsushi-ui`, `utsushi-app`), CI complète, `scripts/verify.ps1`, `deny.toml` | 2 | CI verte sur un espace de travail minimal : format, clippy, tests, construction, `cargo deny`, CodeQL | aucun (outille tous) | aucune |
| **1.2** Contrats IPC | `utsushi-ipc` versionné : poignée de main avec version, `Open`, `Probe`, `PoolInit`, `FrameReady`, `FrameRelease`, `Eos`, `Error`, `epoch_id`, bornes, modèle d'erreur unique | 2 | `cargo test -p utsushi-ipc` : allers-retours, trames invalides rejetées, tests aléatoires déterministes sur 10 000 trames | C15, C16 (côté contrat), C14 (aucun chemin) | 1.1, D2, D4 |
| **1.3** Processus et poignées | lancement des deux fils, ouverture du fichier par le principal et **poignée en lecture seule dupliquée**, détection de perte, délai, arrêt et relance, `SetDefaultDllDirectories` | 2 | test d'intégration : fils tués, bloqués, hors délai ; le principal reste vivant et accepte une nouvelle commande | C8, C13, C14, C17 | 1.2 |
| **1.4** Décodage | port de `decode.rs` de S2 : ouverture Media Foundation **par poignée**, pool de 5 textures, fence, LUID, **recréation du lecteur à chaque seek**, matrice et plage, taille d'affichage, erreurs typées | 3 | exemple exécutable : un H.264 de synthèse est décodé et ses images annoncées ; test de 1000 seeks ; fichiers corrompus rejetés | C1 (décodage), C3, C4, C5, C6, C9, C10, C12 | 1.2, 1.3, D2, D3 |
| **1.5** Analyse | processus sans droits : **sonde MP4 bornée** (durée, dimensions, codec, pistes), limites de taille et de profondeur, corpus de 50 fichiers corrompus et premier harnais de fuzzing | 2 | `utsushi-analyze fichier.mp4` renvoie la sonde ou une erreur typée ; jamais de plantage sur le corpus | C10, C19, C11 | 1.2, 1.3, D3 |
| **1.6** Rendu | `utsushi-render` : import des textures NV12 et de la fence dans wgpu DX12, **surface dédiée dans une fenêtre fille** (D1), rapport d'aspect, DPI, première image, présentation cadencée, redessin initial | 3 | une fenêtre nue affiche une vidéo de synthèse à 60 i/s ; `--verify` : 0 image fausse | C1, C2, C7 | 1.4, D1 |
| **1.7** Fenêtre du lecteur | interface Slint d'après la maquette validée : ouvrir (dialogue, glisser-déposer, ligne de commande), lecture et pause, position et seek, erreurs lisibles, trois thèmes intégrés | 3 | `utsushi.exe fichier.mp4` lit la vidéo avec les commandes ; une erreur s'affiche dans la fenêtre | C2, C3, C7, C8, C9, C11, C22 | 1.0 validée, 1.6, D6, D8 |
| **1.8** Accessibilité et langues | arbre UI Automation conforme, actions, ordre de focus, régions vivantes à l'erreur seulement, `@tr` français et anglais, **contrôle UIA en CI** | 3 | script CI qui échoue si un nœud perd son nom ou son rôle ; test clavier avec garde de focus ; paquet de recette NVDA prêt pour l'utilisateur (#12) | C20, C21, C23, C24 | 1.7, D7 |
| **1.9** Reprise et récents | `%LOCALAPPDATA%\Utsushi\`, sel local, hachage CNG, 10 récents, 365 jours, désactivation, effacement, mode privé, message de première utilisation | 2 | tests : fichiers absents quand c'est désactivé, aucun chemin en clair, purge | C25 à C29 | 1.7, D5 |
| **1.10** Recette et clôture | test de bout en bout (3 processus, 10 s, erreurs), liste des sockets, seuils de consommation (#30), CHANGELOG, mise à jour du README, du modèle de menace et du cadrage | 2 | `scripts/verify.ps1` passe de bout en bout sur la machine de développement ; rapport du lot rédigé (fait, non fait, non vérifié) | C1, C18, C30 | tout |

**Effort total : 25 jours** (1 + 2 + 2 + 2 + 3 + 2 + 3 + 3 + 3 + 2 + 2). **Chemin critique : 20 jours** (1.1, 1.2, 1.3, 1.4, 1.6, 1.7, 1.8, 1.10) ; 1.0, 1.5 et 1.9 se font en parallèle de ce chemin. C'est plus que « petit » : si l'utilisateur veut réduire, la découpe la moins coûteuse est de reporter **1.9** (reprise et récents, 2 jours) au lot 2, où le choix de piste audio mémorisé arrive de toute façon ; cela change une décision du 2026-12-10 (`docs/CADRAGE.md:68`) et reste donc à son appréciation.

## Intégration continue à compléter

Aujourd'hui (`.github/workflows/`) : `spike-s2.yml` (S2) et `spike-s4.yml` (S4, ce cadrage) ; aucune CI pour S1 et S3, et aucune pour le futur espace de travail. Sous-lot 1.1 :

| Contrôle | Où | Remarque |
|---|---|---|
| `cargo fmt --check` | Windows | comme `spike-s2.yml:29` |
| `cargo clippy --all-targets --locked -- -D warnings` | Windows | idem |
| `cargo test --locked` (espace de travail) | Windows | tests sans GPU ; ceux qui en exigent un sont marqués et ignorés en CI |
| `cargo build --release --locked` | Windows | |
| `cargo deny check` (avis, bannissements, licences, sources) | Linux, `targets = ["x86_64-pc-windows-msvc"]` | comme `spike-s2.yml:33-43` ; GPL-3.0-only accepté pour Slint, `LicenseRef-Slint-*` refusées (S3) |
| Cohérence des versions `windows` et `wgpu-hal` | script de CI | piège 5 de S2 ; la vérification wgpu et Slint (#28) devient sans objet avec D1(b) et se limite à un test qui échoue si `unstable-wgpu-*` est activé |
| Contrôle de l'arbre UI Automation | Windows | S3 `:95` ; **à vérifier** : le runner `windows-latest` n'a ni GPU ni session interactive, le contrôle devra peut-être tourner avec le moteur logiciel de Slint (non essayé) |
| CodeQL (Rust) et revue des workflows | GitHub | prévu par les règles de sécurité de la chaîne de livraison ; actions épinglées par SHA (comme S2) |
| Test de fuzz court (analyse) | Windows | quelques minutes par PR, plus long à la demande |
| `scripts/verify.ps1` | local | enchaîne les contrôles ci-dessus plus les tests GPU et le test des sockets ; son résultat est cité dans chaque compte rendu |

Les tests GPU (C1, C4, C30) restent **locaux** tant qu'aucun exécuteur avec GPU n'existe (décision de moyens : #20).

## Non vérifié

- Tout le lot : aucun code n'existe ; les critères sont des intentions de test.
- Les tailles en jours : estimations, aucune n'est mesurée.
- Les seuils de C30 : mesurés par S4 sur une machine partagée avec l'utilisateur, à confirmer au repos.
- D1 : fluidité du redimensionnement à la souris, plein écran, changement d'écran à densité différente, NVDA : non essayés (voir `spikes/s4-composition/README.md`, « Non vérifié »).
- Ouverture d'un fichier par poignée dans Media Foundation (`IMFByteStream` sur un `IStream` construit sur la poignée) : S2 passe un chemin (`spikes/s2-gpu/src/decode.rs:77`) ; c'est le **risque principal du sous-lot 1.4**. Repli si elle échoue : le fils ouvre un chemin donné par le principal pour le seul lot 1, avec écart signalé au cadrage (`docs/CADRAGE.md:202`) et réglé avant l'AppContainer.
- Les autres GPU (Intel), Windows 10, un poste sans extension HEVC (voir S2, « Non vérifié »).
- La CI sans GPU : le contrôle d'accessibilité sur un exécuteur GitHub n'est pas prouvé possible.
- Les points ouverts qui ne sont pas du lot 1 : #11 (moteur), #17 (critères d'accessibilité mesurables), #20 (moyens), #33 (licence de rav1d-safe), #24, #26, #27, #31.
