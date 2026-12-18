//! Spike M.1 (macOS) : confinement des fils. Voie Seatbelt : faucheur parent des fils, lanceur qui confine avant
//! `execve`, preuve du confinement constatee par le principal avant tout envoi du fichier. Chaque `essai` verifie un
//! critere du cadrage (`docs/LOT-MACOS.md`) et sort en erreur s'il ne tient pas.

mod child;
mod media;
mod os;
mod reaper;
mod sandbox;
mod sondes;
mod supervisor;

use std::os::fd::AsRawFd;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use sandbox::Role;
use supervisor::{Refusal, Report, Supervisor, Targets};

type Res = Result<(), String>;

fn expect(ok: bool, what: &str) -> Res {
    if ok {
        println!("  ok   {what}");
        Ok(())
    } else {
        Err(format!("non tenu : {what}"))
    }
}

fn refused(r: &Report, name: &str) -> bool {
    r.probe(name).is_some_and(|v| v.starts_with("REFUSE"))
}

fn allowed(r: &Report, name: &str) -> bool {
    r.probe(name) == Some("PERMIS")
}

const CM4_DENIED: [&str; 4] =
    ["cm4-chemin-du-descripteur", "cm4-dossier-personnel", "cm4-fichier-personnel", "cm4-ecriture-descripteur"];
const CM5_DENIED: [&str; 6] = ["cm5-tcp", "cm5-udp", "cm5-unix", "cm5-posix-spawn", "cm5-fork", "cm5-service-mach"];

fn print_probes(r: &Report) {
    for l in r.lines.iter().filter(|l| l.starts_with("SONDE") || l.starts_with("AVANT") || l.starts_with("APRES")) {
        println!("       {l}");
    }
}

/// CM3, CM4, CM5 sur chaque role, puis temoin negatif (fils non confine : les sondes doivent voir les acces).
fn essai_droits() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    for role in [Role::Analyze, Role::Decode, Role::Audio] {
        println!("-- role {}", role.name());
        let r = sup.session(role, "none", 0, &t, 0, false)?;
        if r.refusal.is_some() {
            println!("  refus : {:?} ; statut : {:?}", r.refusal, r.status);
        }
        print_probes(&r);
        expect(r.refusal.is_none() && r.file_sent, "confinement prouve par le systeme, fichier transmis")?;
        expect(r.fds("AVANT") == Some("[0, 1, 2, 3]"), "CM3 avant : entree, sortie, erreur, canal")?;
        let after = r.fds("APRES").unwrap_or("");
        expect(
            after.starts_with("[0, 1, 2, ")
                && !after.contains(" 3,")
                && !after.ends_with(" 3]")
                && after.matches(',').count() == 3,
            "CM3 apres : canal ferme, fichier seul en plus",
        )?;
        expect(allowed(&r, "cm4-lecture-descripteur"), "CM4 lecture par le descripteur permise")?;
        for p in CM4_DENIED {
            expect(refused(&r, p), &format!("CM4 {p} refuse"))?;
        }
        for p in CM5_DENIED {
            expect(
                refused(&r, p) || r.probe(&format!("{p} (creation)")).is_some_and(|v| v.starts_with("REFUSE")),
                &format!("CM5 {p} refuse"),
            )?;
        }
        expect(r.status.as_deref() == Some("sortie 0"), "fils termine normalement")?;
    }
    println!("-- temoin negatif : fils non confine, envoi force");
    let r = sup.session(Role::Decode, "skip-confinement", 0, &t, 0, true)?;
    print_probes(&r);
    let seen = CM4_DENIED.iter().take(3).chain(CM5_DENIED.iter()).filter(|p| allowed(&r, p)).count();
    expect(seen == 9, "sans confinement, les 9 acces (hors ecriture par descripteur en lecture seule) sont permis")?;
    expect(
        refused(&r, "cm4-ecriture-descripteur"),
        "temoin : l'ecriture reste refusee (descripteur en lecture seule)",
    )?;
    Ok(())
}

