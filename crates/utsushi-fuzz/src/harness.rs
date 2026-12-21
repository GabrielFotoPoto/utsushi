//! Boucle de fuzzing d'une cible : mutations, budget, capture des paniques et des blocages.

use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use utsushi_analyze::corpus::{Rng, mutate};

/// Une cible : les entrées de départ et le contrôle appliqué à chaque entrée mutée.
pub struct Target {
    pub name: &'static str,
    pub seeds: fn() -> Vec<Vec<u8>>,
    /// `Err` : un invariant est violé (la cible ne doit ni paniquer ni se bloquer, quelle que soit l'entrée).
    pub check: fn(&[u8]) -> Result<(), String>,
    /// `true` pour une cible vide en attente d'analyseur : sautée sans attendre le budget.
    pub skeleton: bool,
}

pub struct Config {
    pub seed: u64,
    pub time_per_target: Duration,
    pub max_iterations: u64,
    /// Un seul contrôle plus long que cela est un blocage : l'entrée est écrite puis le processus s'arrête.
    pub hang_limit: Duration,
    pub artifacts: Option<PathBuf>,
}

#[derive(Debug)]
pub struct Failure {
    pub target: &'static str,
    pub iteration: u64,
    pub reason: String,
    pub input: Vec<u8>,
    pub saved_to: Option<PathBuf>,
}

#[derive(Debug)]
pub struct Report {
    pub target: &'static str,
    pub iterations: u64,
    pub failure: Option<Failure>,
}

/// Fait tourner une cible jusqu'au premier défaut ou jusqu'au budget (temps ou itérations).
pub fn fuzz(target: &Target, config: &Config) -> Report {
    if target.skeleton {
        return Report { target: target.name, iterations: 0, failure: None };
    }
    let seeds = (target.seeds)();
    assert!(!seeds.is_empty(), "la cible {} n'a aucune entrée de départ", target.name);
    let mut rng = Rng::new(config.seed ^ name_hash(target.name));
    let watchdog = Watchdog::start(target.name, config);
    let started = Instant::now();
    let mut iteration = 0;
    let mut failure = None;
    while iteration < config.max_iterations && started.elapsed() < config.time_per_target {
        // Les entrées de départ passent d'abord telles quelles, puis les mutations ; une entrée sur huit est du bruit.
        let input = match usize::try_from(iteration).ok().and_then(|i| seeds.get(i)) {
            Some(seed) => seed.clone(),
            None if rng.below(8) == 0 => (0..rng.below(400)).map(|_| rng.byte()).collect(),
            None => {
                let base = rng.below(seeds.len());
                mutate(&mut rng, &seeds[base])
            }
        };
        watchdog.begin(&input);
        let outcome = catch_unwind(AssertUnwindSafe(|| (target.check)(&input)));
        watchdog.end();
        let reason = match outcome {
            Ok(Ok(())) => None,
            Ok(Err(reason)) => Some(reason),
            Err(panic) => Some(format!("panic : {}", panic_message(panic.as_ref()))),
        };
        if let Some(reason) = reason {
            let saved_to = config
                .artifacts
                .as_deref()
                .and_then(|dir| save_input(dir, target.name, config.seed, iteration, &input));
            failure = Some(Failure { target: target.name, iteration, reason, input, saved_to });
            break;
        }
        iteration += 1;
    }
    Report { target: target.name, iterations: iteration, failure }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "(sans message)".to_owned())
}

/// Hachage FNV-1a : une suite de nombres propre à chaque cible pour une même graine.
fn name_hash(name: &str) -> u64 {
    name.bytes().fold(0xCBF2_9CE4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01B3))
}

/// Écrit l'entrée fautive : `<cible>-graine<graine>-n<iteration>.bin`. `None` si l'écriture échoue (le défaut reste signalé).
pub fn save_input(dir: &Path, target: &str, seed: u64, iteration: u64, input: &[u8]) -> Option<PathBuf> {
    fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{target}-graine{seed}-n{iteration}.bin"));
    fs::write(&path, input).ok()?;
    Some(path)
}

type Running = Arc<Mutex<Option<(Instant, Vec<u8>)>>>;

/// Fil de surveillance : un contrôle qui dépasse `hang_limit` est un blocage, qu'on ne peut pas capturer comme une panique.
struct Watchdog {
    current: Running,
}

