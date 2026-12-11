//! Bornes du contrat. Toute valeur reçue hors de ces bornes est refusée sans être utilisée.

/// Taille maximale d'une trame, longueur de l'étiquette et de la charge comprise (hors préfixe de 4 octets).
/// Le plus gros message (`PoolInit` à 16 poignées et nom de 64 octets) fait 225 octets.
pub const MAX_FRAME_LEN: usize = 256;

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
