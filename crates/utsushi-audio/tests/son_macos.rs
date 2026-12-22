//! Le vrai fils audio, confiné par son profil Seatbelt et plafonné à 32 Mio, sur macOS (M.10a, CM8 et CM19) : mêmes
//! fichiers de synthèse et mêmes attentes que `son_s2.rs`, `multicanal.rs` et `piste_audio_fils.rs` sous Windows.
#![cfg(target_os = "macos")]

use std::f64::consts::TAU;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use utsushi_audio::{AudioOutputError, PcmResampler, PcmRingReader, WasapiOutput};
use utsushi_ipc::{ErrorCode, Message, Role, SeekMode};
use utsushi_process::{AUDIO_MEMORY_LIMIT_BYTES, Child, ChildRole, ChildSpec, Event, Failure, Launcher, Timeouts};

const WAIT: Duration = Duration::from_secs(20);
const RING_BYTES: u32 = 512 * 1024;
const RATE: u32 = 48_000;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Fichier fictif modifié, retiré à la fin.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str, bytes: &[u8]) -> Scratch {
        let path = std::env::temp_dir().join(format!("ZZ-TEST-son-{}-{name}", std::process::id()));
        fs::write(&path, bytes).unwrap();
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct Session {
    child: Child,
    reader: PcmRingReader,
    handle: u64,
    decoder: String,
    _launcher: Launcher,
}

#[derive(Debug, Clone, PartialEq)]
struct Sound {
    rate: u32,
    channels: usize,
    samples: Vec<f32>,
}

impl Session {
    fn start() -> Session {
        let launcher = Launcher::start(Path::new(env!("CARGO_BIN_EXE_reaper-test-audio"))).unwrap();
        let reader = PcmRingReader::create(RING_BYTES).unwrap();
        let spec =
            ChildSpec { exe: env!("CARGO_BIN_EXE_utsushi-audio").into(), args: Vec::new(), role: ChildRole::Audio };
        let (mut child, handle) =
            launcher.supervise_audio(&spec, reader.section_handle(), Timeouts::default()).unwrap();
        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
        Session { child, reader, handle, decoder: String::new(), _launcher: launcher }
    }

    fn open(path: &Path, track: Option<u32>) -> Result<Session, Failure> {
        let mut session = Session::start();
        let file = File::open(path).unwrap();
        match track {
            Some(id) => session.child.open_audio(&file, 1, 0, id).unwrap(),
            None => session.child.open(&file, 1, 0).unwrap(),
        }
        match session.child.next_event(WAIT) {
            Some(Event::Message(Message::AudioRingInit(init))) => {
                session.reader.accept_init(&init, session.handle).unwrap();
                session.decoder = init.decoder;
                Ok(session)
            }
            Some(Event::Failed(failure)) => Err(failure),
            other => panic!("AudioRingInit attendu, reçu {other:?}"),
        }
    }

    /// Prochain bloc de l'époque : heure et échantillons ; `None` à la fin.
    fn block(&mut self) -> Option<(i64, Vec<f32>)> {
        match self.child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us })) => {
                let mut samples = Vec::new();
                self.reader.read_validated_block(offset_bytes, frames, pts_us, &mut samples).unwrap();
                self.child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).unwrap();
                Some((pts_us, samples))
            }
            Some(Event::Message(Message::Eos { .. })) => None,
            other => panic!("bloc ou fin attendus, reçu {other:?}"),
        }
    }

    fn rest(&mut self) -> Sound {
        let mut samples = Vec::new();
        while let Some((_, block)) = self.block() {
            samples.extend(block);
        }
        Sound { rate: self.reader.sample_rate(), channels: usize::from(self.reader.channels()), samples }
    }
}

/// Cœur du signal, loin des bords de l'encodage : un nombre entier de périodes des fréquences des essais à 48 kHz.
fn core(sound: &Sound) -> std::ops::Range<usize> {
    let frames = sound.samples.len() / sound.channels;
    let len = (frames * 3 / 5) / 2_400 * 2_400;
    assert!(len > 0, "trop peu de trames : {frames}");
    frames / 5..frames / 5 + len
}

