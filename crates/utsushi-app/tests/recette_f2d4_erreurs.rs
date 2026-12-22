//! Tests de recette du sous-lot F.2d.4 (CF2d.4-2) : fichiers MKV/MOV corrompus ou tronqués,
//! messages traduits FR/EN sans chemin (C104, C29), absence de fuite de poignées par identité
//! et reprise de lecture dans un processus de test dédié.
#![cfg(windows)]

mod commun;
mod f2d4_commun;

use std::collections::BTreeSet;
use std::rc::Rc;
use std::thread;
use std::time::Duration;

use commun::{Harness, Scratch, WAIT, decode_spec, encode_spec, failure_kind, is_failed, is_started, video};
use f2d4_commun::{
    GPU, HandleIdentity, HandleTableEntry, RECETTE_LOCK, STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH,
    STATUS_SUCCESS, assert_packet_pair_confined_and_no_sockets, assert_zero_sockets_for_pids,
    check_handle_leak_snapshot, current_handle_count, parse_handle_snapshot_entries,
    parse_token_capabilities_group_count, query_handle_snapshot_buffer, remux_mp4_to_mkv, remux_mp4_to_mov,
    snapshot_handles, wait_for_zero_children,
};
use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use utsushi_app::engine::{Command, Event};
use utsushi_media::synth::{Matrix, Spec, VideoCodec};
use utsushi_ui::{ErrorKind, Language, MainWindow, Texts};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

fn headless_main_window() -> MainWindow {
    let _ = slint::platform::set_platform(Box::new(Headless));
    MainWindow::new().expect("MainWindow sans écran")
}

fn expected_en_error(kind: ErrorKind) -> (&'static str, &'static str) {
    match kind {
        ErrorKind::Corrupt => (
            "This file is damaged",
            "It is incomplete or corrupted, so Utsushi cannot play it. Try copying or downloading it again.",
        ),
        ErrorKind::Unsupported => (
            "Unsupported format",
            "This version plays MP4 (H.264), AVI (H.264, Xvid, DivX), as well as MKV and MOV (H.264, HEVC). This file uses another format (for example WebM, WMV, or AV1).",
        ),
        ErrorKind::SystemExtensionMissing => (
            "System extension required",
            "This format requires a Windows video extension (for example HEVC, AV1 or VP9) that is not installed on this computer. Install it yourself from the Microsoft Store, then open the file again.",
        ),
        ErrorKind::UnsupportedProfile => (
            "Incompatible profile or hardware",
            "This computer's graphics card cannot decode this video profile in hardware. Utsushi does not fall back to software decoding.",
        ),
        ErrorKind::UnsupportedVideoVariant => (
            "Unsupported video variant",
            "This video variant (for example QPel, GMC, or interlaced) is not supported by this version of Utsushi. Choose another file.",
        ),
        ErrorKind::DecoderFailed => (
            "System decoder failed",
            "The system decoder (Media Foundation) could not process this stream. Open the file again or choose another one.",
        ),
        other => panic!("traduction EN non référencée dans CF2d.4-2 pour {other:?}"),
    }
}

/// Vérifie le titre et le détail effectivement affichés par `Texts` en FR puis en EN, sans fuite de chemin (C29).
fn assert_rendered_error_fr_en(main: &MainWindow, kind: ErrorKind) {
    let (expected_fr_title, expected_fr_detail) = kind.texts();
    let (expected_en_title, expected_en_detail) = expected_en_error(kind);
    let texts = main.global::<Texts>();

    Language::French.apply().expect("langue FR");
    let fr_title = texts.invoke_error_title(kind.id().into()).to_string();
    let fr_detail = texts.invoke_error_detail(kind.id().into()).to_string();
    assert_eq!(fr_title, expected_fr_title, "titre FR affiché pour {kind:?}");
    assert_eq!(fr_detail, expected_fr_detail, "détail FR affiché pour {kind:?}");

    Language::English.apply().expect("langue EN");
    let en_title = texts.invoke_error_title(kind.id().into()).to_string();
    let en_detail = texts.invoke_error_detail(kind.id().into()).to_string();
    assert_eq!(en_title, expected_en_title, "titre EN affiché pour {kind:?}");
    assert_eq!(en_detail, expected_en_detail, "détail EN affiché pour {kind:?}");

    Language::French.apply().expect("retour langue FR");

    for text in [&fr_title, &fr_detail, &en_title, &en_detail] {
        assert!(!text.is_empty(), "texte vide pour {kind:?}");
        for forbidden in ["C:\\", "ZZ-TEST", ".mkv", ".mov", ".mp4"] {
            assert!(!text.contains(forbidden), "C29 violé pour {kind:?} ({forbidden}) : {text}");
        }
    }
}

