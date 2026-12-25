//! Aides des tests du moteur : vrais fils (décodage et analyse) construits par cargo si besoin, vidéos de synthèse
//! générées par l'encodeur de Media Foundation (aucun fichier personnel), mesure des événements du moteur.
#![allow(dead_code)]

#[cfg(windows)]
pub mod proc_tree;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use utsushi_app::engine::{Command, Engine, EngineConfig, Event};
use utsushi_media::Runtime;
use utsushi_media::synth::{Matrix, Spec, VideoCodec, generate};
use utsushi_process::{
    AppContainerProfile, Timeouts, ensure_appcontainer_profile, is_exe_readable_by_appcontainer, profile_ac_dir,
};
use utsushi_render::ColorSetting;

/// Attente maximale d'un événement dans les tests.
pub const WAIT: Duration = Duration::from_secs(30);

/// H.264 de synthèse de 10 s à 30 i/s, 640 x 360.
pub const SHORT: Spec = Spec::new(VideoCodec::H264, 640, 360, 30, 300);
/// H.264 de synthèse de 20 s à 30 i/s.
pub const LONG: Spec = Spec::new(VideoCodec::H264, 640, 360, 30, 600);
pub const HEVC: Spec = Spec::new(VideoCodec::Hevc, 640, 360, 30, 60);

fn target_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("exécutable du test");
    // L'exécutable de test est rangé sous target/<profil>/ (deps/ ou build/<crate>/<hash>/ selon la version de cargo) :
    // on remonte jusqu'au dossier du profil.
    exe.ancestors()
        .find(|dir| dir.file_name().is_some_and(|n| n == "debug" || n == "release"))
        .expect("dossier du profil de build")
        .to_path_buf()
}

/// Construit les deux fils s'ils manquent (le test ne les reçoit pas de cargo : ce sont les binaires d'autres crates).
pub fn child_exe(name: &str) -> PathBuf {
    static BUILD: Mutex<()> = Mutex::new(());
    let dir = target_dir();
    let path = dir.join(format!("{name}.exe"));
    let _guard = BUILD.lock().unwrap_or_else(|p| p.into_inner());
    if !path.exists() {
        let release = dir.ends_with("release");
        let mut build = std::process::Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        build.args(["build", "--locked", "-p", "utsushi-media", "-p", "utsushi-analyze", "-p", "utsushi-audio"]);
        if release {
            build.arg("--release");
        }
        assert!(build.status().expect("cargo").success(), "construction des fils impossible");
    }
    assert!(path.exists(), "{} introuvable : lancer `cargo build --workspace` d'abord", path.display());
    path
}

/// Garde-fou en lecture seule pour les tests de bout en bout qui lancent `utsushi.exe` depuis `target\<profil>` :
/// echoue tot et clairement si les fils ne portent pas l'ACE `*S-1-15-2-1:(RX)` (sinon les fils tombent en
/// `SandboxFolderUnreadable` et les tests qui verifient l'absence de fichier passent en silence).
pub fn assert_children_readable_by_appcontainer() {
    for (name, profile) in [
        ("utsushi-decode", AppContainerProfile::DECODE),
        ("utsushi-analyze-child", AppContainerProfile::ANALYZE),
        ("utsushi-audio", AppContainerProfile::AUDIO),
    ] {
        let exe = child_exe(name);
        let readable = is_exe_readable_by_appcontainer(&exe, &profile)
            .unwrap_or_else(|e| panic!("controle ACL AppContainer impossible sur {}: {e}", exe.display()));
        assert!(
            readable,
            "SandboxFolderUnreadable : {} n'est pas lisible par AppContainer ({}). \
             Poser l'ACE RX *S-1-15-2-1 sur target\\debug et target\\release (ne jamais toucher a target\\tmp) : \
             icacls target\\debug /grant *S-1-15-2-1:(OI)(CI)RX",
            exe.display(),
            profile.name()
        );
    }
}

const SYNTH_CHILD_OUT_ENV: &str = "UTSUSHI_TEST_SYNTH_OUT";
const SYNTH_CHILD_SPEC_ENV: &str = "UTSUSHI_TEST_SYNTH_SPEC";
const SYNTH_CHILD_TEST: &str = "commun::utsushi_generate_synth_video_child";

pub fn encode_spec(spec: &Spec) -> String {
    let codec = match spec.codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "hevc",
    };
    let matrix = match spec.matrix {
        Matrix::Bt709 => "bt709",
        Matrix::Bt601 => "bt601",
    };
    let tagged = u8::from(spec.tagged);
    format!(
        "{codec}:{}:{}:{}:{}:{matrix}:{tagged}:{}:{}:{}",
        spec.width, spec.height, spec.fps, spec.frames, spec.sar.0, spec.sar.1, spec.rotation_degrees
    )
}

