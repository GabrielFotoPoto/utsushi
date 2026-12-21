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

/// Acces que le confinement doit refuser et qu'un fils non confine obtient (le temoin le verifie un par un).
const CM4_DENIED: [&str; 3] = ["cm4-chemin-du-fichier", "cm4-ouverture-dossier-personnel", "cm4-fichier-personnel"];
const CM5_DENIED: [&str; 6] = ["cm5-tcp", "cm5-udp", "cm5-unix", "cm5-posix-spawn", "cm5-fork", "cm5-service-mach"];

/// Un acces reseau est refuse si la creation du socket l'est, ou, creation permise, si la connexion ou l'envoi l'est.
fn network_refused(r: &Report, name: &str) -> bool {
    let creation = r.probe(&format!("{name}-creation"));
    creation.is_some_and(|v| v.starts_with("REFUSE")) || (creation == Some("PERMIS") && refused(r, name))
}

fn cm5_refused(r: &Report, name: &str) -> bool {
    if ["cm5-tcp", "cm5-udp", "cm5-unix"].contains(&name) {
        network_refused(r, name)
    } else {
        refused(r, name)
    }
}

/// Le fils dit-il que son entree et sa sortie d'erreur sont /dev/null ?
fn stdin_and_stderr_are_devnull(r: &Report) -> bool {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let path = std::ffi::CString::new("/dev/null").unwrap();
    if unsafe { libc::stat(path.as_ptr(), &mut st) } != 0 {
        return false;
    }
    let is_null = |fd: u8| r.lines.iter().any(|l| l == &format!("FD{fd} true {}", st.st_rdev));
    is_null(0) && is_null(2)
}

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
        expect(stdin_and_stderr_are_devnull(&r), "CM3 entree et sortie d'erreur vers /dev/null (aucun canal de plus)")?;
        expect(r.lines.iter().any(|l| l == "FICHIER ordinaire"), "CM3 descripteur recu : fichier ordinaire")?;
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
        expect(r.probe("cm4-ecriture-descripteur") == Some("REFUSE 9"), "CM4 ecriture par le descripteur : EBADF")?;
        // F_GETPATH est permis ou non ; s'il l'est, le chemin rendu ne rouvre pas le fichier.
        expect(
            !allowed(&r, "cm4-f-getpath") || refused(&r, "cm4-chemin-de-f-getpath"),
            "CM4 chemin rendu par F_GETPATH : reouverture refusee",
        )?;
        for p in CM5_DENIED {
            expect(cm5_refused(&r, p), &format!("CM5 {p} refuse"))?;
        }
        expect(refused(&r, "cm9-stockage-autre"), "CM9 stockage d'un autre role refuse")?;
        expect(r.status.as_deref() == Some("sortie 0"), "fils termine normalement")?;
    }
    println!("-- temoin negatif : fils non confine, envoi force");
    let r = sup.session(Role::Decode, "skip-confinement", 0, &t, 0, true)?;
    print_probes(&r);
    expect(
        r.proof_result == Some(sandbox::Proof::NotConfined) && r.proof.is_none(),
        "temoin : non confine selon le systeme, aucune preuve enregistree",
    )?;
    for p in CM4_DENIED.iter().chain(CM5_DENIED.iter()).chain(["cm9-stockage-autre"].iter()) {
        let creation_ok = !["cm5-tcp", "cm5-udp", "cm5-unix"].contains(p) || allowed(&r, &format!("{p}-creation"));
        expect(allowed(&r, p) && creation_ok, &format!("temoin : {p} permis sans confinement"))?;
    }
    expect(
        r.probe("cm4-ecriture-descripteur") == Some("REFUSE 9"),
        "temoin : l'ecriture reste refusee (descripteur en lecture seule : ce refus ne doit rien au confinement)",
    )?;
    expect(r.status.as_deref() == Some("sortie 0"), "temoin : fils termine normalement")?;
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
    expect(refused(&r, "cm9-stockage-autre"), "CM9 stockage d'un autre role refuse")?;
    let control = sup.session(Role::Decode, "skip-confinement", 0, &t, victim.pid, true)?;
    print_probes(&control);
    expect(allowed(&control, "cm9-signal"), "temoin : sans confinement, le signal est permis")?;
    expect(allowed(&control, "cm9-stockage-autre"), "temoin : sans confinement, le stockage est lisible")?;
    // task_for_pid est refuse meme sans confinement : ce refus ne doit rien a Seatbelt et ne prouve rien ici.
    expect(
        refused(&control, "cm9-task-for-pid"),
        "temoin : task_for_pid refuse aussi sans confinement (refus non attribuable au confinement)",
    )?;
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
        r.refusal == Some(Refusal::ConfinementNotProven(sandbox::Proof::NotConfined)),
        "absence de confinement constatee par le systeme",
    )?;
    expect(!r.file_sent, "aucun descripteur transmis")?;
    expect(r.status.as_deref() == Some("signal 9"), "fils tue par le principal")?;
    // Confine, mais par le profil d'un autre role : refuse aussi.
    let other = std::env::temp_dir().join(format!("utsushi-m1-profil-{}.sb", std::process::id()));
    std::fs::write(&other, sandbox::profile(Role::Analyze, &os::exe())).map_err(|e| e.to_string())?;
    let r = sup.session(Role::Decode, &format!("profil:{}", other.display()), 0, &t, 0, false)?;
    let _ = std::fs::remove_file(&other);
    println!("  refus : {:?} ; statut : {:?}", r.refusal, r.status);
    expect(
        r.refusal == Some(Refusal::ConfinementNotProven(sandbox::Proof::WrongProfile)) && !r.file_sent,
        "fils de decodage confine par le profil de l'analyse : refuse, rien transmis",
    )?;
    // Profil du bon role, elargi : memes services media (l'ancienne signature l'acceptait), plus le reseau et la
    // lecture des composants audio. La signature etendue le refuse.
    for (extra, label) in [
        ("(allow network-outbound)", "reseau sortant"),
        ("(allow file-read-data (subpath \"/System/Library/Components\"))", "lecture des composants audio"),
    ] {
        let wider = format!("{}{extra}\n", sandbox::profile(Role::Decode, &os::exe()));
        std::fs::write(&other, wider).map_err(|e| e.to_string())?;
        let r = sup.session(Role::Decode, &format!("profil:{}", other.display()), 0, &t, 0, false)?;
        let _ = std::fs::remove_file(&other);
        expect(
            r.refusal == Some(Refusal::ConfinementNotProven(sandbox::Proof::WrongProfile)) && !r.file_sent,
            &format!("profil de decodage elargi ({label}) : refuse, rien transmis"),
        )?;
    }
    // Fils mort entre READY et le constat : sandbox_check repondrait 1, la preuve le refuse.
    let mut paused = Supervisor::start()?;
    paused.pause_before_proof = Some(Duration::from_millis(300));
    let r = paused.session(Role::Decode, "die-after-ready", 0, &t, 0, false)?;
    println!("  refus : {:?} ; statut : {:?}", r.refusal, r.status);
    expect(
        r.refusal == Some(Refusal::ConfinementNotProven(sandbox::Proof::NotAlive)) && !r.file_sent,
        "fils mort avant le constat : pas de preuve, rien transmis",
    )?;
    expect(r.status.as_deref() == Some("sortie 0"), "statut reel du fils mort conserve par le faucheur")?;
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
    expect(r.refusal == Some(Refusal::DiedBeforeReady(code)), "fils arrete avant READY (code dedie)")?;
    expect(!r.lines.iter().any(|l| l.starts_with("AVANT")), "arret avant toute operation du fils")?;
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
        if !os::readable(f.as_raw_fd(), Duration::from_millis(100)) {
            continue;
        }
        let mut buf = [0u8; 256];
        match std::io::Read::read(&mut f, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
    }
    let first = text.lines().next().unwrap_or("").to_string();
    let words: Vec<libc::pid_t> = first.split_whitespace().filter_map(|w| w.parse().ok()).collect();
    let [child_pid, other_pid, reaper_pid] = words[..] else {
        return Err(format!("cm7 : sortie inattendue {text:?}"));
    };
    println!("  fils obstines {child_pid} et {other_pid}, faucheur {reaper_pid}, principal {main}");
    // Laisse le principal entrer dans son attente W avant de le tuer (le principal annonce l'envoi de W ; le
    // faucheur y entre aussitot, l'attente durant 5 s).
    while !text.contains("W envoye") && Instant::now() < deadline {
        if !os::readable(f.as_raw_fd(), Duration::from_millis(100)) {
            continue;
        }
        let mut buf = [0u8; 256];
        match std::io::Read::read(&mut f, &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => text.push_str(&String::from_utf8_lossy(&buf[..n])),
        }
    }
    expect(text.contains("W envoye"), "principal entre dans son attente W")?;
    std::thread::sleep(Duration::from_millis(100));
    unsafe { libc::kill(main, libc::SIGKILL) };
    let killed_at = Instant::now();
    let status = os::wait(main)?;
    expect(os::describe(status) == "signal 9", "principal tue par SIGKILL")?;
    // Le principal tue n'a pas pu retirer ses cibles d'essai : l'essai, qui l'a lance, s'en charge.
    supervisor::remove_targets(main as u32);
    let gone = |pid| unsafe { libc::kill(pid, 0) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
    while !(gone(child_pid) && gone(other_pid) && gone(reaper_pid)) && killed_at.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(5));
    }
    let delay = killed_at.elapsed();
    expect(
        gone(child_pid) && gone(other_pid) && delay < Duration::from_secs(2),
        &format!(
            "deux fils obstines termines en moins de 2 s, faucheur pris pendant une attente W ({} ms)",
            delay.as_millis()
        ),
    )?;
    expect(gone(reaper_pid), "faucheur termine (aucun orphelin)")?;
    Ok(())
}

