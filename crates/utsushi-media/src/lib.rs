//! Processus de décodage : Media Foundation par poignée de fichier, pool de textures partagées (lot 1.4).
//!
//! Le binaire `utsushi-decode` est le fils de décodage du lecteur. Il parle le contrat de `utsushi-ipc` sur son
//! entrée et sa sortie standard (tubes donnés par `utsushi-process`) :
//!
//! - il reçoit la **poignée** du fichier (jamais un chemin) et l'ouvre avec Media Foundation (`IStream` sur la
//!   poignée, [`handle_stream`]) ;
//! - il décode en DXVA vers un **pool de 5 textures NV12 partagées** et les annonce avec une fence ([`gpu`]) ;
//! - un **seek** se fait **sur place** ([`source`]) : vidage du décodeur (`MFT_MESSAGE_COMMAND_FLUSH`) puis `SetCurrentPosition` sur le démultiplexeur, sans recréer le lecteur ni ouvrir de poignée (MP4 comme AVI, issue #165) ;
//! - toute faute est annoncée par un `Error` typé, puis le processus s'arrête ([`decoder`], [`error`]).
//!
//! Détails, mesures et pièges : `docs/DECODAGE.md`. Le code `unsafe` tient dans `handle_stream`, `gpu`, `source` et
//! `synth`, commenté ; le reste est du Rust sûr.
//!
//! Tout ce qui précède vaut pour Windows. Sur macOS, le même binaire est un autre décodeur : [`macos`].

#![cfg(any(windows, target_os = "macos"))]
#![deny(unsafe_code)]

#[cfg(windows)]
pub mod annexb;
#[cfg(windows)]
pub mod decoder;
#[cfg(windows)]
pub mod error;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod gpu;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod handle_stream;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod mft;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod mft_mpeg4s;
#[cfg(windows)]
pub mod packet_bridge;
#[cfg(windows)]
pub mod packet_decoder;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod source;
/// Vidéos de synthèse et motif de contrôle (tests uniquement).
#[cfg(all(windows, feature = "synth"))]
#[allow(unsafe_code)]
pub mod synth;

#[cfg(windows)]
use utsushi_ipc::ErrorCode;
#[cfg(windows)]
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
#[cfg(windows)]
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

#[cfg(windows)]
use crate::error::Fail;

/// COM et Media Foundation démarrés pour la durée de vie du processus (ou du test).
#[cfg(windows)]
#[derive(Debug)]
pub struct Runtime(());

#[cfg(windows)]
impl Runtime {
    pub fn start() -> Result<Runtime, Fail> {
        // SAFETY : initialisation de COM puis de Media Foundation, défaites dans l'ordre inverse par `Drop`.
        #[allow(unsafe_code)]
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().map_err(|e| Fail::internal("com init", &e))?;
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                CoUninitialize();
                return Err(Fail { code: ErrorCode::UnsupportedFormat, at: "mf startup", hresult: Some(e.code().0) });
            }
        }
        Ok(Runtime(()))
    }
}

#[cfg(windows)]
impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY : défait exactement ce que `start` a fait.
        #[allow(unsafe_code)]
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

/// Arguments du processus : `--luid <hexadécimal>` (obligatoire), `--packet-channel` (mode canal de paquets v1
/// F.2a sur l'entrée standard, confiné en AppContainer `utsushi.decode`) et, sous la fonctionnalité de développement
/// `dev-diag` uniquement (absente du binaire livré, CD12), `--diag <fichier>` (une ligne de diagnostic sans chemin ni
/// nom de la vidéo ajoutée au fichier quand le décodeur échoue).
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub luid: u64,
    pub diag: Option<std::path::PathBuf>,
    pub packet_channel: bool,
    pub packet_ipc: bool,
    pub hevc_store_dir: Option<std::path::PathBuf>,
}

