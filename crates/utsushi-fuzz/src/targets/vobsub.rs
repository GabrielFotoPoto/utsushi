//! Squelette de cible de fuzz pour VobSub (complete par ST.6 / ST.20).

use crate::harness::Target;

pub const VOBSUB: Target = Target { name: "vobsub", seeds: vobsub_seeds, check: vobsub_check, skeleton: true };

fn vobsub_seeds() -> Vec<Vec<u8>> {
    vec![Vec::new()]
}

pub fn vobsub_check(_bytes: &[u8]) -> Result<(), String> {
    Ok(())
}
