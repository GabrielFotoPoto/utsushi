//! Bornes de la sonde. Dépasser l'une d'elles est une erreur typée, jamais un traitement plus long.

/// Nombre maximal de boîtes dont l'en-tête est lu, tous niveaux confondus (un fichier de boîtes de
/// 8 octets ne peut pas faire tourner la sonde plus longtemps). Un vrai `moov` en lit quelques dizaines.
pub const MAX_BOXES: u32 = 2048;

/// Nombre maximal d'octets lus dans le fichier, en-têtes et charges confondus. Les lectures ont une
/// taille constante (au plus 44 octets) : la borne ne dépend jamais du contenu.
pub const MAX_BYTES_READ: u64 = 64 * 1024;

/// Taille maximale annoncée pour la boîte `moov`, en octets (un `moov` réel de plusieurs heures de
/// vidéo fait quelques mégaoctets). La sonde ne le lit pas en entier : la borne écarte les tailles absurdes.
pub const MAX_MOOV_SIZE: u64 = 64 * 1024 * 1024;

/// Profondeur d'imbrication maximale des éléments EBML (CF3, section 4.1).
pub const MAX_EBML_DEPTH: usize = 32;

/// Nombre maximal d'éléments EBML examinés par une sonde.
pub const MAX_EBML_ELEMENTS: u32 = 2048;

/// Taille maximale de l'en-tête EBML initial, en octets.
pub const MAX_EBML_HEADER_SIZE: u64 = 64 * 1024;

/// Taille maximale annoncée pour un élément EBML de métadonnées avant rejet immédiat (CF3).
pub const MAX_EBML_ELEMENT_SIZE: u64 = 64 * 1024 * 1024;

/// Taille maximale d'un index (ex. `Cues` EBML), en octets (8 Mio, CF3).
pub const MAX_INDEX_BYTES: u64 = 8 * 1024 * 1024;

/// Nombre maximal d'entrées dans un index (100 000, CF3 et F.2b).
pub const MAX_INDEX_ENTRIES: u32 = 100_000;

/// Profondeur d'imbrication maximale des boîtes ISO BMFF dans le démultiplexeur MOV (F.2b).
pub const MAX_BOX_DEPTH: usize = 32;

/// Taille maximale de `moov` ou d'un `stbl` dans le démultiplexeur MOV (8 Mio, F.2b).
pub const MAX_DEMUX_MOOV_BYTES: u64 = 8 * 1024 * 1024;

/// Taille maximale de `CodecPrivate` (`avcC`/`hvcC`), en octets (64 Kio, F.2a/F.2b/F.2c).
pub const MAX_CODEC_PRIVATE_BYTES: usize = 64 * 1024;

/// Taille maximale d'un paquet vidéo démuxé, en octets (16 Mio, F.2a/F.2b).
pub const MAX_PACKET_BYTES: usize = 16 * 1024 * 1024;

/// Nombre maximal de boîtes ISO BMFF examinées lors de l'ouverture du démultiplexeur MOV.
pub const MAX_DEMUX_BOXES: u32 = 4096;

/// Taille maximale d'un paquet vidéo démultiplexé, en octets (16 Mio, F.2a/F.2c).
pub const MAX_VIDEO_PACKET_BYTES: usize = 16 * 1024 * 1024;

/// Taille maximale d'un préfixe `header stripping` MKV, en octets (64 octets, CF2c-2).
pub const MAX_HEADER_STRIP_BYTES: usize = 64;

/// Nombre maximal d'entrées examinées dans un `SeekHead` MKV.
pub const MAX_SEEKHEAD_ENTRIES: u32 = 64;

/// Nombre maximal d'éléments EBML examinés lors de l'ouverture d'un démux MKV (hors entrées `Cues`).
pub const MAX_DEMUX_OPEN_ELEMENTS: u32 = 16_384;

/// Taille maximale d'un en-tête EBML (identifiant de 1 à 4 octets, taille de 1 à 8 octets).
pub const MAX_EBML_HEADER_LEN: u64 = 12;

