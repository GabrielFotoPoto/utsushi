# Lot formats : proposition de cadrage (conteneurs, codecs vidéo et audio)

Statut : **proposition de cadrage** (2026-12-13), aucun code écrit, aucune dépendance ajoutée. L'utilisateur choisit le périmètre point par point et tranche les questions de la section « Points à trancher ». Document vivant, mis à jour par pull request.

## Intention

Répondre à la décision de l'utilisateur : « il faut prévoir la lecture de tout type de format, y compris les fichiers audio ».

Aujourd'hui, sur `main`, le lecteur n'accepte que le conteneur MP4 (sonde `crates/utsushi-analyze/src/probe.rs:242`, filtre de dialogue `crates/utsushi-app/src/dialog.rs:65`, liste d'extensions `crates/utsushi-app/src/folder.rs:21`) et la vidéo H.264 / HEVC via Media Foundation (`docs/DECODAGE.md`). Le MKV est reconnu uniquement pour être refusé proprement (`probe.rs:28`, `ErrorCode::UnsupportedFormat`) et aucun fichier audio seul n'est lu (`docs/IPC.md:44` : la sonde IPC v2 l'accepte déjà, mais `map::check_probe` le refuse tant que le son n'est pas en place).

Ce cadrage couvre :
- l'inventaire des conteneurs, codecs vidéo et codecs audio avec leur voie de décodage, licence, brevets, maturité et risque de sécurité ;
- l'articulation avec le futur **lot son** (décision D9, `docs/LOT-2.md:47`) sans la casser ;
- un découpage en sous-lots petits et vérifiables (Hors périmètre, critères GIVEN/WHEN/THEN, alternatives écartées) ;
- les exigences de sécurité (isolation, fuzzing, bornes) et de vie privée (RGPD) ;
- les points à trancher par l'utilisateur.

## Décisions déjà prises (à respecter)

- **Moteur hybride (#11, `docs/CADRAGE.md:44-49`, `:84`)** : conteneurs, audio, sous-titres et codecs libres en Rust ; décodage matériel système pour les codecs à brevets (Media Foundation sous Windows, puis VideoToolbox sous macOS et VA-API sous Linux). Pas de FFmpeg ni libmpv embarqués (`docs/CADRAGE.md:57`).
- **Codecs à brevets (#15, `docs/CADRAGE.md:69`)** : uniquement via le décodage du système ou un module optionnel que l'utilisateur installe lui-même, jamais téléchargé automatiquement ; avis juridique avant toute publication.
- **Isolation en 3 processus (#16, `docs/CADRAGE.md:71`, `docs/MODELE-MENACE.md:28-40`)** : principal (broker), analyse sans aucun droit (démultiplexage, parseurs), décodage matériel restreint. Fichier transmis uniquement par poignée en lecture seule (C14).
- **Pas de repli mémoire CPU sur la vidéo (D2, `docs/DECODAGE.md:45`)** : le décodeur vidéo produit des textures GPU partagées. Tout repli logiciel (ex. AV1 via `rav1d`) demande une décision explicite.
- **Licence et ASM de `rav1d` (#33, `docs/CADRAGE.md:87`, `:231`)** : à vérifier avant tout décodage logiciel AV1 (`rav1d` 1.1.0 est BSD-2-Clause mais embarque de l'ASM ; `rav1d-safe` 0.7.0 est AGPL-3.0-only OR commercial).
- **Lot son séparé (D9 et D20, `docs/LOT-2.md:47`, `:59`)** : le lot son couvre l'audio, la lecture de fichiers audio seuls, les listes de lecture (playlists, dossier comme playlist, panneau), avec la **performance comme critère prioritaire** et chaque nouvelle dépendance validée une par une.
- **Zéro réseau par défaut (C18, `docs/MODELE-MENACE.md:52`)**, **aucun chemin dans les journaux (C29)**, **langues FR/EN (C104, D19)**.

---

## 1. Inventaire des formats et codecs

Rappel : les mentions de brevets ci-dessous ne constituent **pas un avis juridique** (`docs/CADRAGE.md:123`). Le statut des crates hors S1 et lot 1 est indiqué comme non vérifié quand il n'a pas été mesuré dans ce dépôt.

### 1.1 Conteneurs

| Conteneur (extensions) | Voie de lecture / démultiplexage | Licence (piste Rust) | Brevets | Maturité | Risque sécurité et isolation |
|---|---|---|---|---|---|
| **MP4 / M4V / M4A / MOV** (`.mp4`, `.m4v`, `.m4a`, `.mov`) | Sonde Rust maison (`utsushi-analyze`) + Symphonia (`isomp4`) pour l'audio ; Media Foundation pour le décodage matériel vidéo existant | Maison (GPL-3.0) ; Symphonia (MPL-2.0) | Format ISO BMFF ouvert (brevets sur les codecs internes, pas sur le conteneur de base) | Haute (MP4 en place au lot 1 ; MOV proche mais atomes spécifiques à vérifier) | Boîtes imbriquées, tailles falsifiées, atomes de 4 Gio (déjà testé sur 747 cas, `DECODAGE.md:77`). Isolé dans `utsushi-analyze` et `utsushi-decode`. |
| **MKV / MKA** (`.mkv`, `.mka`) | Démultiplexeur Rust (Symphonia `mkv` validé en S1 pour l'audio, ou crate EBML/Matroska dédiée pour la vidéo) ; alternative : Media Foundation (Windows 10/11) | MPL-2.0 (Symphonia) | Libre (spécification ouverte) | Moyenne à haute (audio OK en S1 ; extraction vidéo Symphonia non vérifiée, `CADRAGE.md:237`) | EBML récursif, blocs compressés (zlib/header stripping), **polices et pièces jointes embarquées** (menace 4, `MODELE-MENACE.md:20`). Isolé dans `utsushi-analyze`, pièces jointes ignorées tant que hors lot sous-titres. |
| **WebM** (`.webm`) | Sous-ensemble de Matroska (même démultiplexeur EBML que MKV) | MPL-2.0 | Libre | Haute (même base que MKV, plus simple) | Même surface qu'EBML/MKV (sans polices embarquées en standard, mais un fichier hostile peut en contenir). Isolé. |
| **OGG / OGA / OGV** (`.ogg`, `.oga`, `.ogv`) | Symphonia (`ogg`, validé en S1 pour Vorbis) | MPL-2.0 | Libre | Haute (audio vérifié en S1) | Pages chaînées, boucles de recherche de synchronisation, tailles de paquets. Isolé dans `utsushi-analyze` / `utsushi-decode`. |
| **WAV / AIFF** (`.wav`, `.aif`, `.aiff`) | Symphonia (`wav`, validé en S1) | MPL-2.0 | Libre | Haute (vérifié en S1) | En-têtes RIFF/chunks malformés, tailles annoncées fausses. Surface faible, isolé. |
| **FLAC brut** (`.flac`) | Symphonia (`flac`, validé en S1) | MPL-2.0 | Libre | Haute (vérifié en S1) | Blocs de métadonnées et pochettes géantes (bornes mémoire obligatoires). Isolé. |
| **MP3 brut** (`.mp3`) | Symphonia (`mp3`) | MPL-2.0 | Brevets expirés | Haute (non testé en S1) | Tags ID3v2 complexes (synchronisation, images embarquées), faux en-têtes de trame. Isolé. |
| **AVI** (`.avi`) | Media Foundation (système) ou parseur RIFF Rust (non évalué) | OS / à évaluer | Format ancien, sans brevet actif connu (non vérifié) | Moyenne (MF natif Windows, support variable selon codecs internes) | Format RIFF peu strict, index `idx1` corrompus, débordements classiques dans les parseurs C. Isolé dans `utsushi-decode`. |
| **MPEG-TS / M2TS** (`.ts`, `.m2ts`) | Media Foundation (système) ou démultiplexeur Rust (ex. `mpeg2ts-reader`, non évalué) | OS / à évaluer | Norme ISO/IEC 13818-1 (brevets anciens, à vérifier) | Moyenne (paquets 188/192 octets, pas d'index natif, seek difficile) | Flux sans table de fin, resynchronisation infinie, PID multiples, changements de format en cours de flux. Isolé. |
| **FLV** (`.flv`) | Module optionnel ou parseur Rust (non évalué ; absent de MF natif) | À évaluer | Spécification publique (Adobe) | Faible priorité (format en fin de vie) | Tags AMF/script embarqués (à ignorer strictement). Isolé. |
| **ASF / WMV / WMA** (`.asf`, `.wmv`, `.wma`) | Media Foundation (natif Windows) | OS | Propriétaire Microsoft (couvert par l'OS sous Windows) | Haute sous Windows, faible hors Windows | Parseur C++ système (surface MF). Isolé dans `utsushi-decode`. |

### 1.2 Codecs vidéo

| Codec vidéo | Voie de décodage | Licence | Brevets | Maturité | Risque sécurité et isolation |
|---|---|---|---|---|---|
| **H.264 / AVC** | Media Foundation (matériel GPU, déjà en place) ; VideoToolbox (macOS), VA-API (Linux) plus tard | OS | Brevets actifs (#15 : OS uniquement) | Haute (vérifié au lot 1, `DECODAGE.md`) | Décodeur C++ système + pilote GPU. Isolé dans `utsushi-decode` (AppContainer au lot 2c), liste blanche MFT (menace 6). |
| **HEVC / H.265** | Media Foundation + extension HEVC du Microsoft Store (installée par l'utilisateur) | OS / extension utilisateur | Brevets actifs (#15 : jamais embarqué ni téléchargé) | Haute si extension présente (testé au lot 1, `DECODAGE.md:62-72`, fuite de 1 poignée/seek connue) | Même surface que H.264. Si extension absente : erreur typée explicite (jamais un plantage). |
| **VP9** | Voie 1 : Media Foundation + extension VP9 Windows (matériel GPU, zéro-copie D2). Voie 2 : crate Rust / module (aucun décodeur Rust pur mûr vérifié) | OS / extension | Libre de redevances (Google) | Haute via MF/GPU sur matériel récent (non vérifié ici) | Voie MF : surface système isolée dans `utsushi-decode`. |
| **AV1** | Voie 1 : Media Foundation + extension AV1 Windows (matériel GPU, zéro-copie D2). Voie 2 : `rav1d` (Rust + ASM, bloqué sur #33) | OS ; `rav1d` BSD-2-Clause (`rav1d-safe` AGPL-3.0, #33) | Libre de redevances (AOM) | Voie MF : haute sur GPU récents (RTX 30+, Intel Xe+, RDNA2+). `rav1d` : non vérifiée (`CADRAGE.md:240`) | Voie MF : isolé GPU. Voie `rav1d` : ~160 000 lignes d'ASM (non vérifié, `CADRAGE.md:245`), impose un transport mémoire partagée hors D2. |
| **VP8** | Media Foundation (extension Web Media Extensions) ou module optionnel | OS | Libre (Google) | Moyenne (en déclin au profit de VP9/AV1) | Isolé dans `utsushi-decode`. |
| **MPEG-2** | Media Foundation + extension MPEG-2 Windows (installée par l'utilisateur) | OS / extension | Brevets expirés (à confirmer) | Moyenne (usage hérité, DVD écarté par `CADRAGE.md:55`) | Entrelacement fréquent (non vérifié, `DECODAGE.md:100`). Isolé dans `utsushi-decode`. |
| **MPEG-4 Part 2 (DivX/Xvid) / VC-1 / WMV** | Media Foundation (VC-1/WMV natif Windows) ; MPEG-4 Part 2 : module optionnel ou hors v1 | OS / module | Brevets anciens / propriétaires (#15) | Faible priorité (formats hérités) | Parseurs anciens, flux souvent non conformes. Isolé dans `utsushi-decode`. |

### 1.3 Codecs audio

Base vérifiée : rapport du spike S1 (`spikes/s1-audio/RAPPORT.md`).

| Codec audio | Voie de décodage | Licence | Brevets | Maturité (S1 / estimée) | Risque sécurité et isolation |
|---|---|---|---|---|---|
| **PCM / WAV** | Symphonia (`pcm`, `wav`) | MPL-2.0 (`forbid(unsafe_code)`) | Libre | **GO S1** (5.1 exact, `RAPPORT.md:21`) | Très faible (données brutes + en-tête borné). Isolé. |
| **FLAC** | Symphonia (`flac`) | MPL-2.0 (`forbid(unsafe_code)`) | Libre | **GO S1** (5.1 et 7.1 exacts au bit près, `RAPPORT.md:19`) | Faible (Rust sûr sans `unsafe`). Isolé. |
| **Vorbis** | Symphonia (`vorbis`) | MPL-2.0 (`forbid(unsafe_code)`) | Libre | **GO S1** (5.1 OK, SNR 139 dB, `RAPPORT.md:20`) | Faible à moyen (codebooks complexes, risques CPU/RAM). Bornes de mémoire, isolé. |
| **MP3** | Symphonia (`mp3`) | MPL-2.0 (`forbid(unsafe_code)`) | Brevets expirés | Haute (Symphonia mature ; non testé en S1) | Faible (Rust sans `unsafe`). Isolé. |
| **ALAC** | Symphonia (`alac`) | MPL-2.0 (`forbid(unsafe_code)`) | Libre (Apache-2.0 Apple) | Moyenne (non testé en S1) | Faible (Rust sans `unsafe`). Isolé. |
| **AAC stéréo (LC <= 2 ch)** | Symphonia (`aac`) ou Media Foundation | MPL-2.0 / OS | Brevets actifs (#15 : préférer OS ou vérifier périmètre juridique) | Symphonia : stéréo LC seulement, **refuse > 2 ch et SBR/HE-AAC** (`RAPPORT.md:24`) | Symphonia : Rust sans `unsafe`. MF : C++ système isolé dans `utsushi-decode`. |
| **AAC multicanal (5.1/7.1) et HE-AAC** | **NO-GO S1** en Rust (`RAPPORT.md:24`). Voie proposée : **Media Foundation** (décodeur AAC natif Windows) | OS | Brevets actifs (#15 : OS conforme) | Haute via MF (natif Windows, non encore mesuré dans Utsushi) | Décodeur C++ système. Isolé dans `utsushi-decode`, liste blanche MFT. |
| **AC-3 / E-AC-3** | `oxideav-ac3` 0.0.12 (+ `oxideav-core`) | MIT | AC-3 : brevets expirés en 2017 (sources secondaires, `CADRAGE.md:126`) ; E-AC-3 : **à vérifier juridiquement (#15)** | **GO conditionnel S1** (5.1 OK sur tonal, écart 22 dB sur bruit à élucider, très jeune `0.0.12`, `RAPPORT.md:22,67`) | 12 lignes `unsafe` dans `oxideav-core`/`oxideav-ac3` (`RAPPORT.md:66`), crate très jeune : **fuzzing obligatoire** avant adoption, strictement dans `utsushi-decode`. |
| **Opus** | **NO-GO S1** (absent de Symphonia 0.6.1, `RAPPORT.md:25`). Voies : (a) crate Rust pure (`symphonia-codec-opus` sur branche récente ou autre crate sans C) ; (b) Media Foundation (extension Web Media Extensions) | MPL-2.0 / OS | Libre (IETF RFC 6716) | Non vérifiée (branche `master` Symphonia le liste en statut « - », `CADRAGE.md:227`) | Voie Rust pure sans `unsafe` : surface faible. Voie MF : isolé dans `utsushi-decode`. |
| **DTS** | **NO-GO S1** (`RAPPORT.md:27`). Voie : module optionnel installé par l'utilisateur (ou hors v1) | Module externe | Brevets actifs (#15 : jamais embarqué) | Non couvert en Rust pur | Surface C/module externe : frontière de confiance dédiée si retenu. |
| **TrueHD** | **NO-GO S1** (`RAPPORT.md:26`). Voie : module optionnel installé par l'utilisateur (ou hors v1) | Module externe | Brevets actifs (#15 : jamais embarqué) | Non couvert en Rust pur | Idem DTS. |

---

## 2. Articulation avec le lot son (D9 et D20)

La décision **D9** (`docs/LOT-2.md:47`) fixe que le **lot son** est un lot séparé qui couvre le décodage audio, l'horloge audio maître, la chaîne de sonie (S1), les **fichiers audio seuls**, les **listes de lecture (playlists, D20)** et la **performance comme critère prioritaire**, avec validation des dépendances **une par une**.

Le présent lot formats **ne remplace pas** le lot son et ne duplique pas son cadrage : il définit le socle de conteneurs et de codecs qui sert à la fois à la vidéo et à l'audio, dans un ordre qui évite toute réécriture du contrat IPC ou de la sonde.

### Ordre recommandé

```mermaid
flowchart LR
  F1[F.1 Sonde multi-conteneurs et erreurs typees] --> F2[F.2 MKV / WebM / MOV video H.264 et HEVC]
  F1 --> F3[F.3 Lot son D9 : audio + fichiers audio seuls + playlists]
  F2 --> F3
  F2 --> F4[F.4 Video libre : VP9, AV1, VP8 materiel]
  F3 --> F5[F.5 Audio manquant S1 : Opus, AAC 5.1/7.1, ALAC]
  F4 --> F6[F.6 Formats herites et modules optionnels]
  F5 --> F6
```

Pourquoi cet ordre :
1. **F.1 d'abord** : poser une table unique des extensions/conteneurs reconnus, une sonde multi-conteneurs dans `utsushi-analyze` et des codes d'erreur précis (distinguer fichier corrompu, codec absent, extension système HEVC/VP9/AV1 absente). Cela débloque à la fois la vidéo (F.2) et l'audio seul (F.3) sans retoucher `dialog.rs` et `folder.rs` à chaque format.
2. **F.2 avant ou en parallèle du lot son** : apporter le démultiplexage **MKV / WebM / MOV** pour H.264 et HEVC. Le MKV est le conteneur le plus courant pour les films 5.1 : l'avoir prêt permet au lot son de tester aussitôt la synchronisation audio/vidéo et le downmix 5.1 sur MP4 et MKV réels.
3. **F.3 = lot son (D9)** : s'appuie sur F.1 (sonde audio seul déjà permise par `docs/IPC.md:38-44`) et F.2 (MKV/MP4) pour activer la lecture des fichiers audio seuls (`.flac`, `.wav`, `.ogg`, `.mp3`, `.m4a`, `.mka`) et des pistes audio des vidéos, avec les playlists (D20) et les seuils de performance cadrés dans le document dédié du lot son.
4. **F.4 ensuite** : ajouter VP9, AV1 et VP8 en vidéo (voie matérielle Media Foundation d'abord pour garder le zéro-copie GPU D2 et ne pas bloquer sur l'issue #33 de `rav1d`).
5. **F.5 après le socle son** : combler les NO-GO utiles de S1 (AAC 5.1/7.1 via Media Foundation pour respecter #15, Opus via micro-spike Rust pur ou MF, ALAC via Symphonia).
6. **F.6 en dernier (hors v1 recommandé)** : conteneurs hérités (AVI, TS/M2TS, FLV, ASF) et codecs propriétaires non fournis par l'OS (DTS, TrueHD via module optionnel).

---

## 3. Découpage en sous-lots

Chaque sous-lot vise un résultat observable petit, testable en TDD (rouge puis vert) avec des fichiers générés ou synthétiques fictifs (`ZZ-TEST-*`), sans média personnel. Tout message visible nouveau suit **C104** (`fr.po` et `en.po`).

### F.1 : Sonde multi-conteneurs, registre d'extensions et erreurs de format typées

- **Périmètre** :
  - Table unique des formats pris en charge (centralisant ce qui est aujourd'hui en dur dans `dialog.rs:65` et `folder.rs:21`), distinguant vidéo et audio, pour la boîte de dialogue d'ouverture et « fichier suivant / précédent ».
  - Extension de la sonde `utsushi-analyze` (toujours par poignée seule, sans droits) pour identifier par signature d'en-tête (jamais par l'extension seule) : MP4/MOV/M4A, MKV/WebM (EBML), OGG, WAV, FLAC, MP3, AVI, MPEG-TS.
  - Évolution de `utsushi-ipc` (version 3 si le fil change, D11) : énumération `Container`, extension de `Codec` (`message.rs:57`) pour VP8, MPEG-2, codecs audio de base, et code d'erreur `SystemExtensionMissing` (ou détail typé) pour distinguer une extension système absente (ex. HEVC) d'un fichier corrompu ou d'un format inconnu.
- **Dépendances** : lot 2.1 (IPC v2 fusionné). Aucune nouvelle crate requise pour la détection d'en-têtes bornée.
- **Hors périmètre** : décodage effectif des nouveaux conteneurs, lecture audio, playlists, extraction de pochettes ou de polices MKV.
- **Critères** :
  - **CF1** GIVEN un fichier `ZZ-TEST-clip.mkv` renommé en `.mp4` WHEN la sonde l'analyse THEN elle l'identifie comme conteneur Matroska par sa signature EBML et non par son extension.
  - **CF2** *(erreur)* GIVEN un fichier `ZZ-TEST-bruit.mkv` rempli d'octets aléatoires ou tronqué à 12 octets WHEN la sonde l'analyse THEN elle renvoie une erreur typée (`UnsupportedFormat` ou `CorruptMedia`), sans panique ni allocation non bornée, et le processus principal reste utilisable.
  - **CF3** *(erreur, borne)* GIVEN un fichier EBML synthétique dont un élément annonce une taille de 10 Gio ou une profondeur de 128 niveaux WHEN la sonde l'analyse THEN elle rejette le fichier avec `LimitExceeded` ou `CorruptMedia` en moins de 100 ms et sous la borne mémoire.
  - **CF4** *(langues)* GIVEN les nouveaux messages d'erreur (« format non pris en charge », « extension système requise ») THEN ils passent par le catalogue traduit `fr.po` / `en.po` (C104) et aucun chemin de fichier n'apparaît dans le message ni dans le journal (C29).
- **Alternatives écartées** :
  - Se fier uniquement à l'extension du fichier (contournable et source de mauvais diagnostics sur fichiers renommés).
  - Renvoyer un seul `UnsupportedFormat` générique pour un codec absent et une extension HEVC manquante (empêche d'expliquer à l'utilisateur comment débloquer la lecture).

### F.2 : Conteneurs MKV, WebM et MOV (vidéo H.264 et HEVC)

- **Périmètre** :
  - Ouverture, lecture, seek (précis et image clé) et fin de flux pour les fichiers `.mkv`, `.webm` et `.mov` contenant de la vidéo H.264 ou HEVC, dans le processus isolé existant (`utsushi-analyze` / `utsushi-decode`), par poignée en lecture seule.
  - Détection explicite de l'absence de l'extension HEVC sous Windows : message clair guidant l'utilisateur (sans téléchargement automatique ni connexion réseau, #15 et C18).
  - Mise à jour des filtres d'ouverture (`dialog.rs`) et de parcours de dossier (`folder.rs`) via la table de F.1.
  - Corpus de tests corrompus générés pour MKV/WebM (même démarche que `crates/utsushi-analyze/src/corpus.rs` pour MP4).
- **Dépendances** : F.1, arbitrage utilisateur sur la voie de démultiplexage MKV (point à trancher #2 : démultiplexeur Rust + MFT ou Media Foundation durci).
- **Hors périmètre** : piste audio (F.3 / lot son), sous-titres intégrés MKV (lot 3, #5), polices embarquées MKV (ignorées strictement, menace 4), VP9/AV1 (F.4), changement de résolution en cours de flux.
- **Critères** :
  - **CF5** GIVEN un fichier de synthèse `ZZ-TEST-1080p.mkv` en H.264 de 10 s WHEN il est lu THEN les images sont décodées sur GPU (zéro-copie D2) et affichées jusqu'à `Eos`, et un `Seek` à 5 s livre une image de `pts >= 5 s` (C3).
  - **CF6** *(erreur, extension manquante)* GIVEN un fichier `ZZ-TEST-hevc.mkv` sur un environnement sans décodeur/extension HEVC (ou simulé par refus MFT) WHEN l'utilisateur l'ouvre THEN le lecteur affiche un message explicite indiquant que l'extension HEVC système est absente, n'ouvre aucun socket réseau (C18) et reste utilisable.
  - **CF7** *(erreur, corruption)* GIVEN un corpus d'au moins 50 fichiers MKV synthétiques tronqués ou mutés (tailles EBML fausses, clusters bouclés, pistes invalides) WHEN ils sont ouverts THEN chacun renvoie une erreur typée, 0 blocage, 0 panique, principal vivant.
  - **CF8** *(sécurité)* GIVEN un fichier MKV contenant des pièces jointes (polices) et des pistes de sous-titres ASS WHEN il est ouvert THEN les pièces jointes ne sont ni lues en mémoire au-delà de leur en-tête ni extraites ni installées.
- **Alternatives écartées** :
  - Embarquer FFmpeg / libmpv pour couvrir MKV et tous les conteneurs d'un coup (surface d'attaque C très large, contraire à `CADRAGE.md:57` et `MODELE-MENACE.md` menace 1, gestion complexe des licences/brevets).
  - Convertir le MKV en MP4 temporaire sur disque (coût E/S, fuite de données locales, lenteur à l'ouverture).

### F.3 : Articulation Lot Son (D9) - fichiers audio seuls et pistes audio (socle S1)

*Note : le cadrage complet du son (horloge maître, downmix BS.775, voix claires, mode nuit, volume, vitesse/hauteur, playlists D20, seuils de performance) relève du document dédié au **lot son (D9)**. Cette section fixe uniquement le contrat « formats » entre F.1/F.2 et le lot son.*

- **Périmètre formats** :
  - Acceptation par le principal d'une sonde sans piste vidéo (`video = 0`, déjà prévue dans `docs/IPC.md:38-44`) pour les fichiers audio seuls : `.flac`, `.wav`, `.ogg`, `.oga`, `.mp3`, `.m4a`, `.mka`.
  - Pistes audio prises en charge au départ (validées par S1, dépendances à approuver une par une par l'utilisateur selon D9) : PCM/WAV, FLAC, Vorbis, MP3, AAC stéréo (LC <= 2 ch), AC-3 et E-AC-3 (sous réserve de fuzzing préalable d'`oxideav-ac3` et vérification brevets E-AC-3).
  - Refus explicite et propre (jamais un silence, `spikes/s1-audio/RAPPORT.md:29`) pour une piste audio non encore couverte (DTS, TrueHD, Opus, AAC > 2 ch) : si une autre piste audio lisible existe dans la vidéo, bascule ou proposition claire ; sur un fichier audio seul non couvert, erreur typée lisible.
- **Dépendances** : F.1, validation une par une des crates S1 (D9), cadrage du lot son.
- **Hors périmètre** : DTS, TrueHD, Opus, AAC > 2 ch (F.5 / F.6), édition de tags, téléchargement de pochettes.
- **Critères** :
  - **CF9** GIVEN un fichier audio seul de synthèse `ZZ-TEST-son.flac` (5.1) WHEN il est ouvert THEN la sonde annonce 0 piste vidéo et 1 piste audio, le lecteur ne crée pas de pool de textures GPU et joue le flux audio jusqu'à `Eos`.
  - **CF10** *(erreur, codec absent)* GIVEN un fichier audio seul `ZZ-TEST-non-couvert.mka` contenant uniquement une piste DTS WHEN il est ouvert THEN le lecteur affiche une erreur typée « codec audio non pris en charge » (jamais un silence ni un plantage) et reste utilisable.
  - **CF11** *(erreur, fichier corrompu)* GIVEN un fichier `ZZ-TEST-tronque.flac` ou un flux AC-3 muté WHEN il est ouvert THEN seul le processus isolé s'arrête avec une erreur typée et le principal reste vivant.
  - **CF12** *(vie privée)* GIVEN un fichier audio `ZZ-TEST-prive.flac` placé dans un dossier exclu (lot 2.7) ou ouvert en mode privé (C26) THEN aucune trace n'est écrite dans les récents ni la reprise et aucun tag (titre, artiste) n'est journalisé.
- **Alternatives écartées** :
  - Traiter les fichiers audio seuls dans un binaire ou un lecteur séparé (duplique l'interface, les exclusions de vie privée et les playlists).
  - Jouer du silence lorsqu'un codec audio échoue (masque la faute à l'utilisateur, interdit par `CADRAGE.md:171` et S1).

### F.4 : Codecs vidéo libres modernes (VP9, AV1, VP8)

- **Périmètre** :
  - Décodage matériel via Media Foundation et les extensions Windows correspondantes (VP9 Video Extensions, AV1 Video Extension, Web Media Extensions) dans `utsushi-decode`, en conservant le partage de textures GPU zéro-copie (D2) et la liste blanche de MFT (menace 6).
  - Conteneurs associés : WebM, MKV, MP4 (AV1/VP9 en MP4).
  - Option ultérieure (conditionnée au point à trancher #3 et à l'issue #33) : décodeur logiciel isolé `rav1d` pour AV1 sur machines sans accélération matérielle.
- **Dépendances** : F.2 (MKV/WebM).
- **Hors périmètre** : HDR / 10 bits P010 (lot 4, #83 ; reste refusé par C49 tant que non rendu), décodage logiciel par défaut tant que D2 tient, encodage.
- **Critères** :
  - **CF13** GIVEN un fichier `ZZ-TEST-vp9.webm` ou `ZZ-TEST-av1.mkv` 8 bits sur un poste disposant du décodeur matériel système WHEN il est lu THEN les images sont décodées sur GPU et affichées avec respect de la matrice colorimétrique (C5).
  - **CF14** *(erreur, extension absente)* GIVEN un fichier `ZZ-TEST-av1.mkv` sur un poste sans extension AV1 (ou sans décodeur matériel compatible D2) WHEN il est ouvert THEN le lecteur affiche une erreur typée explicite (sans téléchargement automatique, C18) et reste utilisable.
  - **CF15** *(erreur, 10 bits)* GIVEN un fichier `ZZ-TEST-av1-10b.mkv` produisant du P010 WHEN le pool est annoncé THEN le principal le refuse proprement avec `UnsupportedFormat` (C49) jusqu'au lot HDR (#83).
- **Alternatives écartées** :
  - Intégrer `dav1d` ou `libvpx` en C (surface d'attaque C, contraire au principe « Rust d'abord » de `CADRAGE.md:111`).
  - Télécharger automatiquement les extensions AV1/VP9 depuis le Microsoft Store (interdit par C18 zéro réseau et #15).

### F.5 : Audio manquant du spike S1 (Opus, AAC multicanal, ALAC)

- **Périmètre** :
  - **AAC > 2 canaux (5.1 / 7.1) et HE-AAC** : décodage via Media Foundation dans `utsushi-decode` (natif Windows, conforme à #15, zéro dépendance C embarquée), sortie PCM f32 envoyée vers la chaîne de sonie S1.
  - **Opus** (stéréo et 5.1, en OGG, WebM, MKV, MKA) : après un micro-spike court vérifiant une piste Rust pure (`symphonia-codec-opus` ou alternative sans `unsafe`) contre Media Foundation.
  - **ALAC** (en M4A/MP4/MOV) : activation et test de la fonctionnalité `alac` de Symphonia.
- **Dépendances** : F.3 (lot son en place), arbitrage utilisateur (point #4).
- **Hors périmètre** : DTS, TrueHD (F.6), passthrough HDMI/S/PDIF (piste 3, `CADRAGE.md:188`), Atmos / objets spatiaux (JOC).
- **Critères** :
  - **CF16** GIVEN un fichier de synthèse `ZZ-TEST-51.m4a` en AAC 5.1 WHEN il est lu THEN les 6 canaux sont décodés dans le bon ordre et passent par la chaîne BS.775 / -18 LUFS / limiteur -1 dBTP (S1).
  - **CF17** GIVEN un fichier de synthèse `ZZ-TEST-51.opus` ou `.mka` en Opus 5.1 WHEN il est lu THEN il est décodé sans erreur avec un rapport signal/bruit vérifié contre une référence de synthèse.
  - **CF18** *(erreur)* GIVEN un flux AAC 5.1 ou Opus corrompu ou tronqué WHEN il est décodé THEN le processus isolé renvoie une erreur typée et le principal reste vivant.
- **Alternatives écartées** :
  - Embarquer `libopus` ou `fdk-aac` en C (surface C ; de plus `fdk-aac` a une licence non compatible GPL-3.0 et des brevets).
  - Laisser AAC 5.1 en échec permanent (très fréquent dans les MP4/MKV modernes, bloquerait le besoin prioritaire du downmix 5.1).

### F.6 : Conteneurs hérités et codecs propriétaires externes (AVI, TS/M2TS, FLV, MPEG-2, MPEG-4 Part 2, DTS, TrueHD)

- **Périmètre** :
  - Conteneurs hérités lisibles par Media Foundation (AVI, ASF/WMV/WMA, MPEG-TS/M2TS) et codec MPEG-2 (via extension système utilisateur), strictement isolés dans `utsushi-decode`.
  - Si retenu par l'utilisateur (point #5) : contrat de **module optionnel installé par l'utilisateur** (#15) pour DTS, TrueHD, FLV ou MPEG-4 Part 2, exécuté dans un processus isolé dédié sans droit réseau ni accès fichiers (poignée seule), jamais téléchargé par Utsushi.
- **Dépendances** : F.1 à F.5 stabilisés ; révision complète de `docs/MODELE-MENACE.md` avant tout mécanisme de module externe.
- **Hors périmètre** : DVD / Blu-ray / menus, flux réseau / IPTV sur TS (`CADRAGE.md:55`), téléchargement automatique de codecs, filtres DirectShow (`CADRAGE.md:55`).
- **Critères** :
  - **CF19** GIVEN un fichier `ZZ-TEST-ancien.avi` (H.264 + PCM) WHEN il est ouvert THEN il est lu dans `utsushi-decode` sans charger de codec tiers non autorisé (liste blanche MFT, menace 6).
  - **CF20** *(erreur, droits et intégrité)* GIVEN un module optionnel absent, corrompu ou qui tente d'ouvrir un fichier par chemin ou un socket réseau WHEN un fichier DTS est ouvert THEN le lecteur refuse proprement le format ou tue le processus isolé, zéro socket (C18), principal vivant.
  - **CF21** *(erreur, flux hostile)* GIVEN un fichier MPEG-TS synthétique sans paquet de synchronisation valide sur 1 Mio WHEN il est sondé THEN la sonde s'arrête sur borne (`CorruptMedia` / `LimitExceeded`) en moins de 100 ms.
- **Alternatives écartées** :
  - Charger automatiquement les filtres DirectShow ou codecs tiers installés sur Windows (menace 6 de `MODELE-MENACE.md`, vecteur connu de détournement de DLL et d'instabilité).
  - Embarquer un décodeur DTS/TrueHD dans le binaire Utsushi (contraire à la décision #15 sur les brevets).

---

## 4. Sécurité et vie privée (RGPD)

### 4.1 Sécurité par conception

| Frontière / composant | Qui appelle | Données reçues | Si détourné / mesure |
|---|---|---|---|
| **Sonde et démultiplexeurs (`utsushi-analyze`)** | Principal (poignée lecture seule, C14) | Octets bruts de tous les nouveaux conteneurs (EBML/MKV, OGG, FLAC, MP3, AVI, TS) | Processus sans aucun droit (AppContainer au lot 2c). Bornes strictes : profondeur d'imbrication, taille de lecture, nombre de pistes (64), chapitres (128), pièces jointes ignorées. Tout champ renvoyé est revalidé par le principal (`Message::validate`, `docs/IPC.md:67`). |
| **Décodeurs vidéo et audio (`utsushi-decode`)** | Principal (poignée lecture seule) | Flux élémentaires ou conteneurs pour MFT système, `oxideav-ac3`, éventuel `rav1d` | Processus restreint, `SetDefaultDllDirectories` (C17), liste blanche explicite des MFT autorisées (menace 6 : aucun codec tiers inconnu). Aucun texte brut ni chemin ne sort du processus. |
| **Fuzzing obligatoire** | CI / campagne locale dédiée avant fusion de chaque sous-lot | Entrées mutées et corpus généré (comme `corpus.rs`) | Tout nouveau parseur (EBML, OGG, TS, etc.) et toute crate jeune avec `unsafe` (`oxideav-ac3` 0.0.12) passe par un corpus de fichiers corrompus générés (au moins 50 cas par conteneur) et une campagne `cargo-fuzz` bornée avant validation. |
| **Métadonnées (tags audio/vidéo)** | Fichiers média non fiables | Titres, artistes, albums, noms de pistes, pochettes | Assainis côté producteur (`Title::sanitized`, `docs/IPC.md:50`), refusés si invalides côté principal, affichés uniquement en texte brut (Slint), jamais journalisés. Pochettes ignorées tant que non cadrées avec bornes de taille et décodeur d'image sûr. |
| **Chaîne de livraison** | Dépendances Cargo | Nouvelles crates éventuelles | Validation **une par une** par l'utilisateur (D9), `cargo deny check` (licences fermées, advisories), comptage `unsafe` documenté comme en S1. |

Révisions documentaires obligatoires avant implémentation :
- `docs/MODELE-MENACE.md` : ajouter les nouveaux conteneurs/décodeurs dans « Entrées non fiables » (en particulier tags ID3/Vorbis, flux TS sans index) et, si F.6 introduit un module externe, une menace dédiée (intégrité du module, confinement).

### 4.2 Vie privée (RGPD) - les cinq questions

L'élargissement des formats **n'introduit aucune nouvelle donnée personnelle stockée sur disque** :

| Traitement | Quelle donnée | Pourquoi | Qui la voit | Combien de temps | Comment l'effacer |
|---|---|---|---|---|---|
| **Lecture de nouveaux formats vidéo et audio** | Chemin du fichier (récents, reprise HMAC), comme aujourd'hui pour MP4 (`docs/DONNEES-LOCALES.md`) | Retrouver ses fichiers et reprendre la lecture | L'utilisateur, localement ; aucun réseau (C18) | Récents : 10 entrées ; reprise : 365 j (existant) | Effacer l'historique, effacer la reprise, effacer toutes les données ; **aucune écriture en mode privé (C26) ni dans les dossiers exclus (2.7)** |
| **Métadonnées embarquées (tags titre, artiste, album, chapitres)** | Chaînes issues du fichier (potentiellement personnelles : enregistrement vocal, vidéo familiale) | Affichage à l'écran pendant la lecture (si activé) | Processus d'analyse et principal, **en mémoire seulement** | Durée d'ouverture du fichier | Fermeture du fichier ; **jamais écrit sur disque, jamais journalisé (C29), jamais publié dans SMTC tant que D16 s'applique** |
| **Absence d'extension codec (HEVC, AV1, VP9)** | Code d'erreur typé (`SystemExtensionMissing`), sans chemin ni nom de fichier | Informer l'utilisateur | L'utilisateur (et journal local si événement fixe sans chemin) | Rotation du journal (32 Kio) | Effacement du journal ; jamais écrit en mode privé ; **aucun appel réseau** pour vérifier ou télécharger l'extension (C18) |

Vérification : aucune nouvelle catégorie de donnée persistée. Le seul point de vigilance RGPD est le traitement ultérieur des **tags audio** (notamment leur publication éventuelle dans les contrôles système SMTC et les listes de lecture enregistrées), qui est déjà renvoyé au cadrage du lot son (`docs/LOT-2.md:50`, `:73`).

---

## 5. Points à trancher par l'utilisateur

Chaque point propose des options et un conseil. Aucun code ne démarre avant vos décisions.

1. **Périmètre de la première version (v1) sur les formats**
   - *Option A* : F.1 + F.2 (MKV/WebM/MOV H.264/HEVC) + F.3 (articulation lot son : FLAC, WAV, Vorbis, MP3, AAC stéréo, AC-3/E-AC-3) + F.4 matériel (VP9/AV1) + F.5 (Opus, AAC 5.1/7.1, ALAC) ; reporter **F.6** (AVI, TS/M2TS, FLV, MPEG-2, DTS, TrueHD) après la v1.
   - *Option B* : inclure aussi F.6 (au moins AVI et TS via Media Foundation) dès la v1.
   - **Conseil : Option A.** Elle couvre la quasi-totalité des fichiers vidéo et audio modernes (dont le 5.1 courant) sans alourdir la v1 avec des formats hérités ou des modules externes complexes.

2. **Démultiplexage MKV / WebM pour la vidéo (F.2)**
   - *Option A* : démultiplexeur **Rust** (Symphonia ou crate EBML dédiée) qui extrait les paquets vidéo et alimente directement les décodeurs MFT Media Foundation (conforme à `CADRAGE.md:46` et à la séparation 3 processus). Nécessite un micro-spike court (1 jour) pour vérifier l'alimentation d'une MFT H.264/HEVC par paquets Rust.
   - *Option B* : confier le démultiplexage MKV/WebM à **Media Foundation** dans `utsushi-decode` (plus rapide à brancher car même chemin que MP4 aujourd'hui, mais élargit la surface C++ système et ne prépare pas macOS/Linux).
   - **Conseil : Option A** (avec micro-spike de validation en entrée de F.2 ; repli documenté sur B seulement si le micro-spike échoue ou dépasse le seuil de performance).

3. **Décodage vidéo AV1 et VP9 (F.4)**
   - *Option A* : **matériel système uniquement** via Media Foundation et les extensions Windows installées par l'utilisateur (zéro-copie GPU conservé, D2 respectée, zéro dépendance C/ASM, ne bloque pas sur #33).
   - *Option B* : matériel système + repli logiciel isolé `rav1d` pour AV1 sur les anciens GPU (exige de trancher #33 sur AGPL/ASM et d'ouvrir une exception à D2 avec transport mémoire partagée).
   - **Conseil : Option A d'abord.** Garder l'option B pour plus tard uniquement si un besoin concret apparaît sur des postes sans décodage matériel AV1/VP9.

4. **Comblement des NO-GO du spike S1 : AAC multicanal (5.1/7.1) et Opus (F.5)**
   - *Option A* : **AAC 5.1/7.1 et HE-AAC via Media Foundation** dans `utsushi-decode` (respecte #15 sans brevets portés par Utsushi, déjà présent sur Windows) ; **Opus via un micro-spike Rust pur** (sans C) avant de décider entre Rust pur et Media Foundation.
   - *Option B* : laisser AAC > 2 canaux et Opus hors v1 tant que Symphonia ne les couvre pas tous les deux.
   - **Conseil : Option A.** L'AAC 5.1 et l'Opus (WebM, MKV, audio seul) sont très répandus ; l'option A reste fidèle à #15 et à l'architecture hybride.

5. **Codecs propriétaires absents de l'OS (DTS, TrueHD) et mécanisme de module optionnel (F.6)**
   - *Option A* : **refus propre avec message clair** en v1, pas de mécanisme de module externe avant stabilisation du cœur.
   - *Option B* : concevoir dès maintenant un protocole de module externe isolé fourni par l'utilisateur (#15).
   - **Conseil : Option A.** Un mécanisme de plugin/module externe crée une frontière de sécurité majeure (menace à cadrer, intégrité, maintenance) qui ne doit pas retarder MKV et le lot son.

6. **Comportement quand une extension Windows manque (HEVC, AV1, VP9, MPEG-2)**
   - *Option A* : afficher un message explicite traduit (FR/EN) nommant l'extension système manquante et la marche à suivre manuelle, **sans lien réseau ni téléchargement automatique** (strictement conforme à C18 et #15).
   - *Option B* : proposer un bouton ouvrant le Microsoft Store (hors C18 strict, même déclenché par l'utilisateur).
   - **Conseil : Option A.** Simple, transparent et 100 % conforme à la garantie « zéro réseau ».

7. **Métadonnées audio (tags titre / artiste / album et pochettes)**
   - *Option A* : affichage minimal en mémoire seulement (tags assainis), **aucune pochette décodée** dans ce lot, **aucune publication dans SMTC** (cohérent avec D16 ; la question SMTC reste au lot son).
   - *Option B* : décoder aussi les pochettes embarquées (exige un décodeur d'images sûr isolé dans `utsushi-analyze` et des bornes de taille).
   - **Conseil : Option A.** Évite d'ouvrir immédiatement une surface d'attaque d'analyseurs d'images (JPEG/PNG) avant même la lecture audio de base.

---

## Non vérifié

- **Extraction de paquets vidéo par Symphonia 0.6.1** (`isomp4` / `mkv`) et alimentation directe d'une MFT Media Foundation H.264/HEVC par paquets issus de Rust (objet du micro-spike proposé au point #2 ; déjà noté non vérifié dans `docs/CADRAGE.md:237,245`).
- **Décodage matériel VP9, AV1 et AAC 5.1/7.1 via Media Foundation** dans `utsushi-decode` (non mesuré dans le dépôt ; seul H.264 et HEVC ont été mesurés au lot 1).
- **Statut exact d'Opus dans Symphonia** (absent de 0.6.1 selon S1 ; présent mais non évalué sur `master` selon `docs/CADRAGE.md:227`) et maturité des crates Rust pures alternatives pour Opus.
- **Statut juridique des brevets** (notamment E-AC-3, MPEG-2, MPEG-4 Part 2, AAC stéréo via Symphonia) : aucun avis juridique n'a été rendu (`docs/CADRAGE.md:69,243`).
- **Cause de l'écart de 22 dB d'`oxideav-ac3`** sur du bruit rose et de la voix (`spikes/s1-audio/RAPPORT.md:22,75`) et sa robustesse face au fuzzing (`RAPPORT.md:67`).
- **Maturité, performances et comptage exact de l'ASM de `rav1d`** (issue #33, `docs/CADRAGE.md:240,245`).
- **Comportement sur macOS (VideoToolbox) et Linux (VA-API)** : hors périmètre immédiat (Windows d'abord, #14).
