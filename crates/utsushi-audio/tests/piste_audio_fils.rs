//! Tests du lot P.2b dans le vrai fils confiné AppContainer `utsushi.audio` : `OpenAudio`, `SelectAudioTrack` et
//! `AudioTrackReply` de bout en bout (fixture synthétique `ZZ-TEST-lotpiste-bipiste.mkv` : piste 2 stéréo 48 kHz par
//! défaut, piste 3 mono 44,1 kHz, piste 4 Opus illisible, piste 1 vidéo).
#![cfg(windows)]
#![allow(unsafe_code)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use utsushi_audio::PcmRingReader;
use utsushi_ipc::{ErrorCode, Message, Peer, Role, SeekMode};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, Event, Failure, Policies, Supervisor, Timeouts,
    ensure_appcontainer_profile, profile_ac_dir,
};

const WAIT: Duration = Duration::from_secs(20);
const RING_CAPACITY_BYTES: u32 = 256 * 1024;

fn supervisor() -> &'static Supervisor {
    static SUP: OnceLock<Supervisor> = OnceLock::new();
    SUP.get_or_init(|| Supervisor::new().expect("création Supervisor"))
}

struct StagedExe(PathBuf);

impl StagedExe {
    fn stage(tag: &str) -> Self {
        let src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-audio"));
        ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer");
        let dst = profile_ac_dir(&AppContainerProfile::AUDIO)
            .expect("dossier AC")
            .join(format!("ZZ-TEST-audio-piste-{tag}-{}.exe", std::process::id()));
        fs::copy(&src, &dst).expect("copie de l'exécutable");
        Self(dst)
    }
}

impl Drop for StagedExe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn fixture() -> File {
    File::open(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ZZ-TEST-lotpiste-bipiste.mkv"))
        .expect("fixture")
}

struct Session {
    child: Child,
    reader: PcmRingReader,
    expected_handle: u64,
    block: Vec<f32>,
    ring_init: Option<utsushi_ipc::AudioRingInit>,
}

fn start(exe: &StagedExe) -> Session {
    let reader = PcmRingReader::create(RING_CAPACITY_BYTES).expect("section PCM");
    let spec = ChildSpec {
        exe: exe.0.clone(),
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    };
    let (mut child, expected_handle) = supervisor()
        .spawn_with_section(&spec, Peer::Audio, reader.section_handle(), reader.capacity_bytes(), Timeouts::default())
        .expect("spawn");
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));
    Session { child, reader, expected_handle, block: Vec::new(), ring_init: None }
}

impl Session {
    /// Attend `AudioRingInit` et rend (fréquence, canaux).
    fn init(&mut self) -> Result<(u32, u8), Failure> {
        match self.child.next_event(WAIT) {
            Some(Event::Message(Message::AudioRingInit(init))) => {
                let format = self.reader.accept_init(&init, self.expected_handle).expect("AudioRingInit valide");
                self.ring_init = Some(init);
                Ok((format.sample_rate(), format.channels()))
            }
            Some(Event::Failed(f)) => Err(f),
            other => panic!("AudioRingInit attendu, reçu {other:?}"),
        }
    }

    /// Lit un bloc (le libère) et rend son nombre de trames ; panique sur autre chose qu'un bloc.
    fn next_block_frames(&mut self) -> u32 {
        self.next_block().0
    }

    /// Lit un bloc (le libère) : trames et échantillons entrelacés.
    fn next_block(&mut self) -> (u32, Vec<f32>) {
        match self.child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, pts_us })) => {
                let samples = self
                    .reader
                    .read_validated_block(offset_bytes, frames, pts_us, &mut self.block)
                    .expect("bloc valide")
                    .samples()
                    .to_vec();
                self.child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("release");
                (frames, samples)
            }
            other => panic!("bloc attendu, reçu {other:?}"),
        }
    }

    /// Lit jusqu'à la réponse à une sélection (en libérant les blocs rencontrés).
    fn reply(&mut self) -> Message {
        loop {
            match self.child.next_event(WAIT) {
                Some(Event::Message(reply @ Message::AudioTrackReply { .. })) => return reply,
                Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, .. })) => {
                    self.child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("release");
                }
                other => panic!("réponse attendue, reçu {other:?}"),
            }
        }
    }
}

