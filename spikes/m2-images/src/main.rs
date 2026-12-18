//! Spike jetable M.2 (macOS) : voir README.md et RAPPORT.md.

mod child;
mod codec;
mod gpu;
mod mach;
mod parent;
mod pattern;
mod proto;
mod sandbox;
mod surface;

use std::fs::File;
use std::io::{BufReader, BufWriter};
use std::process::ExitCode;

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn arg_u32(args: &[String], name: &str, default: u32) -> Result<u32, String> {
    match arg_value(args, name) {
        None => Ok(default),
        Some(v) => v.parse().map_err(|_| format!("{name} : nombre attendu")),
    }
}

fn read_stream(path: &str) -> Result<codec::Stream, String> {
    let file = File::open(path).map_err(|e| format!("ouverture : {e}"))?;
    codec::Stream::read_from(&mut BufReader::new(file))
}

/// `gen <fichier> [--size LxH] [--fps N] [--frames N]` : video de test encodee par VideoToolbox.
fn gen(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("gen : fichier attendu")?;
    let (w, h) = match arg_value(args, "--size") {
        None => (1280, 720),
        Some(s) => {
            let (a, b) = s.split_once('x').ok_or("--size LxH")?;
            (a.parse().map_err(|_| "--size")?, b.parse().map_err(|_| "--size")?)
        }
    };
    let stream = codec::encode(w, h, arg_u32(args, "--fps", 30)?, arg_u32(args, "--frames", 120)?)?;
    let file = File::create(path).map_err(|e| format!("creation : {e}"))?;
    stream.write_to(&mut BufWriter::new(file)).map_err(|e| format!("ecriture : {e}"))?;
    println!("{path} : {} images {w}x{h}", stream.frames.len());
    Ok(())
}

/// `check <fichier>` : decodage dans ce processus, controle CPU de chaque image (reference sans confinement).
fn check(args: &[String]) -> Result<(), String> {
    let stream = read_stream(args.first().ok_or("check : fichier attendu")?)?;
    let mut decoder = codec::Decoder::new(&stream)?;
    let mut seen = 0;
    for (n, data) in stream.frames.iter().enumerate() {
        for d in decoder.decode(data, n as u32)? {
            match codec::classify_buffer(&d.buffer)? {
                pattern::Seen::Frame(k) if k == d.number => seen += 1,
                other => return Err(format!("image {} : {other:?}", d.number)),
            }
        }
    }
    println!("check : {seen} images conformes sur {}", stream.frames.len());
    if seen == stream.frames.len() {
        Ok(())
    } else {
        Err("images manquantes".into())
    }
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn play_options(args: &[String]) -> Result<parent::Options, String> {
    Ok(parent::Options {
        confine: !flag(args, "--no-sandbox"),
        fault: arg_value(args, "--fault"),
        pool: arg_u32(args, "--pool", 4)?,
        probe_lookup: flag(args, "--probe-lookup"),
        try_write: flag(args, "--try-write"),
        pause_at: arg_value(args, "--pause-at").map(|v| v.parse().map_err(|_| "--pause-at")).transpose()?,
        overlap_at: arg_value(args, "--overlap-at").map(|v| v.parse().map_err(|_| "--overlap-at")).transpose()?,
        intruder: flag(args, "--intruder"),
        late_intruder: flag(args, "--late-intruder"),
        profile: arg_value(args, "--profile"),
        check_confinement: flag(args, "--check-confinement"),
        hold: flag(args, "--hold"),
        overlap_mode: arg_value(args, "--overlap-mode").unwrap_or_else(|| "reference".into()),
    })
}

/// Session saine et complete : aucun refus, chaque image affichee et conforme (si la verification est active).
fn complete(outcome: &parent::Outcome, verify: bool) -> Result<(), String> {
    if let Some(r) = &outcome.rejection {
        return Err(format!("session refusee : {r:?}"));
    }
    if outcome.shown != outcome.frames {
        return Err(format!("{} images affichees sur {}", outcome.shown, outcome.frames));
    }
    if verify && (outcome.conforming != outcome.frames || !outcome.mismatched.is_empty()) {
        return Err(format!("{} images conformes sur {}", outcome.conforming, outcome.frames));
    }
    if outcome.pause.is_some() && outcome.pause_stable != Some(true) {
        return Err("pause : redessin, liberation ou reutilisation non conformes".into());
    }
    Ok(())
}

/// Le controle de confinement doit tout refuser au fils confine, et tout lui permettre sans confinement.
fn confinement_holds(outcome: &parent::Outcome, options: &parent::Options) -> Result<(), String> {
    if !options.check_confinement {
        return Ok(());
    }
    let confined = options.confine;
    let Some(probes) = outcome.confinement else { return Err("controle de confinement demande mais absent".into()) };
    let expected = if confined { sandbox::Probe::Denied } else { sandbox::Probe::Allowed };
    if probes.iter().all(|p| *p == expected) {
        Ok(())
    } else {
        Err(format!("controle de confinement : {probes:?}, attendu {expected:?} partout"))
    }
}

/// `play <fichier> [options]` : principal (voir README.md).
fn play(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("play : fichier attendu")?;
    let options = play_options(args)?;
    let verify = !flag(args, "--no-verify");
    let outcome = if flag(args, "--cpu") {
        parent::play(path, &options, &mut parent::CpuCheck::new())?
    } else {
        let mut display = gpu::MetalDisplay::new(verify)?;
        println!("GPU : {}", display.adapter_name);
        let outcome = parent::play(path, &options, &mut display)?;
        if flag(args, "--then-normal") {
            // Refus attendu, fils encore vivant et tue par le principal ; puis le meme principal (meme
            // peripherique, meme affichage) relit tout le fichier avec un fils sain.
            println!("{outcome:#?}");
            if outcome.rejection.is_none() {
                return Err("aucun refus".into());
            }
            if !outcome.child_killed {
                return Err("le fils n'a pas ete tue par le principal".into());
            }
            let normal = parent::Options { fault: None, hold: false, ..options.clone() };
            let after = parent::play(path, &normal, &mut display)?;
            println!("apres refus, nouvelle session : {} images conformes sur {}", after.conforming, after.frames);
            confinement_holds(&after, &normal)?;
            return complete(&after, verify).map_err(|e| format!("principal inutilisable apres le refus : {e}"));
        }
        outcome
    };
    println!("{outcome:#?}");
    confinement_holds(&outcome, &options)?;
    complete(&outcome, verify)
}

/// Dossier de l'executable (CoreFoundation y cherche le paquet principal ; en production, le `.app`).
fn exe_dir() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("exe : {e}"))?;
    Ok(exe.parent().ok_or("dossier de l'executable")?.to_string_lossy().into_owned())
}

