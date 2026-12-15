//! Tests du cycle de vie Media Foundation pour `utsushi_media::synth::generate` :
//! `generate` suppose un `Runtime` déjà démarré par l'appelant et ne doit jamais appeler `MFStartup` de son côté
//! (sans quoi `Runtime::drop` ne fermerait plus Media Foundation).
#![cfg(windows)]

use std::path::PathBuf;
use std::sync::Mutex;

use utsushi_media::Runtime;
use utsushi_media::synth::{Spec, VideoCodec, generate};

static MF_LOCK: Mutex<()> = Mutex::new(());

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ZZ-TEST-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dossier temporaire synth_runtime");
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn given_no_mf_runtime_when_generate_called_then_fails_without_starting_mf() {
    let _guard = MF_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("synth-no-rt");
    let path = dir.path("ZZ-TEST-no-runtime.mp4");
    let spec = Spec::new(VideoCodec::H264, 160, 120, 30, 2);

    let res = generate(&path, &spec);
    assert!(res.is_err(), "generate ne doit pas démarrer Media Foundation lui-même sans Runtime::start()");
}

#[test]
#[ignore = "exige l'encodeur Media Foundation (GPU/local)"]
fn given_runtime_started_and_dropped_after_generate_then_mf_is_shut_down() {
    let _guard = MF_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = TempDir::new("synth-rt-drop");
    let first = dir.path("ZZ-TEST-with-runtime.mp4");
    let second = dir.path("ZZ-TEST-after-drop.mp4");
    let spec = Spec::new(VideoCodec::H264, 320, 180, 30, 5);

    {
        let _runtime = Runtime::start().expect("Runtime::start");
        generate(&first, &spec).expect("generate avec Runtime actif");
        assert!(first.exists(), "la vidéo synthétique doit exister");
    }

    // Une fois Runtime détruit, MFShutdown a dû ramener le compteur de références à 0 :
    // aucun MFStartup orphelin ne doit laisser Media Foundation actif.
    let after_drop = generate(&second, &spec);
    assert!(
        after_drop.is_err(),
        "generate après drop(Runtime) doit échouer (MFShutdown équilibré, pas de MFStartup orphelin)"
    );
}