/// Principal de l'essai CM7 : lance un fils obstine confine, publie les PID, attend d'etre tue.
fn cm7_principal() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let a = sup.session(Role::Analyze, "stubborn", 0, &t, 0, false)?;
    let d = sup.session(Role::Decode, "stubborn", 0, &t, 0, false)?;
    if !(a.file_sent && d.file_sent) {
        return Err("fils obstines non lances".into());
    }
    println!("{} {} {}", a.pid, d.pid, sup.reaper);
    // Le faucheur est occupe a attendre un fils qui ne finira pas (commande W, 5 s) quand le principal est tue.
    println!("W envoye");
    let _ = sup.wait(a.pid);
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
        // Pic : maximum de l'empreinte physique tenu par le noyau sur toute la vie du fils, lu apres sa fin. Le
        // compte annonce par le fils (tranches de 64 Kio touchees) n'est qu'un repere.
        let peak = r.peak_mib.ok_or("pic illisible")?;
        let touched =
            r.lines.iter().filter_map(|l| l.strip_prefix("TOUCHE ")?.parse::<f64>().ok()).fold(0.0, f64::max) / 16.0;
        println!(
            "  {spec:12} -> {status} ({} ms) ; pic noyau {peak:.4} Mio ; touche annonce {touched:.1} Mio",
            start.elapsed().as_millis()
        );
        if killed && spec.ends_with(":1") {
            // Le noyau arrete au premier franchissement : au plus une page (16 Kio) au-dela de la limite.
            expect(
                peak <= LIMIT_MIB + 16.0 / 1024.0,
                &format!("{spec} : pic noyau au plus une page au-dela de la limite"),
            )?;
        }
        // Allocations concurrentes : le depassement est mesure a part (`essai cm8-depassement`), sans seuil ici.
        let ok =
            if killed { status == "signal 9" } else { status == "sortie 0" && r.lines.iter().any(|l| l == "ALLOC OK") };
        expect(
            ok && r.file_sent,
            &format!("{spec} : {}", if killed { "tue par le noyau" } else { "sous la limite, termine" }),
        )?;
    }
    // Temoin : le meme fils sans limite termine normalement ; l'arret ci-dessus vient donc de la limite.
    let r = sup.session(Role::Audio, "alloc:96:1", 0, &t, 0, false)?;
    expect(
        r.status.as_deref() == Some("sortie 0") && r.lines.iter().any(|l| l == "ALLOC OK"),
        "temoin sans limite : 96 Mio alloues, fils termine normalement",
    )?;
    let r = sup.session(Role::Analyze, "none", 0, &t, 0, false)?;
    expect(r.status.as_deref() == Some("sortie 0"), "principal utilisable ensuite")?;
    Ok(())
}

