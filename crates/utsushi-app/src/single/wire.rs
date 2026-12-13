//! Le message du canal de l'instance unique (2.2, D13) : la `Command` de C42, rien d'autre.
//!
//! Une seule forme de message, de taille bornée, décodée strictement : tout ce qui n'est pas exactement ce format est
//! refusé (C53). Aucune variante d'erreur ne porte un morceau du message : un chemin n'entre jamais dans un journal
//! (C29). Le drapeau « nouvelle fenêtre » ne voyage pas : un lancement `--new-window` n'utilise pas le canal (C51).
//!
//! ```text
//! octets 0..4   "UTSI"
//! octet  4      version du format (1)
//! octet  5      drapeaux : bit 0 = plein écran ; tout autre bit est refusé
//! octets 6..10  nombre d'unités UTF-16 du chemin, entier 32 bits petit-boutiste (0 = aucun fichier, 32 767 au plus)
//! octets 10..   le chemin en UTF-16 petit-boutiste, absolu, sans unité nulle
//! ```
//!
//! La réponse de l'instance tient en un octet, écrit par le fil du serveur : [`ACCEPTED`] (commande prise, elle sera
//! exécutée) ou [`REFUSED`] (abandonnée ou invalide, elle ne le sera jamais). Le second lancement n'ouvre seul que sur
//! [`REFUSED`] (voir `client.rs`).

use std::ffi::OsString;
use std::fmt;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use utsushi_ui::cmdline::{Command, MAX_PATH_UNITS};

pub const MAGIC: [u8; 4] = *b"UTSI";
pub const VERSION: u8 = 1;
pub const HEADER_LEN: usize = 10;
/// Taille maximale d'un message valide : l'en-tête et 32 767 unités de chemin (même borne que `cmdline.rs`).
pub const MAX_MESSAGE: usize = HEADER_LEN + 2 * MAX_PATH_UNITS;
pub const FLAG_FULLSCREEN: u8 = 0b01;
/// Décision « prise » : l'instance exécute la commande (une erreur d'ouverture s'affiche dans sa fenêtre).
pub const ACCEPTED: u8 = 1;
/// Décision « abandonnée » : la commande n'a pas été prise et ne sera jamais exécutée (délai, fermeture, message invalide).
pub const REFUSED: u8 = 0;

/// Pourquoi un message est refusé. Aucune variante ne porte de donnée du message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// Trop court ou trop long, ou taille différente de celle annoncée.
    Size,
    Magic,
    Version,
    /// Un bit de drapeau inconnu, dont celui de « nouvelle fenêtre » qui ne voyage jamais.
    Flags,
    /// Chemin trop long, contenant une unité nulle, ou non absolu.
    Path,
    /// `new_window` à l'émission : le canal n'est pas utilisé dans ce cas.
    NewWindow,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            WireError::Size => "taille du message invalide",
            WireError::Magic => "message inconnu",
            WireError::Version => "version du message inconnue",
            WireError::Flags => "drapeaux du message invalides",
            WireError::Path => "chemin du message invalide",
            WireError::NewWindow => "une nouvelle fenêtre ne passe pas par le canal",
        })
    }
}

impl std::error::Error for WireError {}

/// Encode la commande d'un second lancement. Le chemin doit déjà être absolu (le client le rend absolu : le répertoire
/// courant du second processus n'a aucun sens pour l'instance).
pub fn encode(command: &Command) -> Result<Vec<u8>, WireError> {
    if command.new_window {
        return Err(WireError::NewWindow);
    }
    let units: Vec<u16> = match &command.open {
        Some(path) => {
            if !path.is_absolute() {
                return Err(WireError::Path);
            }
            path.as_os_str().encode_wide().collect()
        }
        None => Vec::new(),
    };
    if units.len() > MAX_PATH_UNITS || units.contains(&0) {
        return Err(WireError::Path);
    }
    let count = u32::try_from(units.len()).map_err(|_| WireError::Path)?;
    let flags = if command.fullscreen { FLAG_FULLSCREEN } else { 0 };
    let mut bytes = Vec::with_capacity(HEADER_LEN + 2 * units.len());
    bytes.extend(MAGIC);
    bytes.extend([VERSION, flags]);
    bytes.extend(count.to_le_bytes());
    bytes.extend(units.iter().flat_map(|unit| unit.to_le_bytes()));
    Ok(bytes)
}

