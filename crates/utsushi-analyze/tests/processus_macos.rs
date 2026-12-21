//! Le vrai fils d'analyse sur macOS, confiné et supervisé comme dans le lecteur (sous-lot M.4 de `docs/LOT-MACOS.md` :
//! CM3, CM4, CM6). Mêmes attentes que `tests/processus.rs` sous Windows. Le superviseur ne rend un fils qu'après avoir
//! prouvé son confinement auprès du système : un lancement réussi vaut preuve.

#![cfg(target_os = "macos")]

use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use utsushi_analyze::corpus::{Expected, reference_avi_file, reference_file, reference_info, samples};
use utsushi_analyze::corpus_avi::{SynthAviSpec, build_synth_avi, synth_frames};
use utsushi_analyze::corpus_mkv::{ebml_header, reference_mkv_h264, reference_mkv_hevc};
use utsushi_analyze::corpus_mov::{reference_mov_h264, reference_mov_hevc};
use utsushi_analyze::probe;
use utsushi_ipc::packet::{
    MAX_PACKET_QUEUE_BYTES, MAX_PACKET_QUEUE_ITEMS, PacketMessage, PacketSession, VideoPacket, read_packet_message,
    write_packet_message,
};
use utsushi_ipc::{Codec, ErrorCode, Kind, Message, ProbeInfo, Role, SeekMode, State, read_message, write_message};
use utsushi_process::child_side::FILE_FROM_CHANNEL;
use utsushi_process::{
    Child, ChildEnd, ChildRole, ChildSpec, ConfinedChild, DemuxChild, Event, Failure, Launcher, SpawnError, Timeouts,
    packet_link,
};

const LIMIT: Duration = Duration::from_secs(15);

const SRT: &str = "1\n00:00:01,000 --> 00:00:02,500\nZZ-TEST premiere\n";
const VTT: &str = "WEBVTT\n\n00:01.000 --> 00:02.500\nZZ-TEST\n";
const ASS: &str = "[Script Info]\nScriptType: v4.00+\n\n[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.00,0:00:02.50,Default,,0,0,0,,ZZ-TEST\n";

/// Dossier temporaire propre à un test, supprimé à la fin.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("utsu-analyse-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dossier temporaire");
        Scratch(dir)
    }

    fn file(&self, name: &str, bytes: &[u8]) -> File {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("fichier temporaire");
        File::open(path).expect("ouverture")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Un seul principal pour tous les tests, comme dans le lecteur.
fn launcher() -> &'static Launcher {
    static LAUNCHER: OnceLock<Launcher> = OnceLock::new();
    LAUNCHER.get_or_init(|| Launcher::start(Path::new(env!("CARGO_BIN_EXE_reaper-test-macos"))).expect("faucheur"))
}

fn spec(role: ChildRole, args: &[&str]) -> ChildSpec {
    ChildSpec {
        exe: env!("CARGO_BIN_EXE_utsushi-analyze-child").into(),
        args: args.iter().map(ToString::to_string).collect(),
        role,
    }
}

fn next(child: &mut Child) -> Event {
    child.next_event(LIMIT).expect("aucun événement")
}

fn supervise(role: ChildRole, args: &[&str]) -> Child {
    let mut child = launcher().supervise(&spec(role, args), Timeouts::default()).expect("fils confiné");
    assert_eq!(next(&mut child), Event::Message(Message::Hello { role: Role::Analyze }));
    child
}

fn analyse(file: &File) -> Result<ProbeInfo, Failure> {
    let mut child = supervise(ChildRole::Analyze, &[]);
    child.open(file, 1, 0).expect("ouverture");
    match next(&mut child) {
        Event::Message(Message::Probe(info)) => {
            assert_eq!(child.session().state(), State::Done);
            assert_eq!(next(&mut child), Event::Failed(Failure::Exited(0)), "le fils s'arrête de lui-même");
            Ok(info)
        }
        Event::Failed(failure) => Err(failure),
        other => panic!("sonde ou erreur attendue, reçu {other:?}"),
    }
}

/// Ce que rend la sonde dans ce processus, déjà éprouvée par le corpus.
fn expected(bytes: &[u8]) -> Result<ProbeInfo, Failure> {
    probe(Cursor::new(bytes)).map_err(|error| Failure::Reported(error.code()))
}