/// CM8a, allocations concurrentes : depassement de la limite par le pic noyau, sur 100 essais par cas.
/// Observation, sans seuil : chaque fils doit seulement etre tue par le noyau.
fn essai_cm8_depassement() -> Res {
    const RUNS: usize = 100;
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    // Resultats bruts gardes pour relecture : cas, essai, depart, tranches annoncees, statut, duree de la session.
    // Un fichier par serie (horodate) : les series precedentes ne sont jamais ecrasees.
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let raw_path = std::path::PathBuf::from(format!("target/cm8-depassement-{stamp}.csv"));
    let mut raw = String::from("cas,essai,pic_noyau_mio,depassement_mio,statut,session_ms\n");
    for spec in ["alloc:16:8", "alloc:8:16", "alloc:4:32"] {
        let mut overshoot = Vec::with_capacity(RUNS);
        let mut longest: u128 = 0;
        for run in 0..RUNS {
            let start = Instant::now();
            let r = sup.session(Role::Audio, spec, 32, &t, 0, false)?;
            let ms = start.elapsed().as_millis();
            let status = r.status.clone().unwrap_or_default();
            let peak = r.peak_mib.ok_or("pic illisible")?;
            let over = (peak - 32.0).max(0.0);
            raw.push_str(&format!("{spec},{run},{peak:.3},{over:.3},{status},{ms}\n"));
            if status != "signal 9" {
                return Err(format!("{spec} : {status} au lieu de signal 9"));
            }
            overshoot.push(over);
            longest = longest.max(ms);
        }
        overshoot.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "  {spec:11} : {RUNS} essais, tous tues ; depassement median {:.2}, 95e centile {:.2}, pire {:.2} Mio ; \
             session la plus longue {longest} ms",
            overshoot[RUNS / 2],
            overshoot[RUNS * 95 / 100],
            overshoot[RUNS - 1]
        );
    }
    std::fs::write(&raw_path, raw).map_err(|e| format!("resultats bruts : {e}"))?;
    println!("  resultats bruts : {}", raw_path.display());
    Ok(())
}