impl Watchdog {
    fn start(target: &'static str, config: &Config) -> Self {
        let current: Running = Arc::new(Mutex::new(None));
        let watched = Arc::clone(&current);
        let (limit, artifacts, seed) = (config.hang_limit, config.artifacts.clone(), config.seed);
        // Le fil s'arrête avec le processus ; il ne retient que l'entrée en cours.
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(250));
                let Ok(guard) = watched.lock() else { return };
                if let Some((since, input)) = guard.as_ref().filter(|(since, _)| since.elapsed() > limit) {
                    let saved = artifacts.as_deref().and_then(|dir| save_input(dir, target, seed, u64::MAX, input));
                    eprintln!(
                        "BLOCAGE : {target} ne rend pas la main depuis {:?} (entree : {saved:?}, graine {seed})",
                        since.elapsed()
                    );
                    std::process::exit(1);
                }
            }
        });
        Self { current }
    }

    fn begin(&self, input: &[u8]) {
        if let Ok(mut guard) = self.current.lock() {
            *guard = Some((Instant::now(), input.to_vec()));
        }
    }

    fn end(&self) {
        if let Ok(mut guard) = self.current.lock() {
            *guard = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(artifacts: Option<PathBuf>) -> Config {
        Config {
            seed: 7,
            time_per_target: Duration::from_secs(5),
            max_iterations: 1000,
            hang_limit: Duration::from_secs(60),
            artifacts,
        }
    }

    fn one_seed() -> Vec<Vec<u8>> {
        vec![b"abcdef".to_vec()]
    }

    fn dossier(nom: &str) -> PathBuf {
        std::env::temp_dir().join(format!("utsushi-fuzz-test-{}-{nom}", std::process::id()))
    }

    #[test]
    fn given_une_cible_sans_defaut_when_on_la_fait_tourner_then_le_budget_est_consomme_sans_echec() {
        let target = Target { name: "ok", seeds: one_seed, check: |_| Ok(()), skeleton: false };
        let report = fuzz(&target, &config(None));
        assert!(report.failure.is_none());
        assert_eq!(report.iterations, 1000);
    }

    #[test]
    fn given_une_cible_squelette_when_on_la_fait_tourner_then_elle_est_sautee_sans_attendre_le_budget() {
        let target = Target {
            name: "squelette",
            seeds: one_seed,
            check: |_| panic!("le controle d'un squelette ne doit pas etre appele"),
            skeleton: true,
        };
        let started = Instant::now();
        let report = fuzz(&target, &config(None));
        assert!(report.failure.is_none());
        assert_eq!(report.iterations, 0);
        assert!(started.elapsed() < Duration::from_secs(1), "squelette trop lent : {:?}", started.elapsed());
    }

    #[test]
    fn given_une_cible_qui_panique_when_on_la_fait_tourner_then_l_entree_fautive_est_ecrite_en_fichier() {
        let dir = dossier("panic");
        let target = Target {
            name: "panique",
            seeds: one_seed,
            check: |bytes| {
                assert_ne!(bytes, b"abcdef", "entree interdite");
                Ok(())
            },
            skeleton: false,
        };
        let report = fuzz(&target, &config(Some(dir.clone())));
        let failure = report.failure.expect("le panic doit etre signale");
        assert!(failure.reason.contains("entree interdite"), "{}", failure.reason);
        let saved = failure.saved_to.expect("l'entree doit etre ecrite");
        assert_eq!(fs::read(&saved).unwrap(), b"abcdef");
        assert_eq!(saved.file_name().unwrap().to_str().unwrap(), "panique-graine7-n0.bin");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn given_un_invariant_viole_when_on_la_fait_tourner_then_la_raison_est_donnee_sans_panic() {
        let target = Target { name: "invariant", seeds: one_seed, check: |_| Err("viole".to_owned()), skeleton: false };
        let report = fuzz(&target, &config(None));
        assert_eq!(report.failure.unwrap().reason, "viole");
        assert_eq!(report.iterations, 0);
    }

    #[test]
    fn given_la_meme_graine_when_on_rejoue_then_la_meme_suite_d_entrees() {
        fn refuse_les_longues(bytes: &[u8]) -> Result<(), String> {
            if bytes.len() > 20 { Err(format!("{bytes:?}")) } else { Ok(()) }
        }
        let target = Target { name: "rejeu", seeds: one_seed, check: refuse_les_longues, skeleton: false };
        let (a, b) = (fuzz(&target, &config(None)), fuzz(&target, &config(None)));
        assert_eq!(a.failure.map(|f| (f.iteration, f.input)), b.failure.map(|f| (f.iteration, f.input)));
    }
}