pub fn decode_spec(raw: &str) -> Result<Spec, String> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() != 10 {
        return Err(format!("spec synthétique invalide (10 champs attendus, {} reçus) : {raw}", parts.len()));
    }
    let codec = match parts[0] {
        "h264" => VideoCodec::H264,
        "hevc" => VideoCodec::Hevc,
        other => return Err(format!("codec inconnu : {other}")),
    };
    let parse_u32 = |field: &str, value: &str| -> Result<u32, String> {
        value.parse::<u32>().map_err(|e| format!("{field} invalide ({value}) : {e}"))
    };
    let width = parse_u32("width", parts[1])?;
    let height = parse_u32("height", parts[2])?;
    let fps = parse_u32("fps", parts[3])?;
    let frames = parse_u32("frames", parts[4])?;
    let matrix = match parts[5] {
        "bt709" => Matrix::Bt709,
        "bt601" => Matrix::Bt601,
        other => return Err(format!("matrice inconnue : {other}")),
    };
    let tagged = match parts[6] {
        "1" => true,
        "0" => false,
        other => return Err(format!("tagged invalide : {other}")),
    };
    let sar_num = parse_u32("sar_num", parts[7])?;
    let sar_den = parse_u32("sar_den", parts[8])?;
    let rotation_degrees = parse_u32("rotation_degrees", parts[9])?;
    Ok(Spec { codec, width, height, fps, frames, matrix, tagged, sar: (sar_num, sar_den), rotation_degrees })
}

/// Vidéo de synthèse décrite par `spec`, générée au premier besoin dans un sous-processus isolé
/// (afin que le processus de test qui mesure ses poignées ne charge jamais Media Foundation)
/// et gardée dans le dossier de build.
pub fn video(spec: Spec) -> PathBuf {
    static GENERATION: Mutex<()> = Mutex::new(());
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("utsushi-app-videos");
    let path = dir.join(spec.file_name());
    let _guard = GENERATION.lock().unwrap_or_else(|p| p.into_inner());
    if path.exists() {
        return path;
    }
    std::fs::create_dir_all(&dir).expect("dossier des vidéos");
    let partial = dir.join(format!("partial-{}-{}", std::process::id(), spec.file_name()));
    let _ = std::fs::remove_file(&partial);

    let exe = std::env::current_exe().expect("exécutable du test");
    let output = std::process::Command::new(exe)
        .args(["--exact", "--ignored", "--nocapture", "--test-threads=1", SYNTH_CHILD_TEST])
        .env(SYNTH_CHILD_OUT_ENV, &partial)
        .env(SYNTH_CHILD_SPEC_ENV, encode_spec(&spec))
        .output()
        .expect("lancement du sous-processus de génération synthétique");
    if !output.status.success() {
        let _ = std::fs::remove_file(&partial);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!("génération synthétique de {spec} échouée ({}) :\nstdout:\n{stdout}\nstderr:\n{stderr}", output.status);
    }
    assert!(partial.exists(), "le sous-processus de génération n'a pas créé {}", partial.display());
    if let Err(e) = std::fs::rename(&partial, &path) {
        let _ = std::fs::remove_file(&partial);
        assert!(path.exists(), "rangement de {} vers {} : {e}", partial.display(), path.display());
    }
    path
}

#[test]
#[ignore = "helper interne invoqué en sous-processus par commun::video"]
fn utsushi_generate_synth_video_child() {
    let Some(out) = std::env::var_os(SYNTH_CHILD_OUT_ENV) else {
        return;
    };
    let raw_spec = std::env::var(SYNTH_CHILD_SPEC_ENV).expect("variable de spécification synthétique manquante");
    let spec = decode_spec(&raw_spec).unwrap_or_else(|e| panic!("{e}"));
    let _runtime = Runtime::start().expect("Media Foundation");
    generate(Path::new(&out), &spec).unwrap_or_else(|e| panic!("{e}"));
}