/// Une analyse à la main, sans superviseur : la réponse, sa durée et la fin du fils, avec son pic mémoire.
fn analyse_measured(file: &File) -> (Message, Duration, ChildEnd) {
    let mut child = launcher().spawn(&spec(ChildRole::Analyze, &[])).expect("fils confiné");
    let (mut input, mut output) = child.take_io().expect("tubes");
    write_message(&mut input, &Message::Hello { role: Role::Main }).expect("Hello");
    assert_eq!(read_message(&mut output), Ok(Some(Message::Hello { role: Role::Analyze })));
    let start = Instant::now();
    child.send_file(file).expect("transmission");
    write_message(&mut input, &Message::Open { epoch: 1, file_handle: FILE_FROM_CHANNEL, start_us: 0 }).expect("Open");
    let answer = read_message(&mut output).expect("réponse lisible").expect("réponse");
    let elapsed = start.elapsed();
    let mut rest = Vec::new();
    output.read_to_end(&mut rest).expect("fin de la sortie");
    assert!(rest.is_empty(), "une seule réponse");
    (answer, elapsed, end_of(&mut child))
}

fn end_of(child: &mut ConfinedChild) -> ChildEnd {
    child.wait(LIMIT).expect("faucheur").expect("fils encore en vie")
}

#[test]
fn chaque_conteneur_lu_donne_la_sonde_attendue_sous_confinement() {
    let scratch = Scratch::new("conteneurs");
    assert_eq!(analyse(&scratch.file("reference.mp4", &reference_file())), Ok(reference_info()));
    for (name, bytes) in [
        ("h264.mov", reference_mov_h264()),
        ("hevc.mov", reference_mov_hevc()),
        ("h264.mkv", reference_mkv_h264()),
        ("hevc.mkv", reference_mkv_hevc()),
        ("h264.avi", reference_avi_file()),
    ] {
        let info = expected(&bytes);
        assert!(info.is_ok(), "{name} : {info:?}");
        assert_eq!(analyse(&scratch.file(name, &bytes)), info, "{name}");
    }
}

/// Le fils ne lit que par le descripteur reçu : le chemin n'existe plus quand l'analyse commence.
#[test]
fn un_fichier_supprime_apres_son_ouverture_est_analyse_sans_chemin() {
    let scratch = Scratch::new("supprime");
    let file = scratch.file("film-ZZ-TEST.mp4", &reference_file());
    std::fs::remove_file(scratch.0.join("film-ZZ-TEST.mp4")).expect("suppression");
    let (answer, _, end) = analyse_measured(&file);
    assert_eq!(answer, Message::Probe(reference_info()));
    assert!(end.status.success(), "{end:?}");
}

#[test]
fn le_corpus_corrompu_donne_la_meme_sonde_ou_la_meme_erreur_typee() {
    let scratch = Scratch::new("corpus");
    let mut analyses = 0;
    for (index, sample) in samples().iter().enumerate() {
        // Tous les cas d'erreur, plus un fichier valide ou libre sur dix, comme sous Windows.
        if !matches!(sample.expected, Expected::Error(_) | Expected::AnyError) && index % 10 != 0 {
            continue;
        }
        let file = scratch.file(&format!("{index}.mp4"), &sample.bytes);
        assert_eq!(analyse(&file), expected(&sample.bytes), "{}", sample.name);
        analyses += 1;
    }
    assert!(analyses >= 50, "{analyses} analyses seulement");
}

#[test]
fn un_fichier_vide_donne_un_message_lisible_sans_chemin() {
    let scratch = Scratch::new("vide");
    let failure = analyse(&scratch.file("vide-ZZ-TEST.mp4", &[])).expect_err("erreur attendue");
    assert!(matches!(failure, Failure::Reported(_)), "{failure:?}");
    let text = failure.to_string();
    assert!(!text.is_empty() && !text.contains('/') && !text.contains("ZZ-TEST"), "{text}");
}