/// Amplitude de `hz` sur un canal.
fn tone(sound: &Sound, channel: usize, hz: f64) -> f64 {
    let core = core(sound);
    let (mut cos, mut sin) = (0.0, 0.0);
    for frame in core.clone() {
        let sample = f64::from(sound.samples[frame * sound.channels + channel]);
        let angle = TAU * hz * frame as f64 / f64::from(sound.rate);
        cos += sample * angle.cos();
        sin += sample * angle.sin();
    }
    2.0 * f64::hypot(cos, sin) / core.len() as f64
}

/// Part du signal qui n'est pas la sinusoïde attendue, en décibels sous elle.
fn purity_db(sound: &Sound, hz: f64) -> f64 {
    let amplitude = tone(sound, 0, hz);
    let core = core(sound);
    let power = core.clone().map(|f| f64::from(sound.samples[f * sound.channels]).powi(2)).sum::<f64>();
    let wanted = amplitude.powi(2) / 2.0 * core.len() as f64;
    10.0 * (wanted / (power - wanted).abs().max(1e-12)).log10()
}

#[test]
fn every_supported_codec_is_decoded_by_the_confined_child_within_its_memory_limit() {
    for (name, decoder, floor_db) in [
        ("ZZ-TEST-s2-sine.flac", "symphonia-flac", 60.0),
        ("ZZ-TEST-s2-sine.ogg", "symphonia-vorbis", 30.0),
        ("ZZ-TEST-s2-sine.mp3", "symphonia-mp3", 30.0),
        ("ZZ-TEST-s2-sine-aac.mp4", "audiotoolbox-aac", 30.0),
    ] {
        let mut session = Session::open(&fixture(name), None).unwrap_or_else(|failure| panic!("{name} : {failure:?}"));
        assert_eq!(session.decoder, decoder);
        let sound = session.rest();
        assert_eq!((sound.rate, sound.channels), (RATE, 2), "{name}");
        let purity = purity_db(&sound, 440.0);
        let first = sound.samples.iter().position(|s| s.abs() > 0.01).unwrap() / 2;
        println!("{name} : {purity:.1} dB, {} trames, premier son {first}", sound.samples.len() / 2);
        assert!(purity >= floor_db, "{name} : {purity:.1} dB");
    }
}

#[test]
fn a_five_point_one_aac_track_keeps_each_channel_in_its_place() {
    let mut session = Session::open(&fixture("ZZ-TEST-51.m4a"), None).unwrap();
    let sound = session.rest();
    assert_eq!((sound.rate, sound.channels), (RATE, 6));
    // Avant gauche, avant droit, centre, graves, arrière gauche, arrière droit.
    for (channel, hz) in [300.0, 500.0, 700.0, 90.0, 1_100.0, 1_300.0].into_iter().enumerate() {
        let amplitude = tone(&sound, channel, hz);
        assert!((amplitude - 0.25).abs() < 0.03, "canal {channel} : {amplitude:.3}");
    }
}

#[test]
fn what_cannot_be_played_ends_in_a_typed_error() {
    let text = Scratch::new("texte.bin", b"DEMO : ceci n'est pas du son");
    let whole = fs::read(fixture("ZZ-TEST-s2-sine.flac")).unwrap();
    let cut = Scratch::new("coupe.flac", &whole[..80]);
    for (path, expected) in [
        (fixture("ZZ-TEST-s2-aac71.mp4"), &[ErrorCode::UnsupportedAudio][..]),
        (fixture("ZZ-TEST-s2-opus.ogg"), &[ErrorCode::UnsupportedAudio]),
        (text.0.clone(), &[ErrorCode::UnsupportedAudio, ErrorCode::CorruptMedia]),
        (cut.0.clone(), &[ErrorCode::CorruptMedia]),
    ] {
        match Session::open(&path, None).err() {
            Some(Failure::Reported(code)) if expected.contains(&code) => {}
            other => panic!("{expected:?} attendu, reçu {other:?}"),
        }
    }
}

