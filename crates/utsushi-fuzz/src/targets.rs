//! Les cibles : chaque analyseur d'une entrée qui ne vient pas du programme (fichier média, trame d'un processus
//! fils, fichiers de données de l'utilisateur).
//!
//! Seulement des crates sans interface ni GPU (`utsushi-analyze`, `-ipc`, `-store`) : le message de l'instance unique
//! (`utsushi-app`) et la ligne de commande (`utsushi-ui`) tirent Slint et wgpu, dont la construction en release a pris
//! plus de 30 minutes sur le runner. Ils attendent une crate légère qui porte `cmdline` et `wire`.
//!
//! Chaque contrôle exige l'absence de panique et, quand l'entrée est acceptée, un aller-retour stable : ce que
//! l'analyseur accepte, l'encodeur doit pouvoir le réécrire et le relire à l'identique.

use std::io::Cursor;
use std::path::Path;

use utsushi_analyze::MovDemuxer;
use utsushi_analyze::corpus::{reference_file, samples};
use utsushi_analyze::corpus_mkv::{mkv_samples, reference_mkv_h264, reference_mkv_header_strip, reference_mkv_hevc};
use utsushi_analyze::corpus_mov::{mov_samples, reference_mov_h264, reference_mov_hevc};
use utsushi_analyze::demux::mkv::MkvDemuxer;
use utsushi_analyze::limits::{MAX_CODEC_PRIVATE_BYTES, MAX_VIDEO_PACKET_BYTES};
use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Message, PixelFormat, PoolInit, Role, Rotation, SeekMode};
use utsushi_ipc::{decode_frame, encode_frame, read_message};
use utsushi_store::prefs::{self, Preferences, Theme, WindowPlacement};
use utsushi_store::recent::RecentList;

use crate::harness::Target;

pub const ALL: &[Target] = &[PROBE, DEMUX_MOV, DEMUX_MKV, IPC, PREFERENCES, RECENT];

const PROBE: Target = Target { name: "probe", seeds: probe_seeds, check: probe_check };
const DEMUX_MOV: Target = Target { name: "demux_mov", seeds: demux_mov_seeds, check: demux_mov_check };
const DEMUX_MKV: Target = Target { name: "demux_mkv", seeds: demux_mkv_seeds, check: demux_mkv_check };
const IPC: Target = Target { name: "ipc", seeds: ipc_seeds, check: ipc_check };
const PREFERENCES: Target = Target { name: "preferences", seeds: prefs_seeds, check: prefs_check };
const RECENT: Target = Target { name: "recent", seeds: recent_seeds, check: recent_check };

// --- Sonde MP4 (processus d'analyse) ---------------------------------------------------------------

fn probe_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds = vec![reference_file()];
    seeds.extend(samples().into_iter().map(|s| s.bytes).filter(|bytes| bytes.len() <= MAX_SEED_LEN));
    seeds
}

pub fn probe_check(bytes: &[u8]) -> Result<(), String> {
    match utsushi_analyze::probe(Cursor::new(bytes)) {
        Ok(info) => Message::Probe(info).validate().map_err(|e| format!("sonde hors contrat : {e}")),
        Err(error) => {
            let _ = (error.code(), error.to_string());
            Ok(())
        }
    }
}

// --- Démultiplexeur MOV (processus d'analyse, F.2b) ------------------------------------------------

fn demux_mov_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds = vec![reference_mov_h264(), reference_mov_hevc()];
    seeds.extend(mov_samples().into_iter().map(|s| s.bytes).filter(|bytes| bytes.len() <= MAX_SEED_LEN));
    seeds
}

pub fn demux_mov_check(bytes: &[u8]) -> Result<(), String> {
    match MovDemuxer::open(Cursor::new(bytes)) {
        Ok(mut demux) => {
            let track = demux.track();
            if track.width == 0 || track.height == 0 || track.codec_private.is_empty() {
                return Err("piste MOV acceptée avec métadonnées invalides".to_owned());
            }
            for _ in 0..8 {
                if demux.next_packet().is_err() {
                    break;
                }
            }
            let _ = demux.seek(5_000_000);
            let _ = demux.next_packet();
            Ok(())
        }
        Err(error) => {
            let _ = (error.code(), error.to_string());
            Ok(())
        }
    }
}

// --- Démultiplexeur MKV (F.2c, processus d'analyse) ------------------------------------------------

fn demux_mkv_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds = vec![reference_mkv_h264(), reference_mkv_hevc(), reference_mkv_header_strip()];
    seeds.extend(mkv_samples().into_iter().map(|s| s.bytes).filter(|bytes| bytes.len() <= MAX_SEED_LEN));
    seeds
}

pub fn demux_mkv_check(bytes: &[u8]) -> Result<(), String> {
    let mut demux = match MkvDemuxer::open(Cursor::new(bytes)) {
        Ok(d) => d,
        Err(err) => {
            let _ = (err.code(), err.to_string());
            return Ok(());
        }
    };
    let cfg = demux.video_config();
    if !matches!(cfg.codec, Codec::H264 | Codec::Hevc) {
        return Err(format!("codec vidéo inattendu : {:?}", cfg.codec));
    }
    if cfg.width == 0 || cfg.height == 0 {
        return Err("dimensions vidéo nulles acceptées".to_owned());
    }
    if cfg.codec_private.len() > MAX_CODEC_PRIVATE_BYTES {
        return Err("CodecPrivate dépasse 64 Kio".to_owned());
    }
    for _ in 0..64 {
        match demux.next_packet() {
            Ok(Some(pkt)) => {
                if pkt.data.len() > MAX_VIDEO_PACKET_BYTES {
                    return Err("paquet vidéo dépasse 16 Mio".to_owned());
                }
            }
            Ok(None) => break,
            Err(err) => {
                let _ = (err.code(), err.to_string());
                return Ok(());
            }
        }
    }
    if demux.seek(5_000_000).is_ok() {
        for _ in 0..4 {
            match demux.next_packet() {
                Ok(Some(pkt)) => {
                    if pkt.data.len() > MAX_VIDEO_PACKET_BYTES {
                        return Err("paquet vidéo après seek dépasse 16 Mio".to_owned());
                    }
                }
                Ok(None) | Err(_) => break,
            }
        }
    }
    Ok(())
}