/// CM8 : un fils compromis tente de se re-executer pour allouer hors de sa limite memoire (un `execve` simple la
/// perd, constate). Le profil n'autorisant aucune execution, c'est refuse.
fn essai_reexec() -> Res {
    let sup = Supervisor::start()?;
    let t = Targets::new()?;
    let r = sup.session(Role::Audio, "reexec-alloc:60", 32, &t, 0, false)?;
    let lines: Vec<&String> = r.lines.iter().filter(|l| !l.starts_with("SONDE")).collect();
    println!("  statut {:?} ; lignes {lines:?}", r.status);
    expect(
        r.lines.iter().any(|l| l == "REEXEC REFUSE 1") && r.status.as_deref() == Some("sortie 0"),
        "re-execution refusee (EPERM) : la limite memoire ne peut pas etre perdue",
    )?;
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
        let failed = |name: &str| r.lines.iter().any(|l| l.starts_with(&format!("MEDIA {name} ECHEC")));
        // Hors du role audio, AudioToolbox fait tomber le fils (SIGBUS) une fois la tentative annoncee.
        let aac_crashed = r.lines.iter().any(|l| l == "MEDIA aac-tentative")
            && !r.lines.iter().any(|l| l.starts_with("MEDIA aac-convertisseur"))
            && r.status.as_deref() == Some("signal 10");
        expect(
            ok("memoire-partagee") && shared,
            &format!("{} : memoire partagee ecrite, relue par le principal", role.name()),
        )?;
        match role {
            Role::Decode => {
                expect(ok("vt-session-materielle"), "decodage : session VideoToolbox materielle")?;
                expect(ok("iosurface"), "decodage : IOSurface")?;
                expect(aac_crashed, "decodage : AudioToolbox refuse (le fils tombe, SIGBUS)")?;
            }
            Role::Audio => {
                expect(
                    ok("aac-convertisseur") && ok("aac-decodage"),
                    "audio : AAC decode par AudioToolbox, PCM silencieux",
                )?;
                expect(failed("vt-session-materielle"), "audio : VideoToolbox refuse")?;
                expect(failed("iosurface"), "audio : IOSurface refusee")?;
                expect(r.status.as_deref() == Some("sortie 0"), "audio : fils termine normalement")?;
            }
            Role::Analyze => {
                expect(failed("vt-session-materielle"), "analyse : VideoToolbox refuse")?;
                expect(failed("iosurface"), "analyse : IOSurface refusee")?;
                expect(aac_crashed, "analyse : AudioToolbox refuse (le fils tombe, SIGBUS)")?;
            }
        }
    }
    Ok(())
}

/// Un role sous un profil lu dans un fichier (`profil.sh`) : `essai profil <role> <fichier SBPL>`.
/// Ecrit l'etat de sortie du fils, ses lignes MEDIA, et si la memoire partagee a ete ecrite.
fn essai_profil(role: &str, file: &str) -> Res {
    let role = Role::parse(role).ok_or("role inconnu")?;
    let mut sup = Supervisor::start()?;
    sup.confinement_only = true;
    let t = Targets::new()?;
    let shm = media::create_shm()?;
    let r = sup.session_with(role, &format!("profil:{file}"), 0, &t, 0, false, Some(shm.as_raw_fd()))?;
    println!("STATUT {}", r.status.as_deref().unwrap_or("?"));
    println!("PREUVE {:?}", r.proof_result);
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
            "reexec" => essai_reexec(),
            "profil" => essai_profil(
                rest.get(1).map(String::as_str).unwrap_or(""),
                rest.get(2).map(String::as_str).unwrap_or(""),
            ),
            _ => {
                Err("essais : droits | cm9 | cm26 | cm6 | cm7 | cm8 | cm8-depassement | reexec | media | lancement"
                    .into())
            }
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