/// `profile` : affiche le profil Seatbelt compile du fils (profil.sh l'ampute regle par regle).
fn profile() -> Result<(), String> {
    print!("{}", sandbox::decode_profile(&exe_dir()?));
    Ok(())
}

fn child(args: &[String]) -> Result<(), String> {
    let rendezvous = arg_value(args, "--rendezvous").ok_or("--rendezvous attendu")?;
    let fault = match arg_value(args, "--fault") {
        None => child::Fault::None,
        Some(f) => child::Fault::parse(&f).ok_or("--fault inconnu")?,
    };
    // `--profile` (decouverte du profil, profil.sh) remplace le profil compile.
    let profile = match arg_value(args, "--profile") {
        Some(p) => p,
        None => sandbox::decode_profile(&exe_dir()?),
    };
    let probes = match arg_value(args, "--check-confinement") {
        None => None,
        Some(media_path) => Some(sandbox::ProbeTargets {
            media_path,
            port: arg_value(args, "--probe-port").and_then(|p| p.parse().ok()).ok_or("--probe-port attendu")?,
            dir: arg_value(args, "--probe-dir").ok_or("--probe-dir attendu")?,
        }),
    };
    child::run(&rendezvous, !flag(args, "--no-sandbox"), &profile, probes, fault)
}

/// `probe-lookup <id>` : code 10 si la surface est introuvable par son identifiant, 11 si elle est trouvee, 2 si
/// l'identifiant est invalide. Codes distincts du succes et de l'echec generiques, pour qu'aucune autre sortie ne
/// passe pour un resultat.
fn probe_lookup(args: &[String]) -> ExitCode {
    let Some(id) = args.first().and_then(|v| v.parse::<u32>().ok()) else { return ExitCode::from(2) };
    ExitCode::from(if surface::lookup_global(id).is_some() { 11 } else { 10 })
}

/// `intrude <nom>` : code 10 si le rendez-vous est introuvable, 11 si le bonjour a ete envoye.
fn intrude(args: &[String]) -> ExitCode {
    match parent::intrude(args.first().map(String::as_str).unwrap_or("")) {
        Ok(true) => ExitCode::from(11),
        Ok(false) => ExitCode::from(10),
        Err(e) => {
            eprintln!("erreur : {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = args.split_first().map(|(c, r)| (c.as_str(), r)).unwrap_or(("", &[]));
    let result = match cmd {
        "gen" => gen(rest),
        "check" => check(rest),
        "play" => play(rest),
        "child" => child(rest),
        "intrude" => return intrude(rest),
        "probe-lookup" => return probe_lookup(rest),
        "profile" => profile(),
        _ => Err("usage : gen | check (voir README.md)".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erreur : {e}");
            ExitCode::FAILURE
        }
    }
}