/// GIVEN `OpenAudio` sur la piste 3 THEN le fils annonce le format de cette piste (mono 44,1 kHz) et joue.
#[test]
fn given_open_audio_with_a_track_when_opened_then_that_track_plays() {
    let exe = StagedExe::stage("open3");
    let mut s = start(&exe);
    s.child.open_audio(&fixture(), 1, 0, 3).expect("OpenAudio");
    assert_eq!(s.init().expect("init"), (44_100, 1));
    assert!(s.next_block_frames() > 0);
    s.child.stop();
}

/// Critère 2.2/2.3 (ouverture) : piste Opus, vidéo ou inexistante THEN échec typé annoncé, jamais de silence.
#[test]
fn given_open_audio_with_a_bad_track_when_opened_then_typed_failure() {
    for (tag, id) in [("opus", 4u32), ("video", 1), ("absent", 99)] {
        let exe = StagedExe::stage(tag);
        let mut s = start(&exe);
        s.child.open_audio(&fixture(), 1, 0, id).expect("OpenAudio");
        match s.init() {
            Err(Failure::Reported(ErrorCode::UnsupportedAudio)) => {}
            other => panic!("{tag} : UnsupportedAudio attendu, reçu {other:?}"),
        }
    }
}

/// Critère 2.1 : GIVEN la piste par défaut en lecture WHEN la piste 3 est choisie THEN réponse positive au nouveau
/// format et les blocs continuent.
#[test]
fn given_a_playing_track_when_selecting_another_then_reply_with_the_new_format_and_playback_continues() {
    let exe = StagedExe::stage("select");
    let mut s = start(&exe);
    s.child.open(&fixture(), 1, 0).expect("Open");
    assert_eq!(s.init().expect("init"), (48_000, 2));
    s.next_block_frames();
    s.child.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }).expect("sélection");
    assert_eq!(
        s.reply(),
        Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 44_100, channels: 1 }
    );
    // Le principal adopte le nouveau format du tampon (ce que fera M.1), puis lit la piste 3 : mono, 880 Hz, 44,1 kHz.
    let mut init = s.ring_init.clone().expect("init");
    (init.sample_rate, init.channels) = (44_100, 1);
    s.reader.accept_init(&init, s.expected_handle).expect("nouveau format");
    let mut tone = Vec::new();
    for _ in 0..10 {
        tone.extend(s.next_block().1);
    }
    let crossings = tone.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    let hz = crossings as f64 * 44_100.0 / tone.len() as f64;
    assert!((hz - 880.0).abs() < 40.0, "fréquence après bascule : {hz}");
    s.child.stop();
}

/// Après la fin du flux, le changement de piste reste possible : le fils relit la nouvelle piste. C'est ce qui permet
/// de revenir d'une piste finie avant le film à une piste plus longue.
#[test]
fn given_the_end_of_stream_when_selecting_a_track_then_it_switches_and_plays_again() {
    let exe = StagedExe::stage("apres-eos");
    let mut s = start(&exe);
    s.child.open(&fixture(), 1, 0).expect("Open");
    s.init().expect("init");
    loop {
        match s.child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, .. })) => {
                s.child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("release");
            }
            Some(Event::Message(Message::Eos { epoch: 1 })) => break,
            other => panic!("bloc ou Eos attendu, reçu {other:?}"),
        }
    }
    // Une piste illisible est refusée et le fils reste à l'écoute.
    s.child.send(Message::SelectAudioTrack { epoch: 1, track_id: 4 }).expect("sélection");
    assert!(matches!(s.reply(), Message::AudioTrackReply { code: Some(ErrorCode::UnsupportedAudio), .. }));
    s.child.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }).expect("sélection");
    assert_eq!(
        s.reply(),
        Message::AudioTrackReply { epoch: 1, track_id: 3, code: None, sample_rate: 44_100, channels: 1 }
    );
    let mut init = s.ring_init.clone().expect("init");
    (init.sample_rate, init.channels) = (44_100, 1);
    s.reader.accept_init(&init, s.expected_handle).expect("nouveau format");
    s.child.seek(2, SeekMode::Precise, 0).expect("saut");
    assert!(s.next_block_frames() > 0);
    s.child.stop();
}