#[test]
fn cf2d4_2_given_unaligned_or_short_token_capabilities_buffer_when_parsed_then_checked_without_alignment_ub() {
    let mut raw = [0u8; 9];
    // Décalage volontaire d'1 octet : pointeur non aligné sur u32 / TOKEN_GROUPS.
    raw[1..5].copy_from_slice(&0u32.to_ne_bytes());
    assert_eq!(parse_token_capabilities_group_count(&raw[1..5], 4), Ok(0));

    raw[1..5].copy_from_slice(&3u32.to_ne_bytes());
    assert_eq!(parse_token_capabilities_group_count(&raw[1..9], 8), Ok(3));

    assert!(parse_token_capabilities_group_count(&raw[1..4], 3).is_err(), "tampon de 3 octets doit être refusé");
    assert!(parse_token_capabilities_group_count(&raw[1..9], 2).is_err(), "returned_len < 4 doit être refusé");
}

#[test]
fn cf2d4_2_given_format_error_kinds_when_formatted_then_messages_are_clear_and_leak_no_path() {
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let main = headless_main_window();
    let (_, unsupported_detail) = ErrorKind::Unsupported.texts();
    assert!(
        unsupported_detail.contains("MP4")
            && unsupported_detail.contains("MKV")
            && unsupported_detail.contains("MOV")
            && unsupported_detail.contains("HEVC"),
        "détail Unsupported inattendu : {unsupported_detail}"
    );
    assert!(!unsupported_detail.contains("par exemple MKV"));

    for kind in [
        ErrorKind::Corrupt,
        ErrorKind::Unsupported,
        ErrorKind::SystemExtensionMissing,
        ErrorKind::UnsupportedProfile,
        ErrorKind::UnsupportedVideoVariant,
        ErrorKind::DecoderFailed,
    ] {
        assert_rendered_error_fr_en(&main, kind);
    }
}

