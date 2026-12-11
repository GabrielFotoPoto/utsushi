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

// Les bornes du résultat (durée, dimensions, pistes) sont celles du contrat : `utsushi_ipc::limits`.