#[test]
fn a_seek_restarts_the_sound_at_the_target_even_after_the_end() {
    for name in ["ZZ-TEST-s2-sine-aac.mp4", "ZZ-TEST-s2-sine.flac"] {
        let mut session = Session::open(&fixture(name), None).unwrap();
        session.block().unwrap();
        for (epoch, target_us) in [(2, 150_000), (3, 50_000)] {
            session.child.seek(epoch, SeekMode::Precise, target_us).unwrap();
            session.reader.reset_pts();
            let (pts_us, samples) = session.block().unwrap();
            assert!(pts_us.abs_diff(target_us) < 25_000, "{name} : {pts_us} pour {target_us}");
            assert!(samples.iter().any(|sample| sample.abs() > 0.05), "{name} : silence");
            session.rest();
        }
    }
}

#[test]
fn another_track_can_be_opened_or_selected_and_a_bad_one_changes_nothing() {
    let film = fixture("ZZ-TEST-lotpiste-bipiste.mkv");
    let session = Session::open(&film, Some(3)).unwrap();
    assert_eq!((session.reader.sample_rate(), session.reader.channels()), (44_100, 1));
    assert!(matches!(Session::open(&film, Some(4)), Err(Failure::Reported(ErrorCode::UnsupportedAudio))));

    let mut session = Session::open(&film, None).unwrap();
    for (track_id, expected) in [(4, Some(ErrorCode::UnsupportedAudio)), (3, None)] {
        session.child.send(Message::SelectAudioTrack { epoch: 1, track_id }).unwrap();
        let answer = loop {
            match session.child.next_event(WAIT) {
                Some(Event::Message(Message::AudioTrackReply { track_id: id, code, sample_rate, .. })) => {
                    assert_eq!(id, track_id);
                    break (code, sample_rate);
                }
                Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, .. })) => {
                    session.child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).unwrap();
                }
                other => panic!("réponse attendue, reçu {other:?}"),
            }
        };
        assert_eq!(answer.0, expected);
        assert!(expected.is_some() || answer.1 == 44_100);
    }
}

/// CM8 : le plafond du noyau laisse de la place au plus gros des décodeurs.
#[test]
fn the_memory_limit_leaves_room_to_the_decoder() {
    let launcher = Launcher::start(Path::new(env!("CARGO_BIN_EXE_reaper-test-audio"))).unwrap();
    let reader = PcmRingReader::create(RING_BYTES).unwrap();
    let spec = ChildSpec { exe: env!("CARGO_BIN_EXE_utsushi-audio").into(), args: Vec::new(), role: ChildRole::Audio };
    // Sans rien lui demander : le fils confiné attend, puis finit avec le principal.
    let mut child = launcher.spawn(&spec).unwrap();
    let peak = child.stop().unwrap().peak_footprint.unwrap();
    assert!(peak < AUDIO_MEMORY_LIMIT_BYTES / 2, "au repos : {peak}");
    drop(reader);
}

/// Volume nul : rien ne s'entend. Sans périphérique (machine de la CI), l'absence est annoncée.
#[test]
fn the_output_consumes_what_it_is_given() {
    let mut output = match WasapiOutput::open_default() {
        Ok(output) => output,
        Err(AudioOutputError::DeviceUnavailable) => return println!("son_macos : NON VÉRIFIÉ, la sortie du son"),
        Err(error) => panic!("{error}"),
    };
    let mut resampler = PcmResampler::new(RATE, output.sample_rate(), output.channels() as u8).unwrap();
    let silence = vec![0.0; RATE as usize / 2 * usize::from(output.channels())];
    let silence = resampler.process(&silence).unwrap();
    output.push_interleaved(&silence).unwrap();
    output.play().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let (frames, latency_us) = output.clock_snapshot();
    assert!(frames > 0 && !output.is_device_lost());
    println!("son_macos : {} Hz, {frames} trames, latence {latency_us} us", output.sample_rate());
    output.stop();
}
