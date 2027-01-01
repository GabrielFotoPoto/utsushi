//! Bornes du contrat. Toute valeur reçue hors de ces bornes est refusée sans être utilisée.

/// Taille maximale d'une trame, longueur de l'étiquette et de la charge comprise (hors préfixe de 4 octets).
/// Seuls la sonde (pistes et chapitres titrés), un lot de cues et un morceau d'image de sous-titres peuvent dépasser [`MAX_CONTROL_FRAME_LEN`] : au
/// pire 14 620 octets pour la sonde (64 pistes et 128 chapitres aux titres de 64 octets, identifiant de piste et deux
/// drapeaux compris), donc 16 Kio avec de la marge.
pub const MAX_FRAME_LEN: usize = 16 * 1024;

/// Taille maximale d'une trame de tout message autre que la sonde. Le plus gros (`PoolInit` à 16 poignées et nom
/// de 64 octets) fait 231 octets. Une trame plus longue qui n'est pas une sonde est refusée avant d'être lue.
pub const MAX_CONTROL_FRAME_LEN: usize = 256;

/// Nombre maximal de textures dans le pool (S2 en utilise 5).
pub const MAX_POOL_SLOTS: usize = 16;

/// Largeur ou hauteur maximale d'une image, en pixels.
pub const MAX_DIMENSION: u32 = 16_384;

/// Longueur maximale du nom du décodeur, en octets.
pub const MAX_DECODER_NAME: usize = 64;

/// Durée maximale annoncée par une sonde, en millisecondes (7 jours).
pub const MAX_DURATION_MS: u64 = 7 * 24 * 3600 * 1000;

/// Position ou horodatage maximal en valeur absolue, en microsecondes (7 jours).
pub const MAX_POSITION_US: i64 = MAX_DURATION_MS as i64 * 1000;

/// Nombre maximal de pistes annoncé par une sonde.
pub const MAX_TRACKS: u8 = 64;

/// Nombre maximal de messages d'une époque périmée tolérés après un `Open` (images déjà en route
/// au moment du seek : au plus un pool plein, plus `Eos`, avec de la marge). Au-delà : fils fautif.
pub const MAX_STALE_MESSAGES: u32 = 64;

/// Nombre maximal de chapitres annoncés par une sonde (2.1, C47).
pub const MAX_CHAPTERS: usize = 128;

/// Longueur maximale, en octets UTF-8, du titre d'une piste ou d'un chapitre (2.1, C47).
pub const MAX_TITLE_LEN: usize = 64;

/// Rapport entre les deux composantes d'un SAR : de 1/16 à 16 (au-delà, la valeur est une corruption).
pub const MAX_SAR_RATIO: u32 = 16;

/// Vitesse de lecture réservée pour `Rate`, en millièmes (0,25x à 4x, `docs/LOT-2.md` 2.11).
pub const MIN_RATE_PERMILLE: u16 = 250;
pub const MAX_RATE_PERMILLE: u16 = 4000;

/// Bornes audio du contrat IPC v4 (`docs/LOT-SON.md` S.1).
pub const MAX_AUDIO_CHANNELS: u8 = 8;
pub const MIN_AUDIO_SAMPLE_RATE: u32 = 8_000;
pub const MAX_AUDIO_SAMPLE_RATE: u32 = 384_000;
/// Taille maximale du tampon circulaire PCM anonyme en mémoire partagée (4 Mio).
pub const MAX_AUDIO_RING_BYTES: u32 = 4 * 1024 * 1024;
/// Nombre maximal d'échantillons par canal dans un seul bloc PCM annoncé.
pub const MAX_AUDIO_BLOCK_FRAMES: u32 = 16_384;
/// Nombre maximal de blocs PCM audio annoncés en attente de `AudioBlockRelease` simultanément.
pub const MAX_AUDIO_PENDING_BLOCKS: usize = 16;

