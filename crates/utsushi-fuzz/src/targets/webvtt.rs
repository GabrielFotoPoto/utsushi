//! Squelette de cible de fuzz pour WebVTT (complete par ST.2 / ST.20).

use crate::harness::Target;

pub const WEBVTT: Target = Target { name: "webvtt", seeds: webvtt_seeds, check: webvtt_check, skeleton: true };

fn webvtt_seeds() -> Vec<Vec<u8>> {
    vec![Vec::new()]
}

pub fn webvtt_check(_bytes: &[u8]) -> Result<(), String> {
    Ok(())
}
