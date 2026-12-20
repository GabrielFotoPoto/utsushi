//! Bornes du contrat. Toute valeur reçue hors de ces bornes est refusée sans être utilisée.

/// Taille maximale d'une trame, longueur de l'étiquette et de la charge comprise (hors préfixe de 4 octets).
/// Seule la sonde (pistes et chapitres titrés) peut dépasser [`MAX_CONTROL_FRAME_LEN`] : au pire 14 492 octets
/// (64 pistes et 128 chapitres aux titres de 64 octets, identifiant de piste compris), donc 16 Kio avec de la marge.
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