/// CM9 : un fils confine ne peut ni signaler un autre fils ni obtenir son port de tache.
fn essai_cm9() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let victim = sup.session(Role::Analyze, "stubborn", 0, &t, 0, false)?;
    expect(victim.file_sent, "victime confinee et vivante")?;
    let r = sup.session(Role::Decode, "none", 0, &t, victim.pid, false)?;
    print_probes(&r);
    expect(refused(&r, "cm9-signal"), "CM9 signal vers l'autre fils refuse")?;
    expect(refused(&r, "cm9-task-for-pid"), "CM9 task_for_pid refuse")?;
    let control = sup.session(Role::Decode, "skip-confinement", 0, &t, victim.pid, true)?;
    print_probes(&control);
    expect(allowed(&control, "cm9-signal"), "temoin : sans confinement, le signal est permis")?;
    println!("  note task_for_pid est aussi refuse sans confinement (SIP) : seul le signal discrimine");
    sup.kill(victim.pid)?;
    Ok(())
}

/// CM26 : un fils qui n'est pas confine (lanceur mal configure) se dit pret ; le principal le constate, ne
/// transmet rien, le tue et rend une erreur typee.
fn essai_cm26() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let r = sup.session(Role::Decode, "skip-confinement", 0, &t, 0, false)?;
    println!("  refus : {:?} ; statut : {:?}", r.refusal, r.status);
    expect(
        r.refusal == Some(Refusal::ConfinementNotProven(Some(false))),
        "absence de confinement constatee par le systeme",
    )?;
    expect(!r.file_sent, "aucun descripteur transmis")?;
    expect(r.status.as_deref() == Some("signal 9"), "fils tue par le principal")?;
    let ok = sup.session(Role::Decode, "none", 0, &t, 0, false)?;
    expect(ok.file_sent && ok.status.as_deref() == Some("sortie 0"), "principal utilisable ensuite")?;
    Ok(())
}

/// CM6 : un profil refuse par le systeme ; le code du fils n'est jamais execute, le principal le sait et ne relance
/// jamais sans confinement.
fn essai_cm6() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let r = sup.session(Role::Decode, "bad-profile", 0, &t, 0, false)?;
    println!("  refus : {:?} ; sortie du fils : {:?}", r.refusal, r.lines);
    let code = format!("sortie {}", child::EXIT_CONFINEMENT_FAILED);
    expect(r.refusal == Some(Refusal::DiedBeforeReady(code)), "lanceur arrete avant execve (code dedie)")?;
    expect(!r.lines.iter().any(|l| l.starts_with("AVANT")), "le code du fils n'a jamais tourne")?;
    expect(!r.file_sent, "aucun descripteur transmis, aucune relance sans confinement")?;
    Ok(())
}