/// Décode strictement un message reçu : tout écart est une erreur, jamais une valeur par défaut.
pub fn decode(bytes: &[u8]) -> Result<Command, WireError> {
    if bytes.len() < HEADER_LEN || bytes.len() > MAX_MESSAGE {
        return Err(WireError::Size);
    }
    let (header, body) = bytes.split_at(HEADER_LEN);
    if header[..4] != MAGIC {
        return Err(WireError::Magic);
    }
    if header[4] != VERSION {
        return Err(WireError::Version);
    }
    let flags = header[5];
    if flags & !FLAG_FULLSCREEN != 0 {
        return Err(WireError::Flags);
    }
    let count = u32::from_le_bytes([header[6], header[7], header[8], header[9]]);
    let count = usize::try_from(count).map_err(|_| WireError::Path)?;
    if count > MAX_PATH_UNITS {
        return Err(WireError::Path);
    }
    if body.len() != 2 * count {
        return Err(WireError::Size);
    }
    let units: Vec<u16> = body.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    if units.contains(&0) {
        return Err(WireError::Path);
    }
    let open = if units.is_empty() {
        None
    } else {
        let path = PathBuf::from(OsString::from_wide(&units));
        if !path.is_absolute() {
            return Err(WireError::Path);
        }
        Some(path)
    };
    Ok(Command { open, fullscreen: flags & FLAG_FULLSCREEN != 0, new_window: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(path: Option<&str>, fullscreen: bool) -> Command {
        Command { open: path.map(PathBuf::from), fullscreen, new_window: false }
    }

    fn header(flags: u8, units: u32) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend([VERSION, flags]);
        bytes.extend(units.to_le_bytes());
        bytes
    }

    fn message(path: &str) -> Vec<u8> {
        let units: Vec<u16> = path.encode_utf16().collect();
        let mut bytes = header(0, units.len() as u32);
        bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        bytes
    }

    #[test]
    fn given_a_command_when_encoded_and_decoded_then_it_is_identical() {
        for original in [
            command(Some(r"C:\ZZ-TEST\b.mp4"), false),
            command(Some(r"C:\ZZ-TEST\été 日本語 🎥.mp4"), true),
            command(Some(r"\\serveur\partage\ZZ-TEST.mp4"), false),
            command(None, false),
            command(None, true),
        ] {
            let bytes = encode(&original).unwrap();
            assert_eq!(decode(&bytes), Ok(original));
        }
    }

    #[test]
    fn given_a_path_with_an_unpaired_surrogate_when_round_tripped_then_it_is_preserved() {
        // Un nom de fichier Windows peut contenir une unité UTF-16 isolée : le canal ne doit ni la changer ni la refuser.
        let wide: Vec<u16> = r"C:\ZZ-TEST\".encode_utf16().chain([0xD800]).collect();
        let original = Command { open: Some(PathBuf::from(OsString::from_wide(&wide))), ..Command::default() };
        assert_eq!(decode(&encode(&original).unwrap()), Ok(original));
    }

    #[test]
    fn given_the_largest_valid_message_when_decoded_then_it_is_accepted_and_one_unit_more_is_not() {
        let at_limit = format!(r"C:\{}", "a".repeat(MAX_PATH_UNITS - 3));
        let bytes = message(&at_limit);
        assert_eq!(bytes.len(), MAX_MESSAGE);
        assert!(decode(&bytes).is_ok());
        let over = format!(r"C:\{}", "a".repeat(MAX_PATH_UNITS - 2));
        assert!(decode(&message(&over)).is_err());
        assert_eq!(encode(&command(Some(&over), false)), Err(WireError::Path));
    }

    #[test]
    fn given_a_new_window_command_when_encoded_then_it_is_refused() {
        let original = Command { open: Some(PathBuf::from(r"C:\ZZ-TEST\b.mp4")), fullscreen: false, new_window: true };
        assert_eq!(encode(&original), Err(WireError::NewWindow));
    }

    #[test]
    fn given_a_message_with_the_new_window_bit_or_any_unknown_bit_when_decoded_then_it_is_refused() {
        for flags in [0b10u8, 0b100, 0x80, 0xFF, 0b11] {
            assert_eq!(decode(&header(flags, 0)), Err(WireError::Flags), "{flags:#b}");
        }
        assert!(decode(&header(FLAG_FULLSCREEN, 0)).is_ok());
    }

    #[test]
    fn given_a_wrong_magic_or_version_when_decoded_then_it_is_refused() {
        let mut bytes = message(r"C:\ZZ-TEST\b.mp4");
        bytes[0] = b'X';
        assert_eq!(decode(&bytes), Err(WireError::Magic));
        let mut bytes = message(r"C:\ZZ-TEST\b.mp4");
        bytes[4] = VERSION + 1;
        assert_eq!(decode(&bytes), Err(WireError::Version));
        bytes[4] = 0;
        assert_eq!(decode(&bytes), Err(WireError::Version));
    }

    #[test]
    fn given_a_size_that_does_not_match_the_header_when_decoded_then_it_is_refused() {
        let good = message(r"C:\ZZ-TEST\b.mp4");
        assert_eq!(decode(&[]), Err(WireError::Size));
        assert_eq!(decode(&good[..HEADER_LEN - 1]), Err(WireError::Size));
        assert_eq!(decode(&good[..good.len() - 1]), Err(WireError::Size));
        assert_eq!(decode(&good[..good.len() - 2]), Err(WireError::Size));
        let mut longer = good.clone();
        longer.push(0);
        assert_eq!(decode(&longer), Err(WireError::Size));
        // Longueur annoncée énorme, corps minuscule : jamais d'allocation selon l'en-tête.
        let mut huge = header(0, u32::MAX);
        huge.extend([0, 0]);
        assert_eq!(decode(&huge), Err(WireError::Path));
        assert_eq!(decode(&vec![0u8; 1 << 20]), Err(WireError::Size));
    }

    #[test]
    fn given_a_relative_or_nul_path_when_decoded_then_it_is_refused() {
        for path in ["b.mp4", r"..\b.mp4", r"\b.mp4", "C:b.mp4", "C:\\ZZ\u{0}.mp4", "\u{0}"] {
            assert_eq!(decode(&message(path)), Err(WireError::Path), "{path:?}");
        }
        assert_eq!(encode(&command(Some("b.mp4"), false)), Err(WireError::Path));
    }

    #[test]
    fn given_any_refusal_when_displayed_then_nothing_of_the_message_appears() {
        let secret = message(r"C:\ZZ-TEST-secret\b.mp4");
        let mut wrong_magic = secret.clone();
        wrong_magic[0] = 0;
        for bytes in [&secret[..secret.len() - 1], &secret[..HEADER_LEN], &wrong_magic[..]] {
            let error = decode(bytes).unwrap_err();
            let text = format!("{error} {error:?}");
            assert!(!text.contains("secret") && !text.contains("mp4") && !text.contains("ZZ"), "{text}");
        }
    }

    #[test]
    fn the_bounds_are_the_ones_of_the_command_line() {
        assert_eq!(MAX_MESSAGE, 10 + 2 * 32_767);
        assert_eq!(MAX_PATH_UNITS, 32_767);
    }
}
