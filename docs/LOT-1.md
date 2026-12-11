# Lot 1 : premier lecteur vidéo sous Windows (vidéo seule)

Statut : **cadrage, aucun code de lot** (2026-12-11). Il découle du [cadrage initial](CADRAGE.md) (lot petit, vidéo seule : `docs/CADRAGE.md:71` et `:200-213`) et des trois spikes de la piste 0 : [S1 audio](../spikes/s1-audio/RAPPORT.md) (hors lot 1), [S2 GPU](../spikes/s2-gpu/RAPPORT.md), [S3 interface](../spikes/s3-ui/README.md), plus la mesure [S4 composition](../spikes/s4-composition/README.md) qui tranche le point laissé ouvert par S2 et S3. Document vivant : mis à jour par PR si le périmètre bouge (même intention : on met à jour ; intention changée : nouveau lot).

## Intention

Un premier lecteur qui **ouvre un fichier MP4 H.264 et l'affiche sans son**, avec une fenêtre accessible au clavier et aux lecteurs d'écran, en français et en anglais, en trois processus (principal, analyse, décodage) reliés par des contrats IPC versionnés, **sans aucun réseau**. Les images arrivent du décodeur du système (Media Foundation, DXVA) au GPU du principal **sans copie par le processeur** (S2 : go). Le lot prouve l'architecture et les frontières de confiance avant d'y ajouter l'audio (lot 2), pas un lecteur complet.

Un lot = un résultat observable : `utsushi.exe fichier.mp4` lit 10 secondes de vidéo et un fichier cassé donne une erreur lisible, pas un plantage.

## Décisions à valider avant le sous-lot concerné

Chacune a une recommandation ; aucune n'est prise sans l'accord de l'utilisateur. Les cinq premières bloquent un sous-lot, les autres peuvent suivre.

