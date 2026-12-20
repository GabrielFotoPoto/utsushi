//! Squelette de cible de fuzz pour ASS/SSA (complete par ST.3 / ST.20).

use crate::harness::Target;

pub const ASS: Target = Target { name: "ass", seeds: ass_seeds, check: ass_check, skeleton: true };

fn ass_seeds() -> Vec<Vec<u8>> {
    vec![Vec::new()]
}

pub fn ass_check(_bytes: &[u8]) -> Result<(), String> {
    Ok(())
}
