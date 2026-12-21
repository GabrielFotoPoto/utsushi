//! Squelette de cible de fuzz pour tx3g / mov_text (complete par ST.4 / ST.20).

use crate::harness::Target;

pub const TX3G: Target = Target { name: "tx3g", seeds: tx3g_seeds, check: tx3g_check, skeleton: true };

fn tx3g_seeds() -> Vec<Vec<u8>> {
    vec![Vec::new()]
}

pub fn tx3g_check(_bytes: &[u8]) -> Result<(), String> {
    Ok(())
}
