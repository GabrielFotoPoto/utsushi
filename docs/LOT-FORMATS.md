# Lot formats : cadrage (conteneurs, codecs vidéo et audio)

Statut : **cadrage validé** (2026-12-13, **D-F1 révisée le 2026-12-14** : F.6 passe en v1, **F.2d validé le 2026-12-15**), F.1 fusionné (PR #110, `457bc2e`), micro-spike F.2 terminé en **GO conditionnel** (PR #112, `docs/SPIKE-F2.md`), découpage F.2a à F.2e et F.6 cadrés ci-dessous. Prochain prérequis avant exposition de F.2 et F.6 : confinement AppContainer **D10** (cadré en parallèle). Document vivant, mis à jour par pull request.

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
- **Pas de repli mémoire CPU sur la vidéo (D2, `docs/DECODAGE.md:45`)** : le décodeur vidéo produit des textures GPU partagées (copie GPU vers GPU via `CopySubresourceRegion`, `crates/utsushi-media/src/gpu.rs:220`, sans retour CPU). Tout repli logiciel (ex. AV1 via `rav1d`) demande une décision explicite.
- **Licence et ASM de `rav1d` (#33, `docs/CADRAGE.md:87`, `:231`)** : l'issue indique « vérifier avant tout AV1 » (`rav1d` 1.1.0 est BSD-2-Clause mais embarque de l'ASM ; `rav1d-safe` 0.7.0 est AGPL-3.0-only OR commercial). Même pour un AV1 matériel seul (F.4), confirmer avec l'utilisateur que #33 ne porte que sur le décodage logiciel avant de lancer F.4.
- **Confinement AppContainer (D10, `docs/LOT-2.md:48`)** : lot séparé après IPC v2, avec mesure et seuil de performance ; prérequis de sécurité avant d'exposer les nouveaux parseurs et décodeurs à des formats non fiables.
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
| **VP9** | Voie 1 : Media Foundation + extension VP9 Windows (matériel GPU, sans retour CPU D2). Voie 2 : crate Rust / module (aucun décodeur Rust pur mûr vérifié) | OS / extension | Libre de redevances (Google) | Haute via MF/GPU sur matériel récent (accélération effective à prouver par profil et GPU) | Voie MF : surface système isolée dans `utsushi-decode`. |
| **AV1** | Voie 1 : Media Foundation + extension AV1 Windows (matériel GPU, sans retour CPU D2). Voie 2 : `rav1d` (Rust + ASM, bloqué sur #33) | OS ; `rav1d` BSD-2-Clause (`rav1d-safe` AGPL-3.0, #33) | Libre de redevances (AOM) | Voie MF : haute sur GPU récents (RTX 30+, Intel Xe+, RDNA2+ ; à prouver par profil et GPU). `rav1d` : non vérifiée (`CADRAGE.md:240`) | Voie MF : isolé GPU. Voie `rav1d` : ~160 000 lignes d'ASM (non vérifié, `CADRAGE.md:245`), impose un transport mémoire partagée hors D2. |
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
| **AAC stéréo (LC <= 2 ch)** | **Media Foundation (OS) par défaut** conformément à #15 (`CADRAGE.md:69`) ; Symphonia (`aac`) uniquement si un avis juridique l'autorise | OS (par défaut) / MPL-2.0 | Brevets actifs (#15 : décodage par l'OS uniquement) | MF : natif Windows (à mesurer dans Utsushi). Symphonia : stéréo LC seulement, **refuse > 2 ch et SBR/HE-AAC** (`RAPPORT.md:24`) | MF : C++ système isolé dans `utsushi-decode`, liste blanche MFT. |
| **AAC multicanal (jusqu'à 5.1, 6 ch max) et HE-AAC** | **NO-GO S1** en Rust (`RAPPORT.md:24`). Voie retenue : **Media Foundation** (décodeur AAC natif Windows, plafonné à 6 canaux) ; **> 6 canaux (7.1) et HE-AAC multicanal hors périmètre / refus typé `UnsupportedAudio`** | OS | Brevets actifs (#15 : OS conforme) | **AAC-LC 5.1 livré (lot B)** : MFT vérifiée sur Windows 11 (`out[0]` Float 48 kHz 6 ch, masque WAVE `0x3F`, 6 canaux validés un par un, fold-down MFT écarté au profit du downmix BS.775) ; 7.1 refusé par `SetInputType` (`MF_E_INVALIDMEDIATYPE`) et en amont (`UnsupportedAudio`). HE-AAC multicanal reste hors périmètre. | Décodeur C++ système. Isolé dans `utsushi-audio`, chargement direct `System32\MSAudDecMFT.dll`. |
| **AC-3 / E-AC-3** | `oxideav-ac3` 0.0.12 (+ `oxideav-core`), **conditionnel** | MIT | AC-3 : brevets expirés en 2017 (sources secondaires, `CADRAGE.md:126`) ; **adoption AC-3 et E-AC-3 conditionnée à l'avis juridique (#15, `CADRAGE.md:69`)** | **GO conditionnel S1** (5.1 OK sur tonal, **écart de 22 dB sur bruit rose/voix à élucider** avant adoption, `RAPPORT.md:22,67`, crate très jeune `0.0.12`) | 12 lignes `unsafe` dans `oxideav-core`/`oxideav-ac3` (`RAPPORT.md:66`), crate très jeune : **fuzzing obligatoire** avant adoption, strictement dans `utsushi-decode`. |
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
  F1[F.1 Sonde multi-conteneurs et erreurs typees] --> F2[F.2 MKV et MOV video H.264 et HEVC]
  F1 --> F3[F.3 Lot son D9 : MP4 + audio seul + playlists]
  F2 --> F6[F.6 Formats Windows MF v1 : AVI, TS/M2TS, ASF/WMV/WMA, MPEG-2]
  F2 --> F4[F.4 Video libre : WebM, VP9, AV1, VP8 materiel]
  F3 --> F5[F.5 Audio manquant S1 : Opus, AAC 5.1/HE-AAC, ALAC]
  F3 -. audio et WMA seul .-> F6
  F4 --> M[Lot dedie hors v1 : modules externes DivX/Xvid, FLV, DTS, TrueHD]
  F5 --> M
  F6 --> M
```

Pourquoi cet ordre :
1. **F.1 d'abord** : poser une table unique des extensions/conteneurs reconnus, une sonde multi-conteneurs dans `utsushi-analyze` et des codes d'erreur précis (distinguer fichier corrompu, extension système absente confirmée, profil/GPU incompatible, échec MFT). Cela débloque à la fois la vidéo (F.2) et le lot son (F.3) sans retoucher `dialog.rs` et `folder.rs` à chaque format.
2. **F.3 = lot son (D9) dès F.1, sur MP4 et fichiers audio seuls** : le lot son démarre sans attendre F.2 sur MP4 (déjà en place) et sur les fichiers audio seuls (`.flac`, `.wav`, `.ogg`, `.mp3`, `.m4a`, `.mka`, déjà permis par la sonde IPC v2 `docs/IPC.md:38-44`). Conformément à **D9 et D20 (`docs/LOT-2.md:47,59`)**, le lot son conserve en propre les **playlists** (dossier comme playlist, panneau), les **seuils de performance** (latence, CPU, mémoire, démarrage) et la **validation de chaque bibliothèque une par une**.
3. **F.2 en parallèle ou juste après F.1** : apporter le démultiplexage **MKV et MOV** pour H.264 et HEVC (WebM est déplacé en F.4 car il transporte VP8/VP9/AV1). Le confinement D10 (`docs/LOT-2.md:48`) est exigé avant d'exposer les nouveaux parseurs.
4. **F.6 en v1 juste après F.2d (révision D-F1 du 2026-12-14)** : ouvrir les conteneurs et codecs pris en charge par Media Foundation sous Windows 11 (**AVI, MPEG-TS/M2TS, ASF/WMV/WMA et MPEG-2**) sans nouvelle dépendance, sous confinement D10. La partie **vidéo** peut avancer avant F.3 ou en parallèle de F.3 ; les pistes audio F.6 et `.wma` seul se branchent sur F.3.
5. **F.4 ensuite** : ajouter **WebM** ainsi que VP9, AV1 et VP8 en vidéo (voie matérielle Media Foundation d'abord, sans retour CPU D2 ; confirmer avec l'utilisateur que #33 « avant tout AV1 » ne porte que sur `rav1d` logiciel).
6. **F.5 après le socle son** : combler les NO-GO utiles de S1 (AAC 5.1 et HE-AAC jusqu'à 6 canaux max via Media Foundation pour respecter #15, Opus via micro-spike Rust pur ou MF conforme RFC 7845, ALAC via Symphonia).
7. **Lot dédié modules externes (hors v1)** : **DivX/Xvid (MPEG-4 Part 2), FLV, DTS et TrueHD** restent à part dans un lot dédié ultérieur (dépendance à valider, confinement, intégrité, révision `MODELE-MENACE.md`).

---

## 3. Découpage en sous-lots

Chaque sous-lot vise un résultat observable petit, testable en TDD (rouge puis vert) avec des fichiers générés ou synthétiques fictifs (`ZZ-TEST-*`), sans média personnel. Tout message visible nouveau suit **C104** (`fr.po` et `en.po`).

### F.1 : Sonde multi-conteneurs, registre d'extensions et erreurs de format typées

- **Périmètre** :
  - Table unique des formats pris en charge (centralisant ce qui est aujourd'hui en dur dans `dialog.rs:65` et `folder.rs:21`), distinguant vidéo et audio, pour la boîte de dialogue d'ouverture et « fichier suivant / précédent ».
  - Extension de la sonde `utsushi-analyze` (toujours par poignée seule, sans droits) pour identifier par signature d'en-tête (jamais par l'extension seule) : MP4/MOV/M4A, MKV/WebM (EBML), OGG, WAV, FLAC, MP3, AVI, MPEG-TS.
  - Évolution de `utsushi-ipc` (version 3 si le fil change, D11) : énumération `Container`, extension de `Codec` (`message.rs:57`) pour VP8, MPEG-2, codecs audio de base, et codes d'erreur distincts pour séparer **extension système absente confirmée** (`SystemExtensionMissing`), **profil ou GPU incompatible** (`UnsupportedProfile` / `GpuUnsupported`) et **échec MFT** (`DecoderFailed` / `CorruptMedia`).
- **Dépendances** : lot 2.1 (IPC v2 fusionné). Aucune nouvelle crate requise pour la détection d'en-têtes bornée.
- **Hors périmètre** : décodage effectif des nouveaux conteneurs, lecture audio, playlists, extraction de pochettes ou de polices MKV.
- **Critères** :
  - **CF1** GIVEN un fichier `ZZ-TEST-clip.mkv` renommé en `.mp4` WHEN la sonde l'analyse THEN elle l'identifie comme conteneur Matroska par sa signature EBML et non par son extension.
  - **CF2** *(erreur)* GIVEN un fichier `ZZ-TEST-bruit.mkv` rempli d'octets aléatoires ou tronqué à 12 octets WHEN la sonde l'analyse THEN elle renvoie une erreur typée (`UnsupportedFormat` ou `CorruptMedia`), sans panique ni allocation non bornée, et le processus principal reste utilisable.
  - **CF3** *(erreur, budgets)* GIVEN un fichier EBML synthétique dont un élément annonce une taille de 10 Gio, une profondeur de 128 niveaux (> 32) ou un index dépassant 8 Mio / 100 000 entrées WHEN la sonde l'analyse THEN elle rejette le fichier avec `LimitExceeded` ou `CorruptMedia` en <= 100 ms et sous le budget mémoire de sonde (<= 16 Mio), et une annulation ou un redémarrage du processus fils ne laisse aucune fuite de poignée ; un `Cluster` de taille inconnue suivi de données dans le `Segment` est également rejeté (`CorruptMedia`).
  - **CF4** *(langues)* GIVEN les nouveaux messages d'erreur (« format non pris en charge », « extension système requise ») THEN ils passent par le catalogue traduit `fr.po` / `en.po` (C104) et aucun chemin de fichier n'apparaît dans le message ni dans le journal (C29).
- **Alternatives écartées** :
  - Se fier uniquement à l'extension du fichier (contournable et source de mauvais diagnostics sur fichiers renommés).
  - Renvoyer un seul `UnsupportedFormat` générique pour un codec absent et une extension HEVC manquante (empêche d'expliquer à l'utilisateur comment débloquer la lecture).

### F.2 : Conteneurs MKV et MOV (vidéo H.264 et HEVC)

Le micro-spike F.2 (PR #112, `docs/SPIKE-F2.md`) a validé en **GO conditionnel** la décision **D-F2** : un démultiplexeur Rust alimentant directement une MFT Media Foundation en mode D3D11 DXVA fonctionne pour MKV et MOV en H.264 et HEVC, en conservant une sortie 100 % GPU NV12 sans retour CPU (D2, `IMFDXGIBuffer` -> `CopySubresourceRegion`), avec 0 inversion PTS sur B-frames et un seek en 5 à 21 ms en 1080p.

**Prérequis explicites (hors F.2, bloquants avant toute exposition de F.2) :**
- **F.1** (livré, PR #110) : sonde multi-conteneurs, registre unique `crates/utsushi-app/src/formats.rs`, IPC v3 et codes d'erreur typés (`SystemExtensionMissing`, `UnsupportedProfile`, `DecoderFailed`).
- **Confinement AppContainer D10 (`docs/LOT-2.md:48`)** : cadré en parallèle par un autre lot ; obligatoire avant d'exposer les nouveaux parseurs MKV/MOV et l'adaptateur MFT à des fichiers non fiables (tests de refus d'accès disque par chemin, refus de socket réseau C18, respect du seuil de performance D10).

F.2 est découpé en **quatre sous-lots pour MKV/MOV** (F.2a à F.2d), chacun livrable et vérifiable indépendamment, suivis de **F.2e** (MP4 HEVC). Les critères d'ensemble CF5 à CF8 d'origine sont déclinés et tracés ci-dessous.

#### F.2a : Canal de paquets `utsushi-analyze` -> `utsushi-decode` et adaptateur MFT D3D11

- **Périmètre** :
  - **Canal de paquets versionné `utsushi-analyze` -> `utsushi-decode` (contrat v1, spécifié dans une nouvelle section de `docs/IPC.md`)** (conforme à #16 `docs/CADRAGE.md:71`) : contrat IPC v1 distinct du tube de contrôle (qui plafonne à `MAX_CONTROL_FRAME_LEN` = 256 octets hors `Probe`, `docs/IPC.md:57` et `crates/utsushi-ipc/src/limits.rs:10`). Version exacte (v1) sans négociation (D11), revalidation de chaque champ côté `utsushi-decode`, bornes strictes (`CodecPrivate` <= 64 Kio, paquet vidéo <= 16 Mio, file bornée <= 64 paquets et <= 32 Mio avec contre-pression), fermeture propre sur annulation ou changement d'époque.
  - **Adaptateur `avcC`/`hvcC` -> Annex B et MFT D3D11** : vérification de chaque préfixe de longueur NALU (1, 2 ou 4 octets) contre la taille du paquet avant allocation, injection SPS/PPS/VPS au démarrage, sur chaque image clé et après seek ; énumération MFT sous **liste blanche explicite par CLSID / identité AppX signée Microsoft et nom** (menace 6 : `Microsoft H264 Video Decoder MFT` CLSID `{62CE7E72-4C71-4D20-B15D-452831A87D9D}`, `HEVCVideoExtension` CLSID `{420A51A3-D605-430C-B4FC-45274FA6C562}` ou paquet AppX Microsoft `*_8wekyb3d8bbwe` / `H265Decoder.CH265DecoderTransform`), vérification `MF_SA_D3D11_AWARE == 1`, sortie `IMFDXGIBuffer` NV12 copiée sur GPU par `CopySubresourceRegion` sans retour CPU (D2).
  - **Modèle de menace de l'extension Store HEVC et de l'origine du lancement *(décision de l'utilisateur du 14/12)*** : la confiance repose sur la signature du paquet vérifiée par `PackageManager` (`Store` ou `System`, éditeur Microsoft), le chemin canonique sous la racine système `WindowsApps`, la correspondance du nom de dossier avec une famille autorisée (`ALLOWED_HEVC_APPX_FAMILIES`) et l'identifiant d'éditeur Microsoft (`8wekyb3d8bbwe`), la correspondance de la balise `<Identity>` (`Name` et `Publisher`) dans `AppxManifest.xml`, le contrôle de la DACL du dossier d'installation (non inscriptible par l'utilisateur courant ni par les groupes non administrateurs, refus sinon) et le chargement direct (`LoadLibraryExW`, `DllGetClassObject` ou `DllGetActivationFactory`, réutilisé au seek). `C:\Program Files\WindowsApps` n'est inscriptible que par Windows (`TrustedInstaller`) : un attaquant capable d'y remplacer une DLL est déjà administrateur, ce qui est hors modèle. Les DLL secondaires de l'extension sont hors périmètre. `WinVerifyTrust` sur le fichier DLL n'est pas utilisé (il peut refuser une DLL signée par catalogue ou par paquet). **Origine du lancement (`--packet-channel`)** : le fils vérifie auprès du noyau son profil AppContainer exact (`utsushi.decode`, zéro capacité, intégrité basse `0x1000`) et ses politiques d'atténuation (`Policies::STRICT` via `GetProcessMitigationPolicy`). Un autre processus du même utilisateur Windows peut néanmoins lancer `utsushi-decode --packet-channel` sous ce même profil et ces mêmes politiques : aucune authentification cryptographique du processus parent n'est ajoutée (limite acceptée pour éviter un mécanisme lourd, le fils étant confiné et refusant tout `--hevc-store-dir` ne correspondant pas à un paquet Microsoft HEVC sous `WindowsApps` vérifié avant `LoadLibraryExW`).
  - **Recréation de la MFT HEVC au seek et atténuation #124 / #131** : le spike a mesuré une fuite d'environ **7,8 poignées par seek** avec `MFT_MESSAGE_COMMAND_FLUSH` sur `HEVCVideoExtension` (0 en H.264). F.2a recrée l'instance MFT HEVC au seek (même principe que `Source::open` pour MP4, `crates/utsushi-media/src/source.rs:3-5`), ce qui ramène la fuite à **+1 poignée par seek au plus**. Comme prouvé sur #124 (`docs/DECODAGE.md:73-76`), `Microsoft.HEVCVideoExtension` 2.5.25.0 laisse +1 sémaphore NT par décodage après ouverture ou `FLUSH`, hors de notre code, sans nettoyage interne possible ; le critère d'origine « delta = 0 » est donc irréalisable avec cette extension et est ajusté ci-dessous (CF2a-3) avec témoin H.264 à delta = 0 et vérification inter-processus du dépassement du vrai seuil partagé `DECODE_HANDLE_RECYCLE_THRESHOLD` (= 5 000 poignées, `crates/utsushi-process/src/lib.rs:37`, réexporté par `crates/utsushi-app/src/engine.rs:35`, `crates/utsushi-process/src/child.rs:150-155`). Le déclenchement du recyclage par le moteur (`engine.rs`) sur `--packet-channel` passe en **F.2d** *(décision de l'utilisateur du 14/12)*.
  - **Diagnostic sur poste sans extension HEVC** : distinguer (1) `SystemExtensionMissing` (absence d'extension confirmée quand `MFTEnumEx` ne renvoie aucun candidat autorisé, sans socket réseau C18), (2) `UnsupportedProfile` (profil ou GPU incompatible avec D2), (3) `DecoderFailed` (échec MFT). Un refus simulé ne teste que le parcours d'erreur ; la preuve réelle d'absence d'extension exige un environnement sans `HEVCVideoExtension` (sinon noté « Non vérifié »).
- **Dépendances** : F.1, confinement AppContainer **D10** (`docs/LOT-2.md:48`, prérequis explicite).
- **Hors périmètre** : parseurs MOV et MKV (F.2b, F.2c), activation dans `formats.rs` et l'interface (F.2d), déclenchement du recyclage de `--packet-channel` par le moteur `engine.rs` (F.2d, décision de l'utilisateur du 14/12), DLL secondaires de l'extension Store HEVC (décision de l'utilisateur du 14/12), WebM et VP8/VP9/AV1 (F.4), décodage logiciel (D2), flux 10 bits P010 (lot 4, C49).
- **Critères** :
  - **CF2a-1** GIVEN un flux de paquets synthétiques H.264 (dont un flux avec vraies B-frames `ctts` / `PTS != DTS`) ou HEVC envoyé sur le canal v1 vers un vrai processus fils `utsushi-decode --packet-channel` par un tube OS (`write_packet_message` -> `read_packet_message_with_scratch`) WHEN la lecture s'exécute THEN les paquets sont revalidés, convertis en Annex B et décodés sur GPU (`IMFDXGIBuffer` NV12, `CopySubresourceRegion`, sans retour CPU D2) jusqu'à `Eos` avec 0 inversion PTS.
  - **CF2a-2** *(erreur, contrat v1 et bornes du canal, spécifiés dans la nouvelle section de `docs/IPC.md`)* GIVEN une trame sur le canal portant une version différente de v1, un `CodecPrivate` > 64 Kio, un paquet vidéo > 16 Mio, une longueur NALU dépassant le paquet (y compris en dernière position) ou un dépassement de la file (64 trames tous types / 32 Mio) WHEN `utsushi-decode` la lit THEN elle est rejetée avant allocation (`Incompatible` / `LimitExceeded` / `CorruptMedia`), le fils fautif est arrêté, 0 fuite de poignée côté principal, et le principal reste vivant pour relancer un fils neuf.
  - **CF2a-3** *(non-fuite au seek et atténuation #124 / #131, ajusté depuis « delta = 0 » irréalisable avec `Microsoft.HEVCVideoExtension` 2.5.25.0 ; décision de l'utilisateur du 14/12)* GIVEN un flux HEVC décodé par `HEVCVideoExtension` WHEN au moins 10 cycles de `Seek` vers des cibles différentes avec recréation de la MFT HEVC sont enchaînés et que les poignées par type NT (sans écarter de type) et la mémoire du processus sont mesurées par seek et en cumulé THEN chaque seek livre l'image cible attendue (PTS exact), la mémoire reste bornée, seul le type NT `Semaphore` peut monter d'au plus **+1 par seek** (preuve #124), et tous les autres types de poignées restent à **<= 0** ; GIVEN le même scénario en H.264 (témoin) WHEN au moins 10 cycles de `Seek` sont enchaînés THEN le delta de poignées est exactement **0** par seek et au total ; GIVEN un processus fils `utsushi-decode --packet-channel` dont les poignées OS dépassent le vrai seuil partagé `DECODE_HANDLE_RECYCLE_THRESHOLD` (= 5 000, `crates/utsushi-process/src/lib.rs:37`) WHEN ce dépassement est mesuré puis que le fils est remplacé par un fils neuf THEN le dépassement (> 5 000) est bien détecté, le fils neuf revient à la ligne de base (sous le seuil) et livre l'image cible suivante avec 0 fuite de poignée côté principal (le déclenchement automatique du recyclage par le moteur `engine.rs` passe en F.2d).
  - **CF2a-4** *(erreur, liste blanche MFT par CLSID/AppX vérifiée et poste sans extension HEVC, ex-CF6)* GIVEN une MFT tierce hors liste blanche (y compris un faux descripteur usurpant les mêmes nom, famille AppX et classe WinRT sans paquet signé `Store`/`System` Microsoft, sans dossier d'installation protégé par DACL contre l'écriture non administrateur ni DLL canonique dans son dossier d'installation) ou l'absence de `HEVCVideoExtension` (`MFTEnumEx` vide) WHEN l'énumération réelle `MFTEnumEx` et la sélection s'exécutent THEN la MFT tierce est refusée (menace 6), quand l'extension Store est présente c'est elle qui est chargée directement (et non la MFT système), et l'absence d'extension renvoie `SystemExtensionMissing` (distinct de `UnsupportedProfile` et `DecoderFailed`), zéro socket TCP/UDP mesuré (C18) ; la preuve réelle sur poste sans extension est exécutée sur un environnement dépourvu de `HEVCVideoExtension` (sinon notée « Non vérifié »).
- **Alternatives écartées** :
  - Transporter les paquets vidéo sur le tube IPC de contrôle existant (plafonné à 256 octets hors `Probe` et transitant par le principal, `docs/IPC.md:57` et `crates/utsushi-ipc/src/limits.rs:10`).
  - Garder `MFT_MESSAGE_COMMAND_FLUSH` en HEVC avec un seuil de tolérance de poignées (fuite mesurée de ~7,8 poignées/seek dans le spike, inacceptable sur une lecture longue).
  - Placer le démultiplexeur dans `utsushi-decode` (déroge à la séparation 3 processus #16 et élargit la surface exposée au pilote GPU).

#### F.2b : Démultiplexeur MOV (ISO BMFF, H.264 et HEVC)

- **Périmètre** :
  - Démultiplexeur MOV maison borné dans `utsushi-analyze` (0 `unsafe`, cohérent avec `probe.rs` ; profondeur <= 32, <= 64 pistes, `moov`/`stbl` <= 8 Mio et <= 100 000 entrées, paquet <= 16 Mio), gérant `moov` en début ou fin de fichier, `stts`, `ctts` v0/v1, `stss`, `co64`, `avcC`/`hvcC` et seek par image clé.
  - **Traitement explicite des cas identifiés par le spike** :
    - **`edts` / `elst` (listes d'édition)** : prise en charge du cas simple d'un décalage initial unique (1 entrée d'offset/rognage de début, courant en MOV) pour aligner les PTS ; les listes `edts` complexes multi-segments (coupes multiples, boucles, changement de cadence) sont **refusées proprement** avec `UnsupportedFormat` (jamais de désynchronisation silencieuse).
    - **MOV fragmentés (`moof` / `traf` / `trun` / `mvex`)** : **refusés proprement** avec `UnsupportedFormat` dès détection (évite d'exposer un parseur de fragments non prioritaire sans avertir l'utilisateur).
  - Corpus de régression déterministe >= 50 fichiers MOV synthétiques mutés en CI + cible de fuzzing dédiée.
- **Dépendances** : F.2a (le confinement AppContainer **D10** n'est pas requis avant le développement de F.2b, qui peut avancer en parallèle ; D10 reste obligatoire avant exposition en F.2d).
- **Hors périmètre** : MOV fragmentés (`moof`), `edts` multi-segments complexes, codecs hors H.264/HEVC (ProRes, MJPEG, VP9/AV1), piste audio (F.3), écriture/remuxage.
- **Critères** :
  - **CF2b-1** GIVEN un fichier de synthèse `ZZ-TEST-1080p.mov` (H.264 ou HEVC, B-frames `ctts`, `moov` en fin de fichier ou `edts` simple de décalage initial) WHEN il est lu et repositionné (`Seek` à 5 s) THEN les paquets sont produits sur le canal F.2a avec décalage `edts` appliqué, 0 inversion PTS jusqu'à `Eos`, et le seek livre une image `pts >= 5 s`.
  - **CF2b-2** *(erreur, MOV fragmenté et `edts` complexe)* GIVEN un fichier `ZZ-TEST-frag.mov` contenant `moof`/`mvex` ou `ZZ-TEST-edts-multi.mov` à plusieurs segments d'édition WHEN il est ouvert THEN `utsushi-analyze` le refuse proprement avec `UnsupportedFormat` (message traduit C104, aucun chemin journalisé C29), sans lecture silencieusement tronquée ou décalée.
  - **CF2b-3** *(erreur, corpus de régression et bornes, ex-CF7)* GIVEN un corpus de régression >= 50 fichiers MOV synthétiques mutés (profondeur > 32, > 64 pistes, tailles falsifiées, `stbl` > 8 Mio / > 100 000 entrées, atomes bouclés, paquet > 16 Mio) WHEN ils sont ouverts ou annulés en cours de lecture THEN chacun renvoie une erreur typée (`CorruptMedia` / `LimitExceeded`), 0 panique, 0 blocage, 0 fuite de poignée, principal vivant.
- **Alternatives écartées** :
  - Ajouter une crate externe (`mp4parse` ou autre) pour MOV (redondante avec `probe.rs` ; le parseur maison borné tient en ~350 lignes sans `unsafe`, `docs/SPIKE-F2.md:63`).
  - Ignorer silencieusement `moof` ou `edts` multi-segments (produirait une lecture tronquée ou désynchronisée sans erreur).

#### F.2c : Démultiplexeur MKV (EBML / Matroska, H.264 et HEVC)

- **Périmètre** :
  - Démultiplexeur MKV maison borné dans `utsushi-analyze` (0 `unsafe`, zéro dépendance, sur la base du prototype du spike `docs/SPIKE-F2.md:65`), gérant `SeekHead`, `Tracks` (<= 64 pistes), `Cues` (<= 8 Mio, <= 100 000 entrées), `SimpleBlock`, `BlockGroup`, profondeur EBML <= 32, paquet <= 16 Mio.
  - **Traitement explicite des cas identifiés par le spike** :
    - **`ContentEncodings`** : prise en charge bornée du `header stripping` (préfixe <= 64 octets, utilisé pour `00 00 00 01`) ; **refus propre** (`UnsupportedFormat`) de la compression `zlib`/bzip2/lzo et du chiffrement sur piste vidéo (évite bombes de décompression et dépendance C/zlib).
    - **Lacing MKV sur piste vidéo** : **refus propre** (`UnsupportedFormat`) sur piste vidéo (non standard en H.264/HEVC moderne ; évite la surface de découpage Xiph/EBML/fixed-size sur entrée non fiable). Refuser à l'ouverture un bloc lacé situé n'importe où dans le fichier imposerait de lire tous les `Cluster`s dès l'ouverture ; le refus se fait donc à l'ouverture si le premier bloc vidéo (trouvé par sondage borné ; `LimitExceeded` s'il est introuvable dans la borne) est lacé, puis au paquet (`UnsupportedFormat`) avec arrêt propre de la lecture si un bloc vidéo ultérieur est lacé.
    - **Pièces jointes et polices (`Attachments`)** et `Tags` : strictement sautés par `seek` sans jamais lire leur contenu en mémoire (menace 4, ex-CF8).
  - Corpus de régression déterministe >= 50 fichiers MKV synthétiques mutés en CI + cible de fuzzing dédiée.
- **Dépendances** : F.2a (le confinement AppContainer **D10** n'est pas requis avant le développement de F.2b, qui peut avancer en parallèle ; D10 reste obligatoire avant exposition en F.2d).
- **Hors périmètre** : WebM et codecs VP8/VP9/AV1 (F.4), piste audio (F.3), sous-titres intégrés MKV (lot 3, #5), compression `zlib` et lacing sur piste vidéo, extraction ou installation de polices.
- **Critères** :
  - **CF2c-1** GIVEN un fichier de synthèse `ZZ-TEST-1080p.mkv` (H.264 ou HEVC, B-frames, avec ou sans `header stripping` <= 64 octets) WHEN il est lu et repositionné (`Seek` à 5 s via `Cues`) THEN les paquets sont décodés sur GPU (D2) jusqu'à `Eos` avec 0 inversion PTS et le seek livre une image `pts >= 5 s`.
  - **CF2c-2** *(erreur, `ContentEncodings` non permis et lacing vidéo)* GIVEN un fichier `ZZ-TEST-zlib.mkv` (compression `zlib` ou chiffrement), `ZZ-TEST-strip-geante.mkv` (préfixe `header stripping` > 64 octets) ou `ZZ-TEST-lacing.mkv` (lacing sur piste vidéo) WHEN il est ouvert THEN `utsushi-analyze` le refuse proprement (`UnsupportedFormat` ou `LimitExceeded`), sans décompression ni allocation non bornée : pour le lacing vidéo, le refus a lieu à l'ouverture lorsque le premier bloc vidéo (atteint par sondage borné, `LimitExceeded` si hors borne) est lacé, et au paquet avec arrêt propre de la lecture et message clair lorsqu'un bloc vidéo ultérieur est lacé (*ajustement validé par l'utilisateur le 14/12/2026* : une garantie à l'ouverture imposerait de lire tout le fichier).
  - **CF2c-3** *(sécurité, pièces jointes, ex-CF8)* GIVEN un fichier MKV contenant des pièces jointes (polices) et des pistes de sous-titres ASS WHEN il est ouvert THEN les pièces jointes sont sautées par `seek` sans être lues en mémoire au-delà de leur en-tête, ni extraites ni installées.
  - **CF2c-4** *(erreur, corpus de régression et bornes, ex-CF7)* GIVEN un corpus de régression >= 50 fichiers MKV synthétiques mutés (profondeur EBML > 32, > 64 pistes, tailles falsifiées 10 Gio, clusters bouclés, `Cues` > 8 Mio / > 100 000 entrées, paquet > 16 Mio) WHEN ils sont ouverts ou annulés THEN chacun renvoie une erreur typée, 0 panique, 0 blocage, 0 fuite de poignée, principal vivant.
- **Alternatives écartées** :
  - Utiliser `symphonia-format-mkv` (dépendance nouvelle sans gain démontré).
  - Embarquer FFmpeg / libmpv pour couvrir MKV (surface d'attaque C très large, contraire à `CADRAGE.md:57` et menace 1).
  - Convertir le MKV en MP4 temporaire sur disque (coût E/S, fuite de données locales, lenteur à l'ouverture).
  - Accepter la compression `zlib` ou le lacing sur piste vidéo (surface de bombes de décompression et dépendance C/zlib inutile pour H.264/HEVC).

#### F.2d : Intégration lecteur, filtres, confinement D10 vérifié et validation bout en bout

- **Statut** : cadrage détaillé validé par l'utilisateur le 2026-12-15 (PR #140, aucune nouvelle dépendance Cargo).
- **Constats vérifiés sur `main` (`84999ee`)** :
  - `crates/utsushi-app/src/formats.rs:37-38` garde `mov` et `mkv` à `playable: false` ; `crates/utsushi-app/src/map.rs:95-104` (`check_probe`) n'accepte que `Container::Mp4` et `Codec::H264`.
  - `crates/utsushi-analyze/src/probe.rs:578` renvoie `container_only(Container::Mkv)` (sans `video`, `duration_ms` ni `tracks`) ; `crates/utsushi-analyze/src/serve.rs:32-75` ne sert qu'une sonde ponctuelle (`Probe`) puis s'arrête.
  - `crates/utsushi-media/src/packet_decoder.rs:149-159,336-359` (`--packet-channel`) consomme le canal de paquets v1 mais renvoie encore des lignes texte (`FRAME`, `CREDIT`, `EOS`, `ERR`) sur `stdout` au lieu de partager un `Pool` GPU via `utsushi-ipc` v3 (`PoolInit`, `FrameReady`, `FrameRelease`, `Seek`, `Step`, `Stats`).
  - `crates/utsushi-app/src/engine.rs:535,641,712` lance uniquement `utsushi-decode` en mode `IMFSourceReader` (`decode_child_spec`) ; la pré-vérification AppX HEVC `query_verified_appx_package` vit dans `crates/utsushi-media/src/mft.rs:767`, alors que `crates/utsushi-app/Cargo.toml:18-51` ne dépend pas de `utsushi-media` en `[dependencies]`.
- **Prérequis livrés** : F.1 (#110), F.2a (#132), F.2b (#136), F.2c (#134), D10.1 (#135), D10.2 (#137), sonde MKV multi-clusters (#139).
- **Hors périmètre global F.2d** :
  - piste audio des MKV/MOV (lot son F.3, #138) ;
  - WebM, VP8, VP9, AV1 (F.4) et formats Windows MF AVI/TS/ASF/MPEG-2 (F.6) ;
  - sous-titres intégrés MKV (lot 3, #5) ;
  - changement de résolution ou de codec en cours de flux, flux 10 bits P010 (lot 4, C49) ;
  - décodage logiciel vidéo (D2) et toute nouvelle dépendance Cargo ;
  - lecture HEVC dans MP4 (reportée au lot **F.2e** ci-dessous, décision Q1 du 2026-12-15).

##### Ce qui change à l'écran (texte seulement, pas de maquette)

Aucun nouveau bouton, panneau ni changement de mise en page : **pas de maquette visuelle requise**. Seuls le filtre d'ouverture et trois textes existants évoluent (traduits FR/EN via `fr.po` / `en.po`, C104, aucun chemin C29) :
- **Menu Ouvrir (`crates/utsushi-app/src/dialog.rs:64-68`, `formats.rs:37-38`)** : le filtre principal passe de `*.mp4` à `*.mp4;*.mov;*.mkv` ; son libellé (`crates/utsushi-ui/ui/texts.slint:46`) passe de « Vidéos MP4 (*.mp4) » à « Vidéos (*.mp4;*.mov;*.mkv) ». « Fichier suivant / précédent » (`crates/utsushi-app/src/folder.rs:46-60`) inclut automatiquement `.mov` et `.mkv`.
- **Écran vide (`crates/utsushi-ui/ui/texts.slint:13`)** : « Glissez un fichier vidéo ici, ou ouvrez-en un. Formats lus : MP4, MKV, MOV (H.264, HEVC). » (au lieu de « Format lu : MP4 (H.264). »).
- **Message `ErrorKind::Unsupported` (`crates/utsushi-ui/src/errors.rs:110-113`, `texts.slint:166`)** : mise à jour du détail pour refléter MP4, MKV et MOV (H.264, HEVC) au lieu de citer MKV et HEVC comme exemples refusés (les exemples deviennent par ex. WebM, AVI ou AV1). Les messages `SystemExtensionMissing`, `UnsupportedProfile`, `DecoderFailed` et `SandboxFolderUnreadable` existent déjà (`errors.rs:159-174`).

##### Découpage en 4 sous-lots petits (F.2d.1 à F.2d.4)

###### F.2d.1 : Sonde MKV complète et mode démultiplexage continu de `utsushi-analyze`

- **Résultat observable** : `utsushi-analyze-child` (toujours confiné sous AppContainer `utsushi.analyze`, poignée lecture seule C14, 0 `unsafe`) renseigne un `ProbeInfo` complet pour MKV (`video`, `duration_ms`, `tracks` via `MkvDemuxer`) et dispose d'un mode démultiplexage continu pour MOV et MKV alimentant le canal de paquets v1 (`StreamInit`, `VideoPacket`, `Eos`, `Cancel`) avec contre-pression `Credit` et commandes `Seek` / arrêt du principal.
- **Hors périmètre** : décodage vidéo, rendu GPU, activation UI.
- **Critères** :
  - **CF2d.1-1** GIVEN des fichiers de synthèse `ZZ-TEST-1080p.mkv` et `ZZ-TEST-1080p.mov` (H.264 et HEVC) ouverts par poignée seule WHEN `utsushi-analyze-child` les sonde puis les démultiplexe avec un `Seek` à 5 s THEN la sonde renvoie `Container::Mkv` / `Container::Mov`, le codec exact, la durée et la piste vidéo, et le canal de paquets v1 émet une époque 1 jusqu'à `Eos` puis une époque 2 (`discontinuity = true`, `is_keyframe = true`) après `Seek` en respectant la contre-pression `Credit` (<= 64 trames / <= 32 Mio).
  - **CF2d.1-2** *(erreur / sécurité, fichier hostile et confinement)* GIVEN un fichier hostile `ZZ-TEST-hostile.mkv` (lacing vidéo en cours de flux, taille EBML falsifiée ou `Cluster` de taille inconnue) ou `ZZ-TEST-frag.mov`, ou une tentative d'accès disque par chemin / socket réseau depuis `utsushi-analyze-child` sous AppContainer `utsushi.analyze` WHEN l'opération s'exécute THEN le fichier hostile renvoie une erreur typée (`UnsupportedFormat` / `CorruptMedia` / `LimitExceeded`) sans panique ni fuite de poignée, et l'OS bloque tout accès disque par chemin et tout socket réseau (C18).

###### F.2d.2 : Pont `utsushi-decode` canal de paquets v1 <-> pool GPU `utsushi-ipc` v3 (et HEVC open-GOP / RASL)

- **Résultat observable** : `utsushi-decode` (toujours confiné `utsushi.decode`, `Policies::STRICT`) lit le canal de paquets v1 depuis un tube dédié (direct depuis `utsushi-analyze`, sans transit par le principal, #16), décode sur GPU NV12 sans retour CPU (D2), et dialogue avec le principal sur le tube de contrôle `utsushi-ipc` v3 (`PoolInit` avec textures partagées D3D11/D3D12 + `Fence`, `FrameReady`, `FrameRelease`, `Seek` précis et image clé, `Step` branché dès ce sous-lot, `Stats` répondant `video_bitrate_bps = 0` pour débit inconnu selon C75 / `docs/IPC.md:123`, `Eos`, `Error`). En HEVC après `Seek` (`discontinuity`), les trames `RASL_N`/`RASL_R` (NAL 8/9) associées à un `CRA` (NAL 21) sont filtrées avant décodage pour éviter artefacts, blocages et inversions PTS.
- **Hors périmètre** : orchestration par `engine.rs`, calcul du débit moyen dans les démultiplexeurs (C75), changement de résolution en cours de flux, 10 bits P010 (C49).
- **Critères** :
  - **CF2d.2-1** GIVEN un flux de paquets synthétiques H.264 ou HEVC (incluant B-frames `ctts` et un flux HEVC open-GOP `CRA` + `RASL`) envoyé sur le canal v1 vers `utsushi-decode` confiné WHEN il est lu, repositionné par `Seek` (`Precise` à 5 s et `Keyframe`), avancé en `Step` et interrogé par `Stats` THEN `utsushi-decode` annonce un `PoolInit` NV12 valide, livre des `FrameReady` sur GPU sans retour CPU (D2), filtre les trames `RASL` post-`CRA` au seek sans inversion PTS ni faux `CorruptMedia`, livre une image `pts >= 5 s` en mode `Precise`, répond `video_bitrate_bps = 0` à `Stats` (C75), et libère proprement ses emplacements.
  - **CF2d.2-2** *(erreur / sécurité, HEVC sans extension et canal hostile)* GIVEN un flux HEVC avec absence d'extension Store (`MFTEnumEx` vide), un `--hevc-store-dir` pointant hors `WindowsApps` ou une MFT tierce hors liste blanche, ou une trame de canal v1 malformée / mauvaise version WHEN `utsushi-decode` les traite THEN il renvoie `SystemExtensionMissing` (sans socket réseau C18 ; preuve réelle sur poste sans extension, sinon notée « Non vérifié ») ou rejette la MFT/trame avant allocation et s'arrête proprement avec 0 fuite de poignée côté principal.

###### F.2d.3 : Orchestration moteur `engine.rs`, pré-vérification AppX HEVC et recyclage `--packet-channel`

- **Résultat observable** : `map::check_probe` accepte `Container::Mov` et `Container::Mkv` en H.264/HEVC ; `engine.rs` pré-vérifie l'extension Store HEVC hors AppContainer en appelant `query_verified_appx_package` (déplacée de `utsushi-media` vers `utsushi-process` pour éviter de lier D3D11/MF dans le principal, sans nouvelle dépendance externe), lance et supervise la paire confinée `utsushi-analyze` + `utsushi-decode` reliée par un tube OS direct, gère pause, sauts, image par image, arrêt/crash d'un fils, et déclenche automatiquement le recyclage de `utsushi-decode` à la pause stable lorsque ses poignées dépassent `DECODE_HANDLE_RECYCLE_THRESHOLD` (5 000 poignées, #131, décision utilisateur du 14/12).
- **Hors périmètre** : activation de `.mov`/`.mkv` dans `formats.rs` et modification des textes UI (F.2d.4).
- **Critères** :
  - **CF2d.3-1** GIVEN un fichier de synthèse `ZZ-TEST-1080p.mkv` ou `ZZ-TEST-1080p.mov` (H.264 ou HEVC) ouvert dans `engine.rs` WHEN la lecture démarre, passe en pause, exécute un `Seek` à 5 s puis reprend jusqu'à `Eos` THEN le principal pré-vérifie `query_verified_appx_package` hors AppContainer pour HEVC, relie `utsushi-analyze` et `utsushi-decode` confinés, affiche les textures GPU sans retour CPU (D2) et ne laisse 0 fuite de poignée à la fermeture.
  - **CF2d.3-2** *(recyclage moteur, décision du 14/12)* GIVEN une lecture MKV/MOV via le canal de paquets dont `utsushi-decode` dépasse `DECODE_HANDLE_RECYCLE_THRESHOLD` (5 000 poignées) WHEN le lecteur passe en pause stable (hors seek en cours) THEN `engine.rs` recycle automatiquement le fils, conserve l'image affichée (`prepare_recycle`), reprend la lecture sur un fils neuf revenu sous le seuil et ne laisse 0 fuite de poignée côté principal.
  - **CF2d.3-3** *(erreur / sécurité, échec de confinement et crash d'un fils)* GIVEN un échec d'initialisation du confinement AppContainer (ex. dossier portable illisible `ExecutableUnreadableByAppContainer` ou erreur OS `AppContainerProfileFailed`) ou un arrêt forcé d'un des deux fils (`analyze` ou `decode`) en cours de lecture THEN `engine.rs` refuse tout repli non confiné (renvoie `SandboxFolderUnreadable` ou `DecoderStopped`), tue et nettoie l'autre fils et les tubes sans fuite de poignée, et reste utilisable pour le fichier suivant.
  - **CF2d.3-4** *(F.2d.3 : émission réelle de `Credit` v1 en `--packet-ipc` et méthode duplex `utsushi-process`, reporté depuis F.2d.2, ex-CF2d.3-1)* GIVEN un processus `utsushi-decode --packet-ipc` confiné sous AppContainer (`utsushi.decode`, `Policies::STRICT`) dont le canal de paquets v1 est transmis par une méthode duplex dédiée côté `utsushi-process` (`Child::open` restant strictement en lecture seule pour les fichiers, C14), et un producteur v1 qui attend les `Credit` avant de dépasser la fenêtre (<= 64 trames / <= 32 Mio) WHEN plus de 64 trames (et au moins un `Seek`) sont diffusées sur ce canal réel THEN `utsushi-decode --packet-ipc` émet effectivement `Hello(Decode)` puis les messages `Credit` v1 sur la voie retour au fil de la consommation, le producteur en attente de crédits progresse jusqu'à `Eos` sans blocage ni erreur, et `.mov` / `.mkv` restent `playable: false` tant que ce critère F.2d.3 n'est pas livré et vérifié.

###### F.2d.4 : Activation interface (`formats.rs`, textes FR/EN) et recette bout en bout D10

- **Résultat observable** : `mov` et `mkv` passent à `playable: true` dans `crates/utsushi-app/src/formats.rs:37-38`, le menu Ouvrir et « fichier suivant / précédent » les prennent en charge, les textes FR/EN (`texts.slint`, `errors.rs`, `.po`) sont mis à jour (C104, C29), et la recette bout en bout valide MP4 (non-régression), MKV et MOV (H.264 et HEVC) sous confinement AppContainer D10 avec mesure des seuils de performance D10.
- **Hors périmètre** : piste audio (F.3), formats F.4/F.6, 10 bits P010.
- **Critères** :
  - **CF2d.4-1** *(bout en bout, ex-CF5 ; révisé le 2026-12-15, validé par l'utilisateur)* GIVEN un dossier de test contenant `ZZ-TEST-01.mp4`, `ZZ-TEST-02.mov` et `ZZ-TEST-03.mkv` (H.264 et HEVC) WHEN l'utilisateur les ouvre via le lecteur et navigue avec « suivant / précédent », pause et `Seek` à 5 s THEN les trois formats apparaissent dans le filtre d'ouverture, sont lus sur GPU sans retour CPU (D2) jusqu'à `Eos` avec `pts >= 5 s` au seek (C3) et 0 fuite de poignée côté principal ; le surcoût du confinement AppContainer se mesure sur MP4 (même vidéo avec et sans AppContainer en alternance sur la voie historique, incluant `PoolInit` et `OpenSharedHandle`) sous les seuils de `docs/LOT-D10.md:88-91` (`<= +15 ms` démarrage, `<= +20 ms` ouverture, `<= +5 ms` seek) ; et pour MP4 (non-régression), MOV et MKV (H.264 et HEVC) confinés de bout en bout, la première image arrive en `<= 800 ms` (règle C30, `docs/LOT-1.md:125`) et le seek à 5 s en `<= 100 ms` (en dessous du seuil de délai perceptible pour l'utilisateur).
    - **Raison de la révision (fail-closed)** : la voie paquets (`utsushi-analyze-child --demux-stream` et `utsushi-decode --packet-ipc`) refuse par conception tout lancement hors AppContainer (`crates/utsushi-analyze/src/child_main.rs:46-54` et `crates/utsushi-media/src/main.rs:26-35`), sans contournement de test, ce qui rend impossible une comparaison directe avec/sans AppContainer sur MOV/MKV ; une référence en processus (`serve_demux_stream` + `packet_bridge`) ne paie pas la création des deux processus Windows et n'est pas comparable au seuil D10 de `+20 ms`.
    - **Ancienne formulation (avant le 2026-12-15)** : les trois formats étaient exigés directement « sous les seuils de performance D10 (`docs/LOT-D10.md:86-91`) » sans distinction entre le surcoût relatif (mesuré sur MP4) et les plafonds absolus sur MOV/MKV confinés.
  - **CF2d.4-2** *(erreur / sécurité, fichier hostile, HEVC sans extension et confinement D10)* GIVEN un fichier `ZZ-TEST-corrompu.mkv` (ou renommé `.mp4`), un fichier `ZZ-TEST-hevc.mkv` sur poste sans extension HEVC, et un test d'accès disque par chemin / socket réseau depuis les deux fils confinés THEN le lecteur affiche le message traduit FR/EN exact (`Corrupt`, `SystemExtensionMissing`, `UnsupportedProfile` ou `DecoderFailed`, aucun chemin C29), l'OS bloque disque et réseau (CD2, CD4, C18), 0 fuite de poignée, et le lecteur reste utilisable pour le fichier suivant.

##### Risques identifiés et parades

| Risque | Impact | Parade prévue en F.2d |
|---|---|---|
| **HEVC open-GOP et trames RASL au seek** (déjà vu en F.2b) | Après un seek sur un `CRA` (NAL 21), les trames `RASL_N`/`RASL_R` (NAL 8/9) référencent des images absentes : artefacts, blocage MFT ou inversion PTS rejetée par `check_monotonic_pts` (`packet_decoder.rs:116-126`) | Filtrer les NALU `RASL` (8/9) rattachées au premier `CRA` après `discontinuity`, rejeter les images `pts < target_us` en mode `SeekMode::Precise` (C3), et ajouter un flux synthétique HEVC open-GOP (`CRA` + `RASL`) dans les tests F.2d.2. |
| **Interblocage entre 3 processus** (`main`, `analyze`, `decode`) | `analyze` bloqué en écriture sur le tube de paquets pendant que `decode` attend un `FrameRelease` du principal ou un `Seek` | Contre-pression bornée (`Credit`, <= 64 trames / 32 Mio), lectures de contrôle dans un thread dédié côté `analyze` et `decode`, fermeture immédiate des tubes sur `Cancel` / changement d'époque / crash de l'un des pairs. |
| **Rupture d'isolation ou fuite de poignées au recyclage** | Relancer `utsushi-decode` à la pause (seuil 5 000 poignées, #131) doit recréer le lien vers `utsushi-analyze` sans fuiter les tubes ni régresser sur `HEVCVideoExtension` (+1 sémaphore/seek) | Fermer proprement la paire de tubes du canal avant de recréer le fils neuf (ou la paire `analyze` + `decode` à `resume_target_us`), conserver l'image affichée (`prepare_recycle`), mesurer 0 fuite de poignée côté principal. |
| **Pré-vérification AppX HEVC depuis le principal** | `PackageManager` échoue sous AppContainer ; `utsushi-app` ne dépend pas de `utsushi-media` | Déplacer `query_verified_appx_package` et `ALLOWED_HEVC_APPX_FAMILIES` dans `utsushi-process` (feature WinRT déjà dans `windows 0.62`, zéro nouvelle crate) ; le fils `utsushi-decode` continue de re-vérifier `MFTEnumEx`, DACL et `AppxManifest.xml`. |
| **Poste CI sans GPU ni extension HEVC** | Les runners CI n'ont pas de GPU D3D11/D3D12 ; les tests réels GPU et absence d'extension HEVC ne passent pas tous en CI | Conserver la séparation CI (tests contrat, sonde, corpus hostiles, confinement, mapping erreurs) + recette locale GPU (`scripts/verify.ps1`), et noter explicitement « Non vérifié » tout cas non exécuté sur un vrai poste sans extension HEVC. |

##### Alternatives écartées

- Activer `.mkv` et `.mov` dans `formats.rs` avant le branchement complet du canal de paquets sur `engine.rs` et le confinement D10 (exposerait des formats non lus ou non confinés dans l'interface).
- Faire transiter les paquets vidéo compressés par le processus principal `utsushi-app` (viole l'isolation 3 processus #16 et augmente la surface d'attaque du broker).
- Faire dépendre `utsushi-app` de `utsushi-media` en `[dependencies]` pour appeler `query_verified_appx_package` (tirerait D3D11/Media Foundation dans le principal alors que la vérification AppX tient dans `utsushi-process`).
- Ajouter une nouvelle dépendance Cargo pour le démultiplexage ou les dialogues (inutile : `MovDemuxer`, `MkvDemuxer`, `IFileOpenDialog` et `windows 0.62` sont déjà en place).
- Maintenir des listes d'extensions séparées dans `dialog.rs` et `folder.rs` au lieu d'utiliser `FORMATS` de F.1.

##### Arbitrages validés par l'utilisateur (2026-12-15)

1. **Q1 - MP4 en HEVC (`crates/utsushi-app/src/map.rs:95-104`)** : validé - les MP4 HEVC restent hors de F.2d (`MP4` reste sur H.264 seul dans F.2d) et sont traités dans le lot **F.2e** ajouté ci-dessous.
2. **Q2 - Image par image (`Step`) et débit affiché (`Stats`) sur MKV/MOV** : validé - `Step` est branché dès F.2d.2, et `Stats` répond `video_bitrate_bps = 0` sur MKV et MOV (débit inconnu, affiché « Débit : - », C75, `docs/IPC.md:123`).

#### F.2e : MP4 HEVC

- **Intention** : activer la lecture vidéo HEVC dans le conteneur MP4 en réutilisant la pré-vérification AppX HEVC et le décodage matériel GPU NV12 (D2) sous confinement AppContainer D10, sans régression sur MP4 H.264.
- **Hors périmètre** : cadrage détaillé et critères GIVEN/WHEN/THEN (à rédiger avant codage), piste audio (F.3), décodage logiciel (D2), nouvelle dépendance Cargo. *(Note lot A : C49 est levé pour **HEVC Main 10 4:2:0 SDR BT.709 en P010** sur MKV et MOV ; HDR10/BT.2020/PQ/HLG, HEVC 12 bits, 4:2:2, 4:4:4 et H.264 10 bits restent refusés.)*

### F.3 : Articulation Lot Son (D9) - MP4, fichiers audio seuls et pistes audio (socle S1)

*Note : le cadrage complet du son (horloge maître, downmix BS.775, voix claires, mode nuit, volume, vitesse/hauteur, playlists D20, seuils de performance et validation une par une des bibliothèques selon D9, `docs/LOT-2.md:47,59`) relève du document dédié au **lot son (D9)**. Le lot son démarre sur **MP4 et fichiers audio seuls** sans attendre F.2. Cette section fixe uniquement le contrat « formats » entre F.1 et le lot son.*

- **Périmètre formats** :
  - Acceptation par le principal d'une sonde sans piste vidéo (`video = 0`, déjà prévue dans `docs/IPC.md:38-44`) pour les fichiers audio seuls : `.flac`, `.wav`, `.ogg`, `.oga`, `.mp3`, `.m4a`, `.mka`.
  - Pistes audio prises en charge au départ (dépendances à approuver une par une par l'utilisateur selon D9) : PCM/WAV, FLAC, Vorbis, MP3 (Symphonia), **AAC stéréo (LC <= 2 ch) via l'OS / Media Foundation conformément à #15 (`docs/CADRAGE.md:69`)** ; **AC-3 et E-AC-3 conditionnels** (soumis à l'avis juridique #15, à la résolution de l'écart de qualité de 22 dB constaté en S1 `spikes/s1-audio/RAPPORT.md:22` et au fuzzing préalable d'`oxideav-ac3`).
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

### F.4 : Conteneur WebM et codecs vidéo libres modernes (VP9, AV1, VP8)

- **Périmètre** :
  - Conteneur **WebM** (`.webm`, déplacé ici depuis F.2 car WebM transporte VP8/VP9/AV1) et décodage **matériel seul** via Media Foundation et les extensions Windows correspondantes (VP9 Video Extensions, AV1 Video Extension, Web Media Extensions) dans `utsushi-decode`, en conservant des textures GPU partagées sans retour CPU (D2, copie GPU via `CopySubresourceRegion`, `crates/utsushi-media/src/gpu.rs:220`) et la liste blanche de MFT (menace 6).
  - Conteneurs associés : WebM (corpus de régression >= 50 cas mutés), MKV, MP4 (AV1/VP9 en MP4).
  - Preuve de l'accélération matérielle effective (aucun repli logiciel déguisé en MFT) sur les profils 8 bits (ex. VP9 profil 0, AV1 Main) et les GPU visés.
  - Préalable #33 (`docs/CADRAGE.md:87`, qui indique « vérifier avant tout AV1 ») : confirmer avec l'utilisateur que #33 ne porte que sur le décodage logiciel `rav1d` avant d'ouvrir F.4. Option ultérieure (conditionnée au point à trancher #3 et à #33) : décodeur logiciel isolé `rav1d` sur machines sans accélération matérielle.
- **Dépendances** : F.2 (démultiplexage EBML/MKV et pipeline MFT), confinement D10, confirmation du périmètre de #33.
- **Hors périmètre** : HDR / 10 bits P010 (lot 4, #83 ; reste refusé par C49 tant que non rendu), décodage logiciel par défaut tant que D2 tient, encodage.
- **Critères** :
  - **CF13** GIVEN un fichier `ZZ-TEST-vp9.webm` ou `ZZ-TEST-av1.mkv` 8 bits sur un poste disposant du décodeur matériel système WHEN il est lu THEN l'accélération matérielle GPU effective est vérifiée sur le profil et le GPU cibles (sans retour CPU, D2) et les images sont affichées avec respect de la matrice colorimétrique (C5).
  - **CF14** *(erreur, diagnostic extension / profil / MFT)* GIVEN un fichier `ZZ-TEST-av1.mkv` ou `ZZ-TEST-vp9.webm` WHEN l'ouverture échoue THEN le lecteur distingue (1) extension système absente confirmée, (2) profil ou GPU incompatible avec D2, (3) échec MFT, sans téléchargement automatique ni réseau (C18) et en restant utilisable ; un refus simulé ne prouve pas l'absence réelle de l'extension.
  - **CF15** *(erreur, 10 bits)* GIVEN un fichier `ZZ-TEST-av1-10b.mkv` produisant du P010 WHEN le pool est annoncé THEN le principal le refuse proprement avec `UnsupportedFormat` (C49) jusqu'au lot HDR (#83).
- **Alternatives écartées** :
  - Intégrer `dav1d` ou `libvpx` en C (surface d'attaque C, contraire au principe « Rust d'abord » de `CADRAGE.md:111`).
  - Télécharger automatiquement les extensions AV1/VP9 depuis le Microsoft Store (interdit par C18 zéro réseau et #15).

### F.5 : Audio manquant du spike S1 (Opus, AAC 5.1 / HE-AAC, ALAC)

- **Périmètre** :
  - **AAC multicanal jusqu'à 6 canaux (5.1 max) et HE-AAC** : décodage via Media Foundation dans `utsushi-audio` (natif Windows, conforme à #15, zéro dépendance C embarquée ; le décodeur AAC de Microsoft plafonne à 6 canaux, cf. documentation Microsoft MF AAC Decoder), sortie PCM f32 envoyée vers le downmix BS.775 après vérification du masque de canaux de sortie (`0x3F`/`0x60F`) et de chaque canal individuellement. **Avancement (2026-12-19, lot B)** : AAC-LC 5.1 livré (6 canaux WAVE + downmix BS.775 côté principal avant `rubato`, refus typé `UnsupportedAudio` pour AAC 7.1, PCE et 3/4/5/7 canaux) ; HE-AAC multicanal, normalisation -18 LUFS et limiteur `-1 dBTP` restent hors lot B.
  - **Opus** (stéréo et 5.1 multistream, en OGG, WebM, MKV, MKA) : après un micro-spike court vérifiant une piste Rust pure (`symphonia-codec-opus` ou alternative sans `unsafe`) contre Media Foundation, avec validation conforme RFC 7845 (5.1 multistream, ordre des canaux, délai initial `pre-skip`, pré-roll au seek, troncature de fin de flux).
  - **ALAC** (en M4A/MP4/MOV) : activation et test de la fonctionnalité `alac` de Symphonia.
- **Dépendances** : F.3 (lot son en place), confinement D10, arbitrage utilisateur (point #4).
- **Hors périmètre** : **AAC > 6 canaux (7.1, au-delà du plafond du décodeur AAC Microsoft : refus typé propre)**, DTS, TrueHD (F.6 / lot dédié), passthrough HDMI/S/PDIF (piste 3, `CADRAGE.md:188`), Atmos / objets spatiaux (JOC).
- **Critères** :
  - **CF16** GIVEN un fichier de synthèse `ZZ-TEST-51.m4a` en AAC 5.1 et un fichier de synthèse HE-AAC WHEN ils sont décodés via Media Foundation THEN le masque de canaux de sortie et chacun des 6 canaux sont vérifiés individuellement avant downmix, puis passent par la chaîne BS.775 / -18 LUFS / limiteur -1 dBTP (S1) ; GIVEN un fichier AAC 7.1 (> 6 canaux) THEN il renvoie une erreur typée propre (sans silence ni plantage).
  - **CF17** GIVEN un fichier de synthèse `ZZ-TEST-51.opus` ou `.mka` en Opus 5.1 multistream WHEN il est lu et repositionné (`Seek`) THEN sont vérifiés : le décodage multistream 5.1, l'ordre des canaux, le retrait du délai initial (`pre-skip`), le pré-roll au seek, la troncature de fin de flux (RFC 7845) et le SNR contre une référence de synthèse.
  - **CF18** *(erreur)* GIVEN un flux AAC 5.1, HE-AAC ou Opus corrompu ou tronqué WHEN il est décodé THEN le processus isolé renvoie une erreur typée et le principal reste vivant.
- **Alternatives écartées** :
  - Embarquer `libopus` ou `fdk-aac` en C (surface C ; de plus `fdk-aac` a une licence non compatible GPL-3.0 et des brevets).
  - Laisser AAC 5.1 en échec permanent (très fréquent dans les MP4/MKV modernes, bloquerait le besoin prioritaire du downmix 5.1).

### F.6 : Formats Windows Media Foundation en v1 (AVI, MPEG-TS / M2TS, ASF / WMV / WMA et MPEG-2)

*Révision D-F1 du 2026-12-14 : F.6 passe en v1, juste après F.2d. Les formats exigeant un module externe ou une dépendance à valider (DivX/Xvid MPEG-4 Part 2, FLV, DTS, TrueHD) sont sortis de F.6 vers un lot dédié ultérieur.*

- **Intention** : ouvrir dès la v1 le maximum de formats vidéo et audio courants pris en charge par **Windows Media Foundation** (**AVI**, **MPEG-TS / M2TS**, **ASF / WMV / WMA** et **MPEG-2**), **sans nouvelle dépendance Cargo** et sans embarquer de décodeur soumis à brevets (#15), en maintenant l'isolation par AppContainer (D10), la liste blanche MFT (menace 6) et la sortie GPU NV12 sans retour CPU (D2).
- **Prise en charge native Windows 11 (Microsoft Learn)** :

| Format / codec | Support Windows 11 (Media Foundation) | Extension Windows requise ? | Référence Microsoft Learn |
|---|---|---|---|
| **AVI** (`.avi`) | Natif via *AVI File Source* (conteneur RIFF/AVI ; codecs internes courants : H.264, MJPEG, PCM, MP3, ADPCM) | Non pour le conteneur ; dépend du codec interne | [Supported Media Formats in Media Foundation](https://learn.microsoft.com/en-us/windows/win32/medfound/supported-media-formats-in-media-foundation), [Supported codecs](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/supported-codecs) |
| **ASF / WMV / WMA** (`.asf`, `.wmv`, `.wma`) | Natif via *ASF Media Source*, *Windows Media Video 9 Decoder* (`CLSID_CWMVDecMediaObject` : `WMV3`, `WVC1`/VC-1, `WMVP`/`WVP2`) et *Windows Media Audio Decoder* (`CLSID_CWMADecMediaObject` : WMA Standard `0x0161`, Pro `0x0162`, Lossless `0x0163`) | Non (composants natifs Windows) | [Supported Media Formats in Media Foundation](https://learn.microsoft.com/en-us/windows/win32/medfound/supported-media-formats-in-media-foundation), [Windows Media Video 9 Decoder](https://learn.microsoft.com/en-us/windows/win32/medfound/windows-media-video-9-decoder), [Windows Media Audio Decoder](https://learn.microsoft.com/en-us/windows/win32/medfound/windows-media-audio-decoder) |
| **MPEG-TS / M2TS** (`.ts`, `.m2ts`) | Pris en charge par les composants média Windows (conteneurs MPEG-2 TS / M2TS) pour la lecture de flux H.264, HEVC ou MPEG-2 | Dépend du codec vidéo (H.264 natif ; HEVC -> *HEVC Video Extensions* ; MPEG-2 -> *MPEG-2 Video Extension*) | [Supported codecs](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/supported-codecs) |
| **MPEG-2 vidéo** (H.262, ISO/IEC 13818-2) | Décodeur MFT MPEG-1/MPEG-2 (Simple/Main jusqu'à 1080p, DXVA D3D11) | **Oui sur Windows 11** si non préinstallé : *MPEG-2 Video Extension* (installée par l'utilisateur, jamais téléchargée par Utsushi, C18/D-F6) | [MPEG-2 Video Decoder](https://learn.microsoft.com/en-us/windows/win32/medfound/mpeg-2-video-decoder), [Supported codecs](https://learn.microsoft.com/en-us/windows/uwp/audio-video-camera/supported-codecs) |

- **Voie technique choisie et justification** : **lecteur de source Media Foundation (`IMFSourceReader`)** dans `utsushi-decode` confiné (D10), plutôt que le canal de paquets F.2a :
  - `Source::open` (`crates/utsushi-media/src/source.rs:123-160`) ouvre déjà un `IMFSourceReader` à partir d'une poignée en lecture seule (`HandleStream::open` -> `MFCreateMFByteStreamOnStreamEx` -> `MFCreateSourceReaderFromByteStream`, `:127-130`), impose la sortie GPU NV12 sans retour CPU (`IMFDXGIBuffer`, `source.rs:79-98`) et recrée le lecteur au seek (`:3-5`, `:145-156`).
  - `decoder_name` (`crates/utsushi-media/src/source.rs:336-361`) inspecte déjà `IMFSourceReaderEx::GetTransformForStream` (`:342`) et `MF_SA_D3D11_AWARE` (`:356`), ce qui permet d'appliquer la **liste blanche MFT** (menace 6) et de refuser explicitement les sous-types vidéo exclus (DivX/Xvid `DIVX`/`DX50`/`XVID`/`MP4V`) dès `GetNativeMediaType` (`source.rs:244`).
  - Passer par le canal de paquets F.2a exigerait d'écrire et fuzzer trois démultiplexeurs Rust complets (RIFF/AVI, MPEG-TS/M2TS PAT/PMT/PES, ASF GUID) uniquement pour alimenter des décodeurs Windows MF, sans gain de portabilité ni de simplicité.
  - **Encadrement sécurité (dérogation explicite à #16, identique à MP4 au lot 1)** : pré-validation bornée par signature d'en-tête dans `utsushi-analyze` (AVI déjà détecté dans `crates/utsushi-analyze/src/probe.rs:308-318`, MPEG-TS/M2TS dans `probe.rs:362-385` ; ajout de la signature ASF GUID 16 octets `30 26 B2 75 8E 66 CF 11 A6 D9 00 AA 00 62 CE 6C` dans `probe.rs`, de `Container::Asf` et des variantes `Codec` nécessaires dans `crates/utsushi-ipc/src/message.rs:58-92` avec incrément de version IPC selon D11, et des entrées `.asf`/`.wmv`/`.wma` + `playable: true` dans `crates/utsushi-app/src/formats.rs:33-52`), puis exécution stricte dans `utsushi-decode` sous **AppContainer D10** et liste blanche MFT.
- **Place dans l'ordre des sous-lots et dépendances** :
  - **Place** : juste après **F.2d** (qui valide le confinement AppContainer D10 bout en bout et l'activation coordonnée dans `formats.rs`). La partie **vidéo** de F.6 (AVI, MPEG-TS/M2TS, ASF/WMV, MPEG-2) **peut avancer avant F.3 ou en parallèle de F.3** : rien ne l'en empêche, car `Source::open` (`crates/utsushi-media/src/source.rs:132-135`) ne sélectionne que `FIRST_VIDEO`. En revanche, les pistes audio des conteneurs F.6 et les fichiers audio seuls `.wma` dépendent de **F.3** (le principal refuse `video == 0` tant que le lot son n'est pas en place, `docs/IPC.md:44`).
  - **Dépendances** : F.1 (livré), **confinement AppContainer D10** (prérequis bloquant avant toute exposition de `IMFSourceReader` aux nouveaux conteneurs), F.2d (chaîne confinée et registre `formats.rs` en place) ; **aucune dépendance au canal de paquets F.2a** ; **F.3** requis uniquement pour les pistes audio et `.wma` seul.
- **Hors périmètre** :
  - **DivX / Xvid (MPEG-4 Part 2)**, **FLV**, **DTS**, **TrueHD** (reportés au lot dédié modules externes, hors v1, dépendance à valider) ;
  - **VOB / DVD** (menus, chiffrement CSS, IFO, `docs/CADRAGE.md:55`) ;
  - **Flux réseau / IPTV** sur MPEG-TS (`docs/CADRAGE.md:55`, C18 zéro réseau) ;
  - Téléchargement automatique ou lien vers le Microsoft Store pour une extension absente (C18, D-F6), filtres DirectShow (`docs/CADRAGE.md:55`), encodage/remuxage, et tout repli en décodage vidéo CPU (D2 maintenue, décision utilisateur 2026-12-14 : les anciens profils WMV7/WMV8 ou autres flux sans décodage GPU sont refusés avec un message clair).
- **Critères** :
  - **CF6-1** *(lecture nominale AVI, MPEG-TS/M2TS, ASF/WMV, MPEG-2)* GIVEN des fichiers vidéo de synthèse `ZZ-TEST-clip.avi` (H.264), `ZZ-TEST-clip.ts` et `ZZ-TEST-clip.m2ts` (H.264 ou MPEG-2 si l'extension est présente), et `ZZ-TEST-clip.wmv` (WMV9/VC-1) WHEN ils sont ouverts dans `utsushi-decode` confiné sous AppContainer (D10) via `IMFSourceReader` THEN `utsushi-analyze` identifie chaque conteneur par sa signature d'en-tête, la MFT sélectionnée appartient à la liste blanche (menace 6), le flux est décodé sur GPU NV12 sans retour CPU (D2, `CopySubresourceRegion`) jusqu'à `Eos`, et un `Seek` livre l'image cible sans régression sur MP4/MKV/MOV.
  - **CF6-2** *(erreur, extension Windows absente sans lien)* GIVEN un fichier de synthèse `ZZ-TEST-mpeg2.ts` (vidéo MPEG-2) sur un poste dépourvu de « MPEG-2 Video Extension » WHEN l'ouverture est tentée THEN le lecteur renvoie `SystemExtensionMissing` et affiche un message traduit FR/EN (C104) nommant l'extension et la démarche manuelle, **sans lien ni appel réseau** (C18, D-F6), et le principal reste utilisable (preuve réelle exigée sur poste sans extension, sinon notée « Non vérifié »).
  - **CF6-3** *(erreur, fichier corrompu sans chemin)* GIVEN un fichier corrompu ou tronqué `ZZ-TEST-corrompu.avi`, `ZZ-TEST-corrompu.asf` ou un fichier `ZZ-TEST-bruit.ts` sans paquet de synchronisation `0x47` valide sur 1 Mio WHEN il est sondé ou ouvert THEN `utsushi-analyze` (en <= 100 ms sur borne) ou `utsushi-decode` renvoie une erreur typée (`CorruptMedia` ou `LimitExceeded`), **sans chemin ni nom de fichier dans le message ni dans le journal** (C29), 0 panique, 0 fuite de poignée, principal vivant.
  - **CF6-4** *(erreur, codec non pris en charge dans un AVI, ex. DivX/Xvid)* GIVEN un fichier de synthèse `ZZ-TEST-divx.avi` contenant une piste vidéo MPEG-4 Part 2 (FourCC `DIVX`, `DX50`, `XVID` ou `MP4V`) WHEN il est ouvert THEN `utsushi-decode` le **refuse proprement et explicitement** avec `UnsupportedFormat` (message traduit FR/EN C104, sans chemin C29), sans charger de MFT tierce ni de filtre DirectShow hors liste blanche (menace 6).
  - **CF6-5** *(sécurité, confinement D10 et liste blanche MFT)* GIVEN `utsushi-decode` confiné sous AppContainer (D10) ouvrant un conteneur F.6 (`ZZ-TEST-clip.avi`, `.ts`, `.asf`) WHEN un test tente un accès fichier par chemin, une ouverture de socket réseau (C18) ou le chargement d'une MFT hors liste blanche THEN l'OS ou la liste blanche bloque l'opération avant décodage, 0 fuite de poignée, principal vivant.
  - **CF6-6** *(articulation audio / `.wma` avec F.3)* GIVEN un fichier audio seul de synthèse `ZZ-TEST-son.wma` WHEN il est ouvert avant F.3 THEN `utsushi-analyze` l'identifie comme `Container::Asf` et le principal le refuse proprement (`UnsupportedFormat`) ; WHEN il est ouvert après F.3 THEN il est décodé via Media Foundation (*Windows Media Audio Decoder*) vers la chaîne audio F.3 sans créer de pool de textures GPU.
  - **CF6-7** *(erreur, flux sans décodage GPU, ex. WMV7/WMV8, décision utilisateur 2026-12-14)* GIVEN un fichier de synthèse `ZZ-TEST-wmv8.wmv` (ou tout flux WMV7/WMV8 dont la MFT ne produit pas d'`IMFDXGIBuffer` D3D11) WHEN il est ouvert dans `utsushi-decode` THEN le lecteur le **refuse proprement** avec `UnsupportedProfile` (`crates/utsushi-ipc/src/message.rs:115`) et affiche un message clair traduit FR/EN (C104, sans chemin C29), sans bascule en décodage CPU (D2), sans fuite de poignée, et le principal reste utilisable.
- **Alternatives écartées** :
  - Démultiplexer AVI, MPEG-TS/M2TS et ASF en Rust dans `utsushi-analyze` via le canal F.2a (trois nouveaux parseurs complets à écrire et fuzzer pour des formats hérités alors que `IMFSourceReader` existe déjà dans `crates/utsushi-media/src/source.rs:123-160`).
  - Charger automatiquement les filtres DirectShow ou codecs tiers installés sur Windows (menace 6 de `MODELE-MENACE.md`, vecteur connu de détournement de DLL et d'instabilité).
  - Accepter silencieusement DivX/Xvid dans un AVI ou embarquer un décodeur FFmpeg/DTS/TrueHD (contraire à #15, `docs/CADRAGE.md:57,69` et à la séparation du lot modules externes).
  - Afficher un lien cliquable vers le Microsoft Store quand l'extension MPEG-2 manque (contraire à C18 zéro réseau et à D-F6).
  - Ajouter un chemin de décodage vidéo CPU pour WMV7/WMV8 ou autres flux sans sortie GPU (plus de code et un chemin de plus à sécuriser ; à revoir si l'utilisateur croise de tels fichiers).

### F.6b : AVI MPEG-4 Part 2 (Xvid / DivX) via `Mpeg4s Decoder MFT` (cadrage apres spike)

*Spike valide le 2026-12-21 en **GO conditionnel** (`spikes/avi-mpeg4-asp/RAPPORT.md`). **Accord de l'utilisateur du 2026-12-21** pour les 4 lots F.6b (Xvid/DivX sous Windows), derogation ciblee a D2 comprise (upload CPU `NV12` -> D3D11 limite a ce decodeur). Ce cadrage a conduit a la prise en charge des AVI Xvid/DivX (MPEG-4 Part 2 ASP) via le decodeur systeme Windows `Mpeg4s Decoder MFT` (`System32\mp4sdecd.dll`) sans nouvelle dependance Cargo ni FFmpeg embarque (conforme a `docs/CADRAGE.md:69`) ; les lots F.6b.1 a F.6b.4 sont livres sur main.*

- **Intention** : lire les fichiers AVI encodes en MPEG-4 Part 2 (FourCC `XVID`, `DIVX`, `DX50`, `MP4V`, `FMP4` presentes en `MP4V`) avec B-frames et packed bitstream grace au decodeur Windows `Mpeg4s Decoder MFT` (`CLSID {5686A0D9-FE39-409F-9DFF-3FDBC849F9F5}` dans `System32\mp4sdecd.dll`), accompagnes de leur piste audio MP3 (tag `0x0055`, CBR/ABR/VBR), tout en restant confine dans AppContainer `utsushi.decode` et `utsushi.audio` sans nouvelle dependance.
- **Constats du spike (`spikes/avi-mpeg4-asp/RAPPORT.md`)** :
  - `Mpeg4s Decoder MFT` se charge directement depuis `System32\mp4sdecd.dll` dans l'AppContainer `utsushi.decode` (0 capacite), decode les 88 images d'un flux Xvid ASP L5 `512x272` `29.97` fps avec packed bitstream (91 paquets `00dc` dont 32 N-VOPs) avec 0 inversion PTS ni visuelle, et reprend proprement apres `MFT_MESSAGE_COMMAND_FLUSH` sur keyframe. Les N-VOPs doivent etre transmis tels quels (les filtrer casse la monotonie PTS).
  - `MF_SA_D3D11_AWARE = 0` : la MFT est **100 % logicielle CPU** (sortie `NV12` / `YV12`, `provides_samples = false`). Elle requiert une derogation ciblee a D2 (copie CPU `NV12` vers texture partagee D3D11 dans `utsushi-decode`, limitee a ce decodeur).
  - **Audio MP3 ABR/VBR dans AVI** : lu par le lot F.6b.1 (#288) : demultiplexeur AVI audio borne dans `crates/utsushi-audio/src/avi.rs` (`WAVEFORMATEX` `0x0055`, CBR/ABR/VBR), parsing `WAVEFORMATEX` `0x0055` des pistes `auds` dans `crates/utsushi-analyze/src/avi.rs:677`.
- **Hors perimetre** :
  - code de production dans cette PR de cadrage ;
  - toute nouvelle dependance Cargo, FFmpeg/libxvid embarque, ou filtre DirectShow ;
  - macOS et Linux ;
  - DTS, TrueHD et FLV (restent dans le lot modules externes hors v1) ;
  - options MPEG-4 ASP **QPel** et **GMC** (refusees proprement a la sonde/ouverture) ;
  - codecs voisins MSMPEG4v1/v2/v3 (`DIV3`, `DIV4`, `DIV5`, `MP42`, `MP43`, `MPG4`) qui restent refuses ;
  - encodage, remuxage et pistes audio AVI autres que celles deja prises en charge (PCM, MP3). *Le son AAC des AVI a ete ajoute ensuite, voir « Son AAC des AVI ».*
- **Criteres** :
  - **CF6b-1** *(lecture nominale AVI Xvid/DivX packed bitstream + MP3 ABR/VBR)* GIVEN un fichier de synthese `ZZ-TEST-xvid-packed-mp3.avi` (FourCC `XVID` ou `DIVX`/`DX50`, MPEG-4 ASP L5, B-frames, packed bitstream avec N-VOPs, sans QPel/GMC, audio MP3 `0x0055` ABR 128 kb/s 48 kHz stereo) WHEN il est ouvert, lu et repositionne (`Seek` sur keyframe puis lecture jusqu'a `Eos`) THEN les images sont decodees en `NV12` par `Mpeg4s Decoder MFT` dans l'ordre visuel avec 0 inversion PTS, la reprise apres `FLUSH` est propre, et la piste MP3 ABR/VBR est demultiplexee et jouee synchronisee.
  - **CF6b-2** *(erreur, fichier corrompu ou tronque)* GIVEN un fichier `ZZ-TEST-xvid-corrompu.avi` (en-tete RIFF/AVI tronque, taille de chunk `00dc`/`01wb` depassant la taille du fichier ou index `idx1` falsifie) WHEN il est sonde ou ouvert THEN `utsushi-analyze` ou `utsushi-decode` renvoie une erreur typee (`CorruptMedia` ou `LimitExceeded`), sans chemin dans le message ni le journal (C29), 0 panique, 0 fuite de poignee, principal vivant.
  - **CF6b-3** *(erreur, dimensions excessives)* GIVEN un fichier `ZZ-TEST-xvid-geant.avi` annoncant des dimensions depassant `MAX_DIMENSION` (dans l'en-tete AVI `strf` ou le VOL header MPEG-4) WHEN il est sonde ou ouvert THEN il est rejete avant toute allocation de tampon ou ouverture de la MFT avec `LimitExceeded` ou `UnsupportedProfile`, 0 fuite de poignee.
  - **CF6b-4** *(erreur, MFT absente)* GIVEN un environnement depourvu de `System32\mp4sdecd.dll` (ou chargement direct refuse) WHEN l'ouverture d'un AVI Xvid/DivX est tentee THEN `utsushi-decode` renvoie une erreur typee (`DecoderFailed` ou `UnsupportedFormat`) traduite FR/EN (C104, sans chemin C29), sans charger de MFT tierce ni DirectShow, avec 0 socket reseau (C18).
  - **CF6b-5** *(erreur, codec voisin et options non supportees toujours refuses)* GIVEN un fichier `ZZ-TEST-div3.avi` (MSMPEG4v3 `DIV3`, `DIV4`, `DIV5`, `MP43`, `MP42` ou `MPG4`) ou `ZZ-TEST-xvid-qpel-gmc.avi` (MPEG-4 ASP avec drapeau QPel ou GMC dans le VOL header) WHEN il est ouvert THEN il est refuse proprement (`UnsupportedFormat` ou `UnsupportedProfile`), sans appel a `Mpeg4s Decoder MFT` ni chargement de codec tiers.
  - **CF6b-6** *(securite, confinement AppContainer et liste blanche MFT)* GIVEN `utsushi-decode` confine sous AppContainer `utsushi.decode` (`Policies::STRICT`, 0 capacite) ouvrant un AVI Xvid/DivX WHEN la MFT est instanciee THEN seule la DLL canonique `System32\mp4sdecd.dll` portant exactement `CLSID {5686A0D9-FE39-409F-9DFF-3FDBC849F9F5}` est chargee par `LoadLibraryExW(LOAD_LIBRARY_SEARCH_SYSTEM32)` + `DllGetClassObject` (aucune enumeration COM/registre ni MFT tierce), et toute tentative d'acces disque par chemin ou de socket reseau (C18) est bloquee par l'OS.
- **Alternatives ecartees** :
  - Embarquer FFmpeg ou `libxvid` (surface d'attaque C large, licence/brevets, contraire a `docs/CADRAGE.md:57,69`).
  - Utiliser DirectShow ou des codecs tiers installes sur Windows (menace 6 de `MODELE-MENACE.md`, vecteur de detournement de DLL).
  - Ecrire un decodeur MPEG-4 Part 2 ASP en Rust pur (complexite elevee et exposition brevets par rapport au decodeur deja fourni par Windows).
  - Filtrer les paquets N-VOP de 7 octets avant envoi a la MFT (mesure dans le spike : introduit 29 PTS non monotones).
- **Impact sur `docs/MODELE-MENACE.md`** :
  - **Entrees non fiables** : `mp4sdecd.dll` est un parseur/decodeur C++ Microsoft ancien expose a des flux elementaires MPEG-4 ASP non fiables.
  - **Reduction de surface (menaces 1, 6, 11)** : chargement direct strict par chemin canonique `System32\mp4sdecd.dll` + CLSID unique (comme `mft_aac.rs`), zero enumeration MFT/DirectShow, execution confinee dans AppContainer `utsushi.decode` (0 capacite, `Policies::STRICT`, Job Object memoire), pre-validation bornee du conteneur AVI et du VOL header (dimensions `<= MAX_DIMENSION`, rejet QPel/GMC) dans `utsushi-analyze` (0 `unsafe`), et cible de fuzzing dediee pour le demultiplexeur AVI.
  - **Derogation ciblee a D2** : copie CPU `NV12` -> texture D3D11 bornee aux dimensions validees, limitee a `Mpeg4s Decoder MFT` (les codecs H.264/HEVC/AV1/VP9/VC-1 restent 100 % GPU sans retour CPU).
- **Contrat d'interface entre F.6b.2 (`utsushi-analyze`) et F.6b.3 (`utsushi-decode`)** :
  - **Canal** : canal de paquets `utsushi-ipc` v2 (`PACKET_PROTOCOL_VERSION = 2`, `PROTOCOL_VERSION = 9`, PR #285), sans modification de la structure binaire des trames `StreamInit` et `VideoPacket`.
  - **Configuration (`StreamInit`)** :
    - `codec = Codec::Mpeg4Part2` (`= 22` dans `crates/utsushi-ipc/src/message.rs`), autorise dans `PacketMessage::validate()` (`crates/utsushi-ipc/src/packet.rs`) aux cotes de `H264` et `Hevc` uniquement.
    - `width`, `height` : dimensions deja validees par F.6b.2 (`2..=MAX_DIMENSION`, paires, issues de `strf` et coherentes avec le VOL header), et **revalidees** par F.6b.3 avant toute allocation de tampon ou ouverture MFT (`CF6b-3`).
    - `codec_private` (`1..=64 Kio`, non vide) : octets bruts de l'en-tete VOL MPEG-4 Part 2 (Video Object Layer, code de debut `00 00 01 20..2F`), extrait par F.6b.2 depuis `strf` extradata ou depuis le debut de la premiere image cle `00dc`, apres verification de l'absence de QPel et GMC.
  - **Regles cote F.6b.2 (`utsushi-analyze`)** :
    - **Image cle `idx1` verifiee dans le flux** : un chunk marque `AVIIF_KEYFRAME` (`0x10`) dans `idx1` doit etre confirme dans les octets du flux (VOP de type I : code `00 00 01 B6` suivi des 2 bits `vop_coding_type == 00`) ; un faux drapeau `idx1` ne doit jamais servir de point d'entree au demarrage ni apres `Seek` (`CorruptMedia` si aucune vraie image cle n'existe).
    - **Horodatage et chunks vides / N-VOPs** : `pts_us` (`0..=MAX_POSITION_US`) est calcule en microsecondes a partir de l'indice de chunk video `00dc` et du rapport `dwScale / dwRate` de `strh` (`dwScale > 0`, `dwRate > 0`, `pts_us = floor(index * dwScale * 1_000_000 / dwRate)`). Les chunks `00dc` vides (0 octet) font avancer l'indice temporel sans etre emis sur `VideoPacket` (`VideoPacket.data` exige `1..=16 Mio`) ; en revanche, les **paquets N-VOP (ex. 7 octets) sont conserves et emis tels quels** (les filtrer casse la monotonie PTS de `Mpeg4s Decoder MFT`). `dts_us` vaut toujours `None` (AVI sans `ctts`).
    - **Drapeaux `VideoPacket`** : `is_keyframe = true` uniquement sur vraie image cle verifiee ; `discontinuity = true` sur le premier paquet emis apres un `Seek` (declenche `MFT_MESSAGE_COMMAND_FLUSH` cote F.6b.3).
  - **Regles cote F.6b.3 (`utsushi-decode`)** :
    - **Bornes NV12 (codees dans #286)** : `validate_mpeg4s_dimensions` (`crates/utsushi-media/src/mft_mpeg4s.rs:58-66`) et `validate_nv12_upload_layout` (`crates/utsushi-media/src/gpu.rs:34-55`) imposent avant toute allocation et avant `UpdateSubresource` : `width` et `height` pairs dans `2..=MAX_DIMENSION` (`CorruptMedia` si 0 ou impair, `LimitExceeded` si `> MAX_DIMENSION`), `row_pitch >= width`, calcul `checked_mul(row_pitch, height + height / 2)` sans debordement, et `buf_len >= required`. Copie CPU `NV12` -> texture partagee D3D11 limitee exclusivement a `Codec::Mpeg4Part2`.
    - **Reanalyse du VOL et VOL repete en cours de flux** : le decodeur doit reanalyser le VOL de `StreamInit.codec_private` (dimensions coherentes avec `width`/`height`, absence de QPel/GMC) ; dans les `VideoPacket` suivants, un en-tete VOL repete strictement identique a celui de `StreamInit` est accepte, tandis qu'un VOL different (changement de dimensions/profil ou activation QPel/GMC) est refuse (`UnsupportedProfile` / `CorruptMedia`). *Etat sur main : l'analyseur partage `utsushi_ipc::mpeg4` (`find_and_parse_vol`, `validate_packet_vols`) est utilise par `crates/utsushi-analyze/src/demux/avi.rs:113,209`, `crates/utsushi-media/src/annexb.rs:409-442` et `crates/utsushi-media/src/mft_mpeg4s.rs:623` ; la reanalyse du VOL et le refus des VOL repetes differents sont en place.*
    - **Conversion horodatage** : `pts_us` est converti en unites 100 ns (`pts_us.saturating_mul(10)`) lors de `SetSampleTime` (`crates/utsushi-media/src/mft_mpeg4s.rs`).
  - **Emplacement de l'analyseur VOL et partage (eviter deux analyseurs)** :
    - L'analyseur VOL unique est place dans `crates/utsushi-ipc/src/mpeg4.rs` ; `parse_mpeg4_vol` dans `crates/utsushi-media/src/annexb.rs:409-425` n'est plus qu'un adaptateur prive qui appelle `find_and_parse_vol`.
    - **Placement retenu** : placer l'analyseur VOL unique dans **`crates/utsushi-ipc/src/mpeg4.rs`** (0 `unsafe`, sur le modele exact de `crates/utsushi-ipc/src/h264.rs` et `crates/utsushi-ipc/src/hevc.rs`), deja importe a la fois par `utsushi-analyze` (F.6b.2), `utsushi-media` (F.6b.3) et `utsushi-fuzz`.
  - **Erreurs typees (`ErrorCode`)** : `LimitExceeded` / `UnsupportedProfile` (dimensions `> MAX_DIMENSION`, QPel/GMC ou changement de VOL), `DecoderFailed` / `UnsupportedFormat` (`System32\mp4sdecd.dll` absente ou MFT hors liste blanche), `CorruptMedia` (paquet, VOL, dimensions nulles/impaires ou faux keyframe invalide).
- **Decoupage en petits lots** :
  1. **F.6b.1 - Audio MP3 en AVI** : parser `WAVEFORMATEX` (`wFormatTag = 0x0055`) dans `crates/utsushi-analyze/src/avi.rs` + demultiplexeur AVI audio borne (`01wb`, `idx1`, `dwScale`/`dwRate` pour CBR/ABR/VBR) alimentant le decodeur MP3 Symphonia existant dans `utsushi-audio` + tests unitaires et corpus corrompu.
  2. **F.6b.2 - Demultiplexeur video AVI borne dans `utsushi-analyze`** : extraction des paquets `00dc` (N-VOPs conserves) et `idx1` (keyframes), pre-validation VOL header (dimensions `<= MAX_DIMENSION`, rejet QPel/GMC, rejet `DIV3`/`MP43`), branchement sur le canal de paquets v2 (F.6b, `crates/utsushi-ipc/src/packet.rs:21`) + cible de fuzzing `demux_avi`.
  3. **F.6b.3 - Adaptateur `Mpeg4s Decoder MFT` liste blanche dans `utsushi-decode`** : chargement direct `System32\mp4sdecd.dll` (`CLSID {5686A0D9-FE39-409F-9DFF-3FDBC849F9F5}`), entree `MP4V`, gestion `FLUSH`/`DRAIN`, upload CPU `NV12` -> texture partagee D3D11, tests de confinement AppContainer et de non-fuite au seek (>= 10 cycles).
  4. **F.6b.4 - Integration moteur/UI, `MODELE-MENACE.md` et recette** : autoriser `XVID`/`DIVX`/`DX50`/`MP4V`/`FMP4` dans le chemin AVI dedie (en gardant `DIV3`/`MP43` refuses), mettre a jour `docs/MODELE-MENACE.md`, traduire les messages (FR/EN) et valider la recette bout en bout sur `ZZ-TEST-xvid-packed-mp3.avi` (video + audio MP3 ABR/VBR + seek).

### Lot dédié hors v1 : Modules externes (FLV, DTS, TrueHD)

- **Statut** : hors v1 (D-F5 et révision D-F1 du 2026-12-14 ; DivX/Xvid en AVI sort de ce lot pour passer en **F.6b** via `Mpeg4s Decoder MFT` après le spike du 2026-12-21). Tout chargement de module externe ou nouvelle dépendance pour **FLV**, **DTS** et **TrueHD** fera l'objet de son propre lot dédié après stabilisation de la v1 (validation de dépendance, confinement sans droit disque/réseau, vérification d'intégrité, révision de `docs/MODELE-MENACE.md`, jamais téléchargé automatiquement par Utsushi, #15).

---

## 4. Sécurité et vie privée (RGPD)

### 4.1 Sécurité par conception

#### Placement des parseurs, canal inter-processus et prérequis D10

- **Où tourne chaque parseur (à trancher explicitement avant F.2)** :
  - **Sonde d'en-têtes (F.1)** : dans **`utsushi-analyze`** (poignée en lecture seule C14, résultat `Probe` <= 16 Kio sur l'IPC existant).
  - **Démultiplexage continu (paquets vidéo/audio pour la lecture)** :
    - *Voie 1 (conforme #16 `docs/CADRAGE.md:71`)* : les parseurs/démultiplexeurs Rust tournent dans **`utsushi-analyze`**. Le protocole IPC de contrôle existant **ne peut pas transporter les paquets média** : il borne toute trame hors `Probe` à `MAX_CONTROL_FRAME_LEN` = **256 octets** (`docs/IPC.md:11`) et passe par le principal. Cette voie exige donc de **définir un canal de données dédié `utsushi-analyze` -> `utsushi-decode`** (tampon circulaire en mémoire partagée borné ou tube de paquets dédié, à spécifier et versionner avant F.2).
    - *Voie 2 (alternative)* : le démultiplexeur (Rust ou MF) tourne dans **`utsushi-decode`** (comme `IMFSourceReader` pour MP4 aujourd'hui), ce qui évite un canal inter-fils mais déroge à la répartition stricte de #16 et nécessite une validation explicite.
  - **Décodeurs (MFT vidéo/audio, `oxideav-ac3`, Symphonia audio, éventuel Opus/`rav1d`)** : dans **`utsushi-decode`**.
- **Confinement D10 obligatoire avant exposition** : le confinement **AppContainer (D10, `docs/LOT-2.md:48`)** est requis avant d'exposer les nouveaux parseurs et décodeurs (F.2+) à des formats non fiables, sous le seuil de performance fixé par D10.
- **Tests de sécurité exigés** :
  - tests automatisés prouvant le **refus d'accès disque par chemin** et le **refus d'ouverture de socket réseau** dans les processus confinés (`utsushi-analyze` et `utsushi-decode`) ;
  - tests automatisés vérifiant l'application de la **liste blanche des MFT** (menace 6 : refus d'une MFT tierce ou non listée).

#### Budgets chiffrés, résilience et fuzzing

- **Budgets chiffrés (plafonds initiaux, à contrôler par tests)** :
  - **CPU / temps** : sonde <= 100 ms ; garde-fou `NoFrame` du principal (20 s sans image, 2 s pour une fence, `docs/DECODAGE.md:47`) ;
  - **RAM** : <= 16 Mio par sonde (`utsushi-analyze`), <= 32 Mio par file/tampon de paquets ;
  - **Index et structures** : profondeur d'imbrication <= 32 niveaux (EBML/ISO BMFF), index (cues/stbl) <= 8 Mio ou <= 100 000 entrées, pistes <= 64, chapitres <= 128 (`docs/IPC.md`) ;
  - **Paquets et files d'attente** : paquet vidéo <= 16 Mio, paquet audio <= 1 Mio ; files d'attente bornées (<= 64 paquets vidéo, <= 128 paquets audio) avec contre-pression, sans allocation illimitée.
- **Annulation et redémarrage** : tests dédiés couvrant l'annulation en cours de sonde ou de lecture (fermeture du tube, dépassement de délai) et le redémarrage propre du processus fils après crash ou arrêt forcé, sans fuite de poignée.
- **Séparation corpus de régression / fuzzing** :
  1. **Corpus de régression** (exécuté en CI à chaque PR, déterministe, >= 50 cas synthétiques mutés par conteneur, sur le modèle de `corpus.rs`) ;
  2. **Campagnes de fuzzing (`cargo-fuzz`)** sur trois cibles séparées : (a) **parseurs / démultiplexeurs** (EBML, ISO BMFF, OGG, FLAC, MP3, TS, et `oxideav-ac3`), (b) **adaptateur MFT** (conversion Annex B, paramètres codec, paquets tronqués/désordonnés, flush/drain), (c) **messages IPC** (`utsushi-ipc`) ;
  3. **Invariants vérifiables** : 0 panique, 0 dépassement des budgets CPU/RAM/index/paquets/files, erreur typée ou arrêt propre du fils, 0 fuite de poignée, principal réactif.

| Frontière / composant | Qui appelle | Données reçues | Si détourné / mesure |
|---|---|---|---|
| **Sonde et parseurs (`utsushi-analyze`)** | Principal (poignée lecture seule, C14) | Octets bruts des conteneurs (EBML/MKV, ISO BMFF, OGG, FLAC, MP3, AVI, TS) | Processus confiné sans aucun droit (**AppContainer D10 requis avant F.2+** ; tests de refus disque/réseau). Budgets chiffrés ci-dessus, pièces jointes ignorées. Tout champ renvoyé est revalidé par le principal (`Message::validate`, `docs/IPC.md:67`). |
| **Canal analyse -> décodage (si démux dans `utsushi-analyze`)** | `utsushi-analyze` vers `utsushi-decode` | Paquets élémentaires bornés (vidéo <= 16 Mio, audio <= 1 Mio) | Canal de données dédié distinct du tube de contrôle IPC (qui plafonne à 256 octets hors `Probe`, `docs/IPC.md:11`). Files bornées avec contre-pression et revalidation côté `utsushi-decode`. |
| **Décodeurs vidéo et audio (`utsushi-decode`)** | Principal (poignée lecture seule) ou canal analyse -> décodage | Flux élémentaires ou conteneurs pour MFT système, `oxideav-ac3`, Symphonia audio, éventuel `rav1d` | Processus confiné (**AppContainer D10**, `SetDefaultDllDirectories` C17), tests de refus disque/réseau et **liste blanche explicite des MFT** testée (menace 6 : aucun codec tiers inconnu). Aucun texte brut ni chemin ne sort du processus. |
| **Métadonnées (tags audio/vidéo)** | Fichiers média non fiables | Titres, artistes, albums, noms de pistes, pochettes | **Tags bornés et assainis en mémoire seulement** (`Title::sanitized`, `docs/IPC.md:50`), refusés si invalides côté principal, affichés uniquement en texte brut (Slint), jamais journalisés. **Pochettes ignorées** ; **D16 maintenue pour SMTC** (aucune publication). |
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

## 5. Points tranchés par l'utilisateur

Les 7 points ci-dessous ont été tranchés par l'utilisateur le 2026-12-13 (« ok pour tout » : les 7 options conseillées sont retenues telles quelles).

1. **Périmètre de la première version (v1) sur les formats**
   - *Option A (historique, 2026-12-13)* : F.1 + F.2 (MKV et MOV H.264/HEVC) + F.3 (articulation lot son D9/D20 : démarrage sur MP4 et fichiers audio seuls, playlists, seuils de performance et validation de chaque bibliothèque une par une ; FLAC, WAV, Vorbis, MP3, AAC stéréo via OS, AC-3/E-AC-3 conditionnels) + F.4 matériel (WebM, VP9/AV1/VP8) + F.5 (Opus RFC 7845, AAC 5.1/HE-AAC jusqu'à 6 ch max, ALAC) ; reporter **F.6** (AVI, TS/M2TS, FLV, MPEG-2) et le lot dédié aux modules externes (DTS, TrueHD) après la v1.
   - *Option B (retenue en révision, 2026-12-14)* : inclure **F.6 en v1**, juste après MKV et MOV (F.2d), pour **AVI, MPEG-TS / M2TS, ASF / WMV / WMA et MPEG-2** décodés par Windows (Media Foundation) **sans nouvelle dépendance** ; laisser **DivX/Xvid (MPEG-4 Part 2), FLV, DTS et TrueHD** à part dans le lot dédié aux modules externes (plus tard, dépendance à valider).
   - **Historique (2026-12-13, D-F1 initiale)** : Option A retenue au premier cadrage (F.6 reporté hors v1).
   - **Révisé le 2026-12-14 (D-F1 révisée, « oui » de l'utilisateur) : Option B retenue.** Raison : « ouvrir le maximum de formats » dès la v1 en s'appuyant sur Media Foundation sous Windows 11, sans nouvelle dépendance ni exposition aux modules externes.

2. **Démultiplexage MKV et MOV pour la vidéo (F.2) et placement des parseurs**
   - *Option A* : démultiplexeur **Rust** (Symphonia ou crate EBML dédiée) qui extrait les paquets vidéo et alimente directement les décodeurs MFT Media Foundation (conforme à `CADRAGE.md:46` et à la séparation 3 processus ; exige de définir le canal analyse -> décodage si le démux reste dans `utsushi-analyze`, car l'IPC de contrôle plafonne à 256 octets, `docs/IPC.md:11`). Le Source Reader actuel (`crates/utsushi-media/src/source.rs:127`) ne prouve pas l'alimentation directe d'une MFT : un **micro-spike court** doit valider : formatage **Annex B**, transmission des **paramètres codec** (SPS/PPS/VPS), **ordre de décodage (DTS) et PTS**, **seek avec purge**, **fin de flux (drain/EOS)** et **sortie en texture GPU D3D11 (D2)**.
   - *Option B* : confier le démultiplexage MKV/MOV à **Media Foundation** dans `utsushi-decode` (évite un canal inter-fils mais déroge à #16, élargit la surface C++ système et ne prépare pas macOS/Linux ; la prise en charge MF reste **à valider par conteneur et par version de Windows**).
   - **Conseil : Option A** (avec micro-spike de validation complet en entrée de F.2 et définition du canal analyse -> décodage ; repli documenté sur B seulement après validation par conteneur et par version de Windows si le micro-spike échoue ou dépasse le seuil de performance).
   - **Tranché le 2026-12-13 (D-F2) : option conseillée retenue** (Option A).

3. **Décodage vidéo AV1, VP9 et VP8 (F.4, avec WebM)**
   - *Option A* : **matériel système uniquement** via Media Foundation et les extensions Windows installées par l'utilisateur (textures GPU partagées sans retour CPU, D2, copie GPU via `CopySubresourceRegion`, `crates/utsushi-media/src/gpu.rs:220`, zéro dépendance C/ASM ; prouver l'accélération matérielle effective sur les profils et GPU visés ; confirmer avec l'utilisateur que #33 « avant tout AV1 », `docs/CADRAGE.md:87`, ne bloque que `rav1d` logiciel).
   - *Option B* : matériel système + repli logiciel isolé `rav1d` pour AV1 sur les anciens GPU (exige de trancher #33 sur AGPL/ASM et d'ouvrir une exception à D2 avec transport mémoire partagée).
   - **Conseil : Option A d'abord.** Garder l'option B pour plus tard uniquement si un besoin concret apparaît sur des postes sans décodage matériel AV1/VP9.
   - **Tranché le 2026-12-13 (D-F3) : option conseillée retenue** (Option A).

4. **Comblement des NO-GO du spike S1 : AAC 5.1 / HE-AAC et Opus (F.5)**
   - *Option A* : **AAC 5.1 (6 canaux max) et HE-AAC via Media Foundation** dans `utsushi-decode` (respecte #15 sans brevets portés par Utsushi ; retirer toute promesse 7.1 car le décodeur AAC Microsoft plafonne à 6 canaux ; tester le masque de sortie et chaque canal avant downmix) ; **Opus via un micro-spike Rust pur** (sans C) contre MF, en validant 5.1 multistream, ordre des canaux, délai initial, pré-roll au seek et fin de flux (RFC 7845).
   - *Option B* : laisser AAC > 2 canaux et Opus hors v1 tant que Symphonia ne les couvre pas tous les deux.
   - **Conseil : Option A.** L'AAC 5.1 et l'Opus (WebM, MKV, audio seul) sont très répandus ; l'option A reste fidèle à #15 et à l'architecture hybride.
   - **Tranché le 2026-12-13 (D-F4) : option conseillée retenue** (Option A).

5. **Codecs propriétaires ou hérités absents de l'OS (DivX/Xvid, FLV, DTS, TrueHD) et mécanisme de module optionnel**
   - *Option A* : **refus propre avec message clair** en v1 ; le chargement de modules externes fera l'objet de **son propre lot dédié** (confinement, intégrité, révision `MODELE-MENACE.md`) après stabilisation du cœur.
   - *Option B* : concevoir dès maintenant un protocole de module externe isolé fourni par l'utilisateur (#15).
   - **Conseil : Option A.** Un mécanisme de plugin/module externe crée une frontière de sécurité majeure (confinement, intégrité, maintenance) qui exige son propre lot dédié et ne doit pas retarder MKV et le lot son.
   - **Tranché le 2026-12-13 (D-F5) : option conseillée retenue** (Option A).

6. **Comportement quand une extension Windows manque (HEVC, AV1, VP9, MPEG-2)**
   - *Option A* : distinguer **extension absente confirmée** (message explicite traduit FR/EN nommant l'extension et la marche à suivre manuelle, sans lien réseau ni téléchargement automatique, C18 et #15), **profil ou GPU incompatible**, et **échec MFT** ; noter qu'un refus simulé ne prouve pas l'absence réelle de l'extension.
   - *Option B* : proposer un bouton ouvrant le Microsoft Store (hors C18 strict, même déclenché par l'utilisateur).
   - **Conseil : Option A.** Simple, transparent, diagnostic exact et 100 % conforme à la garantie « zéro réseau ».
   - **Tranché le 2026-12-13 (D-F6) : option conseillée retenue** (Option A).

7. **Métadonnées audio (tags titre / artiste / album et pochettes)**
   - *Option A* : **tags bornés et assainis en mémoire seulement** (`Title::sanitized`, `docs/IPC.md:50`), **pochettes ignorées**, **D16 maintenue pour SMTC** (aucune publication aux contrôles système ; la question SMTC reste au lot son).
   - *Option B* : décoder aussi les pochettes embarquées (exige un décodeur d'images sûr isolé dans `utsushi-analyze` et des bornes de taille).
   - **Conseil : Option A.** Évite d'ouvrir immédiatement une surface d'attaque d'analyseurs d'images (JPEG/PNG) et préserve D16 avant le cadrage complet du lot son.
   - **Tranché le 2026-12-13 (D-F7) : option conseillée retenue** (Option A).

---

## Non vérifié

- **Extraction de paquets vidéo par Symphonia 0.6.1** (`isomp4` / `mkv`) : non vérifiée (le micro-spike F.2, PR #112, a validé la chaîne démultiplexeur Rust maison -> Annex B -> MFT Media Foundation D3D11 GPU NV12 sans retour CPU pour MKV et MOV en H.264 et HEVC, mais Symphonia vidéo n'a pas été testé).
- **Non vérifié à l'issue du micro-spike F.2 (à couvrir dans F.2a à F.2d)** : exécution sous confinement AppContainer (D10) et surcoût du canal inter-processus `utsushi-analyze` -> `utsushi-decode` ; recréation de la MFT HEVC sur >= 10 cycles de seek avec tolérance 0 poignée ; refus propre des MOV fragmentés (`moof`), `edts` complexes, `ContentEncodings` (`zlib`/chiffrement) et lacing vidéo MKV.
- **Repli Media Foundation pour MKV et MOV** : prise en charge et comportement non vérifiés par conteneur et par version de Windows.
- **Décodage matériel effectif VP9, AV1 et décodage AAC 5.1 / HE-AAC (<= 6 ch) via Media Foundation** dans `utsushi-decode` (masque de canaux, vérification par canal avant downmix, profils et GPU cibles non mesurés dans le dépôt ; seul H.264 et HEVC ont été mesurés au lot 1).
- **Détection d'absence réelle d'extension système (HEVC, AV1, VP9, MPEG-2)** sur un poste effectivement dépourvu de l'extension (un refus simulé ne prouve que le parcours d'erreur).
- **Sortie GPU D3D11 / DXVA (`IMFDXGIBuffer`, D2) pour WMV9/VC-1, WMV7/WMV8 et MPEG-2 sous Windows 11** via `IMFSourceReader` : non encore mesurée dans Utsushi (à vérifier sur matériel réel lors de l'implémentation de F.6 ; conformément à la décision utilisateur du 2026-12-14, tout flux sans sortie GPU `IMFDXGIBuffer`, notamment WMV7/WMV8, est refusé proprement avec `UnsupportedProfile`, cf. CF6-7).
- **Statut exact d'Opus dans Symphonia** (absent de 0.6.1 selon S1 ; présent mais non évalué sur `master` selon `docs/CADRAGE.md:227`) et conformité RFC 7845 (5.1 multistream, ordre des canaux, délai initial, pré-roll au seek, fin de flux) des crates Rust pures alternatives.
- **Statut juridique des brevets** (notamment AC-3, E-AC-3, MPEG-2, MPEG-4 Part 2, et toute utilisation hors OS d'AAC) : aucun avis juridique n'a été rendu (`docs/CADRAGE.md:69,243`).
- **Cause de l'écart de 22 dB d'`oxideav-ac3`** sur du bruit rose et de la voix (`spikes/s1-audio/RAPPORT.md:22,75`) et sa robustesse face au fuzzing (`RAPPORT.md:67`).
- **Maturité, performances et comptage exact de l'ASM de `rav1d`** et portée exacte de #33 « avant tout AV1 » (`docs/CADRAGE.md:87,240,245`).
- **Comportement sur macOS (VideoToolbox) et Linux (VA-API)** : hors périmètre immédiat (Windows d'abord, #14).
- **AVI OpenDML multi-segments (`RIFF AVI ` + `RIFF AVIX`, `indx` + `ix##`)** : pris en charge dans la sonde AVI (`utsushi-analyze/src/avi.rs`, sonde Option A bornee a `MAX_BYTES_READ = 64 Kio`), le démultiplexeur vidéo (`utsushi-analyze/src/demux/avi/container.rs`) et le lecteur audio MP3 (`utsushi-audio/src/avi.rs`, une seule table active en mémoire pour la piste choisie ; changement de piste = nouvelle ouverture relisant l'index de la nouvelle piste, au plus 2 tables pouvant coexister pendant la bascule) via `utsushi-riff` (`parse_riff_segments_budgeted`, `probe_opendml_index_budgeted`, `parse_opendml_index_with_budget`, `verify_movi_tails_budgeted`, `index_covers_strh_length`). Budget strict de `500 000` entrées par lecteur sur la piste choisie (duree maximale ~3 h 20 en MP3 48 kHz a une trame par bloc, ~5 h 33 en video 25 i/s ; refus explicite au-dela). En multi-segment, tout `RIFF AVIX` sans `indx` valide, tout segment perdu (debut `RIFF` < 12 octets, `....AVIX` avec `RIFF` abime, `indx` visant au-dela du dernier segment reconnu) ou tout chunk non indexé en fin de segment avant `MAX_TAIL_SCAN_CHUNKS = 8 192` est explicitement refusé (jamais de repli silencieux sur `idx1` ou `movi`) ; si la borne `8 192` est atteinte sans bloc non indexé, l'acceptation n'a lieu que si l'index couvre déjà `strh.dwLength`. Sur un AVI audio seul contenant des entrees vides, la sonde peut accepter un fichier que le lecteur MP3 refuse ensuite avec une erreur claire ; rien n'est coupe en silence. **Limite connue héritée de `main`** : en AVI H.264 mono-segment (`idx1`), un trou au milieu de `idx1` n'est pas détecté (`covers()` dans `container.rs` ne contrôle que la fin de `movi` après la dernière image indexée ; déjà présent sur `origin/main`). Non vérifié : lecture complète en lecture temps réel GPU + WASAPI sur un fichier réel > 4 Gio hors mesure d'ouverture synthétique > 1 Gio et film 3 h synthétique (270 000 images + 2 x 450 000 entrées MP3).

## Son AAC des AVI

- **Formats lus** : AAC-LC brut avec `AudioSpecificConfig` dans `strf` (`0x00FF`, ou `0x1610` charge utile 0) et ADTS (`0x00FF` sans configuration, `0x1600`, `0x1610` charge utile 1). Une trame AAC par chunk ; HE-AAC suit la regle des MP4 (non eprouve sur AVI).
- **Refus (image lue, son signale illisible)** : configuration absente, tronquee ou contraire a `WAVEFORMATEX`, PCE, trames de 960, ADIF, LATM, plusieurs trames ADTS dans un chunk.
- **Bornes (entrees hostiles)** : suite de `WAVEFORMATEX` de 256 octets au plus, configuration de 64 octets, chunk de 8 Kio, 500 000 chunks par piste (environ 2 h 57 a 48 kHz ; au-dela le son est refuse). Un chunk abime au milieu de la piste arrete le son avec un message.
- **Repli entre pistes** : une piste AAC dont la configuration de `strf` est illisible (canaux, HE-AAC multicanal, cadence) est écartée dès les en-têtes et la piste lisible suivante est jouée. **Limite** : en ADTS sans configuration, cela n'est connu qu'au premier chunk ; la piste choisie est alors refusée, sans repli.
- **Synchronisation** : le rang du chunk non vide donne l'horodatage (1 024 echantillons par trame), comme ffmpeg ; l'amorcage de l'encodeur (environ 21 ms a 48 kHz) n'est pas retire, l'AVI ne le declarant pas. La cadence du conteneur doit valoir 1 024 echantillons par chunk (`dwRate * 1024 = frequence * dwScale`), sinon le son est refuse.
- **Limite : trou dans le son** : les chunks vides sont ignores et ne comptent pas comme du temps (ceux du debut viennent du bourrage lie aux images B). Apres une coupure dans le son, la suite arrive donc en avance d'autant (mesure avec ffmpeg 9.1 : coupure de 2 s a 4 s, 385 chunks dont 103 vides, son d'apres environ 2 s trop tot). ffmpeg fait de meme ; hors de ce lot.