/// Bornes de la mesure de volume (EBU R128, #7, contrat IPC v12) : toute valeur non finie ou hors bornes est refusée.
pub const MIN_LOUDNESS_LUFS: f32 = -70.0;
pub const MAX_LOUDNESS_LUFS: f32 = 0.0;
pub const MIN_TRUE_PEAK_DBTP: f32 = -90.0;
pub const MAX_TRUE_PEAK_DBTP: f32 = 20.0;
/// Délai maximal accordé à une mesure de volume dans le second processus son confiné (#7).
pub const AUDIO_MEASURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Bornes du transport des cues de sous-titres (contrat IPC v7, lot T.2a ; mêmes valeurs que l'analyseur SRT).
/// Lignes de texte d'une cue.
pub const MAX_CUE_LINES: usize = 10;
/// Fragments de style (gras, italique, souligné) d'une cue, toutes lignes confondues.
pub const MAX_CUE_SPANS: usize = 64;
/// Octets de texte d'une cue, tous fragments confondus.
pub const MAX_CUE_TEXT_BYTES: usize = 2_048;
/// Cues dans une seule trame : le message n'est jamais plus gros que `MAX_FRAME_LEN`, mais ce nombre est borné
/// avant toute réservation.
pub const MAX_CUES_PER_FRAME: usize = 512;
/// Cues d'un même fichier de sous-titres, tous lots confondus : l'automate ferme la session au-delà.
pub const MAX_SUBTITLE_CUES: usize = 50_000;
/// Durée maximale d'une cue (1 heure) et position maximale d'un horodatage (7 jours), en millisecondes.
pub const MAX_CUE_DURATION_MS: i64 = 60 * 60 * 1_000;
pub const MAX_TIME_MS: i64 = MAX_DURATION_MS as i64;
/// Plafonds **globaux** d'une session de sous-titres, tenus par l'automate et repris par la revalidation (défense en
/// profondeur) : les bornes par cue ne suffisent pas, 50 000 cues pleines feraient plus de 100 Mio.
/// Lots d'une session (un lot compte au moins une cue et tient dans 16 Kio : le légitime en fait au plus un millier).
pub const MAX_SUBTITLE_BATCHES: usize = 2_048;
/// Octets de texte cumulés (même borne que l'analyseur SRT, 8 Mio).
pub const MAX_SUBTITLE_BYTES: usize = 8 * 1024 * 1024;
/// Fragments de style cumulés (l'analyseur plafonne les balises d'un fichier à 100 000).
pub const MAX_SUBTITLE_SPANS: usize = 200_000;

/// Balises (`\\`) d'une piste ASS intégrée au plus : 20 par événement à [`MAX_SUBTITLE_CUES`] événements. Le temps reste
/// borné par les 8 Mio de texte (65 ms mesurées pour 8 millions de barres obliques).
pub const MAX_ASS_TRACK_TAGS: usize = 1_000_000;

/// Temps laissé à la lecture d'une piste de sous-titres d'un conteneur, quel que soit sa taille.
pub const SUBTITLE_SCAN_BASE: std::time::Duration = std::time::Duration::from_secs(10);
/// Débit minimal supposé d'un disque lent (clé USB 2, disque dur occupé) : hypothèse prudente, non mesurée.
pub const SUBTITLE_SCAN_MIN_BYTES_PER_SECOND: u64 = 20_000_000;
/// Au-delà, la lecture est abandonnée quelle que soit la taille annoncée du fichier.
pub const SUBTITLE_SCAN_MAX: std::time::Duration = std::time::Duration::from_secs(600);

/// Temps laissé à la lecture d'une piste de sous-titres d'un fichier de `file_len` octets.
pub fn subtitle_scan_budget(file_len: u64) -> std::time::Duration {
    let transfer = std::time::Duration::from_secs(file_len / SUBTITLE_SCAN_MIN_BYTES_PER_SECOND);
    SUBTITLE_SCAN_BASE.saturating_add(transfer).min(SUBTITLE_SCAN_MAX)
}

/// Pistes texte envoyées en plus de la piste choisie, au plus (v10, lot S-a).
pub const MAX_SUBTITLE_EXTRA_TRACKS: usize = 32;
/// Plafonds de l'ensemble (piste choisie comprise, v10) ; au-delà, les autres pistes sont lues à la demande.
pub const MAX_SUBTITLE_SET_CUES: usize = 2 * MAX_SUBTITLE_CUES;
pub const MAX_SUBTITLE_SET_BYTES: usize = 2 * MAX_SUBTITLE_BYTES;
pub const MAX_SUBTITLE_SET_SPANS: usize = 2 * MAX_SUBTITLE_SPANS;
/// Bornes de l'ouverture d'une piste intégrée et des images de sous-titres (contrat IPC v8, lot ST.0).
/// Durée d'une fenêtre de temps demandée au fils (30 s en usage ; la borne laisse de la marge, un saut en demande une).
pub const MAX_SUBTITLE_WINDOW_MS: i64 = 120_000;
/// Fenêtres demandées et pas encore terminées : la courante et la suivante.
pub const MAX_OUTSTANDING_WINDOWS: usize = 2;
/// Côté maximal d'une image de sous-titres, en pixels, et nombre de pixels (4 mégapixels).
pub const MAX_IMAGE_SIDE: u16 = 4_096;
pub const MAX_IMAGE_PIXELS: u32 = 4 * 1024 * 1024;
/// Entrées de palette d'une image (RGBA, 4 octets chacune) et côté maximal du canevas de référence.
pub const MAX_IMAGE_PALETTE: u16 = 256;
pub const MAX_CANVAS_SIDE: u16 = 8_192;
/// Octets de données d'un morceau d'image : 15 Kio, sous la trame de 16 Kio.
pub const MAX_IMAGE_CHUNK: usize = 15 * 1024;
/// Images d'une même fenêtre et octets cumulés (palette et pixels) par fenêtre ; l'automate ferme la session au-delà.
pub const MAX_WINDOW_IMAGES: usize = 2_048;
pub const MAX_WINDOW_IMAGE_BYTES: usize = 32 * 1024 * 1024;
/// Images affichées en même temps au plus (comme `MAX_SIMULTANEOUS_CUES`) : une de plus ferme la session.
pub const MAX_LIVE_IMAGES: usize = 16;
/// Cues affichées en même temps au plus : une cue de plus à l'instant de son début est écartée (le rendu reste borné).
pub const MAX_SIMULTANEOUS_CUES: usize = 16;
