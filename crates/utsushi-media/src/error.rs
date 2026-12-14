//! Les échecs du décodeur et leur code sur le fil. Le principal ne reçoit que l'[`ErrorCode`] du contrat
//! (jamais de texte, ni chemin, ni code brut) ; le reste ne sert qu'au diagnostic local (`--diag`).

use std::fmt;

use utsushi_ipc::ErrorCode;
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION};
use windows::Win32::Media::MediaFoundation::{
    MF_E_INVALIDMEDIATYPE, MF_E_UNSUPPORTED_BYTESTREAM_TYPE, MF_E_UNSUPPORTED_CAPTURE_DEVICE_PRESENT,
    MF_E_UNSUPPORTED_FORMAT, MF_E_UNSUPPORTED_RATE, MF_E_UNSUPPORTED_REPRESENTATION, MF_E_UNSUPPORTED_SCHEME,
    MF_E_UNSUPPORTED_TIME_FORMAT,
};

/// Où l'échec s'est produit : ce qui décide du code quand Media Foundation répond par un code générique.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Ouverture du lecteur sur la poignée : le conteneur est analysé ici.
    OpenReader,
    /// Choix du format de sortie (NV12) : le décodeur est choisi ici.
    SelectDecoder,
    /// Lecture d'un échantillon : le flux est décodé ici.
    ReadSample,
}

/// Un échec du décodeur : le code envoyé, l'endroit et, si Windows en a donné un, son `HRESULT`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fail {
    pub code: ErrorCode,
    pub at: &'static str,
    pub hresult: Option<i32>,
}

impl Fail {
    pub fn new(code: ErrorCode, at: &'static str) -> Fail {
        Fail { code, at, hresult: None }
    }

    /// Échec d'un appel Windows, classé d'après l'étape et le `HRESULT`.
    pub fn from_windows(stage: Stage, at: &'static str, error: &windows::core::Error) -> Fail {
        Fail { code: classify(stage, error.code().0), at, hresult: Some(error.code().0) }
    }

    /// Échec du GPU : le périphérique, le partage par poignée NT ou la fence ne sont pas disponibles.
    pub fn gpu(at: &'static str, error: &windows::core::Error) -> Fail {
        Fail { code: ErrorCode::GpuSharingUnsupported, at, hresult: Some(error.code().0) }
    }

    pub fn internal(at: &'static str, error: &windows::core::Error) -> Fail {
        Fail { code: ErrorCode::Internal, at, hresult: Some(error.code().0) }
    }
}

impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "code={:?} at={}", self.code, self.at)?;
        if let Some(hresult) = self.hresult {
            write!(f, " hresult={:#010x}", hresult as u32)?;
        }
        Ok(())
    }
}

impl std::error::Error for Fail {}

/// Code du contrat pour un `HRESULT` de Media Foundation à une étape donnée.
///
/// - Format que Media Foundation ne sait pas lire (conteneur inconnu, pas de décodeur pour le codec) :
///   `UnsupportedFormat`. Un fichier dont l'en-tête est assez abîmé pour n'être plus reconnu donne la
///   même réponse : Media Foundation ne les distingue pas.
/// - Fichier que la poignée ne laisse pas lire : `OpenFailed`.
/// - Tout le reste (conteneur reconnu mais incohérent, flux illisible) : `CorruptMedia`.
pub fn classify(stage: Stage, hresult: i32) -> ErrorCode {
    let unsupported = [
        MF_E_UNSUPPORTED_BYTESTREAM_TYPE,
        MF_E_UNSUPPORTED_FORMAT,
        MF_E_UNSUPPORTED_SCHEME,
        MF_E_UNSUPPORTED_REPRESENTATION,
        MF_E_UNSUPPORTED_RATE,
        MF_E_UNSUPPORTED_TIME_FORMAT,
        MF_E_UNSUPPORTED_CAPTURE_DEVICE_PRESENT,
        MF_E_INVALIDMEDIATYPE,
    ];
    if unsupported.iter().any(|known| known.0 == hresult) {
        return ErrorCode::UnsupportedFormat;
    }
    let unreadable = [ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION];
    if unreadable.iter().any(|known| known.to_hresult().0 == hresult) {
        return ErrorCode::OpenFailed;
    }
    match stage {
        // Pas de décodeur pour ce flux : le format n'est pas pris en charge, ce n'est pas une corruption.
        Stage::SelectDecoder => ErrorCode::UnsupportedFormat,
        Stage::OpenReader | Stage::ReadSample => ErrorCode::CorruptMedia,
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Media::MediaFoundation::MF_E_INVALID_FORMAT;

    use super::*;

    #[test]
    fn given_an_unsupported_container_when_classified_then_unsupported_format() {
        let code = classify(Stage::OpenReader, MF_E_UNSUPPORTED_BYTESTREAM_TYPE.0);
        assert_eq!(code, ErrorCode::UnsupportedFormat);
    }

    #[test]
    fn given_an_inconsistent_container_when_classified_then_corrupt_media() {
        assert_eq!(classify(Stage::OpenReader, MF_E_INVALID_FORMAT.0), ErrorCode::CorruptMedia);
        assert_eq!(classify(Stage::ReadSample, MF_E_INVALID_FORMAT.0), ErrorCode::CorruptMedia);
    }

    #[test]
    fn given_a_denied_read_when_classified_then_open_failed() {
        let denied = ERROR_ACCESS_DENIED.to_hresult().0;
        assert_eq!(classify(Stage::OpenReader, denied), ErrorCode::OpenFailed);
    }

    #[test]
    fn cd6_diag_line_never_contains_username_or_env_paths() {
        let username = std::env::var("USERNAME").unwrap_or_default().to_ascii_lowercase();
        let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default().to_ascii_lowercase();
        let samples = [
            Fail::new(ErrorCode::OpenFailed, "open"),
            Fail {
                code: ErrorCode::DecoderFailed,
                at: "read_sample",
                hresult: Some(ERROR_ACCESS_DENIED.to_hresult().0),
            },
            Fail { code: ErrorCode::GpuSharingUnsupported, at: "shared_handle", hresult: Some(-2147024891) },
        ];
        for fail in samples {
            let line = fail.to_string();
            let lower = line.to_ascii_lowercase();
            assert!(!line.contains('\\'), "CD6 : separateur de chemin dans --diag : {line}");
            assert!(!line.contains(":/"), "CD6 : chemin dans --diag : {line}");
            if !username.is_empty() {
                assert!(!lower.contains(&username), "CD6 : USERNAME dans --diag : {line}");
            }
            if !local_app.is_empty() {
                assert!(!lower.contains(&local_app), "CD6 : LOCALAPPDATA dans --diag : {line}");
            }
        }
    }

    #[test]
    fn given_a_missing_decoder_when_classified_then_unsupported_format() {
        assert_eq!(classify(Stage::SelectDecoder, windows::Win32::Foundation::E_FAIL.0), ErrorCode::UnsupportedFormat);
    }

    #[test]
    fn given_a_failure_when_displayed_then_it_carries_no_path_and_a_hex_hresult() {
        let fail = Fail { code: ErrorCode::CorruptMedia, at: "read", hresult: Some(MF_E_INVALID_FORMAT.0) };
        assert_eq!(fail.to_string(), "code=CorruptMedia at=read hresult=0xc00d3e8c");
    }
}