/// Budget d'octets dédié aux en-têtes de premier niveau du `Segment` lors du parcours d'ouverture MKV,
/// déduit de [`MAX_DEMUX_OPEN_ELEMENTS`] (Clusters) et [`MAX_EBML_ELEMENTS`] (autres éléments de
/// premier niveau), sans relever [`MAX_BYTES_READ`].
pub const MAX_TOP_LEVEL_HEADER_BYTES: u64 =
    (MAX_DEMUX_OPEN_ELEMENTS as u64 + MAX_EBML_ELEMENTS as u64) * MAX_EBML_HEADER_LEN;

/// Nombre maximal d'éléments EBML sautés entre deux paquets vidéo lors de la lecture MKV.
pub const MAX_DEMUX_STEP_ELEMENTS: u32 = 4096;

/// Nombre maximal d'images d'un MP4 ou d'un AVI lu par paquets (sous-lot M.5) : plus de 4 h à 60 images par seconde.
/// [`MAX_INDEX_ENTRIES`], gardée pour MOV, refuserait un film de 70 min à 24 images par seconde.
pub const MAX_LONG_INDEX_ENTRIES: u32 = 1_000_000;

/// Taille maximale de `moov` et de `stbl` d'un MP4 lu par paquets : celle que la sonde accepte.
pub const MAX_LONG_MOOV_BYTES: u64 = MAX_MOOV_SIZE;

/// Nombre maximal de blocs AVI examinés à l'ouverture : les images et les blocs de son entrelacés.
pub const MAX_AVI_CHUNKS: u32 = 4_000_000;

// Les bornes du résultat (durée, dimensions, pistes) sont celles du contrat : `utsushi_ipc::limits`.

/// Cues d'une piste de sous-titres MKV lues au plus (ST.7).
pub const MAX_SUBTITLE_CUES: usize = 50_000;

/// Bloc d'une piste de sous-titres MKV en texte, en octets (ST.7).
pub const MAX_SUBTITLE_TEXT_BLOCK_BYTES: usize = 64 * 1024;

/// Total d'octets de blocs lus pour une piste de sous-titres MKV en texte (ST.7).
pub const MAX_SUBTITLE_TEXT_TOTAL_BYTES: usize = 8 * 1024 * 1024;

/// Bloc d'une piste de sous-titres MKV en images (PGS, VobSub), en octets (ST.7).
pub const MAX_SUBTITLE_IMAGE_BLOCK_BYTES: usize = 1024 * 1024;

/// Total d'octets de blocs lus pour une piste de sous-titres MKV en images (ST.7).
pub const MAX_SUBTITLE_IMAGE_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// Éléments EBML parcourus au plus pour lire une piste de sous-titres MKV (ST.7). Un film de 3 h avec une piste TrueHD
/// (environ 1 200 blocs par seconde, soit 13 millions) et plusieurs autres en compte moins de 20 millions (calcul). Le
/// temps reste borné par l'échéance, la mémoire ne dépend pas de ce nombre.
pub const MAX_SUBTITLE_SCAN_ELEMENTS: u32 = 32_000_000;

/// Durée de lecture d'une piste de sous-titres MKV au plus, en millisecondes (ST.7 ; valeur provisoire, voir 7.5).
pub const MAX_SUBTITLE_SCAN_TIME_MS: u64 = 10_000;

/// Echantillons d une piste de sous-titres MP4 lus au plus (ST.8).
pub const MAX_TEXT_SAMPLES: usize = 50_000;

/// Taille d un echantillon de sous-titres MP4 au plus, en octets (ST.8).
pub const MAX_TEXT_SAMPLE_BYTES: usize = 64 * 1024;

/// Total d octets d echantillons lus pour une piste de sous-titres MP4 (ST.8).
pub const MAX_TEXT_TOTAL_BYTES: usize = 8 * 1024 * 1024;