/// Lit les arguments ; tout ce qui n'est pas connu est refusé (le principal est le seul à lancer ce processus).
#[cfg(windows)]
pub fn parse_args<I: IntoIterator<Item = String>>(args: I) -> Result<Args, &'static str> {
    let mut args = args.into_iter();
    let (mut luid, mut packet_channel, mut packet_ipc, mut hevc_store_dir) = (None, false, false, None);
    #[cfg(feature = "dev-diag")]
    let mut diag = None;
    #[cfg(not(feature = "dev-diag"))]
    let diag = None;
    while let Some(name) = args.next() {
        match name.as_str() {
            "--packet-channel" => packet_channel = true,
            "--packet-ipc" => packet_ipc = true,
            "--hevc-store-dir" => {
                let value = args.next().ok_or("missing value")?;
                let path = std::path::PathBuf::from(value);
                if !path.is_absolute() {
                    return Err("bad --hevc-store-dir");
                }
                hevc_store_dir = Some(path);
            }
            "--luid" => {
                let value = args.next().ok_or("missing value")?;
                let digits = !value.is_empty() && value.len() <= 16 && value.bytes().all(|b| b.is_ascii_hexdigit());
                luid = Some(u64::from_str_radix(&value, 16).ok().filter(|_| digits).ok_or("bad --luid")?);
            }
            #[cfg(feature = "dev-diag")]
            "--diag" => {
                let value = args.next().ok_or("missing value")?;
                diag = Some(std::path::PathBuf::from(value));
            }
            _ => return Err("unknown argument"),
        }
    }
    if packet_channel && packet_ipc {
        return Err("conflicting packet modes");
    }
    Ok(Args { luid: luid.ok_or("missing --luid")?, diag, packet_channel, packet_ipc, hevc_store_dir })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, &'static str> {
        parse_args(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn given_a_luid_when_parsed_then_it_is_read_as_hexadecimal() {
        assert_eq!(
            parse(&["--luid", "1f2a"]).unwrap(),
            Args { luid: 0x1f2a, diag: None, packet_channel: false, packet_ipc: false, hevc_store_dir: None }
        );
        assert_eq!(parse(&["--luid", "ffffffffffffffff"]).unwrap().luid, u64::MAX);
        assert_eq!(
            parse(&["--luid", "1f2a", "--packet-channel"]).unwrap(),
            Args { luid: 0x1f2a, diag: None, packet_channel: true, packet_ipc: false, hevc_store_dir: None }
        );
        assert_eq!(
            parse(&["--luid", "1f2a", "--packet-ipc"]).unwrap(),
            Args { luid: 0x1f2a, diag: None, packet_channel: false, packet_ipc: true, hevc_store_dir: None }
        );
        assert_eq!(
            parse(&["--luid", "1f2a", "--packet-channel", "--hevc-store-dir", r"C:\Program Files\WindowsApps\pkg"])
                .unwrap(),
            Args {
                luid: 0x1f2a,
                diag: None,
                packet_channel: true,
                packet_ipc: false,
                hevc_store_dir: Some(std::path::PathBuf::from(r"C:\Program Files\WindowsApps\pkg")),
            }
        );
        assert!(parse(&["--luid", "1f2a", "--hevc-store-dir", "relative\\dir"]).is_err());
    }

    #[test]
    fn given_bad_arguments_when_parsed_then_refused() {
        for bad in [
            &[][..],
            &["--luid"][..],
            &["--luid", ""][..],
            &["--luid", "xyz"][..],
            &["--luid", "+1"][..],
            &["--luid", "10000000000000000"][..],
            &["--luid", "1", "--file", "a.mp4"][..],
            &["--diag", "d.txt"][..],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[cfg(feature = "dev-diag")]
    #[test]
    fn given_a_diag_file_when_parsed_then_it_is_kept() {
        let args = parse(&["--luid", "1", "--diag", "d.txt"]).unwrap();
        assert_eq!(args.diag.as_deref(), Some(std::path::Path::new("d.txt")));
    }

    #[cfg(not(feature = "dev-diag"))]
    #[test]
    fn given_a_diag_file_without_dev_feature_when_parsed_then_refused() {
        assert!(parse(&["--luid", "1", "--diag", "d.txt"]).is_err());
    }
}
