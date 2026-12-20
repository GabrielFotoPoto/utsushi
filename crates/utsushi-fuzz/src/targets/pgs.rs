//! Squelette de cible de fuzz pour PGS (complete par ST.5 / ST.20).

use crate::harness::Target;

pub const PGS: Target = Target { name: "pgs", seeds: pgs_seeds, check: pgs_check, skeleton: true };

fn pgs_seeds() -> Vec<Vec<u8>> {
    vec![Vec::new()]
}

pub fn pgs_check(_bytes: &[u8]) -> Result<(), String> {
    Ok(())
}