/// CF2, CF3 : budget de la sonde, 100 ms et 16 Mio, sur des fichiers qui annoncent des tailles démesurées.
#[test]
fn un_fichier_hostile_est_refuse_dans_le_budget_de_temps_et_de_memoire() {
    const MAX_FOOTPRINT: u64 = 16 * 1024 * 1024;
    let header = ebml_header("matroska");

    let mut ten_gib = header.clone();
    ten_gib.extend([0x18, 0x53, 0x80, 0x67]);
    ten_gib.extend((0x0100_0000_0000_0000u64 | (10 << 30)).to_be_bytes());
    ten_gib.extend([0; 32]);

    let mut deep = header.clone();
    for level in 0..128u16 {
        deep.push(0xAE);
        deep.extend((0x4000 | ((127 - level) * 3)).to_be_bytes());
    }

    let entries = 100_001u32;
    let mut cues = header.clone();
    cues.extend([0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    cues.extend([0x1F, 0x43, 0xB6, 0x75, 0x90]);
    cues.extend([0; 16]);
    cues.extend([0x1C, 0x53, 0xBB, 0x6B]);
    cues.extend((0x1000_0000 | (entries * 2)).to_be_bytes());
    cues.extend([0xBB, 0x80].repeat(entries as usize));

    let scratch = Scratch::new("hostile");
    for (name, bytes) in [("10-gio", ten_gib), ("profondeur-128", deep), ("cues-100k", cues)] {
        let (answer, elapsed, end) = analyse_measured(&scratch.file(name, &bytes));
        assert_eq!(answer, Message::Error { code: ErrorCode::LimitExceeded }, "{name}");
        assert!(end.status.success(), "{name} : {end:?}");
        assert!(elapsed <= Duration::from_millis(100), "{name} : {elapsed:?}");
        let peak = end.peak_footprint.expect("pic mémoire");
        assert!(peak <= MAX_FOOTPRINT, "{name} : {peak} octets");
    }
}

/// Un argument inconnu, comme un chemin, est refusé même lancé par le lecteur.
#[test]
fn le_fils_refuse_un_argument_inconnu() {
    let refused = launcher().spawn(&spec(ChildRole::Analyze, &["/ZZ-TEST/film.mp4"]));
    assert_eq!(refused.err(), Some(SpawnError::NotReady));
}

/// Le fils n'attend pas un fichier que le principal n'a pas annoncé.
#[test]
fn une_annonce_de_fichier_fausse_donne_open_failed_sans_attendre() {
    for (role, args) in [(ChildRole::Analyze, &[][..]), (ChildRole::Subtitles, &["--subtitles"])] {
        let mut child = supervise(role, args);
        child.send(Message::Open { epoch: 1, file_handle: 0x7777_7770, start_us: 0 }).expect("Open");
        assert_eq!(next(&mut child), Event::Failed(Failure::Reported(ErrorCode::OpenFailed)), "{role:?}");
    }
}

#[test]
fn les_sous_titres_texte_sont_reconnus_par_leur_contenu() {
    let scratch = Scratch::new("texte");
    // L'indice de format est volontairement faux deux fois sur trois.
    for (name, text) in [("a", SRT), ("b", VTT), ("c", ASS)] {
        let mut child = supervise(ChildRole::Subtitles, &["--subtitles"]);
        child.open_subtitles(&scratch.file(name, text.as_bytes()), 1, 0, Codec::Srt).expect("ouverture");
        let Event::Message(Message::SubtitleCues { last: true, cues }) = next(&mut child) else {
            panic!("un lot final attendu")
        };
        let times: Vec<_> = cues.iter().map(|cue| (cue.start_ms, cue.end_ms)).collect();
        assert_eq!(times, [(1_000, 2_500)]);
        assert!(cues[0].lines[0].spans[0].text.starts_with("ZZ-TEST"));
        assert_eq!(next(&mut child), Event::Failed(Failure::Exited(0)), "{name} : fin sans erreur attendue");
    }

    let mut child = supervise(ChildRole::Subtitles, &["--subtitles"]);
    child.open_subtitles(&scratch.file("d", b"ni SRT ni autre"), 1, 0, Codec::Srt).expect("ouverture");
    assert_eq!(next(&mut child), Event::Failed(Failure::Reported(ErrorCode::UnsupportedSubtitle)));
}

/// CM3 sur le programme livré, avec une session PGS : elle garde le fils en vie après la transmission du fichier.
#[test]
fn le_fils_n_a_que_ses_tubes_et_son_fichier_et_sert_des_images_pgs() {
    let scratch = Scratch::new("pgs");
    let mut child = supervise(ChildRole::Subtitles, &["--subtitles"]);
    assert_eq!(descriptors(child.pid()), [(0, PIPE), (1, PIPE), (2, VNODE), (3, SOCKET)]);

    child.open_subtitles(&scratch.file("images", &sup_file()), 1, 0, Codec::Pgs).expect("ouverture");
    child.send(Message::SubtitleWindow { epoch: 1, from_ms: 0, to_ms: 10_000 }).expect("fenêtre");
    let mut kinds = Vec::new();
    while kinds.last() != Some(&Kind::SubtitleWindowDone) {
        match next(&mut child) {
            Event::Message(message) => kinds.push(message.kind()),
            other => panic!("image attendue, reçu {other:?}"),
        }
    }
    assert_eq!(kinds, [Kind::SubtitleImage, Kind::SubtitleImageData, Kind::SubtitleWindowDone]);

    // Le canal du fichier et le fichier, lu en entier, sont fermés.
    assert_eq!(descriptors(child.pid()), [(0, PIPE), (1, PIPE), (2, VNODE)]);
}

/// Un flux `.sup` d'une image unie de 8 x 4 pixels, affichée de 1 à 2,5 s.
fn sup_file() -> Vec<u8> {
    let window = [&[1, 0][..], &[0, 100, 0, 100, 0, 8, 0, 4]].concat();
    let palette = [0, 0, 0, 16, 128, 128, 0, 1, 235, 128, 128, 255];
    let row = [0x00, 0x88, 1, 0, 0];
    let object = [&[0, 0, 0, 0xC0, 0, 0, 24, 0, 8, 0, 4][..], &row.repeat(4)].concat();
    let screen = [0x07, 0x80, 0x04, 0x38, 0x10];
    let shown = [&screen[..], &[0, 1, 0x80, 0, 0, 1], &[0, 0, 0, 0, 0, 100, 0, 100]].concat();
    let cleared = [&screen[..], &[0, 2, 0, 0, 0, 0]].concat();

    let mut sup = Vec::new();
    for (time_ms, kind, payload) in [
        (1_000u32, 0x16, &shown[..]),
        (1_000, 0x17, &window),
        (1_000, 0x14, &palette),
        (1_000, 0x15, &object),
        (1_000, 0x80, &[]),
        (2_500, 0x16, &cleared),
        (2_500, 0x80, &[]),
    ] {
        sup.extend(b"PG");
        sup.extend((time_ms * 90).to_be_bytes());
        sup.extend(0u32.to_be_bytes());
        sup.push(kind);
        sup.extend(u16::try_from(payload.len()).expect("segment court").to_be_bytes());
        sup.extend(payload);
    }
    sup
}

const VNODE: u32 = 1;
const SOCKET: u32 = 2;
const PIPE: u32 = 6;

/// `struct proc_fdinfo` de `<sys/proc_info.h>`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FdInfo {
    fd: i32,
    kind: u32,
}

unsafe extern "C" {
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut std::ffi::c_void, size: i32) -> i32;
}