| # | Question | Recommandation | Bloque |
|---|---|---|---|
| D1 | Où porter wgpu pour la vidéo ? (S4) | **(b)** surface wgpu dédiée dans une fenêtre fille, Slint en femtovg : CPU en lecture 1080p60 de 5,8 % contre 11,1 % d'un cœur, fenêtre en 150 ms contre 727 ms, wgpu libéré de la version de Slint (`spikes/s4-composition/README.md`, tableau « Verdict »). **Coût** : 35 Mo résidents de plus en lecture (139 Mo contre 104 Mo pour le principal), absorbés par le seuil de 180 Mo de C30. Contrainte : une fenêtre fille se dessine toujours au-dessus de la scène Slint ; la barre de commandes en plein écran passe donc par **une seconde fenêtre Slint possédée, sans activation, placée au-dessus de la vidéo** (C37 ; arbre UI Automation intact, car c'est une vraie fenêtre Slint ; à éprouver au sous-lot 1.6). Retour à (a) estimé à 2 ou 3 jours. | 1.0, 1.6 |
| D2 | Transport des images : le cadrage prévoyait la mémoire partagée au lot 1 (`docs/CADRAGE.md:202`) | **Zéro-copie par défaut, pas de repli mémoire partagée dans le lot 1** : S2 est un go (`spikes/s2-gpu/RAPPORT.md:7-13`), le repli est du travail en plus (hors périmètre, lot 2 ou plus tard) ; si le GPU ne convient pas (LUID, pilote), erreur lisible. C'est un écart au cadrage, à valider. | 1.2, 1.4 |
| D3 | Où est le démultiplexage MP4 au lot 1 ? (question ouverte, `docs/CADRAGE.md:213`) | Media Foundation démultiplexe **dans le processus de décodage** (c'est son lecteur de source, `spikes/s2-gpu/src/decode.rs:77`). Le processus d'analyse sans droits ne fait au lot 1 qu'une **sonde bornée** (durée, dimensions, codec, nombre de pistes) pour que la frontière existe et soit testée. **Conséquence à dire franchement : au lot 1, le seul parseur exposé au fichier hostile est Media Foundation, dans le processus qui a accès au GPU, sans confinement du système** (l'AppContainer arrive au lot 2) ; la sonde du processus d'analyse ne protège pas le décodage, elle éprouve seulement la frontière. | 1.4, 1.5 |
| D4 | Format des messages IPC | **Format binaire à longueur préfixée de S2** (`spikes/s2-gpu/src/ipc.rs`, 3 messages + `Eos`, 25 octets par image, testé) étendu, **sans postcard** (cité dans `docs/CADRAGE.md:306`) : zéro dépendance de plus, surface de désérialisation minimale. | 1.2 |
| D5 | Hachage des identifiants du cache de reprise (#32) | **HMAC-SHA256 par Windows CNG** (`BCryptHash` avec `BCRYPT_ALG_HANDLE_HMAC_FLAG`, déjà dans la crate `windows`) dont la **clé aléatoire de 32 octets est propre à l'installation** (un simple SHA-256 de sel et de chemin se retrouve par force brute sur les chemins probables ; la clé secrète l'empêche tant qu'elle n'est pas lue avec le cache), **sans BLAKE3** (nouvelle dépendance à valider, #32). Si l'utilisateur préfère BLAKE3 : dépendance à approuver (nom, licence, maintenance, audit). | 1.9 |
| D6 | Ouvrir un fichier | Dialogue Windows natif (`IFileOpenDialog`, crate `windows`) **avec l'option `FOS_DONTADDTORECENT`** (sinon Windows alimente sa liste « Documents récents » et C26 échoue), glisser-déposer sur la fenêtre, argument de ligne de commande. Pas de crate de dialogue. | 1.7 |
| D7 | Langues | `@tr` de Slint et fichiers `.po` français et anglais (reco de S3, `spikes/s3-ui/README.md:93`) : pas de colle, pluriels et nombres localisés ; Fluent écarté tant qu'aucune traduction chargée sans recompilation n'est exigée. | 1.8 |
| D8 | Thèmes | Au lot 1 : trois thèmes **intégrés** en jetons TOML (sombre, clair, contraste élevé avec jetons de bordure et de focus, recommandations de S3 `:91-92`). Le chargement d'un thème fourni par l'utilisateur (`src/theme.rs` de S3) est hors lot 1. | 1.7 |

## Hors périmètre

- **Audio** et synchronisation audio/vidéo (lot 2) ; l'horloge est donc le temps système, **sans prétention de dérive** (issue #24 reste ouverte). Le `epoch_id` existe dans les messages et sert à purger après un seek.
- **Confinement AppContainer** (lot 2) : jusqu'à lui, les trois processus sont séparés mais **non confinés par le système** (`docs/MODELE-MENACE.md:33`) ; le lot ne le présente pas comme une protection réalisée.
- Sous-titres, indicateur de débit, choix de pistes, chapitres, AV1, HEVC et MKV (le décodeur de S2 sait lire l'HEVC, mais le lot ne le promet pas : le message d'erreur dit « format non pris en charge »), HDR, 10 bits, entrelacé, fréquence variable.
- Thèmes fournis par l'utilisateur, templates. Le **plein écran avec barre de commandes** est **dans** le périmètre (C37, seconde fenêtre Slint possédée sans activation) ; ce qui reste hors périmètre : sous-titres et indicateur de débit dessinés par-dessus la vidéo.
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
- **C10** GIVEN un fichier MP4 corrompu (en-tête abîmé, tailles de boîtes mensongères, octets aléatoires) WHEN on l'ouvre THEN **le processus de décodage ou d'analyse renvoie une erreur typée ou est tué** (par lui-même ou par le principal), le principal affiche une erreur lisible (sans chemin complet ni code brut) et ne plante pas ; un jeu fixe d'au moins 50 fichiers corrompus générés est rejoué dans la suite de tests.
- **C11** GIVEN un fichier inexistant, un fichier sans droit de lecture, un MKV ou un HEVC WHEN on l'ouvre THEN un message distinct et lisible dit pourquoi et le lecteur reste utilisable.
- **C12** GIVEN un poste dont le GPU du principal et celui du décodeur diffèrent (LUID forcé) WHEN le pool est annoncé THEN le partage est **refusé avant l'ouverture** avec une erreur claire (#29, `spikes/s2-gpu/src/play.rs:271-277`) ; GIVEN un poste dont le GPU **n'accepte pas le partage de ressources par poignée NT** (WARP, session de bureau à distance, pilote d'affichage de base) WHEN le pool est créé ou ouvert THEN une erreur lisible dit que le GPU ne convient pas (pas de repli en lot 1, D2), sans plantage ni image fausse.
- **C13** GIVEN un décodage qui ne produit aucune image pendant 20 s WHEN le délai est dépassé THEN le principal tue le fils et affiche une erreur (menace 3, `docs/MODELE-MENACE.md:46`) ; GIVEN un `FrameReady` dont la **fence n'est pas signalée sous 2 s** WHEN le délai est dépassé THEN le fils est tué et une erreur est affichée (S2 attend sans délai : `spikes/s2-gpu/src/play.rs:449` et `:505` ; l'attente GPU `Wait` n'a pas de délai, le principal doit donc armer un événement sur la fence et attendre au plus 2 s avant de soumettre).

### Sécurité (droits et frontières)

- **C14** GIVEN un fichier ouvert par le principal WHEN il est transmis aux fils THEN c'est une **poignée en lecture seule** (jamais un chemin : aucun message IPC ne contient le chemin, vérifié par test sur les trames), et une tentative d'écriture par le fils échoue.
- **C15** GIVEN un fils compromis qui envoie un message de longueur supérieure à la borne, un type inconnu, une version inconnue ou une trame tronquée, **ou un message valide mais hors séquence** (deux `PoolInit`, un `FrameReady` avant le `PoolInit`, un `Eos` suivi d'un `FrameReady`, un `FrameRelease` venu du fils) WHEN le principal le lit THEN le message est rejeté, le fils est arrêté, le principal reste vivant (menace 2, `docs/MODELE-MENACE.md:45`) ; le contrat porte un automate d'états testé transition par transition.
- **C16** GIVEN un fils compromis qui annonce un `slot` hors du pool, un `fence_val` régressif, une taille d'image démesurée ou un nombre de poignées excessif WHEN le principal le reçoit THEN il le refuse sans utiliser la valeur ; GIVEN une poignée de texture annoncée comme du NV12 de L x H WHEN le principal l'a ouverte (`OpenSharedHandle`) THEN il **compare la description réelle de la ressource (format NV12, dimensions, nombre de sous-ressources) à l'annonce** et refuse en cas d'écart (S2 ne le fait pas : `spikes/s2-gpu/src/play.rs:316-323` et `:619` ouvrent la poignée sans lire sa description) (menaces 8 et 13, `docs/MODELE-MENACE.md:51` et `:56`).
- **C17** GIVEN une DLL canari `utsushi-canary.dll` (dont le `DllMain` écrit un fichier témoin) placée dans le dossier de travail et à côté du fichier ouvert WHEN le processus de décodage démarre et tente de la charger par son nom seul (crochet d'essai réservé aux tests) THEN le chargement échoue et le fichier témoin n'existe pas (`SetDefaultDllDirectories` avec `LOAD_LIBRARY_SEARCH_SYSTEM32`, première moitié du critère de #27).
- **C18** GIVEN une exécution du lot (lecture de 10 s, erreur, seek) WHEN on liste les sockets de **chacun des trois processus** THEN aucun socket TCP ou UDP n'est ouvert (`docs/CADRAGE.md:207`).
- **C19** GIVEN une analyse (sonde) qui reçoit un fichier WHEN elle s'exécute THEN elle ne produit que les champs bornés du contrat (durée, dimensions, codec, nombre de pistes) et le principal **revalide** chacun avant de l'afficher.
- **C34** GIVEN les deux fils lancés WHEN le processus principal meurt (arrêt brutal compris) THEN les deux fils meurent aussi (**job object** avec `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), aucun processus orphelin ne garde le GPU ni le fichier.
- **C35** GIVEN un fils lancé WHEN on liste ses poignées héritées THEN il ne détient **que** celles de la liste explicite (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST` : **les deux extrémités du tube seulement** ; la poignée du fichier en lecture seule n'est pas héritée, elle est dupliquée dans le fils après son lancement par `DuplicateHandle`, conclusion du micro-spike 1.2a), aucune autre poignée du principal n'est héritée ; S2 laisse `Stdio::piped` hériter sans liste (`spikes/s2-gpu/src/play.rs:235`).
- **C36** GIVEN un fils lancé WHEN on lit ses politiques d'atténuation THEN la **création de processus fils est interdite**, le **chargement de DLL distantes** (chemin réseau) est refusé et **CFG** (control flow guard) est actif, posés à la création (`PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY` et `PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY`) ; le code dynamique n'est pas interdit (les pilotes graphiques en ont besoin) ; si Media Foundation refuse de fonctionner avec l'une de ces politiques, elle est retirée avec l'écart documenté, pas contournée en silence.

### Ouverture par poignée (micro-spike 1.2a)

- **C38** GIVEN un fichier MP4 H.264 de synthèse ouvert en lecture seule par un processus A WHEN la poignée est dupliquée vers un processus B qui ne reçoit aucun chemin THEN Media Foundation dans B (`IMFByteStream` construit sur un `IStream` qui lit la poignée) décode la première image ; GIVEN que ce n'est pas faisable (ou pas avec un décodage matériel) THEN le micro-spike le consigne par écrit et **décide le repli** (chemin transmis au fils pour le seul lot 1, écart au cadrage `docs/CADRAGE.md:202` à valider) **avant** que 1.3 et 1.4 soient codés.

### Interface et accessibilité

- **C20** GIVEN la fenêtre du lecteur WHEN l'arbre UI Automation est lu THEN chaque contrôle a un rôle, un nom et, si utile, une valeur numérique et une description (curseurs : valeur en secondes, texte dans la description), aucun nœud muet ne reste (`accessible-role: none` sur le décoratif, y compris la zone vidéo), et les actions `Invoke`, `SetValue` et `Select` déclarées fonctionnent sans clavier (S3 `:35-46`) ; **vérifié à chaque PR par un script en CI** (`tools/uia3-dump.ps1` adapté) ; la recette NVDA reste humaine, aux jalons (#12).
- **C21** GIVEN le clavier seul WHEN on utilise Tab, Maj+Tab, flèches, Début, Fin, Espace, Entrée et Échap THEN toutes les fonctions du lot sont atteignables (ouvrir, lecture et pause, seek de 5 s, fermer une erreur) dans un ordre de focus stable, et le focus ne reste jamais pris par la zone vidéo.
- **C22** GIVEN le thème « contraste élevé » WHEN la fenêtre est affichée THEN chaque contrôle a une bordure visible et les contrastes de texte atteignent 4,5 pour 1 (3 pour 1 pour le focus) ; GIVEN un thème intégré invalide WHEN le programme démarre THEN il refuse de démarrer avec un message (test sur le fichier, pas sur l'interface).
- **C23** GIVEN la langue du système en français ou en anglais WHEN le lecteur démarre THEN l'interface est dans cette langue ; GIVEN une autre langue THEN l'anglais ; GIVEN un identifiant de traduction manquant THEN le texte est visible (jamais vide) ; changement de langue à chaud sans redémarrage (S3 `:54`).
- **C24** GIVEN une erreur affichée WHEN un lecteur d'écran est actif THEN le message est annoncé poliment (région vivante) sans voler le focus ; la région du statut n'est vivante qu'à l'apparition d'une erreur (jamais une valeur qui change chaque seconde, S3 `:46`).

- **C37** GIVEN le plein écran WHEN la souris bouge ou qu'une touche est pressée THEN une **barre de commandes s'affiche au-dessus de la vidéo** : c'est une seconde fenêtre Slint **possédée par la fenêtre du lecteur et créée sans activation** (le focus clavier et le lecteur d'écran restent cohérents), atteignable au clavier, présente dans l'arbre UI Automation avec les mêmes rôles et noms que la barre normale ; elle se masque après inactivité (sauf si un lecteur d'écran est actif) et Échap quitte le plein écran. Si l'essai du sous-lot 1.6 montre que cette fenêtre vole le focus ou casse UI Automation, le sous-lot le signale et s'arrête (repli : option (a), D1).

### Préférences

- **C31** GIVEN une première exécution WHEN le lecteur démarre THEN les valeurs par défaut s'appliquent (langue du système, thème sombre, matrice de couleur « automatique », reprise et récents activés, mode privé inactif) ; GIVEN la langue, le thème, la matrice de couleur ou une option de vie privée modifiés WHEN le lecteur est relancé THEN le choix est retrouvé (la matrice choisie pour un fichier de la lecture C5 est réglable et s'applique à la lecture suivante) ; GIVEN le mode privé actif THEN aucun réglage ni donnée n'est écrit pendant la session.
- **C32** GIVEN un fichier de préférences absent, tronqué, de plus de 16 Ko, avec une clé inconnue ou une valeur hors bornes WHEN le lecteur démarre THEN les valeurs par défaut s'appliquent, un message lisible le dit, rien n'est exécuté et le fichier fautif n'est pas écrasé avant que l'utilisateur ne le décide (mêmes règles de schéma que le thème de S3, `spikes/s3-ui/README.md:48`).
- **C33** GIVEN « Réinitialiser les réglages » WHEN l'utilisateur confirme THEN le fichier de préférences est supprimé et les valeurs par défaut reviennent sans redémarrage.

### Vie privée

- **C25** GIVEN une installation par défaut WHEN un fichier est lu jusqu'à la fermeture THEN la reprise de lecture et le fichier récent sont enregistrés (valeurs par défaut décidées le 2026-12-10, `docs/CADRAGE.md:68`) et un message à la première utilisation les annonce avec le moyen de les désactiver.
- **C26** GIVEN la reprise de lecture ou les fichiers récents désactivés (ou le mode privé) WHEN un fichier est lu THEN aucun fichier de données n'est créé ni modifié et la liste système « Documents récents » de Windows n'est jamais alimentée (ni par le lecteur, ni par le dialogue d'ouverture, qui est créé avec `FOS_DONTADDTORECENT` ; test : la liste du dossier `Recent` de Windows est identique avant et après).
- **C27** GIVEN le fichier de reprise WHEN on l'inspecte THEN aucun chemin, nom ni titre n'y apparaît en clair (identifiant = HMAC-SHA256 par CNG avec une clé locale de 32 octets, D5 et #32) ; GIVEN l'effacement demandé THEN les entrées, la liste et la clé locale sont supprimées.
- **C28** GIVEN des entrées plus anciennes que 365 jours (reprise) ou au-delà de 10 entrées (récents) WHEN le lecteur démarre THEN elles sont purgées.
- **C29** GIVEN les journaux du lecteur WHEN une erreur se produit THEN ils ne contiennent ni chemin ni nom de fichier ni titre (menace 7), et leur taille est bornée.

### Consommation (#30)

- **C30** GIVEN un H.264 1080p60 de synthèse WHEN il est lu 20 s en décodage matériel THEN le CPU total (principal et fils) reste sous le seuil, la mémoire résidente du principal reste sous le seuil et la première image vidéo arrive sous le seuil ; GIVEN le lecteur au repos 60 s THEN le CPU reste sous le seuil ; GIVEN un dépassement THEN le test échoue. **Seuils proposés d'après S4 (machine partagée, à confirmer sur machine au repos)** : CPU lecture 1080p60 <= 12 % d'un cœur (mesuré : médiane 5,8, maximum 8,1), CPU au repos <= 1 %, mémoire résidente du principal en lecture <= 180 Mo (mesuré 139, soit 35 Mo de plus que l'option (a) à 104 Mo, D1), fenêtre <= 300 ms et première vidéo <= 800 ms (mesurés : 150 et 682).

## Alternatives écartées

- **(a) Moteur wgpu de Slint pour la vidéo** : +5 points de CPU en lecture 1080p60, +577 ms au démarrage, dépendance à une fonctionnalité instable de Slint qui impose la version de wgpu (#28) ; gardé comme repli (D1).
- **Mémoire partagée comme transport par défaut** (cadrage initial) : le zéro-copie est prouvé, le repli coûte 8 à 12 points de CPU de plus (`spikes/s2-gpu/RAPPORT.md:76-77`) et du travail (D2).
- **Démultiplexeur MP4 écrit en Rust dans le processus d'analyse dès le lot 1** : un parseur complet est un lot à lui seul et ferait du lot 1 un lot gros ; la sonde bornée suffit à éprouver la frontière (D3).
- **postcard ou serde pour l'IPC** : dépendance et désérialisation générique de plus, alors que six messages se codent à la main et se testent (D4).
- **BLAKE3** pour le cache : nouvelle dépendance ; CNG est déjà dans l'arbre (D5).
- **SHA-256 simple de (sel, chemin)** : le sel est stocké à côté des identifiants, donc une force brute sur les chemins probables retrouve l'historique ; écarté au profit d'un HMAC à clé locale (D5).
- **Barre de plein écran dessinée par wgpu dans la passe vidéo** : inaccessible (hors arbre UI Automation) ; écarté au profit d'une fenêtre Slint possédée (C37).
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
| Principal vers décodage | le principal seul | poignée en lecture seule, LUID, taille de pool | refus si le LUID diffère (C12) ; fils lancé dans un job object, avec liste de poignées héritées et politiques d'atténuation (C34 à C36) |
| Décodage vers principal | un fils **compromettable** | `PoolInit`, `FrameReady`, `Eos` (poignées, entiers) | séquence des messages, `slot`, `fence_val`, tailles, nombre de poignées et description réelle des ressources revérifiés (C15, C16) ; fence attendue 2 s au plus (C13) |
| Utilisateur vers principal | fichiers, glisser-déposer, ligne de commande | chemins, noms | jamais transmis aux fils (C14), jamais journalisés (C29) |

Menaces du [modèle de menace](MODELE-MENACE.md) touchées : 1, 2, 3, 6 (partie DLL), 7, 8, 11, 13 et 12 (cache à HMAC, sous-lot 1.9 ; la menace 12 est mise à jour dans cette PR). La version du modèle est à relire à la fin du lot (une entrée non fiable de plus : le fichier ouvert ; aucune frontière nouvelle).

## Les cinq questions de vie privée (RGPD)

Le lot ajoute **trois** traitements de données personnelles locales. Aucune donnée ne quitte le poste (C18).

| Traitement | Quelle donnée | Pourquoi | Qui la voit | Combien de temps | Comment l'effacer |
|---|---|---|---|---|---|
| **Fichiers récents** | chemin complet et nom des 10 derniers fichiers ouverts, date d'ouverture | rouvrir un fichier en un clic | l'utilisateur, en local ; fichier dans `%LOCALAPPDATA%\Utsushi\` lisible par les processus du même compte (pas de chiffrement au lot 1 : DPAPI évalué, écarté pour garder le lot petit) | 10 entrées au plus, ancien remplacé ; effacé au démarrage s'il est désactivé | bouton « Effacer les fichiers récents » ; option de désactivation (activé par défaut, décision du 2026-12-10) ; mode privé : aucune écriture ; la liste « Documents récents » de Windows n'est jamais utilisée |
| **Reprise de lecture** | identifiant du fichier (HMAC-SHA256 par CNG avec une clé locale de 32 octets), position en secondes, date | reprendre là où on s'était arrêté | l'utilisateur, en local ; **aucun chemin ni nom en clair** (C27) | 365 jours, purge au démarrage (`docs/CADRAGE.md:173`) | « Effacer la reprise » : entrées et clé supprimées (le cache devient illisible) ; désactivable ; mode privé : aucune écriture |
| **Préférences** (sous-lot 1.9, C31 à C33) | langue, thème, matrice de couleur choisie, état des options de reprise, de récents et du mode privé (aucun chemin ni nom de fichier) | retrouver ses réglages | l'utilisateur, en local ; fichier validé par un schéma borné (16 Ko, clés connues) | jusqu'à suppression du dossier ; rien n'est écrit en mode privé | « Réinitialiser les réglages » (C33) ; supprimer `%LOCALAPPDATA%\Utsushi\` |

Journaux : ni chemin, ni nom, ni titre ; taille bornée ; effaçables avec le dossier (C29). Les captures de documentation et les tests n'utilisent que des fichiers de synthèse.

## Découpage en sous-lots

Tailles en **jours d'un développeur, ordre de grandeur non mesuré** (la durée réelle d'un agent diffère ; les tailles servent à découper et à ordonner, pas à planifier). Chaque sous-lot est construit, testé et exécuté pour de vrai avant son commit, avec un « oui » de l'utilisateur ; chaque issue porte le milestone « Lot 1 ».

| Sous-lot | Contenu | Taille | Résultat observable | Critères | Dépend de |
|---|---|---|---|---|---|
| **1.0** Maquette | **Maquette HTML autonome** de la fenêtre du lecteur : états (aucun fichier, lecture, pause, erreur, récents), 3 thèmes, français et anglais, navigation au clavier simulée, **plein écran avec barre de commandes au-dessus de la vidéo** (seconde fenêtre Slint possédée sans activation, C37, D1), écran des préférences et du mode privé ; aucune ligne de code d'interface avant sa validation | 1 | un fichier `docs/maquette/lecteur.html` que l'utilisateur ouvre dans un navigateur et **valide** (porte d'entrée de 1.7 et 1.8) | C21 à C24, C31 et C37 (spécification), D1, D6, D8 | D1 |
| **1.1** Socle | espace de travail Cargo (briques `utsushi-ipc`, `utsushi-media`, `utsushi-analyze`, `utsushi-render`, `utsushi-ui`, `utsushi-app`), CI complète, `scripts/verify.ps1`, `deny.toml` | 2 | CI verte sur un espace de travail minimal : format, clippy, tests, construction, `cargo deny`, CodeQL | aucun (outille tous) | aucune |
| **1.2** Contrats IPC | `utsushi-ipc` versionné : poignée de main avec version, `Open`, `Probe`, `PoolInit`, `FrameReady`, `FrameRelease`, `Eos`, `Error`, `epoch_id`, bornes, modèle d'erreur unique | 2 | `cargo test -p utsushi-ipc` : allers-retours, trames invalides rejetées, tests aléatoires déterministes sur 10 000 trames | C15 (dont l'automate d'états), C16 (côté contrat), C14 (aucun chemin) | 1.1, D2, D4 |
| **1.2a** Micro-spike : ouverture par poignée | jetable, **demi-journée, avant 1.3** : un processus A ouvre un H.264 de synthèse en lecture seule, duplique la poignée vers B, B ouvre Media Foundation sur un `IStream` construit sur la poignée (`IMFByteStream`) et décode une image, sans chemin ; consigne le résultat et **décide le repli** (chemin transmis au fils) avant de coder | 0,5 | un exemple exécutable et un paragraphe de verdict (go, ou no-go avec le repli décidé et l'écart au cadrage à valider) | C38 | 1.1 |
| **1.3** Processus et poignées | lancement des deux fils, ouverture du fichier par le principal et **poignée en lecture seule dupliquée**, **job object** (si le principal meurt, les fils meurent), **liste explicite des poignées héritées** (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`, plus d'héritage par `Stdio::piped`), **politiques d'atténuation posées à la création** (pas de processus fils, pas de DLL distante, CFG), détection de perte, délai, arrêt et relance, `SetDefaultDllDirectories` | 3 | test d'intégration : fils tués, bloqués, hors délai, principal tué (les fils disparaissent) ; poignées héritées et politiques lues par un test ; le principal reste vivant et accepte une nouvelle commande | C8, C13 (délai de 20 s), C14, C17, C34, C35, C36 | 1.2, 1.2a |
| **1.4** Décodage | port de `decode.rs` de S2 : ouverture Media Foundation **par poignée** (ou repli décidé par 1.2a), pool de 5 textures, fence, LUID, **recréation du lecteur à chaque seek**, matrice et plage, taille d'affichage, erreurs typées | 3 | exemple exécutable : un H.264 de synthèse est décodé et ses images annoncées ; test de 1000 seeks ; fichiers corrompus rejetés | C1 (décodage), C3, C4, C5, C6, C9, C10, C12 (LUID) | 1.2, 1.3, 1.2a, D2, D3 |
| **1.5** Analyse | processus sans droits : **sonde MP4 bornée** (durée, dimensions, codec, pistes), limites de taille et de profondeur, corpus de 50 fichiers corrompus et premier harnais de fuzzing | 2 | `utsushi-analyze fichier.mp4` renvoie la sonde ou une erreur typée ; jamais de plantage sur le corpus | C10, C19, C11 | 1.2, 1.3, D3 |
| **1.6** Rendu | `utsushi-render` : import des textures NV12 et de la fence dans wgpu DX12, **surface dédiée dans une fenêtre fille** (D1), rapport d'aspect, DPI, première image, présentation cadencée, redessin initial ; **comparaison de la description réelle de chaque ressource ouverte à l'annonce** ; **attente de la fence avec délai de 2 s** ; erreur lisible si le GPU n'accepte pas le partage NT ; **essai de la seconde fenêtre Slint possédée sans activation** au-dessus de la fenêtre fille (focus, UI Automation) | 4 | une fenêtre nue affiche une vidéo de synthèse à 60 i/s ; `--verify` : 0 image fausse ; tests avec une poignée mensongère, une fence jamais signalée et un GPU sans partage NT (WARP) ; l'essai de la fenêtre possédée consigne son verdict | C1, C2, C7, C12 (GPU sans partage), C13 (fence), C16 (description) | 1.4, D1 |
| **1.7** Fenêtre du lecteur | interface Slint d'après la maquette validée : ouvrir (dialogue avec `FOS_DONTADDTORECENT`, glisser-déposer, ligne de commande), lecture et pause, position et seek, erreurs lisibles, trois thèmes intégrés, **plein écran avec barre de commandes dans une fenêtre possédée** | 4 | `utsushi.exe fichier.mp4` lit la vidéo avec les commandes ; une erreur s'affiche dans la fenêtre ; en plein écran la barre apparaît au-dessus de la vidéo | C2, C3, C7, C8, C9, C11, C22, C37 | 1.0 validée, 1.6, D6, D8 |
| **1.8** Accessibilité et langues | arbre UI Automation conforme, actions, ordre de focus, régions vivantes à l'erreur seulement, `@tr` français et anglais, **contrôle UIA en CI** | 3 | script CI qui échoue si un nœud perd son nom ou son rôle ; test clavier avec garde de focus ; paquet de recette NVDA prêt pour l'utilisateur (#12) | C20, C21, C23, C24 | 1.7, D7 |
| **1.9** Préférences, reprise et récents | `%LOCALAPPDATA%\Utsushi\` : **préférences** (langue, thème, matrice de couleur, options de vie privée, mode privé : schéma validé, bornes, réinitialisation), clé locale de 32 octets, **HMAC-SHA256 par CNG**, reprise 365 jours, 10 récents, désactivation, effacement, message de première utilisation | 3 | tests : valeurs par défaut et fichier hostile (C31, C32, C33) ; fichiers absents quand c'est désactivé, aucun chemin en clair, purge, liste « Récents » de Windows inchangée (C25 à C29) | C25 à C29, C31 à C33 | 1.7, D5 |
| **1.10** Recette et clôture | test de bout en bout (3 processus, 10 s, erreurs), liste des sockets, seuils de consommation (#30), CHANGELOG, mise à jour du README, du modèle de menace et du cadrage | 2 | `scripts/verify.ps1` passe de bout en bout sur la machine de développement ; rapport du lot rédigé (fait, non fait, non vérifié) | C1, C18, C30 | tout |

**Effort total : 29,5 jours** (1.0 : 1, 1.1 : 2, 1.2 : 2, 1.2a : 0,5, 1.3 : 3, 1.4 : 3, 1.5 : 2, 1.6 : 4, 1.7 : 4, 1.8 : 3, 1.9 : 3, 1.10 : 2). **Chemin critique : 23 jours** (1.1, 1.2, 1.3, 1.4, 1.6, 1.7, 1.8, 1.10 ; 1.2a se fait pendant 1.2) ; 1.0, 1.5 et 1.9 se font en parallèle de ce chemin. Le premier cadrage disait 25 jours : la sécurité des processus (1.3 : +1), les contrôles du pool et de la fence et l'essai de la fenêtre possédée (1.6 : +1), le plein écran avec barre (1.7 : +1), les préférences (1.9 : +1) et le micro-spike (+0,5) ajoutent 4,5 jours. C'est plus que « petit » : si l'utilisateur veut réduire, la découpe la moins coûteuse est de reporter au lot 2 la **reprise et les récents** (C25 à C29, environ 1,5 jour de 1.9) et de garder les préférences ; cela change une décision du 2026-12-10 (`docs/CADRAGE.md:68`) et reste donc à son appréciation.

**Écarts constatés en 1.3 (PR #56, `docs/PROCESSUS.md`)** : (1) le code de lancement et de supervision est dans une septième crate, `utsushi-process`, et non dans `utsushi-app` : les fils de 1.4 et 1.5 doivent y appeler `restrict_dll_search` (C17) sans dépendre du principal, qui tirera Slint et wgpu ; (2) les délais de la poignée de main et de la sonde (10 s chacun) ne figurent pas dans les critères, ils sont un choix de 1.3, à valider ; (3) C35 corrigé ci-dessus (liste héritée = deux tubes) ; (4) `.cargo/config.toml` compile avec CFG, protection partielle (la std précompilée n'est pas instrumentée) ; (5) C14 n'est pas un confinement avant le lot 2 (`docs/PROCESSUS.md`). **Écarts constatés en 1.5 (branchement au tube)** : (6) le binaire livré du fils d'analyse est `utsushi-analyze-child` (le critère « `utsushi-analyze fichier.mp4` » décrit le mode de développement `dev-cli`, non livré) ; (7) `utsushi-analyze` dépend de `utsushi-process` (Windows seulement) pour `restrict_dll_search` et `take_handed_file`.

**Écarts constatés en 1.4 (`docs/DECODAGE.md`)** : (1) le LUID de l'adaptateur est donné au fils par l'argument `--luid` (le contrat `Open` n'en porte pas) ; (2) la première image est lue **avant** d'annoncer le pool (le type de sortie de Media Foundation, taille d'affichage et matrice, n'est exact qu'après elle), donc `PoolInit` arrive après le décodage de la première image et non juste après l'ouverture ; (3) bornes plus étroites que le contrat : 8192 de côté et 8192 x 4608 pixels (`LimitExceeded`) ; (4) un seek après la fin de la vidéo donne `Eos` sans image ; (5) les tests qui exigent un GPU (C1, C3, C4, C5, C6, C9, C10, C12) sont `#[ignore]` et tournent par `scripts/verify.ps1` : le runner de la CI n'en a pas ; (6) fuite d'une poignée par seek en HEVC (cause dans Media Foundation, mesurée, non corrigée) ; (7) la matrice de couleur H.264 **est** exposée après la première image pour les fichiers de synthèse (le spike S2 la mesurait avant) : l'heuristique du principal reste nécessaire pour les fichiers qui n'en déclarent pas.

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
- Ouverture d'un fichier par poignée dans Media Foundation (`IMFByteStream` sur un `IStream` construit sur la poignée) : S2 passe un chemin (`spikes/s2-gpu/src/decode.rs:77`) ; c'est le **risque principal du lot**, levé par le micro-spike **1.2a** avant 1.3 et 1.4. Repli si elle échoue : le fils ouvre un chemin donné par le principal pour le seul lot 1, avec écart signalé au cadrage (`docs/CADRAGE.md:202`) et réglé avant l'AppContainer.
- La **seconde fenêtre Slint possédée sans activation** pour la barre du plein écran (C37) : jamais essayée ; proposée par la relecture de la PR, avec arbre UI Automation intact comme hypothèse. Essai au sous-lot 1.6. Slint 1.19 expose-t-il la création sans activation (attributs de fenêtre winit) ? À vérifier.
- Les politiques d'atténuation de C36 avec Media Foundation et les pilotes graphiques : non essayées ; la compatibilité est le risque du sous-lot 1.3.
- L'attente de fence avec délai (C13) : l'API D3D12 `Wait` de file n'en a pas, l'armement d'un événement sur la fence est la piste, non essayée.
- Les autres GPU (Intel), Windows 10, un poste sans extension HEVC (voir S2, « Non vérifié »).
- La CI sans GPU : le contrôle d'accessibilité sur un exécuteur GitHub n'est pas prouvé possible.
- Les points ouverts qui ne sont pas du lot 1 : #11 (moteur), #17 (critères d'accessibilité mesurables), #20 (moyens), #33 (licence de rav1d-safe), #24, #26, #27, #31.