/// Après la fin du flux, la bascule acceptée relance la lecture d'elle-même : le principal n'a pas à sauter.
#[test]
fn given_the_end_of_stream_when_a_switch_is_accepted_then_the_child_reads_on_without_a_seek() {
    let exe = StagedExe::stage("apres-eos-sans-saut");
    let mut s = start(&exe);
    s.child.open(&fixture(), 1, 0).expect("Open");
    s.init().expect("init");
    loop {
        match s.child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch, offset_bytes, frames, .. })) => {
                s.child.send(Message::AudioBlockRelease { epoch, offset_bytes, frames }).expect("release");
            }
            Some(Event::Message(Message::Eos { epoch: 1 })) => break,
            other => panic!("bloc ou Eos attendu, reçu {other:?}"),
        }
    }
    s.child.send(Message::SelectAudioTrack { epoch: 1, track_id: 3 }).expect("sélection");
    assert!(matches!(s.reply(), Message::AudioTrackReply { code: None, .. }));
    // Il envoie des blocs, ou aussitôt la fin si la nouvelle piste n'en a plus. Faute de saut, le principal refuse ce
    // message (le lecteur, lui, saute à la réponse) : seul compte ici que le fils ne reste pas muet, à attendre.
    let next = s.child.next_event(WAIT);
    assert!(next.is_some(), "le fils attend encore après une bascule acceptée");
    s.child.stop();
}

/// Critère 2.2/2.3 : GIVEN la lecture WHEN une piste illisible, vidéo ou inexistante est choisie THEN réponse typée,
/// lecture inchangée, fils vivant.
#[test]
fn given_a_playing_track_when_selecting_a_bad_track_then_typed_reply_and_the_child_survives() {
    let exe = StagedExe::stage("refus");
    let mut s = start(&exe);
    s.child.open(&fixture(), 1, 0).expect("Open");
    assert_eq!(s.init().expect("init"), (48_000, 2));
    s.next_block_frames();
    for id in [4u32, 1, 99] {
        s.child.send(Message::SelectAudioTrack { epoch: 1, track_id: id }).expect("sélection");
        assert_eq!(
            s.reply(),
            Message::AudioTrackReply {
                epoch: 1,
                track_id: id,
                code: Some(ErrorCode::UnsupportedAudio),
                sample_rate: 0,
                channels: 0
            },
            "{id}"
        );
    }
    assert!(s.next_block_frames() > 0, "la lecture continue");
    s.child.stop();
}

/// Critère 2.4 : le principal refuse d'émettre un identifiant nul ou une époque erronée ; le fils n'en voit rien.
#[test]
fn given_a_forged_selection_when_sent_then_refused_before_the_child_and_the_child_survives() {
    let exe = StagedExe::stage("forge");
    let mut s = start(&exe);
    s.child.open(&fixture(), 1, 0).expect("Open");
    s.init().expect("init");
    s.next_block_frames();
    assert!(s.child.send(Message::SelectAudioTrack { epoch: 1, track_id: 0 }).is_err());
    assert!(s.child.send(Message::SelectAudioTrack { epoch: 7, track_id: 3 }).is_err());
    assert!(s.next_block_frames() > 0);
    s.child.stop();
}
