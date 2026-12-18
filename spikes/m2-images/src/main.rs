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
        profile: arg_value(args, "--profile"),
        check_confinement: flag(args, "--check-confinement"),
        hold: flag(args, "--hold"),
        overlap_mode: arg_value(args, "--overlap-mode").unwrap_or_else(|| "reference".into()),
    })
}

/// `play <fichier> [options]` : principal (voir README.md).
fn play(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("play : fichier attendu")?;
    let options = play_options(args)?;
    let outcome = if flag(args, "--cpu") {
        parent::play(path, &options, &mut parent::CpuCheck::new())?
    } else {
        let mut display = gpu::MetalDisplay::new(!flag(args, "--no-verify"))?;
        println!("GPU : {}", display.adapter_name);
        let outcome = parent::play(path, &options, &mut display)?;
        if flag(args, "--then-normal") {
            // Le meme principal (meme peripherique, meme affichage) relit le fichier avec un fils sain.
            println!("{outcome:#?}");
            let normal = parent::Options { fault: None, hold: false, ..options.clone() };
            let after = parent::play(path, &normal, &mut display)?;
            println!("apres refus, nouvelle session : {} images conformes sur {}", after.conforming, after.shown);
            if after.conforming != after.shown || after.shown == 0 {
                return Err("principal inutilisable apres le refus".into());
            }
            return if outcome.rejection.is_some() { Ok(()) } else { Err("aucun refus".into()) };
        }
        outcome
    };
    println!("{outcome:#?}");
    if outcome.confinement_denied.is_some_and(|d| d != sandbox::ALL_DENIED) {
        return Err("le fils confine a pu faire une operation interdite".into());
    }
    if outcome.rejection.is_some() || !outcome.mismatched.is_empty() {
        return Err("session refusee ou non conforme".into());
    }
    Ok(())
}

fn child(args: &[String]) -> Result<(), String> {
    let rendezvous = arg_value(args, "--rendezvous").ok_or("--rendezvous attendu")?;
    let fault = match arg_value(args, "--fault") {
        None => child::Fault::None,
        Some(f) => child::Fault::parse(&f).ok_or("--fault inconnu")?,
    };
    // `--profile` (decouverte du profil, RAPPORT.md) remplace le profil compile.
    let exe = std::env::current_exe().map_err(|e| format!("exe : {e}"))?;
    let exe_dir = exe.parent().ok_or("dossier de l'executable")?.to_string_lossy().into_owned();
    let profile = arg_value(args, "--profile").unwrap_or_else(|| sandbox::decode_profile(&exe_dir));
    let check = arg_value(args, "--check-confinement");
    child::run(&rendezvous, !flag(args, "--no-sandbox"), &profile, check.as_deref(), fault)
}

/// `probe-lookup <id>` : code 0 si la surface est introuvable par son identifiant, 3 si elle est trouvee.
fn probe_lookup(args: &[String]) -> ExitCode {
    let id: u32 = args.first().and_then(|v| v.parse().ok()).unwrap_or(0);
    if surface::lookup_global(id).is_some() {
        ExitCode::from(3)
    } else {
        ExitCode::SUCCESS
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
        "intrude" => parent::intrude(rest.first().map(String::as_str).unwrap_or("")),
        "probe-lookup" => return probe_lookup(rest),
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