/// Les descripteurs ouverts de `pid`, numéro et nature, demandés au système.
fn descriptors(pid: i32) -> Vec<(i32, u32)> {
    const PROC_PIDLISTFDS: i32 = 1;
    let mut infos = [FdInfo::default(); 64];
    // SAFETY : tampon possédé, de la taille annoncée.
    let read = unsafe {
        proc_pidinfo(pid, PROC_PIDLISTFDS, 0, infos.as_mut_ptr().cast(), size_of_val(&infos).try_into().unwrap())
    };
    let count = usize::try_from(read).expect("descripteurs") / size_of::<FdInfo>();
    assert!((1..infos.len()).contains(&count), "{count} descripteurs");
    let mut found: Vec<_> = infos[..count].iter().map(|info| (info.fd, info.kind)).collect();
    found.sort_unstable();
    found
}

/// L'autre bout de la liaison : ce que verra le fils de décodage, règles du contrat comprises.
struct Decoder {
    session: PacketSession,
    input: File,
    output: File,
}

impl Decoder {
    /// Lance le fils de lecture continue et lui ouvre `file`.
    fn play(file: &File) -> (DemuxChild, ProbeInfo, Decoder) {
        let (for_demuxer, for_decoder) = packet_link().expect("liaison");
        let spec = spec(ChildRole::Analyze, &["--demux-stream"]);
        let mut child = launcher().supervise_demux(&spec, for_demuxer, Timeouts::default()).expect("fils confiné");
        let hello = Event::Message(Message::Hello { role: Role::Analyze });
        assert_eq!(child.next_event(LIMIT), Some(hello));
        child.open(file, 1, 0).expect("ouverture");
        let info = match child.next_event(LIMIT) {
            Some(Event::Message(Message::Probe(info))) => info,
            other => panic!("sonde attendue, reçu {other:?}"),
        };
        let (input, output) = for_decoder.into_files_for_test();
        let mut decoder = Decoder { session: PacketSession::new(), input, output };
        assert_eq!(decoder.receive(), PacketMessage::Hello { role: Role::Analyze });
        (child, info, decoder)
    }

