//! `utsushi-fuzz` : fuzzing court de la CI. Voir la documentation de la bibliothèque.
//!
//! ```text
//! utsushi-fuzz [--seconds N] [--seed N] [--artifacts DOSSIER] [--only CIBLE]
//! ```
//!
//! Code de sortie : 0 aucun défaut, 1 au moins un défaut ou un blocage, 2 mauvais arguments.

fn main() {
    std::process::exit(cli::run(std::env::args().skip(1)));
}

mod cli {
    use std::path::PathBuf;
    use std::time::Duration;

    use utsushi_fuzz::harness::{Config, fuzz};
    use utsushi_fuzz::targets;

    const USAGE: &str = "Usage : utsushi-fuzz [--seconds N] [--seed N] [--artifacts DOSSIER] [--only CIBLE]\n  --seconds    durée par cible (30 par défaut)\n  --seed       graine des mutations (celle d'un défaut le rejoue ; défaut : 0)\n  --artifacts  dossier où écrire l'entrée fautive\n  --only       une seule cible";
    /// Un seul contrôle de plus de dix secondes est un blocage.
    const HANG_LIMIT: Duration = Duration::from_secs(10);

    pub fn run(args: impl Iterator<Item = String>) -> i32 {
        let Some((config, only)) = parse(args) else {
            eprintln!("{USAGE}");
            return 2;
        };
        let names: Vec<&str> = targets::ALL.iter().map(|t| t.name).collect();
        if only.as_deref().is_some_and(|name| !names.contains(&name)) {
            eprintln!("cible inconnue ; cibles : {}", names.join(", "));
            return 2;
        }
        println!("graine {} ; {:?} par cible", config.seed, config.time_per_target);
        let mut failed = false;
        for target in targets::ALL.iter().filter(|t| only.as_deref().is_none_or(|name| name == t.name)) {
            if target.skeleton {
                println!("{:<12} squelette, ignore", target.name);
                continue;
            }
            let report = fuzz(target, &config);
            match report.failure {
                None => println!("{:<12} {:>9} entrées, aucun défaut", report.target, report.iterations),
                Some(failure) => {
                    failed = true;
                    println!(
                        "{:<12} DÉFAUT à l'entrée {} : {} ({} octets, écrite dans {:?})",
                        failure.target,
                        failure.iteration,
                        failure.reason,
                        failure.input.len(),
                        failure.saved_to
                    );
                }
            }
        }
        i32::from(failed)
    }

    fn parse(mut args: impl Iterator<Item = String>) -> Option<(Config, Option<String>)> {
        let mut config = Config {
            seed: 0,
            time_per_target: Duration::from_secs(30),
            max_iterations: u64::MAX,
            hang_limit: HANG_LIMIT,
            artifacts: None,
        };
        let mut only = None;
        while let Some(flag) = args.next() {
            let value = args.next()?;
            match flag.as_str() {
                "--seconds" => config.time_per_target = Duration::from_secs(value.parse().ok()?),
                "--seed" => config.seed = value.parse().ok()?,
                "--artifacts" => config.artifacts = Some(PathBuf::from(value)),
                "--only" => only = Some(value),
                _ => return None,
            }
        }
        Some((config, only))
    }

    #[cfg(test)]
    mod tests {
        use super::{run, targets};

        #[test]
        fn given_toutes_les_cibles_actives_when_vobsub_lancee_en_cli_then_retourne_0_et_inconnue_retourne_2() {
            assert!(targets::ALL.iter().all(|t| !t.skeleton), "aucune cible squelette ne doit subsister");
            let code = run(["--only", "vobsub", "--seconds", "0"].into_iter().map(str::to_owned));
            assert_eq!(code, 0, "la cible vobsub doit passer en CLI");
            let unknown = run(["--only", "cible-inconnue", "--seconds", "0"].into_iter().map(str::to_owned));
            assert_eq!(unknown, 2, "une cible inconnue doit retourner 2");
        }
    }
}