/// CM7 : un principal tue par SIGKILL pendant qu'un fils obstine boucle ; le faucheur le tue sous 2 s.
fn essai_cm7() -> Res {
    let (r, w) = os::pipe()?;
    let main = os::spawn(&["cm7-principal".into()], &[(0, 0), (w.as_raw_fd(), 1), (2, 2)], None)?;
    drop(w);
    let mut f = std::fs::File::from(r);
    let mut text = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !text.contains('\n') && Instant::now() < deadline {
        let mut buf = [0u8; 256];
        match std::io::Read::read(&mut f, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
    }
    let words: Vec<libc::pid_t> = text.split_whitespace().filter_map(|w| w.parse().ok()).collect();
    let [child_pid, reaper_pid] = words[..] else { return Err(format!("cm7 : sortie inattendue {text:?}")) };
    println!("  fils obstine {child_pid}, faucheur {reaper_pid}, principal {main}");
    unsafe { libc::kill(main, libc::SIGKILL) };
    let killed_at = Instant::now();
    os::wait(main)?;
    let gone = |pid| unsafe { libc::kill(pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    while !(gone(child_pid) && gone(reaper_pid)) && killed_at.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let delay = killed_at.elapsed();
    expect(gone(child_pid), &format!("fils termine apres la mort du principal ({} ms)", delay.as_millis()))?;
    expect(gone(reaper_pid), "faucheur termine (aucun orphelin)")?;
    Ok(())
}

/// Principal de l'essai CM7 : lance un fils obstine confine, publie les PID, attend d'etre tue.
fn cm7_principal() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let r = sup.session(Role::Analyze, "stubborn", 0, &t, 0, false)?;
    if !r.file_sent {
        return Err("fils obstine non lance".into());
    }
    println!("{} {}", r.pid, sup.reaper);
    std::thread::sleep(Duration::from_secs(60));
    Ok(())
}

/// CM8a : limite memoire noyau de 32 Mio sur le fils audio, posee a la creation.
fn essai_cm8() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    const LIMIT_MIB: f64 = 32.0;
    for (spec, killed) in [("alloc:24:1", false), ("alloc:40:1", true), ("alloc:96:1", true), ("alloc:16:8", true)] {
        let start = Instant::now();
        let r = sup.session(Role::Audio, spec, LIMIT_MIB as i32, &t, 0, false)?;
        let status = r.status.clone().unwrap_or_default();
        // Pic : empreinte de depart + tranches de 64 Kio touchees et annoncees (borne basse) ; au plus une tranche
        // non annoncee par fil (borne haute).
        let base = r.lines.iter().find_map(|l| l.strip_prefix("BASE ")?.parse::<f64>().ok()).unwrap_or(0.0) / 1048576.0;
        let touched =
            r.lines.iter().filter_map(|l| l.strip_prefix("TOUCHE ")?.parse::<f64>().ok()).fold(0.0, f64::max) / 16.0;
        let threads: f64 = spec.rsplit(':').next().and_then(|n| n.parse().ok()).unwrap_or(1.0);
        let low = base + touched;
        println!(
            "  {spec:12} -> {status} ({} ms) ; pic entre {low:.1} et {:.1} Mio (depart {base:.1} Mio)",
            start.elapsed().as_millis(),
            low + threads / 16.0
        );
        if killed && threads == 1.0 {
            expect(low <= LIMIT_MIB, &format!("{spec} : aucun depassement constate avant l'arret"))?;
        }
        // Allocations concurrentes : l'arret par le noyau est asynchrone, le depassement est mesure a part
        // (`essai cm8-depassement`) et n'est pas borne ici.
        let ok =
            if killed { status == "signal 9" } else { status == "sortie 0" && r.lines.iter().any(|l| l == "ALLOC OK") };
        expect(
            ok && r.file_sent,
            &format!("{spec} : {}", if killed { "tue par le noyau" } else { "sous la limite, termine" }),
        )?;
    }
    let r = sup.session(Role::Analyze, "none", 0, &t, 0, false)?;
    expect(r.status.as_deref() == Some("sortie 0"), "principal utilisable ensuite")?;
    Ok(())
}

/// CM8a, allocations concurrentes : depassement de la limite constate avant l'arret, sur 30 essais par cas.
/// Observation, sans seuil : chaque fils doit seulement etre tue par le noyau.
fn essai_cm8_depassement() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    for spec in ["alloc:16:8", "alloc:8:16", "alloc:4:32"] {
        let mut worst: f64 = f64::MIN;
        for _ in 0..30 {
            let r = sup.session(Role::Audio, spec, 32, &t, 0, false)?;
            if r.status.as_deref() != Some("signal 9") {
                return Err(format!("{spec} : {:?} au lieu de signal 9", r.status));
            }
            let base =
                r.lines.iter().find_map(|l| l.strip_prefix("BASE ")?.parse::<f64>().ok()).unwrap_or(0.0) / 1048576.0;
            let touched =
                r.lines.iter().filter_map(|l| l.strip_prefix("TOUCHE ")?.parse::<f64>().ok()).fold(0.0, f64::max)
                    / 16.0;
            worst = worst.max(base + touched - 32.0);
        }
        println!("  {spec:11} : pire depassement constate sur 30 essais : {:.2} Mio", worst.max(0.0));
    }
    Ok(())
}