#[test]
fn cf2d4_2_given_handle_identities_when_checking_leaks_then_only_ntdll_thread_is_allowed() {
    // Suivi strict par identité pour tous les types de poignées, y compris `ALPC Port` :
    // seule l'apparition d'un worker attribué de façon fiable à `ntdll.dll` est admise.
    let set = |pairs: &[(usize, &str)]| -> BTreeSet<HandleIdentity> {
        pairs.iter().map(|(h, k)| HandleIdentity { handle: *h, kind: (*k).to_string() }).collect()
    };

    let base = set(&[(0x10, "File"), (0x20, "Section"), (0x30, "Event"), (0x40, "ALPC Port")]);
    assert_eq!(check_handle_leak_snapshot(&base, &base), Ok(()));

    // Un thread dont l'adresse de départ est attribuée de façon fiable à `ntdll.dll` est admis.
    let with_ntdll_worker =
        set(&[(0x10, "File"), (0x20, "Section"), (0x30, "Event"), (0x40, "ALPC Port"), (0x50, "Thread(ntdll.dll)")]);
    assert_eq!(check_handle_leak_snapshot(&base, &with_ntdll_worker), Ok(()));

    // Une baisse du nombre de poignées (fermeture sans ouverture) est admise.
    let fewer_alpc = set(&[(0x10, "File"), (0x20, "Section"), (0x30, "Event")]);
    assert_eq!(check_handle_leak_snapshot(&base, &fewer_alpc), Ok(()));

    // Une rotation d'ALPC Port (0x40 fermé, 0x44 ouvert, compte inchangé 1 -> 1) est rejetée
    // par le contrôle strict par identité.
    let rotated_alpc = set(&[(0x10, "File"), (0x20, "Section"), (0x30, "Event"), (0x44, "ALPC Port")]);
    let err = check_handle_leak_snapshot(&base, &rotated_alpc).unwrap_err();
    assert!(err.contains("0x44:ALPC Port"), "rotation ALPC Port non détectée : {err}");

    // Une Section fermée (0x20) pendant qu'une nouvelle Section s'ouvre (0x24) ne change pas le total,
    // mais le suivi par identité détecte la nouvelle poignée (aucune tolérance hors ALPC Port).
    let swapped_section = set(&[(0x10, "File"), (0x24, "Section"), (0x30, "Event"), (0x40, "ALPC Port")]);
    let err = check_handle_leak_snapshot(&base, &swapped_section).unwrap_err();
    assert!(err.contains("0x24:Section"), "nouvelle Section non détectée : {err}");

    // Un Event applicatif qui fuit en même temps qu'un worker `ntdll.dll` ne peut plus être masqué.
    let masked_event = set(&[
        (0x10, "File"),
        (0x20, "Section"),
        (0x30, "Event"),
        (0x34, "Event"),
        (0x40, "ALPC Port"),
        (0x50, "Thread(ntdll.dll)"),
    ]);
    let err = check_handle_leak_snapshot(&base, &masked_event).unwrap_err();
    assert!(err.contains("0x34:Event"), "Event fuyant masqué : {err}");

    // Une hausse du compte d'ALPC Port (+1, sans tolérance), un File, un Thread applicatif ou un Thread
    // sans attribution fiable échouent.
    for (handle, kind) in
        [(0x60, "ALPC Port"), (0x64, "File"), (0x68, "Thread(recette_f2d4_erreurs.exe)"), (0x6c, "Thread")]
    {
        let mut after = base.clone();
        after.insert(HandleIdentity { handle, kind: kind.to_string() });
        let err = check_handle_leak_snapshot(&base, &after).unwrap_err();
        assert!(err.contains(kind), "fuite {kind} non détectée : {err}");
    }
}

#[test]
fn cf2d4_2_given_nt_query_handle_buffer_when_errors_or_unaligned_then_retries_only_length_mismatch_and_bounds_entries()
{
    // 1. Erreur définitive (ex. STATUS_ACCESS_DENIED) : échec immédiat dès la 1re tentative, sans réallocation.
    let mut calls = 0usize;
    let err = query_handle_snapshot_buffer(64, 5, |_| {
        calls += 1;
        (0xC000_0022_u32 as i32, 4096)
    })
    .unwrap_err();
    assert_eq!(calls, 1, "une erreur définitive ne doit pas être réessayée");
    assert!(err.contains("0xc0000022"), "statut inattendu : {err}");

    // 2. STATUS_INFO_LENGTH_MISMATCH puis STATUS_BUFFER_TOO_SMALL puis succès.
    let mut seq = 0usize;
    let (buf, valid_len) = query_handle_snapshot_buffer(32, 5, |b| {
        seq += 1;
        match seq {
            1 => (STATUS_INFO_LENGTH_MISMATCH, 128),
            2 => (STATUS_BUFFER_TOO_SMALL, 256),
            _ => {
                assert!(b.len() >= 256);
                (STATUS_SUCCESS, 64)
            }
        }
    })
    .expect("doit réussir après redimensionnement");
    assert_eq!(seq, 3);
    assert_eq!(valid_len, 64);
    assert!(buf.len() >= 256);

    // 3. Plafond de tentatives dépassé -> échec borné.
    let mut attempts = 0usize;
    let err = query_handle_snapshot_buffer(32, 3, |_| {
        attempts += 1;
        (STATUS_INFO_LENGTH_MISMATCH, 64)
    })
    .unwrap_err();
    assert_eq!(attempts, 3);
    assert!(err.contains("3 tentatives"), "message de plafond inattendu : {err}");

    // 4. Lecture sans hypothèse d'alignement (décalage d'1 octet) avec un nombre d'entrées cohérent.
    let header_size = 2 * size_of::<usize>();
    let entry_size = size_of::<HandleTableEntry>();
    let mut raw = vec![0u8; 1 + header_size + 2 * entry_size];
    let slice = &mut raw[1..];
    slice[..size_of::<usize>()].copy_from_slice(&1usize.to_ne_bytes());
    let e0 = HandleTableEntry {
        handle: 0x1234,
        handle_count: 1,
        pointer_count: 2,
        granted_access: 0x1f0003,
        object_type_index: 7,
        handle_attributes: 0,
        reserved: 0,
    };
    let e0_bytes = e0.to_ne_bytes();
    slice[header_size..header_size + entry_size].copy_from_slice(&e0_bytes);

    let parsed = parse_handle_snapshot_entries(slice, header_size + entry_size).expect("parse non aligné");
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0], e0);

    // 5. Inventaire tronqué : le nombre d'entrées déclaré dépasse ce qui est disponible dans `returned_len`.
    slice[..size_of::<usize>()].copy_from_slice(&2usize.to_ne_bytes());
    let err = parse_handle_snapshot_entries(slice, header_size + entry_size).unwrap_err();
    assert!(err.contains("tronqué"), "inventaire tronqué doit être rejeté : {err}");

    slice[..size_of::<usize>()].copy_from_slice(&99usize.to_ne_bytes());
    assert!(
        parse_handle_snapshot_entries(slice, header_size + entry_size).is_err(),
        "declared_count largement supérieur à max_entries doit être rejeté"
    );

    assert!(parse_handle_snapshot_entries(slice, header_size - 1).is_err(), "en-tête tronqué doit échouer");
    assert!(parse_handle_snapshot_entries(slice, slice.len() + 1).is_err(), "returned_len > buf.len() doit échouer");
}

