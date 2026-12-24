//! Lot S-a : mesure de la latence d'un choix de piste de sous-titres avec le vrai fils confiné, sur un MKV fictif
//! fabriqué (`UTSUSHI_MESURE_MKV`, pistes texte 2 et 3). Aucun seuil ici : les chiffres vont dans la PR.
#![cfg(windows)]

mod commun;

use std::fs::File;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use commun::child_exe;
use utsushi_app::subtitles::{SubtitleConfig, analyse_tracks};
use utsushi_ipc::Codec;
use utsushi_process::Timeouts;

#[test]
#[ignore = "mesure manuelle : poser UTSUSHI_MESURE_MKV, fils réel (ACE AppContainer)"]
fn mesure_du_choix_d_une_piste() {
    let path = std::env::var_os("UTSUSHI_MESURE_MKV").expect("UTSUSHI_MESURE_MKV");
    let config = SubtitleConfig { analyze_exe: child_exe("utsushi-analyze-child"), timeouts: Timeouts::default() };
    for track in [2, 3, 2, 3] {
        let file = File::open(&path).expect("MKV de mesure");
        let started = Instant::now();
        let mut primary = None;
        let mut others = 0;
        let cancel = AtomicBool::new(false);
        let result = analyse_tracks(&config, &file, Some((track, Codec::Srt)), &cancel, |id, cues| match id {
            None => primary = Some((started.elapsed().as_millis(), cues.len())),
            Some(_) => others += 1,
        });
        eprintln!(
            "piste {track} : {result:?}, affichée (ms, cues) {primary:?}, {others} autres en {} ms",
            started.elapsed().as_millis()
        );
    }
}
