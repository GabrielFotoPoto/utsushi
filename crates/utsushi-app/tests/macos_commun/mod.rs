//! Outils communs aux essais du lecteur sur macOS : exécutables des fils, vidéo de synthèse, fichiers temporaires.
#![allow(dead_code)] // Chaque essai n'en prend qu'une partie.

use std::path::PathBuf;
use std::sync::{Once, OnceLock};

use utsushi_analyze::corpus_mov::{SynthMovSpec, build_synth_mov};
use utsushi_ipc::{Codec, PixelFormat};
use utsushi_media::macos::synth::Recipe;

pub const FRAME_US: i64 = 40_000;

/// Un exécutable livré, à côté des tests. Cargo ne donne pas à un test ceux d'une autre crate : ils sont construits ici.
pub fn executable(name: &str) -> PathBuf {
    static BUILD: Once = Once::new();
    let test = std::env::current_exe().expect("exécutable du test");
    let profile = test.ancestors().find(|dir| dir.ends_with("debug") || dir.ends_with("release")).expect("profil");
    BUILD.call_once(|| {
        let mut build = std::process::Command::new(env!("CARGO"));
        build.args(["build", "--quiet", "--locked", "-p", "utsushi-media", "-p", "utsushi-analyze"]);
        build
            .args(["-p", "utsushi-process", "-p", "utsushi-audio"])
            .args(profile.ends_with("release").then_some("--release"));
        assert!(build.status().expect("cargo").success(), "construction des fils");
    });
    profile.join(name)
}

/// Une vidéo H.264 d'essai avec du son, à -40 dB.
pub fn fixture(name: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// Un film de 10 secondes.
pub fn film() -> &'static [u8] {
    static FILM: OnceLock<Vec<u8>> = OnceLock::new();
    FILM.get_or_init(|| film_of(250))
}

/// Un film H.264 avec des images B, dans un MOV.
pub fn film_of(count: u32) -> Vec<u8> {
    let (width, height) = (640, 360);
    let format = PixelFormat::Nv12;
    let recipe = Recipe { codec: Codec::H264, format, width, height, count, keyframe_every: 25, reordered: true };
    let clip = recipe.encode();
    let offsets: Vec<i32> = clip.frames.iter().zip(0..).map(|(frame, dts)| frame.number as i32 - dts).collect();
    let delay = -offsets.iter().min().unwrap();
    build_synth_mov(&SynthMovSpec {
        codec_fourcc: *b"avc1",
        config_fourcc: *b"avcC",
        config_bytes: clip.codec_private,
        width: width as u16,
        height: height as u16,
        timescale: 25_000,
        frame_delta: 1_000,
        ctts_pattern: offsets.iter().map(|offset| (offset + delay) * 1_000).collect(),
        simple_edts_media_time: Some(delay * 1_000),
        samples: clip.frames.into_iter().map(|frame| (frame.data, frame.is_key)).collect(),
        ..SynthMovSpec::default()
    })
}

/// Un dossier temporaire vide, effacé à la fin du test.
pub struct ScratchFolder(pub PathBuf);

impl ScratchFolder {
    pub fn new(name: &str) -> ScratchFolder {
        let path = std::env::temp_dir().join(format!("DEMO-utsushi-{}-{name}", std::process::id()));
        std::fs::create_dir(&path).expect("dossier");
        ScratchFolder(path)
    }
}

impl Drop for ScratchFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Un fichier temporaire, effacé à la fin du test.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str, bytes: &[u8]) -> Scratch {
        let path = std::env::temp_dir().join(format!("DEMO-utsushi-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).expect("écriture");
        Scratch(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
