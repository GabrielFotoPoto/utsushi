# Lot vitesse : cadrage de la partie son (issue #69, S.8 de `docs/LOT-SON.md`)

Statut : **cadrage, sans code** (2026-12-16). Complète `docs/LOT-SON.md` (S.8, lignes 284-300) et `docs/LOT-2.md` (2.11, 2.14) sans les contredire : il précise ce qui reste à faire, l'algorithme, les sous-lots et les mesures. Il **s'appuie sur l'horloge audio maître (#24, S.3b) sans la redéfinir** : elle est codée par ailleurs, ce document ne fait que lister ce qu'il lui demande (section 5).

## 1. Ce qui existe sur `main` (7e0b191)

Vérifié dans le code, sauf mention contraire.

- **Partie vidéo de la vitesse : faite** (2.11, C70 à C73). `Pacer::set_rate_percent` borne à 25..=400 % (`crates/utsushi-render/src/pacer.rs:55-57`) ; la date d'affichage est `ancre + (pts - pts_ancre) * 100 / rate_percent` (`pacer.rs:99`) ; `Pacer::sustainable_rate` ramène la vitesse à celle que le décodeur tient (`pacer.rs:65-82`) et le moteur le signale par `Event::Limited` (`crates/utsushi-app/src/engine.rs:1353-1355`). Tests : 10 s à 2x = 5 s à 5 % près sans image jetée (`pacer.rs:149`), bornes (`pacer.rs:180`).
- **Interface : faite et maquettée.** Actions `faster`, `slower`, `normal-rate` : `Ctrl+Maj+Haut`, `Ctrl+Maj+Bas`, `Ctrl+Maj+Entrée` (`crates/utsushi-ui/src/actions.rs:467-469`), vitesse dans la barre et à l'OSD (CHANGELOG, « Choix de la vitesse »). La maquette « hauteur conservée » est déjà validée : `docs/maquettes/son/son-fr.html` et `son-en.html`, section 3.
- **IPC** : `Message::Rate { epoch, rate_permille }`, 250..=4000 (`crates/utsushi-ipc/src/codec.rs:84,207` ; `MIN_RATE_PERMILLE` et `MAX_RATE_PERMILLE`, `docs/LOT-SON.md:33`), accepté par l'automate sous l'époque courante (`crates/utsushi-ipc/src/session.rs:141`). Le décodeur vidéo le refuse (`NotSupported`, `crates/utsushi-media/src/decoder.rs:192`, `docs/IPC.md:130`). `PROTOCOL_VERSION = 5` (`crates/utsushi-ipc/src/lib.rs:31`), `Peer::Audio` existe (`session.rs:21`).
- **Audio** : processus confiné `utsushi-audio` (S.3a livrée), sortie avec compteur `frames_played` (`crates/utsushi-audio/src/output.rs:247-248`), rééchantillonnage `rubato` synchrone, **sans changement de durée** (`crates/utsushi-audio/src/resample.rs:1-9`). Aucun étirement du temps n'existe.
- **Non vérifié** : le comportement sonore actuel à 2x (l'audio reste très probablement à 1x pendant que la vidéo accélère : à constater avant le sous-lot V2) ; l'état d'avancement de #24 (S.3b : horloge pas encore sur `main`, `LOT-SON.md:49`).

## 2. Intention

De 0,25x à 4x, **le son suit la vitesse choisie, garde sa hauteur et reste synchronisé avec l'image**. Le cadencement vidéo ne change pas : seul l'audio apprend la vitesse, et l'horloge maître la lui applique.

## 3. Hors périmètre

Vitesse hors 0,25x-4x ; accélération au-delà de 4x ; changement de hauteur voulu (pitch manuel) ; mémorisation de la vitesse entre fichiers (C73, retour à 1x) ; saut des silences ; correction de la vidéo (déjà faite) ; réécriture de l'horloge (#24) ; nouvelle interface (la maquette de S.8 est validée et inchangée).

## 4. Critères (chacun devient un test, tests écrits avant le code)

- **V1** *(durée)* GIVEN une vidéo de synthèse `ZZ-TEST` de 10 s avec son WHEN la vitesse est 2x THEN la lecture dure 5 s **à 5 % près** (4,75 à 5,25 s) et la durée du son produit est celle de l'image à 5 % près. Idem 0,5x (20 s) et 4x (2,5 s, si le décodeur suit).
- **V2** *(hauteur)* GIVEN un sinus de 440 Hz WHEN il est étiré à 0,5x, 1,5x et 2x THEN la fréquence fondamentale mesurée reste dans 440 Hz **à 2 % près** (autocorrélation sur le PCM produit, hors périphérique).
- **V3** *(synchro, dépend de #24)* GIVEN la vidéo `ZZ-TEST-avsync` WHEN la vitesse change en cours de lecture (1x vers 2x vers 0,5x) THEN `|pts_video - horloge_audio|` repasse sous 40 ms en 150 ms au plus, sans saut ni image antérieure à la position (reprend CS7 et CS8).
- **V4** *(borne)* GIVEN une vitesse demandée hors 0,25x-4x (touches répétées, `Rate` forgé) THEN elle est ramenée à la borne, **l'OSD le dit** (C71), et le fils audio ne reçoit jamais de valeur hors 250..=4000 ; un `Rate` hors borne reçu quand même est rejeté par la validation IPC et le fils fautif arrêté (CS25).
- **V5** *(décodeur qui ne suit pas)* GIVEN 4x sur un 1080p60 que le décodeur ne tient pas WHEN `Pacer::sustainable_rate` ramène la vitesse (C72) THEN **le principal renvoie `Rate` avec la vitesse effective** au fils audio dans la même époque, l'OSD affiche la vitesse réelle, et le son reste synchronisé (pas de son à 4x sur une image à 2x).
- **V6** *(qualité mesurée)* GIVEN une voix de synthèse WHEN elle est étirée à 0,5x, 1,25x, 1,5x et 2x THEN le spike V1 rend un verdict écrit (écoute et mesure) : sans « voix de dessin animé », sans écho ni clic audible aux jonctions ; seuil chiffré : aucune discontinuité au-delà de -40 dBFS aux jonctions.
- **V7** *(réinitialisation)* GIVEN l'ouverture d'un autre fichier THEN la vitesse est 1x et aucun étirement n'est actif (C73) ; GIVEN la vitesse 1x THEN le chemin audio est un passe-plat **sans coût** mesurable (comme `resample.rs:3`).
- **V8** *(sécurité, confinement D10)* GIVEN 1 000 changements de vitesse en rafale WHEN le fils les traite THEN la mémoire reste **bornée et allouée à l'ouverture** (rien de proportionnel au nombre de `Rate`), 0 panique, 0 accès disque ou réseau ; `Rate` avant `Open`, sous une époque périmée ou émis par le fils : refusé (`EpochMismatch` ou `OutOfSequence`).
- **V9** *(CPU)* GIVEN une lecture stéréo 48 kHz à 0,5x et 2x THEN l'étirement coûte **moins de 3 % d'un cœur** (seuil à confirmer par le spike ; CS24 donne 6 % pour tout l'audio).
- **V10** *(erreur)* GIVEN une vitesse que l'étirement ne tient pas (sous-alimentation du tampon PCM) THEN le fils signale l'incident, le principal revient à 1x avec un message à l'OSD, et le son n'est jamais coupé en silence.

## 5. Ce que ce lot demande à l'horloge maître (#24), sans la redéfinir

À confirmer avec le code de #24 avant le sous-lot V4 ; ces points ne sont pas décidés ici :

1. L'horloge s'exprime en **temps de média** (pas en temps réel) : un échantillon de sortie à la vitesse `r` fait avancer le média de `r`. Le calcul d'une position à partir de `frames_played` (`output.rs:247`) doit donc intégrer la vitesse.
2. Un **changement de vitesse est un point d'ancrage** : l'horloge se rebase à la position courante au moment du `Rate`, sans saut visible (mêmes époques que le seek).
3. La latence de sortie et celle de l'étirement (fenêtre WSOLA, quelques dizaines de ms) s'ajoutent à la latence à retrancher (`LOT-SON.md:85-88`) : l'étirement **déclare sa latence** à l'horloge.
4. Repli : sans piste audio, ou son coupé par erreur, `Pacer` reste sur l'horloge monotone avec `rate_percent` (déjà le cas) ; un seul des deux régimes est actif à la fois.

## 6. Choix de l'algorithme de correction de hauteur

**Recommandation : WSOLA écrit dans le projet (Rust pur, sans `unsafe`, sans dépendance)**, dans `crates/utsushi-audio`, conforme à la décision Q7 (`LOT-SON.md:360`) et à D17. Raisons : aucune nouvelle licence ni maintenance externe (D9 : chaque dépendance est validée une par une), confinement D10 intact, mémoire bornée et préallouée (V8), environ 300 lignes testables par mesure de hauteur.

Garde-fou : le **micro-spike V1 tranche avant le code de production** (V6). Si la qualité de la voix est insuffisante, on s'arrête et on soumet à l'accord de l'utilisateur une alternative de la section 7, avec sa licence et sa maintenance relevées ; aucune dépendance n'est ajoutée sans accord.

## 7. Alternatives écartées

- **Rééchantillonner seul avec `rubato`** : change la vitesse mais aussi la hauteur ; voix inintelligibles dès 1,5x et 0,5x.
- **Crate `wsola`** (Rust pur, MIT d'après sa page, très jeune) : maintenance et audit non vérifiés, gain nul face à 300 lignes maison ; **première alternative** si le spike échoue.
- **`signalsmith-stretch`, `ssstretch`, SoundTouch** (liaisons C++) : qualité attendue meilleure, mais compilateur C++ dans la chaîne, licence amont non vérifiée, code non sûr dans un fils confiné ; seulement si WSOLA échoue **et** avec accord.
- **Vocodeur de phase (STFT)** : bon sur la musique, artefacts métalliques sur la voix, latence plus forte, plus de code que WSOLA.
- **Garder l'horloge monotone maître et étirer l'audio pour suivre la vidéo** : artefacts audibles (déjà écarté, `LOT-SON.md:204`).
- **Envoyer `Rate` au décodeur vidéo** : inutile, le cadencement est dans `Pacer` ; le décodeur continue de refuser `Rate` (`decoder.rs:192`).
- **Mémoriser la vitesse entre fichiers** : écarté par C73.

## 8. Découpage en sous-lots

| Sous-lot | Contenu | Dépend de | Effort (non mesuré) | Niveau |
|---|---|---|---|---|
| **V1 spike** | WSOLA jetable hors production : mesures V2, V6, V9 sur voix de synthèse, rapport dans `spikes/`, verdict go/no-go | rien (avant #24) | 1 j | T0 |
| **V2 étirement** | module WSOLA borné dans `utsushi-audio`, tests V2, V8 (mémoire), V9, passe-plat à 1x (V7) ; indépendant de l'horloge | V1 go | 2 j | T1 |
| **V3 contrat `Rate` audio** | le fils audio exécute `Rate` sous l'époque courante, validation (V4, V8), mise à jour de `docs/IPC.md:130` ; décodeur vidéo inchangé. Montée de version seulement si la trame change (a priori non : `Rate` existe déjà en v5) | V2 | 1,5 j | T2 (IPC, confinement) |
| **V4 intégration horloge** | horloge en temps de média, ancrage au `Rate`, latence déclarée, renvoi de la vitesse effective (V5), retour à 1x (V7), mesures V1 et V3 | **#24 fusionnée**, V3 | 2 j | T2 |
| **V5 finitions** | OSD (vitesse effective, message V10), textes `@tr` fr et en (C104), CHANGELOG, `docs/IPC.md`, `docs/LOT-SON.md` | V4 | 0,5 j | T1 |

Total environ 7 j-bot. Chaque sous-lot : tests en rouge d'abord, PR séparée, second avis pour V3 et V4.

## 9. Sécurité et vie privée

- **Qui peut appeler** : le principal seul envoie `Rate` ; le fils audio n'en émet jamais. **Données** : un entier 250..=4000, aucune donnée personnelle, rien de journalisé hors le code d'erreur (C29). **Détournement** : un fils compromis ne gagne rien par `Rate` ; un message forgé est rejeté par la validation IPC et l'automate.
- **RGPD (5 questions)** : donnée : la vitesse du moment ; finalité : régler la lecture ; qui la voit : l'utilisateur seul ; conservation : mémoire vive, **jamais écrite** (C73) ; effacement : fermeture du fichier ou de l'application.

## 10. Non vérifié

Qualité réelle de WSOLA (objet de V1) ; coût CPU mesuré ; état et API de #24 ; son actuel à 2x ; flux audio à échantillonnage variable. Aucune capture ni maquette nouvelle (interface inchangée).