    fn receive(&mut self) -> PacketMessage {
        let message = read_packet_message(&mut self.input).expect("paquet lisible").expect("liaison fermée");
        self.session.receive(&message).expect("ordre du contrat");
        self.grant(self.session.epoch().unwrap_or(1), 1, message.queued_bytes().max(1));
        message
    }

    fn grant(&mut self, epoch: u32, packets: usize, bytes: usize) {
        let credit = PacketMessage::Credit { epoch, packets: packets as u32, bytes: bytes as u32 };
        write_packet_message(&mut self.output, &credit).expect("crédit");
    }

    /// Les images de l'époque `epoch`, jusqu'à la fin du fichier.
    fn images(&mut self, epoch: u32) -> Vec<VideoPacket> {
        let mut images = Vec::new();
        loop {
            match self.receive() {
                PacketMessage::VideoPacket(image) if image.epoch == epoch => images.push(image),
                PacketMessage::Eos { epoch: ended } if ended == epoch => return images,
                // Fin de l'époque précédente et en-tête de la nouvelle.
                PacketMessage::StreamInit(_) | PacketMessage::Cancel { .. } | PacketMessage::VideoPacket(_) => {}
                PacketMessage::Eos { .. } => {}
                other => panic!("{other:?}"),
            }
        }
    }
}

#[test]
fn chaque_conteneur_se_lit_en_continu_et_se_deplace_sous_confinement() {
    let scratch = Scratch::new("continu");
    let avi = build_synth_avi(&SynthAviSpec { frames: synth_frames(300, 25), ..Default::default() });
    for (name, bytes) in [
        ("h264.mov", reference_mov_h264()),
        ("h264.mkv", reference_mkv_h264()),
        ("hevc.mkv", reference_mkv_hevc()),
        ("h264.avi", avi),
    ] {
        let (mut child, info, mut decoder) = Decoder::play(&scratch.file(name, &bytes));
        assert_eq!(Ok(info), expected(&bytes), "{name}");
        let all = decoder.images(1);
        assert!(all.len() > 10 && all[0].is_keyframe, "{name} : {} images", all.len());

        // Retour en arrière après la fin : la même suite, depuis l'image clé qui précède.
        let target_us = all[all.len() / 2].pts_us;
        child.seek(2, SeekMode::Precise, target_us).expect("saut");
        // Un saut annule les crédits : le décodeur ouvre lui-même la nouvelle époque.
        decoder.grant(2, MAX_PACKET_QUEUE_ITEMS, MAX_PACKET_QUEUE_BYTES);
        let rest = decoder.images(2);
        assert!(rest[0].is_keyframe && rest[0].pts_us <= target_us, "{name}");
        let tail = &all[all.len() - rest.len()..];
        assert!(rest.iter().zip(tail).all(|(a, b)| (a.pts_us, &a.data) == (b.pts_us, &b.data)), "{name}");

        // Le départ du décodeur arrête l'analyse.
        drop(decoder);
        assert!(matches!(child.next_event(LIMIT), Some(Event::Failed(Failure::Exited(_)))), "{name}");
    }
}

#[test]
fn un_fichier_illisible_est_refuse_en_lecture_continue_comme_a_la_sonde() {
    let scratch = Scratch::new("continu-refus");
    let (for_demuxer, _for_decoder) = packet_link().expect("liaison");
    let spec = spec(ChildRole::Analyze, &["--demux-stream"]);
    let mut child = launcher().supervise_demux(&spec, for_demuxer, Timeouts::default()).expect("fils confiné");
    assert!(matches!(child.next_event(LIMIT), Some(Event::Message(Message::Hello { .. }))));
    child.open(&scratch.file("faux.mp4", b"ZZ-TEST"), 1, 0).expect("ouverture");
    let Some(Event::Failed(Failure::Reported(code))) = child.next_event(LIMIT) else { panic!("erreur attendue") };
    assert_eq!(Err(Failure::Reported(code)), expected(b"ZZ-TEST"));
}