// --- Trames IPC (principal et fils) ----------------------------------------------------------------

fn ipc_seeds() -> Vec<Vec<u8>> {
    let pool = PoolInit {
        epoch: 1,
        luid: 0x1234,
        width: 1920,
        height: 1080,
        matrix: ColorMatrix::Bt709,
        full_range: false,
        pixel_format: PixelFormat::Nv12,
        sar: None,
        rotation: Rotation::Deg0,
        handles: vec![0x10, 0x20, 0x30],
        fence: 0x40,
        decoder: "Decodeur de test".to_owned(),
    };
    let mut messages = vec![
        Message::Hello { role: Role::Analyze },
        Message::Open { epoch: 1, file_handle: 0x1C8, start_us: 0 },
        Message::PoolInit(pool),
        Message::FrameReady { epoch: 1, slot: 2, fence_val: 9, pts_us: 40_000 },
        Message::FrameRelease { epoch: 1, slot: 2, fence_val: 9 },
        Message::Eos { epoch: 1 },
        Message::Error { code: ErrorCode::CorruptMedia },
        Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 5_000_000 },
        Message::Step { epoch: 2 },
        Message::Rate { epoch: 2, rate_permille: 1500 },
        Message::Stats { epoch: 2 },
    ];
    if let Ok(info) = utsushi_analyze::probe(Cursor::new(reference_file())) {
        messages.push(Message::Probe(info));
    }
    messages
        .iter()
        .filter_map(|message| {
            let mut frame = Vec::new();
            encode_frame(message, &mut frame).ok()?;
            Some(frame[4..].to_vec())
        })
        .collect()
}

pub fn ipc_check(bytes: &[u8]) -> Result<(), String> {
    // Le même flux lu comme un flux de trames (avec son préfixe de longueur) : seule l'absence de panique compte.
    let _ = read_message(&mut &bytes[..]);
    let Ok(message) = decode_frame(bytes) else { return Ok(()) };
    message.validate().map_err(|e| format!("trame acceptée mais hors contrat : {e}"))?;
    let mut again = Vec::new();
    encode_frame(&message, &mut again).map_err(|e| format!("trame acceptée mais non réécrivable : {e}"))?;
    match decode_frame(&again[4..]) {
        Ok(back) if back == message => Ok(()),
        _ => Err("la trame acceptée ne se relit pas à l'identique".to_owned()),
    }
}

// --- Préférences (fichier TOML de l'utilisateur) ---------------------------------------------------

fn prefs_seeds() -> Vec<Vec<u8>> {
    let custom = Preferences {
        theme: Theme::Light,
        recents: false,
        always_on_top: true,
        window: Some(WindowPlacement { x: -20, y: 40, width: 1280, height: 720 }),
        ..Preferences::default()
    };
    [Preferences::default(), custom].iter().map(|p| prefs::render(p).into_bytes()).collect()
}

pub fn prefs_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(parsed) = prefs::parse(bytes) else { return Ok(()) };
    match prefs::parse(prefs::render(&parsed).as_bytes()) {
        Ok(back) if back == parsed => Ok(()),
        _ => Err("des préférences acceptées ne se relisent pas à l'identique".to_owned()),
    }
}

// --- Fichiers récents ------------------------------------------------------------------------------

fn recent_seeds() -> Vec<Vec<u8>> {
    let mut list = RecentList::default();
    for (day, name) in ["a.mp4", "b.mkv", "c d.mp4"].iter().enumerate() {
        let path = Path::new(r"D:\Videos").join(format!("ZZ-TEST-{name}"));
        let _ = list.push(&path, 1_800_000_000 + day as u64);
    }
    vec![list.render().into_bytes(), RecentList::default().render().into_bytes()]
}

pub fn recent_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(parsed) = RecentList::parse(bytes) else { return Ok(()) };
    match RecentList::parse(parsed.render().as_bytes()) {
        Ok(back) if back == parsed => Ok(()),
        _ => Err("des récents acceptés ne se relisent pas à l'identique".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_chaque_cible_when_on_applique_ses_entrees_de_depart_then_toutes_passent() {
        for target in ALL {
            let seeds = (target.seeds)();
            assert!(!seeds.is_empty(), "{} : aucune entrée de départ", target.name);
            for seed in seeds {
                assert_eq!((target.check)(&seed), Ok(()), "{}", target.name);
            }
        }
    }

    #[test]
    fn given_une_entree_vide_ou_invalide_when_on_appelle_les_controles_publics_then_aucun_invariant_n_est_viole() {
        for input in [&[][..], b"\x00\xff\xfe\xfd", b"version = 999\n"] {
            assert_eq!(probe_check(input), Ok(()));
            assert_eq!(demux_mov_check(input), Ok(()));
            assert_eq!(demux_mkv_check(input), Ok(()));
            assert_eq!(ipc_check(input), Ok(()));
            assert_eq!(prefs_check(input), Ok(()));
            assert_eq!(recent_check(input), Ok(()));
        }
    }
}