/// Dossier de travail d'un test, supprimé à la fin (sauf échec).
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Scratch {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier de travail");
        Scratch(dir)
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("écriture");
        path
    }

    pub fn dir(&self) -> &Path {
        &self.0
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    pub fn copy_of(&self, name: &str, source: &Path) -> PathBuf {
        let path = self.0.join(name);
        std::fs::copy(source, &path).expect("copie");
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Copie un exécutable fils dans le dossier `AC` de son profil AppContainer (emplacement déjà lisible/exécutable
/// par ce profil, sans aucune modification d'ACL, D10), et supprime ce dossier temporaire à la destruction.
struct StagedChildren {
    dirs: Vec<PathBuf>,
}

impl StagedChildren {
    fn stage_trio(analyze_src: &Path, decode_src: &Path, audio_src: &Path) -> (Self, PathBuf, PathBuf, PathBuf) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();

        let (analyze_dir, analyze_exe) =
            stage_for_profile(&AppContainerProfile::ANALYZE, analyze_src, &format!("ZZ-TEST-moteur-a-{pid}-{seq}"));
        let (decode_dir, decode_exe) =
            stage_for_profile(&AppContainerProfile::DECODE, decode_src, &format!("ZZ-TEST-moteur-d-{pid}-{seq}"));
        let (audio_dir, audio_exe) =
            stage_for_profile(&AppContainerProfile::AUDIO, audio_src, &format!("ZZ-TEST-moteur-s-{pid}-{seq}"));

        (Self { dirs: vec![analyze_dir, decode_dir, audio_dir] }, analyze_exe, decode_exe, audio_exe)
    }
}

impl Drop for StagedChildren {
    fn drop(&mut self) {
        for dir in &self.dirs {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn stage_for_profile(profile: &AppContainerProfile, src: &Path, tag: &str) -> (PathBuf, PathBuf) {
    ensure_appcontainer_profile(profile).expect("profil AppContainer");
    let dir = profile_ac_dir(profile).expect("dossier AC du profil").join(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dossier stage");
    let file_name = src.file_name().expect("nom de fichier exécutable");
    let dst = dir.join(file_name);
    std::fs::copy(src, &dst).expect("copie exécutable dans le dossier AC");
    (dir, dst)
}

/// Un moteur et ses événements.
pub struct Harness {
    pub engine: Engine,
    pub events: Receiver<Event>,
    serial: u32,
    _staged: StagedChildren,
}

impl Harness {
    pub fn new() -> Harness {
        Harness::with_decoder(child_exe("utsushi-decode"))
    }

    /// `decoder` : l'exécutable du fils de décodage (une copie renommée permet de le tuer sans toucher aux autres tests).
    pub fn with_decoder(decoder: PathBuf) -> Harness {
        let analyze_src = child_exe("utsushi-analyze-child");
        let audio_src = child_exe("utsushi-audio");
        let (staged, analyze_exe, decode_exe, audio_exe) =
            StagedChildren::stage_trio(&analyze_src, &decoder, &audio_src);
        let config = EngineConfig {
            decode_exe,
            analyze_exe,
            audio_exe,
            timeouts: Timeouts::default(),
            color: ColorSetting::Auto,
            window: None,
        };
        let (tx, events) = mpsc::channel();
        let engine = Engine::start(config, move |event| {
            let _ = tx.send(event);
        })
        .expect("moteur");
        Harness { engine, events, serial: 0, _staged: staged }
    }

    pub fn serial(&self) -> u32 {
        self.serial
    }

    pub fn open(&mut self, path: &Path) {
        self.open_resuming(path, None);
    }

    /// Ouvre un fichier qui a une position de reprise gardée.
    pub fn open_resuming(&mut self, path: &Path, resume_secs: Option<u32>) {
        self.open_at(path, resume_secs, None);
    }

    pub fn open_at(&mut self, path: &Path, resume_secs: Option<u32>, intro_secs: Option<u32>) {
        self.serial += 1;
        self.engine.send(Command::Open { path: path.to_path_buf(), serial: self.serial, resume_secs, intro_secs });
    }

    pub fn seek(&mut self, target_us: i64) {
        self.serial += 1;
        self.engine.send(Command::Seek { target_us, serial: self.serial });
    }

    /// Prochain événement, au plus `limit` d'attente.
    pub fn next(&self, limit: Duration) -> Option<Event> {
        self.events.recv_timeout(limit).ok()
    }

    /// Attend un événement qui satisfait `wanted` ; les autres sont rendus dans l'ordre avec lui.
    pub fn wait_for(&self, limit: Duration, mut wanted: impl FnMut(&Event) -> bool) -> Vec<Event> {
        let end = Instant::now() + limit;
        let mut seen = Vec::new();
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.events.recv_timeout(left) {
                Ok(event) => {
                    let hit = wanted(&event);
                    seen.push(event);
                    if hit {
                        return seen;
                    }
                }
                Err(_) => panic!("événement attendu non reçu en {limit:?} ; reçus : {seen:?}"),
            }
        }
    }

    /// Les événements reçus pendant `duration`.
    pub fn collect(&self, duration: Duration) -> Vec<Event> {
        let end = Instant::now() + duration;
        let mut seen = Vec::new();
        while let Ok(event) = self.events.recv_timeout(end.saturating_duration_since(Instant::now())) {
            seen.push(event);
        }
        seen
    }
}

pub fn positions(events: &[Event]) -> Vec<i64> {
    events.iter().filter_map(|e| if let Event::Position { us, .. } = e { Some(*us) } else { None }).collect()
}

pub fn is_started(event: &Event) -> bool {
    matches!(event, Event::Started(_))
}

pub fn is_failed(event: &Event) -> bool {
    matches!(event, Event::Failed { .. })
}

pub fn failure_kind(events: &[Event]) -> Option<utsushi_ui::ErrorKind> {
    events.iter().rev().find_map(|e| if let Event::Failed { error, .. } = e { Some(error.kind) } else { None })
}

/// Un nom d'exécutable de décodage unique pour ce test.
pub fn unique_decoder(scratch: &Scratch, tag: &str) -> (PathBuf, String) {
    let name = format!("utsushi-decode-{tag}-{}.exe", std::process::id());
    let copy = scratch.copy_of(&name, &child_exe("utsushi-decode"));
    (copy, name)
}

pub fn taskkill(image: &str) -> bool {
    std::process::Command::new("taskkill")
        .args(["/F", "/IM", image])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}