/// Services media sous chaque profil, confinement pose avant `execve`.
fn essai_media() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    for role in [Role::Decode, Role::Audio, Role::Analyze] {
        let shm = media::create_shm()?;
        let raw = shm.as_raw_fd();
        let r = sup.session_with(role, "media", 0, &t, 0, false, Some(raw))?;
        println!("-- role {} ({:?})", role.name(), r.status);
        for l in r.lines.iter().filter(|l| l.starts_with("MEDIA")) {
            println!("       {l}");
        }
        let shared = media::shm_holds_pattern(raw);
        println!("       memoire partagee relue par le principal : {shared}");
        let ok = |name: &str| r.lines.iter().any(|l| l == &format!("MEDIA {name} OK"));
        match role {
            Role::Decode => {
                expect(ok("vt-session-materielle"), "decodage : session VideoToolbox materielle")?;
                expect(ok("iosurface"), "decodage : IOSurface")?;
                expect(!ok("aac-decodage"), "decodage : AudioToolbox refuse (droit de l'audio seulement)")?;
            }
            Role::Audio => {
                expect(ok("aac-convertisseur") && ok("aac-decodage"), "audio : AAC decode par AudioToolbox")?;
                expect(
                    ok("memoire-partagee") && shared,
                    "audio : memoire partagee ecrite par le fils, relue par le principal",
                )?;
                expect(!ok("vt-session-materielle"), "audio : VideoToolbox refuse (droit du decodage seulement)")?;
            }
            Role::Analyze => {
                expect(
                    !ok("vt-session-materielle") && !ok("aac-decodage"),
                    "analyse : ni VideoToolbox ni AudioToolbox",
                )?;
            }
        }
    }
    Ok(())
}

/// Un role sous un profil lu dans un fichier (`profil.sh`) : `essai profil <role> <fichier SBPL>`.
/// Ecrit l'etat de sortie du fils, ses lignes MEDIA, et si la memoire partagee a ete ecrite.
fn essai_profil(role: &str, file: &str) -> Res {
    let role = Role::parse(role).ok_or("role inconnu")?;
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let shm = media::create_shm()?;
    let r = sup.session_with(role, &format!("profil:{file}"), 0, &t, 0, false, Some(shm.as_raw_fd()))?;
    println!("STATUT {}", r.status.as_deref().unwrap_or("?"));
    for l in r.lines.iter().filter(|l| l.starts_with("MEDIA")) {
        println!("{l}");
    }
    println!("PARTAGE {}", media::shm_holds_pattern(shm.as_raw_fd()));
    Ok(())
}

/// Cout du lancement : du lancement demande jusqu'a la preuve du confinement, 20 fois.
fn essai_lancement() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let mut ms: Vec<f64> = Vec::new();
    for _ in 0..20 {
        let r = sup.session(Role::Decode, "none", 0, &t, 0, false)?;
        ms.push(r.proof.ok_or("pas de preuve")?.as_secs_f64() * 1000.0);
    }
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!("  lancement jusqu'a la preuve : min {:.1} ms, mediane {:.1} ms, max {:.1} ms", ms[0], ms[10], ms[19]);
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = sondes::child(&args) {
        return ExitCode::from(code as u8);
    }
    let (cmd, rest) = args.split_first().map(|(c, r)| (c.as_str(), r)).unwrap_or(("", &[]));
    let result = match cmd {
        "reaper" => return ExitCode::from(reaper::run() as u8),
        "launch" => return ExitCode::from(child::launch(rest) as u8),
        "child" => return ExitCode::from(child::run(rest) as u8),
        "sonde" => return ExitCode::from(sondes::run(rest.first().map(String::as_str).unwrap_or("")) as u8),
        "cm7-principal" => cm7_principal(),
        "media-local" => {
            // Temoin : memes appels hors confinement.
            media::checks(None);
            Ok(())
        }
        "profile" => {
            println!(
                "{}",
                sandbox::profile(
                    Role::parse(rest.first().map(String::as_str).unwrap_or("decode")).unwrap_or(Role::Decode),
                    &os::exe()
                )
            );
            Ok(())
        }
        "essai" => match rest.first().map(String::as_str).unwrap_or("") {
            "droits" => essai_droits(),
            "cm9" => essai_cm9(),
            "cm26" => essai_cm26(),
            "cm6" => essai_cm6(),
            "cm7" => essai_cm7(),
            "cm8" => essai_cm8(),
            "lancement" => essai_lancement(),
            "media" => essai_media(),
            "cm8-depassement" => essai_cm8_depassement(),
            "profil" => essai_profil(
                rest.get(1).map(String::as_str).unwrap_or(""),
                rest.get(2).map(String::as_str).unwrap_or(""),
            ),
            _ => Err("essais : droits | cm9 | cm26 | cm6 | cm7 | cm8 | media | lancement".into()),
        },
        _ => Err("usage : essai <nom> | sonde <nom> | profile [role]".into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erreur : {e}");
            ExitCode::FAILURE
        }
    }
}
