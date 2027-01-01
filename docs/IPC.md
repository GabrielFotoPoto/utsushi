# Protocole IPC d'Utsushi (version 10)

Contrat entre le processus principal et ses trois fils (analyse, décodage, audio). Code : `crates/utsushi-ipc` (sous-lot 1.2 du [lot 1](LOT-1.md), issue #41 ; version 2 : sous-lot 2.1 du [lot 2](LOT-2.md), issue #63 ; version 3 : sous-lot F.1 de [LOT-FORMATS.md](LOT-FORMATS.md) ; version 4 : sous-lot S.1 de [LOT-SON.md](LOT-SON.md)). Le contrat ne connaît ni tube, ni processus, ni GPU : il définit des messages, leurs bornes et la séquence permise. Il est écrit à la main, sans dépendance (D4), et chaque fils est considéré comme **compromettable** ([modèle de menace](MODELE-MENACE.md), menaces 2, 3, 8 et 13).

## Trame

```
[longueur u32][étiquette u8][charge]      entiers petit-boutiens
```

La longueur compte l'étiquette et la charge, pas son propre préfixe. Elle est contrôlée **avant** de lire la charge : nulle ou supérieure à `MAX_FRAME_LEN` (16 Kio), la trame est refusée sans lire plus. Seuls la **sonde**, les lots de cues `SubtitleCues` et les morceaux d'image `SubtitleImageData` peuvent dépasser `MAX_CONTROL_FRAME_LEN` (256 octets) : pour tout autre message, une trame plus longue est refusée dès que son étiquette est lue, avant la charge. Une trame de 256 octets au plus est lue dans un tampon fixe ; la seule allocation qui dépend du message est celle d'une sonde longue, après vérification de l'étiquette et de la borne de 16 Kio. Chaque type a une charge de forme fixe (sauf `PoolInit` et `Probe`, dont les nombres et les longueurs sont bornés avant d'être lus) ; des octets en trop ou manquants sont une erreur.

## Messages

| Étiquette | Message | Sens | Charge (après l'étiquette) | Trame |
|---|---|---|---|---|
| 1 | `Hello { role }` | les deux | marqueur `UTSU` (4), version u16, rôle u8 (1 principal, 2 analyse, 3 décodage, 4 audio) | 12 |
| 2 | `Open { epoch, file_handle, start_us }` | principal vers fils, **une seule fois** | u32, u64, i64 | 25 |
| 3 | `Probe(ProbeInfo)` | analyse vers principal | voir « Sonde » | 17 à 13 920 |
| 4 | `PoolInit(PoolInit)` | décodage vers principal | époque u32, LUID u64, largeur u32, hauteur u32, matrice u8, plage u8 (0 ou 1), **format de pixel u8, SAR (u16, u16), rotation u8**, nombre n u8, n poignées u64, fence u64, longueur du nom u8, nom | 52 à 235 |
| 5 | `FrameReady { epoch, slot, fence_val, pts_us }` | décodage vers principal | u32, u32, u64, i64 | 29 |
| 6 | `FrameRelease { epoch, slot, fence_val }` | principal vers décodage | u32, u32, u64 | 21 |
| 7 | `Eos { epoch }` | décodage ou audio vers principal | u32 | 9 |
| 8 | `Error { code }` | fils vers principal | code u8 | 6 |
| 9 | **`Seek { epoch, mode, target_us }`** | principal vers décodage ou audio | u32, mode u8 (1 précis, 2 image clé), i64 | 18 |
| 10 | `Step { epoch }` (2.9) | principal vers décodage | u32 | 9 |
| 11 | `Rate { epoch, rate_permille }` (réservé, 2.14) | principal vers décodage | u32, u16 (250 à 4000 ; 1000 = vitesse normale) | 11 |
| 12 | `Stats { epoch }` (2.16) | principal vers décodage ou audio | u32 | 9 |
| 13 | `StatsReply { epoch, video_bitrate_bps, audio_bitrate_bps }` (2.16, S.1) | décodage ou audio vers principal | u32, u32, u32 (0 = débit inconnu, C75) | 17 |
| 14 | `AudioRingInit(AudioRingInit)` (S.1) | audio vers principal | époque u32, poignée u64, capacité u32, fréquence u32, canaux u8, longueur du nom u8, nom | 28 à 91 |
| 15 | `SelectAudioTrack { epoch, track_id }` (S.1, P.2b) | principal vers audio | u32, u32 (identifiant de piste du conteneur, jamais 0) | 13 |
| 16 | `AudioBlockReady { epoch, offset_bytes, frames, pts_us }` (S.1) | audio vers principal | u32, u32, u32, i64 | 25 |
| 17 | `AudioBlockRelease { epoch, offset_bytes, frames }` (S.1) | principal vers audio | u32, u32, u32 | 17 |
| 18 | `OpenAudio { epoch, file_handle, start_us, track_id }` (P.2b) | principal vers audio, à la place de `Open` | u32, u64, i64, u32 (piste du conteneur, jamais 0) | 29 |
| 19 | `AudioTrackReply { epoch, track_id, code, sample_rate, channels }` (P.2b) | audio vers principal | u32, u32, u8 (0 = bascule faite, sinon code d'erreur), u32, u8 (format de la nouvelle piste, 0 si refus) | 19 |
| 20 | `SubtitleCues { last, cues }` (T.2a, v7) | analyse de sous-titres vers principal | voir « Cues de sous-titres » | 8 à 16 384 |
| 21 | `OpenSubtitles { epoch, file_handle, aux_handle, track_id, format_hint }` (ST.0, v8) | principal vers sous-titres, à la place de `Open` | u32, u64, u64 (poignée auxiliaire en lecture seule, 0 = aucune), u32 (piste du conteneur, 0 = fichier externe), codec u8 (indice : `Unknown` ou un codec de sous-titres) | 30 |
| 22 | `SubtitleWindow { epoch, from_ms, to_ms }` (ST.0, v8) | principal vers sous-titres | u32, i64, i64 | 25 |
| 23 | `SubtitleImage(SubtitleImageHeader)` (ST.0, v8) | sous-titres vers principal | voir « Sous-titres en images » | 43 |
| 24 | `SubtitleImageData { epoch, index, bytes }` (ST.0, v8) | sous-titres vers principal | u32, u16 (numéro du morceau), octets (le reste de la trame, 1 à 15 360) | 12 à 15 371 |
| 25 | `SubtitleWindowDone { epoch, from_ms }` (ST.0, v8) | sous-titres vers principal | u32, i64 | 17 |

Écarts avec le protocole de S2 (`spikes/s2-gpu/src/ipc.rs`) : `epoch` ajouté à `FrameReady` (29 octets au lieu de 25), `FrameRelease` et `Eos` (menace 13) ; `Eos` ne porte plus les compteurs de mesure de S2 (poignées, VRAM) ; étiquettes renumérotées (le format change de toute façon, il est maintenant versionné).

**Aucun chemin** (C14) : `Open` porte la valeur numérique d'une poignée déjà dupliquée dans le fils (1.2a : `DuplicateHandle` après le lancement). Les seuls textes du contrat sont le nom du décodeur, de 1 à 64 octets parmi lettres ASCII, chiffres, espace et `. _ - ( ) +` (ni `\`, ni `/`, ni `:`), et les **titres de pistes et de chapitres** de la sonde (voir plus bas). `Error` ne porte qu'un code (`OpenFailed`, `UnsupportedFormat`, `CorruptMedia`, `GpuMismatch`, `GpuSharingUnsupported`, `LimitExceeded`, `Internal`, `NotSupported`, `SystemExtensionMissing`, `UnsupportedProfile`, `DecoderFailed`, `UnsupportedAudioAc3`, `UnsupportedAudio`, `UnsupportedBitDepth`, `UnsupportedChroma`, `UnsupportedSubtitle`, `SubtitleTooLarge`, `SubtitleEventLimit`, `SubtitleTagLimit`, `SubtitleElementLimit`) : le texte lisible est choisi par le principal.

### Sonde (`Probe`)

```
conteneur u8 (0 inconnu, 1 MP4, 2 MOV, 3 MKV, 4 WebM, 5 OGG, 6 WAV, 7 FLAC, 8 MP3, 9 AVI, 10 MPEG-TS)
durée ms u64
vidéo u8 : 0 = aucune piste vidéo (audio seul), 1 = suivi de
    largeur u32, hauteur u32, codec u8, format de pixel u8, SAR (u16 u16), rotation u8
nombre de pistes u8, puis par piste : nature u8, langue (3 octets), longueur u8, titre, codec u8, canaux u8,
    fréquence u32, défaut u8, **forcée u8, SDH u8** (v7 : 0 ou 1, toute autre valeur est refusée)
nombre de chapitres u8, puis par chapitre : début ms u64, longueur u8, titre
```

- **Pas de vidéo** : `video` absent. Un fichier **audio seul** est une sonde valide du contrat (préparation du futur lot son) ; le lecteur actuel la refuse avec `Unsupported` (`map::check_probe`) tant que le son n'est pas lu.
- **Format de pixel** : `Unknown` (0) quand la sonde ne le sait pas (pour le H.264, elle lit le SPS de `avcC` : plus de 8 bits donne `P010`, refusé par `map::check_probe` en `UnsupportedBitDepth`, et un 4:2:2 ou 4:4:4 en 8 bits échoue avec le code `UnsupportedChroma` ; le 8 bits en 4:2:0 reste `Unknown`), `Nv12` (1), `P010` (2). Le décodeur annonce toujours le format réel dans `PoolInit` (jamais `Unknown`). Le principal compare ce format à la sonde avant d'importer quoi que ce soit (`map::check_pool`, #215) : `P010` si et seulement si la sonde a dit `P010`, sinon `Unsupported`. Un HEVC sur 10 bits donne toujours `P010` : sans `hvcC`, la sonde dit `Unknown`, mais le démultiplexeur refuse le fichier. **Dimensions** : en MP4 et en AVI, le pool suit le vrai flux, et un fichier qui déclare moins se lit en entier. En MKV et en MOV sous Windows, le pool suit le conteneur et une image plus grande serait rognée : le fils de décodage la refuse avant la première image (`UnsupportedFormat`), et `check_pool` refuse un pool plus grand que la sonde, à l'alignement de décodage près (blocs de 64, `fits_declared_size`). Un pool plus petit passe toujours : c'est ce que donne un recadrage valide.
- **SAR** : deux entiers 16 bits non nuls, rapport entre 1/16 et 16 ; 0:0 sur le fil veut dire « inconnu » (`None`). Un seul des deux nul, ou un rapport hors bornes, est une trame invalide. Un producteur qui lit un SAR douteux dans un fichier l'ignore (`Sar::from_ratio`) au lieu de le transmettre.
- **Rotation** : `Deg0` (0), `Deg90` (1), `Deg180` (2), `Deg270` (3), dans le sens horaire. Portée par le contrat, **pas appliquée à l'affichage** (lot 3, #74).
- **Pistes** : nature (`Video` 1, `Audio` 2, `Subtitle` 3, `Other` 4), langue ISO 639-2 en trois lettres minuscules ou trois zéros (inconnue), titre.
- **Drapeaux de piste** (v7) : `forced` (sous-titres forcés) et `hearing_impaired` (SDH) sont de l'information et n'activent rien par elles-mêmes. Elles servent, avec la langue, à retrouver au fichier suivant le type de piste retenu, qui peut alors s'afficher d'office ; une piste dont le titre dit « forced » ou « forcé » (sans « non » ou « not » devant) compte aussi comme forcée pour ce choix. La sonde MKV les lit dans `FlagForced` (0x55AA) et `FlagHearingImpaired` (0x55AB) ; un élément vide, de valeur autre que 0 et 1 ou répété vaut faux sans refuser le fichier. MP4 : non lus (pas de drapeau équivalent vérifié).
- **Chapitres** : début en millisecondes (de 0 à 7 jours), dans l'ordre croissant, titre.
- **Titres** (`Title`) : UTF-8, 64 octets au plus, **sans caractère de contrôle** (C0, C1), **sans séparateur de ligne ou de paragraphe** (U+2028, U+2029), **sans caractère invisible ni de direction** (U+061C, U+200B à U+200F, U+202A à U+202E, U+2060 à U+2064, U+2066 à U+2069, U+FEFF ; interdire le liant U+200D coupe les emojis composés en leurs éléments, c'est voulu). Règle du principal : **refus** (`InvalidField("title")`, le fils est arrêté), aucune correction. Règle du producteur (le processus d'analyse) : **assainissement** (`Title::sanitized`) : retrait des caractères interdits puis coupe à 64 octets sur une frontière de caractère. Un `Title` ne peut pas être construit hors règle, et son `Debug` n'écrit que la longueur : le texte d'un fichier n'entre jamais dans un journal. Le texte ne doit être affiché qu'en texte brut, jamais interprété (chemin, format, balise).

### Cues de sous-titres (`SubtitleCues`, v7)

Le processus d'analyse envoie des cues **déjà assainies** par l'analyseur (`utsushi-analyze`, `subtitles::transport::cue_messages`) ; le principal ne leur fait jamais confiance (`subtitle::revalidate_cues`). Un lot tient dans une trame de `MAX_FRAME_LEN` (16 Kio) au plus : pas de canal en bloc, des lots successifs jusqu'à `last`.

```
dernier lot u8 (0 ou 1), nombre de cues u16 (au plus 512), puis par cue :
    début ms i64, fin ms i64, drapeaux u8 (v8 : bits 0 à 3 alignement 0 à 9, 0 = défaut, pavé numérique ; bit 4 cue tronquée ;
    bits 5 à 7 refusés), nombre de lignes u8 (au plus 10), puis par ligne :
        nombre de fragments u8, puis par fragment : style u8 (bit 0 gras, 1 italique, 2 souligné, 3 couleur (v8) ; autres bits refusés),
        couleur RGB sur 3 octets (v8, seulement si le bit 3 est posé, au plus 0xFFFFFF),
        longueur u16 (1 à 2 048), texte UTF-8
```

- **Bornes de forme avant lecture** (`InvalidField` sinon) : au plus 10 lignes, 64 fragments et 2 048 octets de texte par cue, texte UTF-8 non vide par fragment ; une trame de plus de 16 Kio est refusée dès son étiquette (`FrameTooLarge`). Un lot trop gros est refusé à l'encodage, sans rien écrire.
- **Session** (`Peer::Subtitles`) : `Hello`, `Hello`, `Open` ou `OpenSubtitles` avec un indice texte (le fichier de sous-titres, par poignée en lecture seule), puis des lots jusqu'à `last` (`Done`). Plafonds **globaux** de la session, la fermant au-delà (`InvalidField`) : 50 000 cues (`cues`), 2 048 lots (`batches`), 8 Mio de texte (`bytes`), 200 000 fragments (`spans`) ; un lot vide n'est permis que s'il est le dernier (`cues`).  Une cue hors session de sous-titres, ou le principal qui en envoie, est refusé (`OutOfSequence`, `WrongDirection`). Le chien de garde pose **une échéance globale** (le délai de la sonde) à l'`Open`, jamais réarmée par un lot, levée au lot `last`.
- **Revalidation du principal** (`revalider_texte_cue`, `revalidate_cues`) : écarte une cue au minutage négatif, hors bornes (7 jours), de fin non postérieure au début ou de plus d'une heure ; retire les contrôles C0 et C1 (sauf le saut de ligne), U+2028, U+2029, U+200B à U+200D, U+202A à U+202E, U+2060 à U+2064, U+2066 à U+2069 et U+FEFF ; **garde U+200E, U+200F et U+061C** (arabe, hébreu) ; borne à 10 lignes, 64 fragments et 2 048 octets ; écarte une cue sans texte visible ; **trie** par (début, fin) ; **au plus 16 cues actives en même temps** (une de plus à l'instant de son début est écartée) ; reprend les plafonds globaux (50 000 cues, 8 Mio, 200 000 fragments). Un saut de ligne dans un fragment devient une espace avant toute borne. Le texte n'est jamais journalisé (`Debug` n'en écrit que la taille, C29).

### Sous-titres en images (v8, lot ST.0)

`OpenSubtitles` remplace `Open` pour une session de sous-titres : `file_handle` est le fichier (le conteneur ou le `.sub`), `aux_handle` une seconde poignée en lecture seule (le `.idx` d'un VobSub externe, 0 sinon), `track_id` la piste du conteneur (0 pour un fichier externe), `format_hint` l'indice de codec (`Srt`, `Ass`, `WebVtt`, `Tx3g`, `Pgs`, `VobSub`, ou `Unknown`). Les deux poignées sont distinctes et dans les bornes d'une poignée (le fils ne reçoit jamais de chemin). `Open` reste valable pour un fichier externe en texte.

- **Texte** (indice texte ou `Unknown`) : comme `Open` : des lots `SubtitleCues` jusqu'à `last`, avec l'échéance globale de la sonde.
- **Images** (indice `Pgs` ou `VobSub`) : état `SubtitleImages`, un flux de **fenêtres** sans fin jusqu'à la fermeture. Le principal envoie `SubtitleWindow { epoch, from_ms, to_ms }` (de 1 ms à 120 s de large, dans les 7 jours) ; le fils répond par zéro ou plusieurs images puis `SubtitleWindowDone { epoch, from_ms }` (écho du début de la fenêtre, la plus ancienne en attente). **Deux fenêtres au plus en attente** par époque. Une fenêtre d'**époque supérieure** est un saut : les fenêtres et l'image en cours de l'ancienne époque sont abandonnées ; une époque inférieure est refusée (`EpochNotIncreasing`) ; ce qui arrive encore de l'ancienne époque est jeté (`Verdict::Stale`, 64 au plus, `StaleFlood` au-delà) ; une époque jamais demandée est refusée (`EpochFromFuture`).
- **Image** : `SubtitleImage` (époque, début et fin d'affichage en ms, position x y et taille largeur hauteur sur le canevas de référence, taille du canevas, longueur de palette, longueur des données) puis des `SubtitleImageData` numérotés 0, 1, 2... sans trou. Les données sont la **palette RGBA** (`palette_len * 4` octets) puis un indice de palette d'**un octet** par pixel, ligne par ligne (`width * height`) ; `data_len = palette_len * 4 + width * height` exactement. Le principal ne décode rien, il revalide la forme et copie.
- **Plafonds** (`limits`, tout dépassement ferme la session) : image de 4 Mpx au plus et 4 096 pixels de côté, palette de 1 à 256 entrées, canevas de 8 192 pixels de côté au plus et contenant l'image, morceau de 15 Kio au plus, **2 048 images et 32 Mio par fenêtre**, **16 images vivantes** (affichées en même temps ; les débuts d'image ne reculent pas dans une fenêtre, `image_order`, et la fin de la fenêtre vide le compte), image qui doit rencontrer sa fenêtre ; **tout morceau non final est plein** (15 Kio, `image_chunk_size`), donc le nombre de morceaux est borné par la longueur annoncée ; un saut remet à zéro le compte des messages périmés ; `aux_handle` est distinct de `file_handle`. Un morceau hors ordre, en trop, un `SubtitleWindowDone` avec une image incomplète, ou sans fenêtre en attente : `InvalidField` ou `OutOfSequence`, session fermée.
- **Chien de garde** : une échéance **par fenêtre** (2 s, `Timeouts::subtitle_window`, `Failure::SubtitleWindowTimeout`), posée quand la fenêtre devient la première en attente, réarmée à chaque `SubtitleWindowDone`, levée par un saut ou une erreur. Une session image n'attend pas de sonde.
- **Erreurs** : `UnsupportedSubtitle` (16, codec ou variante non lisible), `SubtitleTooLarge` (17, plafond dépassé côté fils), et pour une piste ASS intégrée `SubtitleEventLimit` (18, plus de 50 000 événements) et `SubtitleTagLimit` (19, plus de 1 000 000 de balises), et `SubtitleElementLimit` (20, plus de 32 millions d'éléments à parcourir) ; le fils s'arrête après l'une ou l'autre, comme pour toute erreur.

### Service du fils de sous-titres (lot ST.9)

Le fils livré (`utsushi-analyze-child --subtitles`, confiné, `forbid(unsafe_code)`) sert les deux ouvertures : `Open` (T.2b, SRT) et `OpenSubtitles`. **Le contenu décide du format, jamais l'extension** : signature `PG` d'un `.sup`, `WEBVTT`, première section d'un script ASS/SSA, ou ligne de minutage SRT dans les 4 Kio du début ; un contenu inconnu, ou d'une autre nature que la session (un `.sup` dans une session texte, du texte dans une session image), reçoit `Error(UnsupportedSubtitle)`. Un dépassement de borne reçoit `Error(SubtitleTooLarge)`. Avec l'ancien `Open`, ces deux cas gardent les codes que connaît le principal d'aujourd'hui : `CorruptMedia` et `LimitExceeded`. L'indice `format_hint` ne choisit que la nature de la session (image si `Pgs` ou `VobSub`) ; `VobSub` reçoit `UnsupportedSubtitle` tant que ST.6 n'est pas branché. L'alignement (1 à 9) et la couleur (0xRRGGBB) du fichier sont transmis dans les cues.

- **Texte** : lecture bornée à 8 Mio (au-delà : `SubtitleTooLarge`), analyse, cues par lots jusqu'à `last`, fin du fils. Les plafonds **globaux** du fil (50 000 cues, 2 048 lots, 200 000 fragments, 8 Mio de texte) sont contrôlés avant l'envoi : un dépassement est une erreur typée, jamais une session fermée par le principal.
- **Piste d'un conteneur** (`track_id` non nul) : un lecteur de blocs est branché par la fonction de service (`serve_subtitles_session`) ; ses blocs (minutage du conteneur) passent par les mêmes analyseurs (SRT, WebVTT, ASS avec `CodecPrivate`, tx3g, PGS). Les plafonds valent pour **toute la piste** : octets de texte, nombre de blocs (50 000 cues, 20 000 événements ASS), balises (100 000), et pour le PGS le budget de 32 Mio d'octets vivants du décodeur (pas de vidage en cours de route). Tant que le lecteur MKV (ST.7) et MP4 (ST.8) n'est pas fusionné, le fils livré répond `UnsupportedSubtitle`.
- **Image** (`Pgs`) : le décodage se fait à la **première** fenêtre, donc sous l'échéance de 2 s du chien de garde. Chaque fenêtre `[from_ms, to_ms[` reçoit les images dont l'affichage la rencontre, par début croissant, avec les plafonds que l'automate du principal fait respecter (16 images vivantes, 2 048 images et 32 Mio par fenêtre : le fils écarte ce qui ferait fermer la session), chacune en un en-tête et des morceaux de 15 Kio (tous pleins sauf le dernier), puis `SubtitleWindowDone` (écho de `from_ms`). Un fil de lecture voit arriver une fenêtre d'une époque supérieure entre deux images : le travail en cours est abandonné, **avant chaque message** (y compris entre les morceaux d'une image : un 1080p en a jusqu'à 274, plus que les 64 messages périmés tolérés) et avant `SubtitleWindowDone`, qui n'est alors pas envoyé ; la nouvelle fenêtre est servie. Une fenêtre d'une époque inférieure, ou tout autre message, est une faute du principal : le fils s'arrête.

### Autres pistes d'un même passage (v10, lot S-a)

Pour une piste **intégrée en texte** (`track_id` non nul), le fils lit le MKV **une seule fois** : après les lots de la piste choisie (jusqu'à `last`), il envoie pour chaque autre piste texte `SubtitleNextTrack { track_id }` (étiquette 26) suivi de ses lots, puis `SubtitleTracksDone` (étiquette 27). Un fichier externe (`track_id` 0) et les sessions en images ne changent pas ; un MP4 envoie seulement `SubtitleTracksDone`.

- **Automate** : `SubtitleNextTrack` n'est permis qu'après un lot `last`, pour une piste non nulle, différente de la piste choisie et jamais répétée, 32 au plus (`track_id`). Les plafonds d'une piste repartent de zéro ; ceux de l'**ensemble** ferment la session : 100 000 cues (`set_cues`), 16 Mio de texte (`set_bytes`), 400 000 fragments (`set_spans`).
- **Fils** : une autre piste illisible, trop grande ou qui ferait dépasser un plafond d'ensemble est omise sans erreur (le principal la demandera à part) ; jamais au détriment de la piste choisie.
- **Délai** : l'échéance globale de l'`Open` couvre aussi les autres pistes ; elle est levée par `SubtitleTracksDone`. Un échec après la piste choisie n'est pas signalé à l'utilisateur.
- **Principal** : les pistes reçues sont gardées en mémoire (jamais écrites ni journalisées) jusqu'à la fermeture ou au changement de fichier.

## Bornes (`utsushi_ipc::limits`)

| Champ | Borne |
|---|---|
| Trame | 1 à 16 384 octets pour la sonde, les lots de cues et les morceaux d'image, 1 à 256 pour tout autre message |
| Poignée (`file_handle`, textures, fence) | 1 à 4 294 967 294 : une poignée Windows tient sur 32 bits, étendue **par zéro** (pas par signe) par le fils ; 4 294 967 295 est refusé car c'est INVALID_HANDLE_VALUE (-1) tronqué ; poignées d'un pool toutes distinctes |
| Pool | 1 à 16 poignées, dimensions de 1 à 16 384 |
| `slot` | inférieur à 16, puis inférieur à la taille du pool annoncé (automate) |
| `fence_val` | non nul, puis strictement croissant (automate) ; `u64::MAX` est accepté une fois, après quoi plus aucune image ne peut passer et le fils est arrêté |
| `start_us`, `target_us`, `pts_us` | 0 à 7 jours, ou -7 jours à 7 jours pour `pts_us` |
| Sonde | durée au plus 7 jours, dimensions de 1 à 16 384 (si vidéo), au plus 64 pistes, au plus 128 chapitres, titres de 64 octets au plus |
| SAR | composantes non nulles, rapport de 1/16 à 16 |
| `rate_permille` | 250 à 4000 |
| Tampon PCM audio (`AudioRingInit`, `AudioBlockReady`, `AudioBlockRelease`) | capacité `1..=4 194 304` octets (multiple de 4), `sample_rate` `8 000..=384 000` Hz, `channels` `1..=8`, `frames` `1..=16 384`, au plus `16` blocs en attente (`MAX_AUDIO_PENDING_BLOCKS`) |
| Énumérations | toute valeur inconnue est refusée (rôle, codec, matrice, code d'erreur, plage, mode de seek, format de pixel, rotation, nature de piste) |

Les mêmes contrôles (`Message::validate`) s'appliquent à l'encodage (on n'émet pas de message invalide), au décodage et à l'entrée de l'automate. Le principal **revalide** donc la sonde (C19) et les champs de `PoolInit` et `FrameReady` avant tout usage (C16, côté contrat).

## Version

La version (u16, aujourd'hui **10**) n'est portée que par `Hello`, premier message de chaque sens. **La version est exacte, sans négociation** (D11) : le principal et ses deux fils sont livrés ensemble. Une autre valeur, plus ancienne ou plus récente, donne `UnsupportedVersion(v)`, un marqueur faux `BadMagic` ; le principal arrête le fils (jamais d'échange de fonctionnalités), et le lecteur affiche « Composant incompatible » (`ErrorKind::Incompatible`) en restant utilisable. Un fils qui lit un `Hello` de version différente s'arrête sans répondre. Un changement de format incompatible incrémente la version.

## Automate de session (C15)

Le principal tient une `Session` par fils et y fait passer chaque message envoyé (`send`) et reçu (`receive`). Un message valide mais interdit dans l'état courant est refusé :

- à la **réception**, la session passe à `Closed` : le principal arrête le fils (le principal reste vivant) ;
- à l'**envoi**, l'erreur est une faute du principal : rien n'est émis, l'état ne change pas.

Un message `Error` du fils est livré puis ferme la session (un fils en échec est relancé, pas réutilisé). Un `Error` reçu avant la poignée de main est livré aussi (un fils qui échoue à démarrer peut le dire).

**Toute erreur de décodage arrête le fils (C15, appliqué en 1.3).** Une erreur de `read_message` (longueur, étiquette inconnue, version, troncature, rupture du tube) n'est pas vue par la `Session`, qui ne reçoit que des messages décodés. L'appelant doit alors appeler `Session::close()` et tuer le fils, comme après un refus de `receive`.

```mermaid
stateDiagram-v2
    [*] --> AwaitMainHello
    AwaitMainHello --> AwaitPeerHello: envoi Hello
    AwaitPeerHello --> Idle: reçu Hello (rôle attendu)
    Idle --> AwaitProbe: envoi Open (analyse)
    Idle --> AwaitPoolInit: envoi Open (décodage)
    Idle --> AwaitAudioRingInit: envoi Open (audio)
    Idle --> AwaitCues: envoi Open ou OpenSubtitles (sous-titres, indice texte)
    Idle --> SubtitleImages: envoi OpenSubtitles (indice Pgs ou VobSub)
    SubtitleImages --> SubtitleImages: envoi SubtitleWindow, reçu SubtitleImage/SubtitleImageData/SubtitleWindowDone
    AwaitProbe --> Done: reçu Probe
    AwaitCues --> AwaitCues: reçu SubtitleCues (pas le dernier, 50 000 cues au plus)
    AwaitCues --> Done: reçu SubtitleCues (last, fichier externe)
    AwaitCues --> AwaitNextTrack: reçu SubtitleCues (last, piste intégrée)
    AwaitNextTrack --> AwaitCues: reçu SubtitleNextTrack (32 pistes au plus)
    AwaitNextTrack --> Done: reçu SubtitleTracksDone
    AwaitNextTrack --> Closed: erreur du fils ou violation
    AwaitPoolInit --> Streaming: reçu PoolInit (époque de l'Open)
    AwaitAudioRingInit --> Streaming: reçu AudioRingInit (époque de l'Open)
    Streaming --> Streaming: reçu FrameReady/AudioBlockReady, envoi FrameRelease/AudioBlockRelease, envoi Seek/Step/SelectAudioTrack/Stats
    Streaming --> EndOfStream: reçu Eos
    EndOfStream --> EndOfStream: envoi FrameRelease/AudioBlockRelease, envoi Step/SelectAudioTrack/Stats
    EndOfStream --> Streaming: envoi Seek
    AwaitMainHello --> Closed: erreur du fils ou violation
    AwaitPeerHello --> Closed: erreur du fils ou violation
    Idle --> Closed: erreur du fils ou violation
    AwaitProbe --> Closed: erreur du fils ou violation
    AwaitCues --> Closed: erreur du fils ou violation
    SubtitleImages --> Closed: erreur du fils ou violation
    Done --> Closed: erreur du fils ou violation
    AwaitPoolInit --> Closed: erreur du fils ou violation
    AwaitAudioRingInit --> Closed: erreur du fils ou violation
    Streaming --> Closed: erreur du fils ou violation
    EndOfStream --> Closed: erreur du fils ou violation
    Closed --> [*]
```

Version BPMN 2.0 de la séquence nominale : [`diagrammes/ipc-session.drawio`](diagrammes/ipc-session.drawio) (un diagramme d'états se double d'un BPMN ; le BPMN décrit la séquence et le refus, une note y rappelle `Seek`, le tableau ci-dessus et le Mermaid décrivent les états exacts) Sa seconde page décrit la session des pistes de sous-titres (v10), avec `AwaitNextTrack`.

### Règles

- **Sens** : le fils n'envoie jamais `Open`, `OpenAudio`, `OpenSubtitles`, `SubtitleWindow`, `Seek`, `Step`, `Rate`, `Stats`, `FrameRelease`, `SelectAudioTrack` ni `AudioBlockRelease`, le principal n'envoie jamais `Probe`, `PoolInit`, `FrameReady`, `AudioRingInit`, `AudioBlockReady`, `Eos`, `Error` ni `StatsReply`, `SubtitleCues`, `SubtitleImage`, `SubtitleImageData`, `SubtitleWindowDone`, `SubtitleNextTrack` ni `SubtitleTracksDone` (`WrongDirection`).
- **Un seul `Open`** par session : il donne le fichier et fixe l'époque. Un second `Open` est hors séquence.
- **Un seul `PoolInit`** par session (le pool survit aux seeks) ; `FrameReady` et `Eos` avant `PoolInit`, ou `FrameReady` après `Eos` de la même époque, sont hors séquence.
- **Époques** : `PoolInit` doit porter l'époque de l'`Open`. Un **`Seek`** porte une époque **strictement supérieure** à la courante (`EpochNotIncreasing` sinon) ; il rend tous les emplacements au fils. Après lui, un `FrameReady` ou un `Eos` d'une époque antérieure (déjà en route) est jeté (`Verdict::Stale`) sans effet, au plus 64 fois par `Seek` (`StaleFlood` au-delà) ; une époque postérieure à la courante est refusée.
- **`Seek` hors séquence** : avant l'`Open`, ou tant que le pool n'est pas annoncé (`AwaitPoolInit`), ou dans une session d'analyse : `OutOfSequence`. Un mode inconnu ou une cible hors bornes sont refusés au décodage.
- **Mode de seek** : `Precise` livre d'abord une image dont le `pts` est au moins la cible (C3) ; `Keyframe` livre l'image clé qui précède la cible, sans décoder jusqu'à elle (plus rapide).
- **Seek et textures tenues** : `Seek` rend tous les emplacements **sans `FrameRelease`**. Avant de l'émettre, le principal doit avoir cessé de lire les textures qu'il tient (rendu en cours terminé ou abandonné), car le fils peut les réécrire dès qu'il traite le `Seek` (`quiesce_for_seek`, `docs/RENDU.md`).
- **Image par image** (`Step`, sous-lot 2.9) : accepté par l'automate en lecture (`Streaming` ou `EndOfStream`), sous l'époque courante (`EpochMismatch` sinon, `OutOfSequence` avant `Open` ou avant `PoolInit`). Le décodeur produit **une** image puis s'arrête jusqu'au prochain `Step` ou `Seek` ; à la fin du flux, un `Step` est sans effet ni erreur (C67) ; hors séquence côté décodeur (avant `Open` ou sous une autre époque), il répond `Error(Internal)` et s'arrête (C69).
- **Message réservé** (`Rate`) : accepté par l'automate en lecture, sous l'époque courante (`EpochMismatch` sinon) ; **le décodeur répond `Error(NotSupported)` puis s'arrête**, jusqu'à 2.14. Le principal n'en envoie donc pas avant.
- **`Stats` / `StatsReply`** (2.16) : `Stats` est accepté par l'automate en lecture, sous l'époque courante, en train de lire ou juste après `Eos` (`EpochMismatch` sinon). Le décodeur répond un `StatsReply` de la même époque avec le débit vidéo courant (bits par seconde), `0` si le flux ne le déclare pas (C75). `StatsReply` d'une époque périmée (déjà en route au moment d'un `Seek`) est jeté comme les autres messages du fils (`Verdict::Stale`).
- **Moment du `PoolInit`** : le décodeur l'envoie après avoir lu la première image du lecteur (sa taille d'affichage et sa matrice n'étant définitives qu'alors), pas juste après l'`Open`. Le délai d'image du principal (`NoFrame`, armé à l'`Open`) couvre ce décodage complet (voir `PROCESSUS.md`).
- **Pool** : `slot` inférieur à la taille annoncée (`SlotOutOfPool`), emplacement pas déjà tenu (`SlotBusy`), `fence_val` strictement supérieure à la précédente, toutes époques confondues (`FenceRegression`). `FrameRelease` rend un emplacement tenu avec la fence de son image (`SlotNotHeld`, `FenceMismatch`).
- **Analyse** : une seule sonde, puis `Done` ; tout autre message est hors séquence. **Analyse de sous-titres** : des lots de cues jusqu'à `last`, puis `Done`.

## Ce que le contrat ne fait pas

- Pas de tube, de délai ni de file : les délais (C13) et la file bornée relèvent de 1.3. L'automate compte seulement les messages périmés.
- La comparaison de la description réelle d'une texture ouverte à l'annonce (C16, seconde moitié) relève de 1.6.
- Pas d'automate côté fils : seul le principal, qui est la cible de l'attaque, impose la séquence (le décodeur revérifie néanmoins l'unicité de l'`Open` et l'époque d'un `Seek`).
- Aucune négociation de version ni de fonctionnalité : voir « Version ».
- Aucune réponse du fils n'est signée ni chiffrée : un fils compromis peut mentir sur le contenu des images ; le contrat limite seulement ce que le principal accepte d'utiliser.
- Les titres de pistes et de chapitres sont des données de fichier non fiables : le contrat garantit leur forme (UTF-8 court, sans contrôle ni BiDi), pas leur sens.

## Historique des versions

- **11** : codes d'erreur `SubtitleEventLimit` (18), `SubtitleTagLimit` (19) et `SubtitleElementLimit` (20), pour que le journal local nomme le plafond atteint. Un pair v10 est refusé dès le `Hello`.
- **10** (lot S-a) : `SubtitleNextTrack` (26) et `SubtitleTracksDone` (27) : les autres pistes texte suivent la piste choisie, lues au même passage. Un pair v9 est refusé dès le `Hello`.
- **9** (lot F.6b) : ajout du codec `Mpeg4Part2` (22) pour AVI Xvid/DivX ; le canal de paquets passe en version 2 (`PACKET_PROTOCOL_VERSION = 2`) et `StreamInit` accepte `H264`, `Hevc` et `Mpeg4Part2`. Un pair v8 est refusé dès le `Hello` (`UnsupportedVersion`), et un pair paquets v1 dès le `Hello` `UTPK`.
- **8** (lot ST.0) : codecs `Srt`, `Ass`, `WebVtt`, `Tx3g`, `Pgs`, `VobSub` (16 à 21) ; `OpenSubtitles` (21), `SubtitleWindow` (22), `SubtitleImage` (23), `SubtitleImageData` (24), `SubtitleWindowDone` (25) ; cue stylée (drapeaux d'alignement et de troncature, couleur par fragment) ; codes d'erreur `UnsupportedSubtitle` (16) et `SubtitleTooLarge` (17). Un seul saut pour tous les lots de sous-titres complets. Un pair v7 est refusé dès le `Hello`.
- **7** (lot T.2a) : drapeaux `forced` et `hearing_impaired` dans chaque piste de la sonde (deux octets de plus par piste, après `track_id`) et message `SubtitleCues` (étiquette 20) pour transporter les cues de sous-titres, avec la session `Peer::Subtitles`. Les deux changements partagent **une seule** incrémentation. Un pair v6 est refusé dès le `Hello`.
- **6** (lot P.2b) : `TrackInfo` porte `track_id` (`tkhd` en MP4, `TrackNumber` en MKV, `0` = inconnu) ; `SelectAudioTrack` désigne la piste par cet identifiant (et non par son rang) ; `OpenAudio` ouvre directement la piste voulue (le fils audio n'ouvre plus la piste par défaut avant de pouvoir en choisir une autre) ; `AudioTrackReply` répond à une sélection (format de la nouvelle piste, ou refus typé sans arrêter le fils). Pour le fils audio, `OpenAudio` remplace `Open` dans la séquence, `Open` ouvrant la piste par défaut. La sonde grossit de 4 octets par piste (14 492 octets au plus). Un pair v6 est refusé dès le `Hello`.

- **5** : nouveaux codes d'erreur `UnsupportedBitDepth` (14) et `UnsupportedChroma` (15) (H.264 10 bits ou hors 4:2:0). La version monte : un pair v4 les rejette (`InvalidField("code")`) et afficherait une fausse panne ; avec la v5 il est refusé dès le `Hello` (« Composant incompatible »). La v4 est celle du lot son S.1.
- **3** : `Stats` n'est plus réservé, réponse `StatsReply { epoch, video_bitrate_bps }` du décodage (débit vidéo en bits par seconde, `0` = inconnu, sous-lot 2.16) ; champ `container` (`Container`) dans `ProbeInfo`, extension de `Codec` (VP8, MPEG-2 et codecs audio de base : AAC, FLAC, Vorbis, Opus, MP3, PCM, ALAC, AC-3, E-AC-3), nouveaux codes d'erreur distincts `SystemExtensionMissing`, `UnsupportedProfile` et `DecoderFailed` (sous-lot F.1).
- **2** (sous-lot 2.1) : `Seek` distinct d'`Open` (mode précis ou image clé), un seul `Open`, format de pixel, SAR et rotation dans la sonde et le pool, sonde sans vidéo (audio seul), pistes et chapitres titrés, `MAX_FRAME_LEN` relevé à 16 Kio pour la sonde seule, messages `Step`, `Rate` et `Stats` réservés, code d'erreur `NotSupported`.
- **1** (sous-lot 1.2) : première version.

## Canal de paquets (`utsushi-analyze` -> `utsushi-decode`, version 2)

Contrat distinct du tube de contrôle ci-dessus (qui reste plafonné à `MAX_CONTROL_FRAME_LEN` = 256 octets hors `Probe`), introduit par le sous-lot F.2a et étendu en v2 par F.6b ([LOT-FORMATS.md](LOT-FORMATS.md)). Il transporte les paquets vidéo compressés du démultiplexeur (`utsushi-analyze`, producteur) vers le décodeur (`utsushi-decode`, consommateur) sans transiter par le processus principal (#16). Code : `crates/utsushi-ipc/src/packet.rs`.

### Trame et version

```
[longueur u32][étiquette u8][charge]      entiers petit-boutiens
```

- La longueur compte l'étiquette et la charge (hors préfixe de 4 octets). Elle est contrôlée **avant toute allocation** : nulle (`EmptyFrame`), supérieure à la borne de l'étiquette (`FrameTooLarge`) ou supérieure au budget restant de la file en places ou en octets (`QueueLimitExceeded` via `read_packet_message_bounded` / `read_packet_message_validated`, appliqué à **tous** les types de trames).
- Pour `VideoPacket` (H.264/HEVC), `read_packet_message_validated` valide également chaque préfixe NALU (1, 2 ou 4 octets, déduit de `StreamInit` via `nal_length_size_from_codec_private`) contre les octets restants avant d'allouer ou de copier le NALU (`PacketError::InvalidNalu` -> `ErrorCode::CorruptMedia`). Pour `Codec::Mpeg4Part2`, `nal_length_size_from_codec_private` renvoie `Some(0)` : flux élémentaire brut sans préfixe de longueur NALU (bornes `MAX_VIDEO_PACKET_LEN` et budget file vérifiées avant allocation), distinct de `None` qui indique un canal non initialisé (avant `StreamInit` ou après `Cancel`, rejeté `OutOfSequence`).
- **Marqueur** : `UTPK` (4 octets, distinct de `UTSU` du tube de contrôle).
- **Version exacte** : `PACKET_PROTOCOL_VERSION = 2`, sans négociation (D11). Toute autre version renvoie `PacketError::UnsupportedVersion(v)` (`Incompatible`), tout autre marqueur renvoie `PacketError::BadMagic` (`Incompatible`).

### Messages du canal de paquets v2

| Étiquette | Message | Sens | Charge (après l'étiquette) | Borne de trame |
|---|---|---|---|---|
| 1 | `Hello { role }` | les deux | marqueur `UTPK` (4), version u16 (`2`), rôle u8 (`Analyze = 2` ou `Decode = 3` ; `Main` refusé) | 8 (max 64) |
| 2 | `StreamInit(StreamInit)` | analyse vers décodage | `epoch` u32, `codec` u8 (`H264 = 1`, `Hevc = 2` ou `Mpeg4Part2 = 22`), `width` u32, `height` u32, `matrix` u8, `full_range` u8 (0/1), `sar` (u16, u16), `rotation` u8, `codec_private_len` u32 (1..=64 Kio), `codec_private` (`avcC`/`hvcC` ou en-tête VOL MPEG-4 Part 2) | 26 à 65 561 |
| 3 | `VideoPacket(VideoPacket)` | analyse vers décodage | `epoch` u32, `pts_us` i64, `dts_us` i64 (0 si absent), `flags` u8 (bit 0 = `KEYFRAME`, bit 1 = `DISCONTINUITY`, bit 2 = `HAS_DTS`, bits 3..7 = 0), `data_len` u32 (1..=16 Mio), `data` | 27 à 16 777 242 |
| 4 | `Eos { epoch }` | analyse vers décodage | `epoch` u32 | 5 (max 64) |
| 5 | `Cancel { epoch }` | les deux | `epoch` u32 (fermeture propre sur annulation ou changement d'époque) | 5 (max 64) |
| 6 | `Credit { epoch, packets, bytes }` | décodage vers analyse | `epoch` u32, `packets` u32 (1..=64), `bytes` u32 (1..=32 Mio) | 13 (max 64) |
| 7 | `Error { code }` | les deux | `code` u8 (`ErrorCode`) | 2 (max 64) |

### Bornes et contre-pression (`utsushi_ipc::packet`)

| Champ / ressource | Borne |
|---|---|
| `CodecPrivate` (`avcC` / `hvcC`) | 1 à 65 536 octets (64 Kio) |
| Paquet vidéo (`VideoPacket.data`) | 1 à 16 777 216 octets (16 Mio) |
| File bornée | au plus **64 trames** (`MAX_PACKET_QUEUE_ITEMS`, tous types confondus) ET au plus **32 Mio** (`MAX_PACKET_QUEUE_BYTES`, `VideoPacket` et `StreamInit.codec_private`) |
| Trame de contrôle paquets (`Hello`, `Eos`, `Cancel`, `Credit`, `Error`) | 1 à 64 octets (tampon fixe, 0 allocation) |
| Dimensions (`width`, `height`) | 1 à 16 384 |
| `pts_us`, `dts_us` | -7 jours à +7 jours (`MAX_POSITION_US`) |
| `codec` (v2) | `Codec::H264`, `Codec::Hevc` ou `Codec::Mpeg4Part2` uniquement |

- **Revalidation côté `utsushi-decode`** : chaque message reçu est validé (`PacketMessage::validate`), l'automate `PacketSession` impose l'ordre (`AwaitHello` -> `AwaitStreamInit` -> `Streaming` -> `EndOfStream` / `Closed`), les époques croissantes et la direction des messages.
- **Contre-pression et dépassement** : un producteur coopératif attend les crédits ou la place dans `BoundedPacketChannel` (contre-pression bloquante, réveillée proprement par `recv`, `advance_epoch` ou `cancel`). Un producteur fautif qui dépasse 64 paquets ou 32 Mio en file provoque `PacketError::QueueLimitExceeded` (`ErrorCode::LimitExceeded`), rejeté avant allocation de la charge.
- **Fermeture propre** : sur `Cancel` ou changement d'époque (`advance_epoch`), les paquets de l'époque précédente sont purgés et les threads bloqués en envoi/réception sont réveillés proprement sans fuite.

## Tests

`cargo test -p utsushi-ipc` : allers-retours, trames tronquées à chaque octet, surdimensionnées, version et marqueur inconnus, bornes champ par champ, table des transitions de l'automate (chaque message, chaque sens, chaque état), scénarios de C15 et C16, et des tests à l'aléatoire déterministes (générateur SplitMix64 maison, graine fixe, 10 000 cas par famille, automate comparé à un modèle). Un échec se rejoue à l'identique. `tests/v2.rs` couvre C44 à C49 au niveau du contrat. Les autres crates ont leurs tests de la version 2 : `utsushi-process` (fils d'une autre version, `Seek` hors séquence), `utsushi-analyze` (`tests/pistes.rs` : SAR, rotation, pistes, chapitres), `utsushi-media` (`tests/protocole.rs` sans GPU ; `tests/decodage.rs` avec GPU, marqués `#[ignore]`), `utsushi-app` (`map.rs`).
