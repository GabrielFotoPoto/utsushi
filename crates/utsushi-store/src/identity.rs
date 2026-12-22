//! Identifiant d'un fichier pour la reprise de lecture : HMAC-SHA256 par le système avec la clé locale (D5, C27).
//!
//! Sans la clé, l'identifiant ne se retrouve pas par force brute sur les chemins probables ; avec elle (qui
//! est dans le même dossier), il ne sert qu'à retrouver un fichier dont on connaît déjà le chemin : le fichier
//! de reprise ne permet pas de lire l'historique, il permet de vérifier une hypothèse (limite documentée dans
//! `docs/DONNEES-LOCALES.md`).

#[cfg(any(windows, target_os = "macos"))]
use crate::error::StoreError;
#[cfg(any(windows, target_os = "macos"))]
use crate::system_crypto;
#[cfg(any(windows, target_os = "macos"))]
use std::fmt;
use std::path::Path;

/// HMAC-SHA256 du chemin normalisé. Pas de chemin, pas de nom : 32 octets sans lien lisible avec le fichier.
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ResumeId([u8; system_crypto::MAC_LEN]);

#[cfg(any(windows, target_os = "macos"))]
impl ResumeId {
    /// Forme écrite dans le fichier : 64 chiffres hexadécimaux en minuscules.
    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Relit la forme écrite ; `None` si ce n'est pas exactement 64 chiffres hexadécimaux en minuscules.
    pub fn from_hex(text: &str) -> Option<Self> {
        if text.len() != system_crypto::MAC_LEN * 2
            || !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let mut bytes = [0u8; system_crypto::MAC_LEN];
        for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).ok()?;
            *byte = u8::from_str_radix(pair, 16).ok()?;
        }
        Some(Self(bytes))
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl fmt::Debug for ResumeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ResumeId({})", &self.to_hex()[..8])
    }
}

/// Forme comparable d'un chemin : barres obliques ramenées à des barres inverses et minuscules (Windows ne
/// distingue pas la casse). L'appelant (1.7) passe le chemin absolu déjà résolu.
#[cfg(not(target_os = "macos"))]
pub(crate) fn normalize(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// Forme comparable d'un chemin : minuscules, et lettres accentuées en un seul caractère. macOS ne distingue ni la casse
/// (par défaut) ni les deux écritures d'un « é ».
#[cfg(target_os = "macos")]
pub(crate) fn normalize(path: &Path) -> String {
    let text = path.to_string_lossy().to_lowercase();
    if text.is_ascii() {
        return text;
    }
    objc2_foundation::NSString::from_str(&text).precomposedStringWithCanonicalMapping().to_string()
}

/// Identifiant de reprise d'un fichier avec la clé locale.
#[cfg(any(windows, target_os = "macos"))]
pub fn identify(key: &[u8; system_crypto::KEY_LEN], path: &Path) -> Result<ResumeId, StoreError> {
    system_crypto::hmac_sha256(key, normalize(path).as_bytes()).map(ResumeId)
}
