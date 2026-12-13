//! Les cibles : chaque analyseur d'une entrée qui ne vient pas du programme (fichier média, trame d'un processus
//! fils, fichiers de données de l'utilisateur, message d'un second lancement, ligne de commande).
//!
//! Chaque contrôle exige l'absence de panique et, quand l'entrée est acceptée, un aller-retour stable : ce que
//! l'analyseur accepte, l'encodeur doit pouvoir le réécrire et le relire à l'identique.

use std::ffi::OsString;
use std::io::Cursor;
use std::os::windows::ffi::OsStringExt;
use std::path::Path;

use utsushi_analyze::corpus::{reference_file, samples};
use utsushi_app::single::wire;
use utsushi_ipc::{ColorMatrix, ErrorCode, Message, PixelFormat, PoolInit, Role, Rotation, SeekMode};
use utsushi_ipc::{decode_frame, encode_frame, read_message};
use utsushi_store::prefs::{self, Preferences, Theme, WindowPlacement};
use utsushi_store::recent::RecentList;
use utsushi_ui::cmdline::{self, Command};

use crate::harness::Target;

pub const ALL: &[Target] = &[PROBE, IPC, PREFERENCES, RECENT, WIRE, CMDLINE];

/// Le fichier de démonstration, jamais un chemin réel.
const SAMPLE_PATH: &str = r"C:\Videos\ZZ-TEST-film.mp4";

const PROBE: Target = Target { name: "probe", seeds: probe_seeds, check: probe_check };
const IPC: Target = Target { name: "ipc", seeds: ipc_seeds, check: ipc_check };
const PREFERENCES: Target = Target { name: "preferences", seeds: prefs_seeds, check: prefs_check };
const RECENT: Target = Target { name: "recent", seeds: recent_seeds, check: recent_check };
const WIRE: Target = Target { name: "wire", seeds: wire_seeds, check: wire_check };
const CMDLINE: Target = Target { name: "cmdline", seeds: cmdline_seeds, check: cmdline_check };

// --- Sonde MP4 (processus d'analyse) ---------------------------------------------------------------

fn probe_seeds() -> Vec<Vec<u8>> {
    const MAX_SEED_LEN: usize = 64 * 1024;
    let mut seeds = vec![reference_file()];
    seeds.extend(samples().into_iter().map(|s| s.bytes).filter(|bytes| bytes.len() <= MAX_SEED_LEN));
    seeds
}

fn probe_check(bytes: &[u8]) -> Result<(), String> {
    match utsushi_analyze::probe(Cursor::new(bytes)) {
        Ok(info) => Message::Probe(info).validate().map_err(|e| format!("sonde hors contrat : {e}")),
        Err(error) => {
            let _ = (error.code(), error.to_string());
            Ok(())
        }
    }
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

fn ipc_check(bytes: &[u8]) -> Result<(), String> {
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

fn prefs_check(bytes: &[u8]) -> Result<(), String> {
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

fn recent_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(parsed) = RecentList::parse(bytes) else { return Ok(()) };
    match RecentList::parse(parsed.render().as_bytes()) {
        Ok(back) if back == parsed => Ok(()),
        _ => Err("des récents acceptés ne se relisent pas à l'identique".to_owned()),
    }
}

// --- Canal de l'instance unique (message d'un second lancement) ------------------------------------

fn wire_seeds() -> Vec<Vec<u8>> {
    let with_file = Command { open: Some(SAMPLE_PATH.into()), fullscreen: true, new_window: false };
    [with_file, Command::default()].iter().filter_map(|command| wire::encode(command).ok()).collect()
}

fn wire_check(bytes: &[u8]) -> Result<(), String> {
    let Ok(command) = wire::decode(bytes) else { return Ok(()) };
    match wire::encode(&command) {
        Ok(again) if again == bytes => Ok(()),
        _ => Err("un message accepté ne se réécrit pas à l'identique (le format est strict)".to_owned()),
    }
}

// --- Ligne de commande -----------------------------------------------------------------------------

/// Les arguments tiennent dans un seul tampon : unités UTF-16 petit-boutistes, séparées par l'unité 0x001F.
const ARGUMENT_SEPARATOR: u16 = 0x001F;

fn cmdline_seeds() -> Vec<Vec<u8>> {
    let lines: [&[&str]; 4] =
        [&["--fullscreen", SAMPLE_PATH], &["--new-window", "--", "-fichier.mp4"], &[SAMPLE_PATH], &[]];
    lines.iter().map(|args| join_arguments(args)).collect()
}

fn join_arguments(args: &[&str]) -> Vec<u8> {
    let units = args.iter().enumerate().flat_map(|(i, arg)| {
        let separator = (i > 0).then_some(ARGUMENT_SEPARATOR);
        separator.into_iter().chain(arg.encode_utf16())
    });
    units.flat_map(u16::to_le_bytes).collect()
}

fn cmdline_check(bytes: &[u8]) -> Result<(), String> {
    let _ = cmdline::parse(split_arguments(bytes));
    Ok(())
}

fn split_arguments(bytes: &[u8]) -> Vec<OsString> {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    units.split(|unit| *unit == ARGUMENT_SEPARATOR).map(OsString::from_wide).collect()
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
    fn given_les_arguments_d_une_commande_when_on_les_joint_puis_les_decoupe_then_on_retrouve_la_commande() {
        let bytes = join_arguments(&["--fullscreen", SAMPLE_PATH]);
        let args = split_arguments(&bytes);
        let command = cmdline::parse(args).unwrap();
        assert!(command.fullscreen);
        assert_eq!(command.open.as_deref(), Some(Path::new(SAMPLE_PATH)));
    }
}
