# Lot son : cadrage (décodage audio, horloge maître, sonie, fichiers audio seuls et playlists)

Statut : **proposition de cadrage** (2026-12-14), documentation seule, aucun code produit, aucune dépendance ajoutée. Document vivant, mis à jour par pull request.

Méthode (`docs/METHODE.md`) : ce cadrage fixe l'intention, les décisions déjà prises, l'état réel relevé dans le code (`main`), l'architecture confinée (D10), les critères mesurables de synchronisation A/V et de performance (D9), le découpage en petits sous-lots vérifiables (Hors périmètre, critères GIVEN/WHEN/THEN avec cas d'erreur/refus et sécurité, alternatives écartées), la sécurité et la vie privée (RGPD), puis les questions à trancher par l'utilisateur.

---

## 1. Intention et décisions déjà prises (à reprendre telles quelles)

Aujourd'hui, sur `main`, Utsushi n'affiche que la vidéo : la piste audio n'est pas lue et les fichiers audio seuls sont refusés. L'utilisateur veut le son.

Décisions déjà tranchées par l'utilisateur (reprises telles quelles) :

- **D9 (`docs/LOT-2.md:47`)** : le son fait l'objet d'un lot dédié qui couvre aussi les **fichiers audio seuls** et les **listes de lecture (playlists, D20 `docs/LOT-2.md:59`)**. **La performance passe avant tout** (latence, CPU, mémoire, démarrage mesurés sous seuils). Chaque nouvelle dépendance est **validée une par une** par l'utilisateur.
- **Stéréo prioritaire** : downmix 5.1 et 7.1 correct vers stéréo (BS.775, options voix claires et mode nuit validées par S1).
- **Normalisation** : cible à **-18 LUFS**, réglable de **-23 à -16 LUFS**, avec limiteur vraie crête à **-1 dBTP** (métadonnées d'abord, mesure complète en tâche de fond).
- **Pistes et débit** : choix des pistes audio à la volée (#6) et indicateur de débit audio à la demande (#4, complément de 2.16).
- **Lot formats (`docs/LOT-FORMATS.md:74-79,221-238,257-271`)** : AAC 5.1 (jusqu'à 6 canaux) via Media Foundation (pas de 7.1, refus typé), Opus en Rust après essai (micro-spike F.5), DTS et TrueHD refusés proprement (jamais un silence).
- **Résultats du spike S1 (PR #35, `spikes/s1-audio/RAPPORT.md`)** :
  - **Go** : `ebur128`, limiteur vraie crête (maison), `rubato`, `cpal` (WASAPI partagé), `symphonia` pour FLAC, Vorbis (et PCM/WAV), `oxideav-ac3` pour AC-3 et E-AC-3 (avec réserves S1 : avis juridique #15, écart 22 dB sur bruit/voix, fuzzing préalable).
  - **No-go** : AAC à plus de 2 canaux en Rust, DTS, TrueHD, Opus.
- **Règles transverses** : confinement AppContainer **D10** (`docs/LOT-D10.md`), zéro réseau par défaut (C18), aucun chemin dans les journaux (C29), bilingue FR/EN contrôlé par `crates/utsushi-ui/tests/traductions.rs` (C104, D19), aucune touche raccourci à une seule lettre (D15), maquettes validées avant tout code d'interface.

---

## 2. État réel constaté dans le code (`main`)

Points d'appui vérifiés dans le dépôt :

- **Protocole IPC (`crates/utsushi-ipc`)** :
  - `PROTOCOL_VERSION = 3` (`crates/utsushi-ipc/src/lib.rs:29`), version exacte sans négociation (D11).
  - Bornes (`crates/utsushi-ipc/src/limits.rs:6,10,28,38,44-45`) : `MAX_FRAME_LEN = 16 Kio` (sonde seule), `MAX_CONTROL_FRAME_LEN = 256 octets`, `MAX_TRACKS = 64`, `MAX_TITLE_LEN = 64`, `MIN_RATE_PERMILLE = 250`, `MAX_RATE_PERMILLE = 4000`.
  - Messages existants (`crates/utsushi-ipc/src/message.rs:34-48,295-357`) : `Hello`, `Open`, `Probe`, `PoolInit`, `FrameReady`, `FrameRelease`, `Eos`, `Error`, `Seek`, `Step`, `Rate` (réservé), `Stats`, `StatsReply { epoch, video_bitrate_bps }`.
  - `Container` et `Codec` couvrent déjà les conteneurs et codecs audio de base (`message.rs:58-92` : `Mp4`, `Mov`, `Mkv`, `WebM`, `Ogg`, `Wav`, `Flac`, `Mp3`, `Avi`, `MpegTs` ; `Aac`, `Flac`, `Vorbis`, `Opus`, `Mp3`, `Pcm`, `Alac`, `Ac3`, `Eac3`).
  - `ProbeInfo` autorise déjà `video: None` pour les fichiers audio seuls (`message.rs:263-271`), mais `TrackInfo` (`message.rs:235-240`) ne porte aujourd'hui que `kind`, `language` et `title` (pas de codec, nombre de canaux, fréquence d'échantillonnage ni piste par défaut).
  - Automate `Session` (`crates/utsushi-ipc/src/session.rs:18-50`) : ne connaît que `Peer::Analyze` et `Peer::Decode`, et impose `AwaitPoolInit` après `Open` sur `Peer::Decode`.
- **Processus et supervision (`crates/utsushi-process`)** :
  - `Supervisor::spawn` (`crates/utsushi-process/src/child.rs:46-69`) lance les fils via `launch::launch` avec tubes anonymes, Job Object (C34), liste de poignées (C35) et politiques d'atténuation (C36).
  - `Child::import_handle` (`child.rs:136`) importe une poignée du fils avec droits bornés explicites (réutilisable pour une section mémoire partagée PCM anonyme).
  - Confinement AppContainer D10 : cadré dans `docs/LOT-D10.md` (en cours de déploiement en PR #135/#137 : zéro capacité, profils distincts par rôle, bloc d'environnement minimal, refus par défaut sans repli non confiné).
- **Décodeur média (`crates/utsushi-media`)** :
  - `Source::open` (`crates/utsushi-media/src/source.rs:133-134`) désactive explicitement tous les flux (`ALL_STREAMS, false`) puis n'active que `FIRST_VIDEO` (`MF_SOURCE_READER_FIRST_VIDEO_STREAM`). Aucune piste audio n'est lue.
  - `Decoder::handle` (`crates/utsushi-media/src/decoder.rs:186-208`) renvoie `ErrorCode::NotSupported` sur `Message::Rate` (`decoder.rs:192`), et `Decoder::stats` (`decoder.rs:258-266`) ne renvoie que `video_bitrate_bps`.
- **Moteur, cadencement et formats (`crates/utsushi-app`, `crates/utsushi-render`, `crates/utsushi-store`)** :
  - `map::check_probe` (`crates/utsushi-app/src/map.rs:82-91`) refuse tout conteneur hors `Mp4` et toute sonde avec `video: None` ou codec différent de `H264`.
  - `FORMATS` (`crates/utsushi-app/src/formats.rs:33-52`) liste déjà `.m4a`, `.mka`, `.flac`, `.wav`, `.ogg`, `.oga`, `.mp3` en `MediaKind::Audio` avec `playable: false`.
  - `Worker::begin_analysis` et `Worker::begin_decode` (`crates/utsushi-app/src/engine.rs:481-560`) supposent un seul fils `utsushi-decode` et un `Renderer` GPU obligatoire (`ensure_renderer()` à `engine.rs:528`).
  - `Pacer` (`crates/utsushi-render/src/pacer.rs:1-88`) cadence la vidéo sur une horloge monotone locale (`DEFAULT_MAX_LATE_US = 50_000` us), sans horloge audio maître (`engine.rs:943,1012-1017`).
  - `Preferences` (`crates/utsushi-store/src/prefs.rs:15,79`) est en version 2 et ne contient pas encore les clés `volume`, `muted`, cible LUFS ni langue audio préférée.

---

## 3. Architecture audio et confinement (D10)

Principe de sécurité (modèle 3 processus #16 + D10) : **aucun octet de fichier média ni aucun décodeur audio ne s'exécute dans le processus principal `utsushi.exe`**.

```mermaid
flowchart LR
  Main["utsushi.exe (Principal / Broker)"]
  Analyze["utsushi-analyze-child.exe (AppContainer D10, 0 capacite)"]
  DecVid["utsushi-decode.exe (AppContainer D10, 0 capacite, GPU)"]
  DecAud["utsushi-audio-decode.exe ou role audio confine (AppContainer D10, 0 capacite)"]
  Wasapi["Sortie WASAPI partage (cpal) + chaine de sonie PCM"]

  Main -- "Poignee RO + IPC controle" --> Analyze
  Main -- "Poignee RO + IPC controle" --> DecVid
  Main -- "Poignee RO + IPC controle" --> DecAud
  DecAud -- "Tampon circulaire anonyme (PCM f32 borne + PTS)" --> Main
  Main --> Wasapi
```

- **Confinement du décodeur audio (D10)** : le processus de décodage audio (démultiplexage audio Symphonia, décodeurs `symphonia`, `oxideav-ac3`, et MFT AAC Media Foundation sous liste blanche) tourne en **AppContainer sans capacité** (`CapabilityCount = 0`), profil distinct, bloc d'environnement minimal, `SetDefaultDllDirectories(SYSTEM32)`, poignée de fichier en lecture seule uniquement (C14), aucun accès disque par chemin ni réseau (C18), aucun repli silencieux hors AppContainer.
- **Frontière PCM -> WASAPI** : le fils confiné produit uniquement du **PCM f32 fini** (vérifié contre `NaN`/`Inf`, fréquence et canaux bornés) dans un tampon circulaire anonyme en mémoire partagée (poignée anonyme importée par `Child::import_handle` avec droits stricts, jamais d'objet nommé global). Le traitement PCM pur (`rubato`, downmix BS.775, `ebur128`, limiteur `-1 dBTP`) et la sortie `cpal` (WASAPI partagé) s'exécutent sur des flux PCM déjà décodés et validés, côté principal (ou dans un fil audio dédié du principal) - voir question ouverte Q3.
- **Articulation avec F.2 et F.5** : sur MP4 et fichiers audio seuls, le décodeur audio lit directement la poignée en lecture seule (C14). Sur MKV/MOV (F.2), il s'appuie sur le même contrat de démultiplexage/paquets borné. AAC 5.1 via MF, Opus (après micro-spike Rust) et ALAC s'intègrent sur ce socle dans le cadre de F.5 (`docs/LOT-FORMATS.md:257-271`).

---

## 4. Synchronisation audio/vidéo, latence et seuils de performance (D9)

La décision **D9** place la performance en critère prioritaire. Les seuils ci-dessous sont mesurables et deviennent des tests ou mesures de recette bloquants.

### 4.1 Horloge audio maître

- Quand une piste audio est active, **l'horloge audio est maître** : elle est calculée à partir du nombre d'images PCM réellement consommées par le rappel WASAPI, diminué de :
  1. la latence de sortie rapportée par WASAPI/cpal (mesurée à l'ouverture du flux ; 33 ms sur le périphérique virtuel de S1, `spikes/s1-audio/RAPPORT.md:60`) ;
  2. la latence fixe de la chaîne de sonie (limiteur vraie crête : 3,15 ms, `RAPPORT.md:60`) ;
  3. l'amorçage propre au codec retiré en amont (ex. 256 échantillons = 5,3 ms en AC-3, `RAPPORT.md:23`).
- `Pacer` (`crates/utsushi-render/src/pacer.rs:27-88`) compare le `pts_us` de chaque image vidéo à cette horloge audio maître (au lieu de l'horloge murale seule). Quand le fichier n'a pas de piste audio active (ou après erreur audio avec bascule muette explicite si décidée), `Pacer` retombe sur l'horloge monotone existante.
- En fin de flux audio (piste audio plus courte que la vidéo), `Pacer` bascule proprement sur l'horloge monotone ancrée au dernier instant audio sans saut.

### 4.2 Critères mesurables (seuils D9)

| Indicateur | Méthode de mesure | Seuil maximal acceptable |
|---|---|---|
| **Précision de synchronisation A/V (régime établi)** | Signal de synthèse bip + flash vidéo (1080p60 + 48 kHz) sur 30 min | `\|pts_video - horloge_audio\| <= 20 ms` en nominal, **`<= 40 ms` au pire cas** (P99), 0 dérive cumulative |
| **Recalage A/V après `Seek` ou `Pause/Resume`** | 30 seeks aléatoires sur fichier de synthèse bip + flash | Première image `pts >= cible` (C3), écart A/V `<= 40 ms` en `<= 150 ms` (médiane), fondu court `<= 5 ms` (0 clic) |
| **Latence de commande audio** | Pause, muet, changement de volume, changement de piste | `<= 50 ms` (médiane) entre commande et effet audible/mesuré en sortie |
| **Sous-alimentations (underruns / xruns)** | Lecture continue 10 min (5.1 48 kHz + vidéo 1080p60) | **0 underrun** en régime établi |
| **Coût CPU chaîne audio (hors décodage)** | Médiane release, 5.1 48 kHz (downmix + `ebur128` + limiteur + `rubato`) | `<= 2 %` d'un cœur en temps réel (référence S1 : 0,90 %, `RAPPORT.md:55`) |
| **Coût CPU total audio (décodage + chaîne)** | Médiane release, 5.1 48 kHz | `<= 5 %` d'un cœur en temps réel |
| **Ouverture fichier audio seul -> 1er échantillon** | 30 ouvertures à chaud (`ZZ-TEST-son.flac`) | `<= 150 ms` (médiane) |
| **Mémoire privée ajoutée par la session audio** | `WorkingSet` / `PagefileUsage` | `<= 32 Mo` |
| **Fuites de poignées / mémoire** | 30 seeks + 10 changements de piste | **0 fuite** (delta poignées = 0) |

---

## 5. Découpage en sous-lots

Chaque sous-lot vise un résultat observable petit, testable en TDD (rouge puis vert) avec des fichiers de synthèse fictifs (`ZZ-TEST-*`), sans média personnel. Tout texte visible nouveau suit **C104** (`fr.po` et `en.po`).

```mermaid
flowchart LR
  D10["Prerequis : Confinement D10"] --> S1["S.1 IPC v4, PCM borne et processus audio confine"]
  S1 --> S2["S.2 Decodeurs S1 et sortie WASAPI"]
  S2 --> S3["S.3 Horloge audio maitre et synchro A/V"]
  S2 --> S4["S.4 Downmix 5.1/7.1, sonie -18 LUFS, volume/muet"]
  S3 --> S5["S.5 Choix piste audio et debit audio"]
  S4 --> S5
  S2 --> S6["S.6 Fichiers audio seuls"]
  S4 --> S6
  S6 --> S7["S.7 Listes de lecture (playlists D20)"]
  S3 --> S8["S.8 Vitesse audio avec hauteur corrigee (D17)"]
  S4 --> S8
```

### S.1 : Contrat IPC v4, tampon PCM borné et processus audio confiné (D10)

- **Résultat observable** : le principal lance un processus de décodage audio confiné sous AppContainer D10 sans capacité, échange `Hello`/`Open`/`Seek`/`Eos` en IPC v4 et reçoit des trames PCM f32 synthétiques via un tampon circulaire anonyme borné, sans aucun accès disque ni réseau côté fils.
- **Périmètre** :
  - Montée de `PROTOCOL_VERSION` à 4 (`crates/utsushi-ipc/src/lib.rs:29`, D11 sans négociation).
  - Extension de `TrackInfo` (`message.rs:235-240`) avec champs audio bornés (`codec`, `channels` <= 8, `sample_rate` 8 000..=384 000 Hz, `default: bool`).
  - Extension de `Peer` / `Role` (`message.rs:53`, `session.rs:18`) et de `StatsReply` (`audio_bitrate_bps: u32`), plus messages de sélection de piste audio et d'annonce du tampon circulaire PCM anonyme (taille bornée <= 4 Mio, droits lecture seule côté principal / écriture côté fils ou double-tampon validé).
  - Profil AppContainer D10 dédié (`utsushi.audio`), sans capacité, environnement minimal, poignée de fichier en lecture seule (C14), revalidation stricte de chaque bloc PCM côté principal (filtrage `NaN`/`Inf`, bornes d'échantillons et PTS).
- **Dépendances** : D10.1 (`utsushi-process` AppContainer). Aucune nouvelle crate requise.
- **Hors périmètre** : vrais décodeurs audio (S.2), sortie WASAPI réelle (S.2), chaîne de sonie (S.4), interface utilisateur.
- **Critères** :
  - **CS1** GIVEN le principal et le fils audio lancés sous AppContainer D10 WHEN le principal envoie `Open` (poignée RO) et lit le tampon PCM synthétique THEN la poignée de main v4 réussit, les blocs PCM f32 avec PTS monotones sont reçus jusqu'à `Eos` et le tampon est libéré sans fuite de poignée.
  - **CS2** *(erreur / refus)* GIVEN un fils audio annonçant une version IPC différente de 4, un `sample_rate` hors `[8000, 384000]`, plus de 8 canaux, une taille de tampon > 4 Mio ou écrivant `NaN`/`Inf` dans le tampon PCM WHEN le principal reçoit la trame ou le bloc THEN le principal rejette la trame, arrête le fils dans le délai prévu, ne propage jamais `NaN`/`Inf` et reste utilisable.
  - **CS3** *(sécurité, confinement D10)* GIVEN le processus de décodage audio lancé par `Supervisor::spawn` WHEN un test vérifie son jeton et tente depuis le fils un accès fichier par chemin (`ZZ-TEST-secret.txt`), une écriture sur la poignée RO, une connexion TCP/UDP locale ou l'accès au processus principal THEN `TokenIsAppContainer == 1`, `CapabilityCount == 0`, Windows refuse chaque opération (`ERROR_ACCESS_DENIED` / `WSAEACCES`) et aucun repli hors AppContainer n'est toléré.
- **Alternatives écartées** :
  - Transporter le PCM brut sur le tube IPC de contrôle (plafonné à 256 octets dans `crates/utsushi-ipc/src/limits.rs:10`, surcoût de sérialisation incompatible avec la latence D9).
  - Décoder l'audio dans le processus principal `utsushi.exe` (viole le modèle 3 processus #16 et expose le broker à des parseurs audio non fiables).
  - Utiliser un objet nommé global `CreateFileMappingW` (surface d'accès latéral entre processus ; une poignée anonyme dupliquée par `Child::import_handle` suffit).

### S.2 : Décodeurs audio socle S1 et sortie WASAPI

- **Résultat observable** : un flux audio de synthèse (FLAC, Vorbis, WAV/PCM, AAC stéréo via MF, et AC-3/E-AC-3 si réserves levées) est décodé dans le fils confiné S.1, rééchantillonné si besoin (`rubato`) et envoyé proprement sur la sortie WASAPI partagée (`cpal`) avec 0 underrun.
- **Périmètre** :
  - Intégration dans le fils audio confiné des briques Go de S1 validées une par une (D9) : `symphonia` (FLAC, Vorbis, PCM/WAV, et MP3 si validé en Q1), décodeur AAC <= 2 canaux via Media Foundation sous liste blanche MFT (#15), et `oxideav-ac3` (conditionnel à Q2 : avis juridique #15, diagnostic 22 dB et fuzzing préalable).
  - Sortie audio WASAPI partagé (`cpal`) + rééchantillonnage haute qualité (`rubato`) vers la fréquence du périphérique si nécessaire.
  - Refus typé et explicite (jamais de silence, `spikes/s1-audio/RAPPORT.md:29`) pour DTS, TrueHD, Opus (jusqu'à F.5) et AAC > 2 canaux (jusqu'à F.5).
  - Retrait propre du délai d'amorçage codec (ex. 256 échantillons AC-3) et gestion du changement ou de la déconnexion du périphérique audio.
- **Dépendances** : S.1, validation utilisateur des crates Go (Q1, Q2).
- **Hors périmètre** : synchronisation vidéo (S.3), downmix avancé et normalisation LUFS (S.4), choix de piste (S.5), fichiers audio seuls dans l'UI (S.6), AAC 5.1 / Opus / ALAC (F.5), passthrough HDMI/S/PDIF.
- **Critères** :
  - **CS4** GIVEN des fichiers de synthèse `ZZ-TEST-son.flac`, `ZZ-TEST-son.ogg` (Vorbis), `ZZ-TEST-son.wav` et un MP4 AAC stéréo WHEN ils sont décodés et envoyés vers la sortie audio THEN le signal décodé atteint le SNR de référence S1, la sortie WASAPI fonctionne avec 0 underrun et CPU <= 5 % d'un cœur.
  - **CS5** *(erreur / refus)* GIVEN un flux audio DTS, TrueHD, Opus, AAC 7.1 ou un fichier FLAC tronqué/corrompu WHEN le décodeur tente de l'ouvrir THEN il renvoie une erreur typée (`UnsupportedFormat` ou `CorruptMedia`), ne produit jamais un silence trompeur, et le principal reste utilisable.
  - **CS6** *(sécurité, confinement D10)* GIVEN un corpus de flux audio malformés (trames tronquées, tailles falsifiées, en-têtes corrompus) soumis au décodeur dans son processus AppContainer D10 WHEN le décodage échoue ou que le fils est tué THEN le fils n'accède ni au disque ni au réseau, aucune allocation ne dépasse le budget mémoire (<= 32 Mo) et le principal récupère sans fuite de poignée.
- **Alternatives écartées** :
  - Utiliser le décodeur AAC de Symphonia par défaut (brevets actifs #15 ; de plus Symphonia refuse > 2 canaux et HE-AAC, `RAPPORT.md:24`).
  - Laisser Windows rééchantillonner silencieusement 44,1 kHz -> 96 kHz (qualité non maîtrisée, `RAPPORT.md:9` ; `rubato` ne coûte que 0,05 % d'un cœur).

### S.3 : Horloge audio maître et synchronisation audio/vidéo

- **Résultat observable** : une vidéo MP4 (ou MKV/MOV après F.2) avec piste audio se lit en synchronisation A/V mesurée sous 20 ms nominal (40 ms max), y compris après pause, reprise et 30 seeks.
- **Périmètre** :
  - Horloge audio maître basée sur les échantillons consommés par WASAPI, corrigée des latences de sortie et de chaîne.
  - Adaptation de `Pacer` (`crates/utsushi-render/src/pacer.rs:27-88`) et de `Worker` (`crates/utsushi-app/src/engine.rs:943,1012-1017`) pour asservir la présentation vidéo sur l'horloge audio maître, avec repli propre sur l'horloge monotone pour les vidéos sans son ou après fin de piste audio.
  - Coordination d'époque (`epoch`) entre `utsushi-decode` (vidéo) et le fils audio lors de `Seek`, `Pause`, `Resume`, `StepFrame` (image par image en silence, sans clic) et fin de flux (`Eos`).
  - Fondu court (<= 5 ms) aux transitions pause/reprise/seek pour éviter tout clic audible.
- **Dépendances** : S.2.
- **Hors périmètre** : vitesse != 1x avec correction de hauteur (S.8), décalage A/V réglable par l'utilisateur (lot 3), sous-titres.
- **Critères** :
  - **CS7** *(mesurable)* GIVEN une vidéo de synthèse `ZZ-TEST-avsync.mp4` (1080p60 + bip audio 48 kHz aligné sur flash visuel) WHEN elle est lue en continu THEN `|pts_video - horloge_audio| <= 20 ms` en régime établi (`<= 40 ms` P99), 0 dérive cumulative et 0 underrun.
  - **CS8** *(mesurable + seek)* GIVEN la même vidéo WHEN 30 `Seek` et cycles `Pause`/`Resume` sont enchaînés THEN la première image après seek a `pts >= cible` (C3), l'écart A/V repasse sous `40 ms` en `<= 150 ms` (médiane), 0 fuite de poignée, et `StepFrame` avance d'une image sans déclencher de son parasite.
  - **CS9** *(erreur / refus)* GIVEN un débranchement ou une erreur du périphérique audio en cours de lecture, ou un arrêt forcé du fils audio WHEN l'événement survient THEN le principal ne se bloque pas (aucun interblocage de `Pacer`), signale l'incident par un avis traduit FR/EN (C104, sans chemin C29) et permet de fermer ou relire proprement.
  - **CS10** *(sécurité, confinement D10)* GIVEN un fils audio confiné D10 compromis envoyant des PTS incohérents (saut hors `[-MAX_POSITION_US, MAX_POSITION_US]` ou recul massif) WHEN le principal lit l'horodatage THEN le principal borne/rejette la valeur (C15), tue le fils fautif et ne fige ni ne fait paniquer le rendu vidéo.
- **Alternatives écartées** :
  - Garder l'horloge système monotone maître et étirer/couper l'audio pour suivre la vidéo (provoque des artefacts audibles ou des craquements ; l'oreille tolère beaucoup moins les dérives que l'œil).
  - Piloter la vidéo et l'audio dans un seul processus de décodage monolithique (mélange la surface pilote GPU avec les parseurs audio et casse l'isolation latérale D10).

### S.4 : Downmix stéréo 5.1/7.1, normalisation -18 LUFS (-23 à -16) et volume/muet

- **Résultat observable** : un flux 5.1 ou 7.1 est downmixé proprement en stéréo, normalisé à -18 LUFS (réglable de -23 à -16 LUFS, plafond -1 dBTP) avec options voix claires / mode nuit, et le volume/muet est pilotable au clavier, à la souris et par les préférences.
- **Périmètre** :
  - Chaîne DSP stéréo prioritaire (reprise de S1) : downmix BS.775 5.1/7.1 vers stéréo, options « voix claires » (+3 / +6 dB centre) et « mode nuit » (compression douce), mesure `ebur128` (métadonnées ReplayGain/EBU R128 d'abord, puis mesure complète en tâche de fond dans le fils confiné, jamais l'estimation précoce seule qui échoue de 12,6 LU, `RAPPORT.md:45`), limiteur vraie crête `-1 dBTP`.
  - Réglage de cible de normalisation `-23` à `-16 LUFS` (défaut `-18 LUFS`), persisté dans les préférences.
  - Volume (0 à 100 %, ou bornes définies sur maquette) et muet : actions `Ctrl+Haut` / `Ctrl+Bas`, `Ctrl+molette`, `F8` (D15), retour OSD (2.8), persistance des clés `volume` et `muted` dans `Preferences` (D12, `crates/utsushi-store/src/prefs.rs`), aucune écriture en mode privé (C26/C87).
  - **Maquette HTML préalable validée par l'utilisateur** (FR/EN, C104) avant tout code d'interface.
- **Dépendances** : S.2, validation `ebur128` (Q1), validation maquette.
- **Hors périmètre** : sortie multicanal directe (5.1/7.1 natif, hors priorité stéréo), égaliseur multibande, écriture de tags ReplayGain dans les fichiers média.
- **Critères** :
  - **CS11** GIVEN un flux de synthèse 5.1 ou 7.1 à -12 LUFS WHEN la normalisation est réglée à -18 LUFS (puis -23 et -16 LUFS) THEN la sonie mesurée en sortie atteint la cible à `<= 0,5 LU` près, la vraie crête ne dépasse jamais `-1,0 dBTP` et le CPU de la chaîne reste `<= 2 %` d'un cœur.
  - **CS12** GIVEN la lecture en cours WHEN l'utilisateur modifie le volume (`Ctrl+Haut`/`Ctrl+Bas`/`Ctrl+molette`) ou active le muet (`F8`) THEN l'effet audio intervient en `<= 50 ms`, l'OSD affiche la valeur traduite (C104), et en mode privé aucune préférence n'est écrite sur disque (C87).
  - **CS13** *(erreur / refus)* GIVEN une valeur de volume hors bornes ou une cible LUFS hors `[-23, -16]` dans `preferences.toml` ou reçue par commande THEN la valeur est ramenée à la borne ou refusée proprement sans saturer ni produire de gain > plafond, et un fichier sans métadonnée de sonie ne bloque pas le démarrage.
  - **CS14** *(sécurité, confinement D10)* GIVEN la mesure de sonie complète en tâche de fond lancée sur un fichier non fiable WHEN elle analyse le fichier THEN elle s'exécute exclusivement dans le processus audio confiné AppContainer D10 (poignée RO seule, C14), bornée en temps et mémoire, sans accès disque par chemin ni réseau.
- **Alternatives écartées** :
  - Normalisation par estimation précoce sur les 3 ou 10 premières secondes (écart mesuré de 12,6 LU en S1 sur dialogue suivi d'action, `RAPPORT.md:45`).
  - Laisser le signal dépasser 0 dBFS et compter sur le limiteur système Windows (introduit des distorsions non maîtrisées selon le pilote).

### S.5 : Choix de piste audio et indicateur de débit audio à la demande

- **Résultat observable** : l'utilisateur voit la liste des pistes audio (langue, titre assaini, codec, canaux), change de piste sans redémarrer la vidéo, et l'indicateur de débit (`Ctrl+Maj+D`, 2.16) affiche le débit audio à côté du débit vidéo.
- **Périmètre** :
  - Enrichissement de la sonde `utsushi-analyze` pour renseigner les métadonnées audio dans `TrackInfo` (codec, canaux, fréquence, défaut, langue ISO 639-2, titre assaini C47).
  - Changement de piste audio à la volée (#6) : commande vers le fils audio confiné à l'instant courant de l'horloge, sans recréer le décodeur vidéo ni perdre la position, avec fondu court `<= 5 ms`.
  - Extension de `StatsReply` (`crates/utsushi-ipc/src/message.rs:353-356`) avec `audio_bitrate_bps` (`0` = inconnu -> affiche « - », C75) et mise à jour de l'OSD débit (`Ctrl+Maj+D`, coût nul quand masqué, C74).
  - Préférence de langue audio (Q4) sans mémorisation par fichier.
  - **Maquette HTML préalable validée par l'utilisateur** (menu/sélecteur de pistes et bloc débit, FR/EN, C104).
- **Dépendances** : S.3, S.4, validation maquette, Q4.
- **Hors périmètre** : pistes de sous-titres (lot 3, #5), pistes audio externes (fichiers séparés), mémorisation de la piste par fichier.
- **Critères** :
  - **CS15** GIVEN un fichier de synthèse `ZZ-TEST-bipiste.mp4` contenant deux pistes audio (FR et EN) WHEN l'utilisateur bascule vers la piste 2 THEN la piste change en `<= 150 ms` sans redémarrer la vidéo ni décaler l'image au-delà de 40 ms, et l'indicateur `Ctrl+Maj+D` affiche le débit audio (ou « - » si inconnu, C75).
  - **CS16** *(erreur / refus)* GIVEN un fichier contenant une piste 1 FLAC lisible et une piste 2 DTS non couverte (ou corrompue) WHEN l'utilisateur sélectionne la piste 2 THEN un message traduit FR/EN (C104, sans chemin C29) indique que la piste n'est pas prise en charge, **la piste 1 reste active** sans couper la vidéo et sans jouer de silence.
  - **CS17** *(sécurité, confinement D10 et C47)* GIVEN un fichier dont une piste porte un titre > 64 octets, des caractères de contrôle/BiDi ou un indice de piste hors `0..MAX_TRACKS` WHEN `utsushi-analyze` (confiné D10) et le fils audio confiné le traitent THEN les titres sont assainis côté producteur, revalidés/refusés côté principal (C47), jamais journalisés, et un indice hors bornes est rejeté sans panique.
- **Alternatives écartées** :
  - Fermer et rouvrir tout le fichier (y compris le décodeur vidéo) lors d'un changement de piste audio (provoque un écran noir et une perte de fluidité).
  - Stocker la piste choisie par fichier dans la base locale (crée une nouvelle trace de vie privée non nécessaire par rapport à une langue préférée globale).

### S.6 : Lecture de fichiers audio seuls

- **Résultat observable** : Utsushi ouvre et lit directement `.flac`, `.wav`, `.ogg`, `.oga`, `.mp3`, `.m4a`, `.mka` sans créer de pool GPU, en respectant les exclusions de vie privée et le mode privé.
- **Périmètre** :
  - Passage de `playable: true` pour les formats audio couverts dans `FORMATS` (`crates/utsushi-app/src/formats.rs:45-51`), mettant à jour automatiquement le dialogue d'ouverture et « suivant/précédent ».
  - Acceptation dans `map::check_probe` (`crates/utsushi-app/src/map.rs:82-91`) des sondes avec `video: None` et au moins une piste audio couverte.
  - Chemin d'exécution sans pool GPU dans `Worker::begin_decode` (`crates/utsushi-app/src/engine.rs:526-560`) : aucun `utsushi-decode.exe` vidéo ni texture D3D12 n'est créé.
  - Vue audio sobre dans la fenêtre principale (contrôles de lecture, temps, volume, normalisation, piste ; **maquette HTML préalable validée**, FR/EN C104).
  - Application stricte de `note_opened` / `save_position`, filtre d'exclusion (2.7, C92) et mode privé (C26).
- **Dépendances** : S.2, S.4, validation maquette.
- **Hors périmètre** : affichage de pochettes embarquées (risque parseur image hors lot), édition de tags ID3/Vorbis, bibliothèque musicale / indexation de disque, visualiseur spectral.
- **Critères** :
  - **CS18** GIVEN un fichier de synthèse `ZZ-TEST-son.flac` (5.1) WHEN il est ouvert dans Utsushi THEN la sonde annonce `video: None`, aucun pool de textures GPU ni processus `utsushi-decode` vidéo n'est créé, la lecture démarre en `<= 150 ms` (médiane) et va jusqu'à `Eos` avec seek et pause fonctionnels (reprend CF9).
  - **CS19** *(erreur / refus)* GIVEN un fichier audio seul `ZZ-TEST-dts.mka` (codec non couvert) ou `ZZ-TEST-tronque.flac` WHEN il est ouvert THEN Utsushi affiche une erreur typée traduite FR/EN (jamais de silence ni de plantage, reprend CF10/CF11) et reste utilisable.
  - **CS20** *(sécurité D10 + vie privée CF12)* GIVEN un fichier audio `ZZ-TEST-prive.flac` placé dans un dossier exclu (C92) ou ouvert en mode privé (C26) WHEN il est lu dans le fils audio confiné D10 THEN le fils reste sans accès disque/réseau, aucune trace n'est écrite dans les récents ni la reprise, et aucun tag (titre, artiste) n'est journalisé.
- **Alternatives écartées** :
  - Créer un contexte GPU et une texture noire factice pour réutiliser le chemin vidéo (gaspillage mémoire/démarrage contraire à D9).
  - Extraire et afficher les pochettes embarquées dès ce sous-lot (ajoute une surface d'attaque décodeur d'images JPEG/PNG dans le principal).

### S.7 : Listes de lecture (playlists, D9 et D20)

- **Résultat observable** : l'utilisateur peut ouvrir un dossier comme liste de lecture, voir la liste dans un panneau dédié avec le fichier en cours repéré, cliquer pour passer à un autre fichier, et naviguer de façon cohérente avec « suivant/précédent », l'action de fin et SMTC.
- **Périmètre** :
  - Ouverture d'un **dossier comme liste de lecture** (D20) : énumération bornée (`<= 10 000` entrées, ordre naturel comme C81/C85, mêmes filtres `FORMATS` et contrôles `checked_path`).
  - **Panneau de la liste de lecture** (D20) : affiche les entrées en texte brut assaini (jamais de chemin complet exposé si non souhaité, pas d'interprétation), repère le fichier en cours, permet un clic ou le clavier pour passer à une autre entrée. **Maquette HTML préalable validée** (FR/EN, C104).
  - Cohérence avec « fichier suivant / précédent » (2.4), action de fin (2.5) et touches multimédia SMTC (2.10) : quand une liste de lecture est active, « suivant / précédent » suit la liste.
  - Respect du filtre d'exclusion (2.7) et du mode privé (C26) : liste tenue en mémoire seulement par défaut (voir Q5 pour les fichiers `.m3u8`).
- **Dépendances** : S.6, validation maquette, Q5.
- **Hors périmètre** : playlists distantes/HTTP (interdit par C18 zéro réseau), lecture récursive profonde non bornée, création/édition de bibliothèque musicale persistante.
- **Critères** :
  - **CS21** GIVEN un dossier contenant `ZZ-TEST-2.flac`, `ZZ-TEST-10.flac`, `ZZ-TEST-3.mp4` WHEN l'utilisateur ouvre le dossier comme liste de lecture THEN le panneau affiche les 3 fichiers dans l'ordre naturel (2, 3, 10), repère le fichier en cours, un clic ou « suivant » passe à l'entrée choisie, et la fin d'un fichier enchaîne selon l'action de fin.
  - **CS22** *(erreur / refus / borne)* GIVEN un dossier de 100 000 entrées, un dossier illisible ou une entrée supprimée en cours de liste WHEN la liste est chargée ou avancée THEN l'énumération est bornée à 10 000 entrées sans geler l'interface, une entrée illisible affiche un avis traduit FR/EN sans fermer le lecteur et permet de passer à l'entrée suivante.
  - **CS23** *(sécurité D10 + chemins non fiables)* GIVEN un dossier contenant des noms avec caractères de contrôle/BiDi, des liens vers chemins réseau UNC ou un fichier hostile en entrée de liste WHEN la liste est chargée et jouée THEN les noms sont assainis à l'affichage, les chemins réseau sont refusés (C18), aucun chemin n'est journalisé (C29) et chaque média est lu dans les fils confinés AppContainer D10.
- **Alternatives écartées** :
  - Enregistrer automatiquement toute liste de lecture sur disque dans le dossier de données (crée une nouvelle donnée personnelle de chemins en clair non demandée, contraire à la minimisation RGPD).
  - Permettre des URL `http://` ou `\\serveur\` dans les listes de lecture (viole C18 zéro réseau).

### S.8 : Vitesse de lecture audio avec correction de hauteur (D17, ex-2.14)

- **Résultat observable** : de 0,25x à 4x, le son reste synchronisé avec la vidéo (2.11) et conserve sa hauteur d'origine sans effet « voix de dessin animé » ni décrochage.
- **Périmètre** :
  - **Micro-spike qualité préalable** (D17, `docs/LOT-2.md:51,295`) : comparer WSOLA maison (~300 lignes Rust pur, 0 dépendance, 0 `unsafe`) face à une alternative uniquement si la qualité s'avère insuffisante sur voix à 0,5x, 1,25x, 1,5x et 2x.
  - Activation de `Message::Rate { epoch, rate_permille }` (déjà réservé dans `crates/utsushi-ipc/src/message.rs:343-346`, 250..=4000, aujourd'hui refusé par `decoder.rs:192`) et ajustement de l'horloge audio maître au facteur de vitesse.
  - Comportement cohérent avec 2.11 : retour à 1x à l'ouverture d'un nouveau fichier (C73), alignement si la vitesse est ramenée par `Pacer::sustainable_rate` (C72).
- **Dépendances** : S.3, S.4, micro-spike D17, Q7.
- **Hors périmètre** : vitesse hors `[0,25x, 4x]`, réglage indépendant de la hauteur (pitch shift manuel), mémorisation de la vitesse entre fichiers (C73).
- **Critères** :
  - **CS24** *(mesurable)* GIVEN une vidéo de synthèse de 10 s avec un sinus de 440 Hz et voix synthétique WHEN la vitesse passe à 0,5x, 1,5x et 2x THEN la durée réelle suit le facteur de vitesse (tolérance 5 %), la fréquence fondamentale reste à 440 Hz (tolérance <= 2 %), l'écart A/V reste `<= 40 ms` et le CPU total audio reste `<= 6 %` d'un cœur.
  - **CS25** *(erreur / refus)* GIVEN un message `Rate` hors `[250, 4000]` ou hors séquence (avant `Open` ou époque périmée) WHEN il est reçu THEN il est rejeté par la validation IPC (C15) et le fils fautif est arrêté ; GIVEN un changement de fichier THEN la vitesse revient à 1x (C73).
  - **CS26** *(sécurité, confinement D10)* GIVEN des changements rapides de vitesse en rafale sur un flux lu dans le fils audio confiné D10 WHEN le moteur traite les commandes THEN la mémoire des tampons WSOLA reste strictement bornée (pas d'allocation dynamique non bornée), le fils reste confiné sans accès disque/réseau et 0 panique ne survient.
- **Alternatives écartées** :
  - Accélérer l'audio par simple rééchantillonnage `rubato` sans correction de hauteur (rend les voix inintelligibles dès 1,5x ou 0,5x).
  - Embarquer une bibliothèque C++ (`signalsmith-stretch` / `soundtouch`) sans nécessité démontrée (ajoute un compilateur C++ et une surface mémoire non sûre).

---

## 6. Inventaire des dépendances (validation une par une, D9)

Aucune dépendance n'est ajoutée sans accord explicite de l'utilisateur (D9).

### 6.1 Liste Go du spike S1 (`spikes/s1-audio/Cargo.toml:13-17`, `RAPPORT.md:64-67`)

| Crate | Version S1 | Rôle | Licence | `unsafe` (S1) | Statut et précaution |
|---|---|---|---|---|---|
| `symphonia` | 0.6.1 | Décodage FLAC, Vorbis, PCM/WAV (+ démultiplexage) | MPL-2.0 | 0 (`forbid(unsafe_code)`) | **GO S1** ; `cargo deny` OK. À valider (Q1). |
| `ebur128` | 0.1.11 | Mesure sonie EBU R128 (I, LRA, vraie crête) | MIT | 44 lignes | **GO S1** ; ne traite que du PCM déjà décodé. À valider (Q1). |
| `rubato` | 5.1.1 | Rééchantillonnage FFT haute qualité | MIT | 54 lignes | **GO S1** ; ne traite que du PCM déjà décodé. À valider (Q1). |
| `cpal` | 0.18.2 | Sortie audio WASAPI partagé | Apache-2.0 | via API OS | **GO S1** ; sortie audio uniquement. À valider (Q1). |
| `oxideav-ac3` | 0.0.12 | Décodage AC-3 et E-AC-3 | MIT | 1 ligne | **GO conditionnel S1** : très jeune (`0.0.12`), avis juridique #15, écart 22 dB bruit/voix, fuzzing obligatoire dans le fils confiné (Q2). |

*(Le limiteur vraie crête `-1 dBTP`, le downmix BS.775 et les filtres voix claires/mode nuit sont du code maison Rust pur, 0 dépendance, 0 `unsafe`.)*

### 6.2 Dépendances hors liste Go signalées comme questions

- **`oxideav-core` (`0.1`, MIT, 11 lignes `unsafe`)** : **hors liste Go initiale**, mais **imposée directement** par `oxideav-ac3` qui ne ré-exporte pas ses types d'interface publique (`spikes/s1-audio/Cargo.toml:18-19`, `RAPPORT.md:65`). Soumise à validation explicite en Q1/Q2.
- **Fonctionnalité `mp3` de `symphonia`** : déjà dans la même crate `symphonia` (MPL-2.0, 0 `unsafe`), mais **non testée en S1** (`docs/LOT-FORMATS.md:45,72`). Soumise à confirmation en Q1.
- **Correction de hauteur (S.8 / D17)** : aucune crate proposée par défaut (recommandation : WSOLA maison sans dépendance, Q7).

---

## 7. Sécurité par conception et vie privée (RGPD)

### 7.1 Sécurité par conception

| Frontière | Qui appelle | Données reçues | Si détourné |
|---|---|---|---|
| **Fils audio confiné (D10)** | Principal via tubes anonymes + poignée RO (C14) | Octets média bruts (conteneurs, flux audio) | AppContainer 0 capacité (pas de disque par chemin, pas de réseau C18), Job Object C34, `SetDefaultDllDirectories`, 0 repli non confiné. |
| **Tampon circulaire PCM partagé** | Fils audio -> Principal | Blocs PCM f32 + PTS | Taille bornée (<= 4 Mio), poignée anonyme (`Child::import_handle`), filtrage `NaN`/`Inf`, bornes PTS/fréquence/canaux ; faute = arrêt du fils. |
| **MFT AAC Media Foundation** | Fils audio confiné | Paquets AAC (<= 2 ch en S.2, <= 6 ch en F.5) | Liste blanche MFT explicite (menace 6), isolé en AppContainer D10. |
| **Panneau liste de lecture (S.7)** | Système de fichiers (dossier) | Noms de fichiers | Entrées non fiables, énumération bornée (`<= 10 000`), assainissement BiDi/contrôle, refus chemins réseau (C18), 0 chemin journalisé (C29). |

### 7.2 Les cinq questions de vie privée (RGPD)

| Traitement | Quelle donnée | Pourquoi | Qui la voit | Combien de temps | Comment l'effacer |
|---|---|---|---|---|---|
| **Volume, muet, cible LUFS, voix claires / mode nuit (S.4)** | Réglages numériques et booléens (non personnels) | Retrouver le confort d'écoute | L'utilisateur, localement | Jusqu'à effacement des préférences | Effacement des préférences ; rien d'écrit en mode privé (C87) |
| **Langue audio préférée (S.5, Q4)** | Code langue ISO 639-2 global (non lié à un fichier) | Choisir automatiquement la langue souhaitée | L'utilisateur, localement | Jusqu'à effacement des préférences | Effacement des préférences |
| **Fichiers audio seuls (S.6)** | Récents et reprise existants (chemins / HMAC) | Retrouver ses lectures | L'utilisateur, localement | Comme les vidéos existantes | Exclusions (2.7), mode privé (C26), « Effacer toutes les données » (C96) |
| **Liste de lecture en mémoire (S.7)** | Liste de chemins du dossier ouvert, en RAM uniquement | Enchaîner et naviguer dans le dossier | Processus principal uniquement | Durée de la session / fermeture | Fermeture du lecteur ; jamais écrite sur disque ni journalisée |
| **Titres / tags audio (S.5, S.6)** | Chaînes lues en mémoire pour l'affichage brut | Identifier pistes et fichiers | L'utilisateur à l'écran | Durée de lecture du fichier | Jamais écrits dans les journaux (C29) ni dans les préférences |

---

## 8. Questions ouvertes à trancher par l'utilisateur

1. **Validation une par une des dépendances Go de S1 + écarts hors liste Go (D9)** : confirmez-vous l'ajout au workspace de `symphonia` (FLAC, Vorbis, PCM/WAV + fonctionnalité `mp3` non testée en S1), `ebur128`, `rubato` et `cpal` ? Et, si AC-3/E-AC-3 est retenu, acceptez-vous **`oxideav-core`** (hors liste Go initiale, imposée par `oxideav-ac3`, `spikes/s1-audio/Cargo.toml:19`) ?
   - *Recommandation* : valider `symphonia` (avec `mp3`), `ebur128`, `rubato`, `cpal` dès maintenant ; différer `oxideav-ac3` + `oxideav-core` jusqu'à levée des réserves S1 (Q2).
2. **Stratégie pour `oxideav-ac3` (AC-3 / E-AC-3)** : faut-il démarrer S.2 sans AC-3/E-AC-3 et l'activer dans un lot de suivi après (a) avis juridique #15, (b) élucidation de l'écart 22 dB sur bruit/voix (`RAPPORT.md:22`) et (c) fuzzing préalable de la crate 0.0.12 ?
   - *Recommandation* : **oui**, démarrer S.2 sur FLAC/Vorbis/WAV/MP3/AAC stéréo MF et n'activer `oxideav-ac3` + `oxideav-core` qu'une fois les trois réserves levées.
3. **Emplacement de la sortie WASAPI (`cpal`) vis-à-vis du confinement D10** : placer la sortie WASAPI et la chaîne PCM (`rubato`/`ebur128`/limiteur) dans le processus principal alimenté par un tampon circulaire PCM f32 anonyme validé venant du fils audio confiné D10, ou tenter WASAPI directement depuis l'AppContainer ?
   - *Recommandation* : **tampon circulaire PCM f32 anonyme -> sortie WASAPI côté principal** ; le fils de décodage reste en AppContainer strict à 0 capacité (aucune capacité audio à ouvrir, risque nul de blocage WASAPI en AppContainer).
4. **Mémoire du choix de piste audio (S.5)** : mémoriser une langue audio préférée globale dans `preferences.toml` (zéro donnée par fichier), ou mémoriser la piste par fichier ?
   - *Recommandation* : **langue préférée globale uniquement** (conforme à la minimisation RGPD).
5. **Format des listes de lecture (S.7, D20)** : en v1, limiter la liste de lecture à l'ouverture d'un dossier en mémoire uniquement (zéro fichier écrit sur disque), ou inclure aussi la lecture de fichiers `.m3u8` locaux ?
   - *Recommandation* : **dossier en mémoire uniquement en v1** (simple, rapide, zéro nouvelle donnée personnelle sur disque ; lecture `.m3u8` bornée dans un sous-lot ultérieur si besoin).
6. **Contrôles système SMTC (D16) pour l'audio seul et les playlists** : conserver la règle D16 actuelle (aucune métadonnée publiée : titre générique, désactivé en mode privé), ou afficher le titre de la piste hors mode privé ?
   - *Recommandation* : **conserver D16** (aucune métadonnée publiée) par cohérence vie privée.
7. **Correction de hauteur (S.8 / D17)** : partir sur un micro-spike WSOLA maison (0 dépendance, ~300 lignes Rust pur) avant d'envisager une crate externe ?
   - *Recommandation* : **oui**, WSOLA maison évalué par micro-spike de qualité sur voix (0,5x à 2x).
8. **Maquettes d'interface (S.4, S.5, S.6, S.7)** : confirmez-vous la production d'un lot de maquettes HTML (FR/EN) pour les contrôles audio (volume, normalisation -23..-16 LUFS, voix claires, mode nuit), le sélecteur de pistes, la vue audio seul et le panneau de liste de lecture avant tout code d'interface ?
   - *Recommandation* : **oui**, conformément à la méthode commune.

---

## 9. Non vérifié dans ce cadrage

- **Aucune écoute réelle** : S1 n'a pas joué de son audible ; les réglages « voix claires » (+3/+6 dB), « mode nuit » et les coefficients 7.1 (0,5) restent à valider à l'oreille (`spikes/s1-audio/RAPPORT.md:71-72`).
- **Périphériques audio réels** : S1 n'a mesuré qu'un périphérique virtuel (SteelSeries Sonar, 33 ms) ; les latences WASAPI sur carte son intégrée, USB, HDMI ou Bluetooth restent à mesurer en S.2/S.3.
- **AAC stéréo / 5.1 via Media Foundation sous AppContainer D10** : non encore mesuré dans Utsushi (le décodage vidéo MF sous D10 est en cours de validation en PR #135/#137).
- **MP3 via Symphonia** : non testé dans le spike S1 (tags ID3v2 complexes et faux en-têtes à couvrir par tests et fuzzing en S.2).
- **AC-3 / E-AC-3** : cause de l'écart 22 dB sur bruit/voix non établie, fuzzing d'`oxideav-ac3` 0.0.12 non fait, avis juridique #15 non obtenu.
- **Qualité WSOLA (S.8)** : non mesurée (objet du micro-spike D17).
- **Performances de la mesure `ebur128` en flux de fond** : mesurée en une passe en S1, pas encore en tâche de fond concurrente à une lecture vidéo 4K60.