#[test]
fn commun_given_synth_specs_when_encoded_and_decoded_then_roundtrips_and_rejects_invalid() {
    let specs = [
        Spec::new(VideoCodec::H264, 640, 360, 30, 90),
        Spec::new(VideoCodec::Hevc, 1280, 720, 60, 180).with_matrix(Matrix::Bt601).untagged(),
        Spec::new(VideoCodec::H264, 320, 240, 24, 48).with_display((4, 3), 90),
    ];
    for spec in specs {
        let encoded = encode_spec(&spec);
        let decoded = decode_spec(&encoded).expect("décodage de spec valide");
        assert_eq!(decoded, spec);
    }
    for bad in [
        "",
        "h264:640:360",
        "vp9:640:360:30:90:bt709:1:1:1:0",
        "h264:abc:360:30:90:bt709:1:1:1:0",
        "h264:640:360:30:90:bt2020:1:1:1:0",
        "h264:640:360:30:90:bt709:2:1:1:0",
    ] {
        assert!(decode_spec(bad).is_err(), "spec invalide acceptée : {bad}");
    }
}

#[test]
#[ignore = "exige un GPU et les fils construits (scripts/verify.ps1)"]
fn cf2d4_2_given_corrupt_mkv_renamed_mp4_and_truncated_mov_when_opened_then_typed_error_no_leak_and_next_file_plays() {
    let _guard = RECETTE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ = GPU;
    let main = headless_main_window();
    let scratch = Scratch::new("ZZ-TEST-cf2d4-2-err");
    let spec = Spec::new(VideoCodec::H264, 640, 360, 30, 90);
    let mp4_src = video(spec);
    let mp4_bytes = std::fs::read(&mp4_src).expect("lecture MP4 synthétique");
    let valid_mkv = scratch.write("ZZ-TEST-valide.mkv", &remux_mp4_to_mkv(&mp4_bytes));
    let valid_mov = scratch.write("ZZ-TEST-valide.mov", &remux_mp4_to_mov(&mp4_bytes));

    // 1. MKV tronqué après l'en-tête EBML.
    let corrupt_mkv_bytes: &[u8] = &[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 0x01, 0xFF, 0xFE, 0xFD];
    let corrupt_mkv = scratch.write("ZZ-TEST-corrompu.mkv", corrupt_mkv_bytes);
    // 2. Même MKV corrompu renommé en .mp4 (la sonde se fie à la signature EBML, pas à l'extension).
    let renamed_mp4 = scratch.write("ZZ-TEST-corrompu-renomme.mp4", corrupt_mkv_bytes);
    // 3. MOV tronqué (en-tête ftyp qt sans moov).
    let truncated_mov = scratch.write("ZZ-TEST-tronque.mov", b"\x00\x00\x00\x14ftypqt  \x00\x00\x00\x00qt  ");

    let mut harness = Harness::new();
    // Chauffe D3D11/D3D12 (chemin erreur et chemin nominal jusqu'à Eos), tables sockets et catalogues FR/EN
    // avant la mesure stricte de poignées.
    harness.open(&corrupt_mkv);
    let warm_err = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
    assert_eq!(failure_kind(&warm_err), Some(ErrorKind::Corrupt), "chauffe erreur MKV : {warm_err:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe erreur");

    harness.open(&valid_mkv);
    let warmup = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
    assert!(warmup.last().is_some_and(is_started), "chauffe MKV : {warmup:?}");
    assert_packet_pair_confined_and_no_sockets("chauffe MKV");
    harness.seek(1_500_000);
    let warm_end = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
    assert!(matches!(warm_end.last(), Some(Event::Ended)), "chauffe MKV Eos : {warm_end:?}");
    harness.engine.send(Command::Close);
    assert!(wait_for_zero_children(Duration::from_secs(5)), "fils non arrêtés après chauffe");
    assert_rendered_error_fr_en(&main, ErrorKind::Corrupt);
    assert_zero_sockets_for_pids(&[std::process::id()], "chauffe CF2d.4-2");
    thread::sleep(Duration::from_millis(150));
    let baseline_handles = current_handle_count();
    let baseline_snapshot = snapshot_handles().expect("snapshot_handles avant CF2d.4-2");

    for (label, bad_path, expected_kind) in [
        ("MKV tronqué", &corrupt_mkv, ErrorKind::Corrupt),
        ("MKV renommé en .mp4", &renamed_mp4, ErrorKind::Corrupt),
        ("MOV tronqué", &truncated_mov, ErrorKind::Corrupt),
    ] {
        harness.open(bad_path);
        let events = harness.wait_for(WAIT, |e| is_failed(e) || is_started(e));
        let kind = failure_kind(&events)
            .unwrap_or_else(|| panic!("erreur typée attendue sur {label} ({}) : {events:?}", bad_path.display()));
        assert_eq!(kind, expected_kind, "ErrorKind exact attendu sur {label}");
        // Vérifie le message exact affiché par Slint (`Texts`) en FR et en EN, sans chemin (C29).
        assert_rendered_error_fr_en(&main, kind);
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après erreur sur {label}");
    }

    // Après les erreurs, le lecteur reste pleinement utilisable sur la paire MKV et MOV,
    // avec ses deux fils confinés en AppContainer sans capacité ni socket (C18 ; CD2/CD4
    // prouvés sur ces mêmes profils dans `crates/utsushi-process/tests/appcontainer.rs:230-297,333-493`).
    for (label, valid_path) in [("MKV valide", &valid_mkv), ("MOV valide", &valid_mov)] {
        harness.open(valid_path);
        let ok_ev = harness.wait_for(WAIT, |e| is_started(e) || is_failed(e));
        assert!(ok_ev.last().is_some_and(is_started), "{label} doit démarrer : {ok_ev:?}");
        assert_packet_pair_confined_and_no_sockets(label);
        let end_ev = harness.wait_for(WAIT, |e| matches!(e, Event::Ended) || is_failed(e));
        assert!(matches!(end_ev.last(), Some(Event::Ended)), "{label} doit atteindre Eos : {end_ev:?}");
        harness.engine.send(Command::Close);
        assert!(wait_for_zero_children(Duration::from_secs(5)), "fils survivants après {label}");
    }

    thread::sleep(Duration::from_millis(150));
    let final_handles = current_handle_count();
    let final_snapshot = snapshot_handles().expect("snapshot_handles après CF2d.4-2");
    let delta = i64::from(final_handles) - i64::from(baseline_handles);
    assert_eq!(
        check_handle_leak_snapshot(&baseline_snapshot, &final_snapshot),
        Ok(()),
        "CF2d.4-2 : fuite de poignées côté principal (avant={baseline_handles}, après={final_handles}, delta={delta})"
    );
}
