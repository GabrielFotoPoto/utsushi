//! Tests d'integration de la reparation des droits de confinement (lot pre-version Windows, V2) :
//! - P1/V2 : dans un dossier prive (sans `S-1-15-2-1`), le lancement AppContainer echoue avec
//!   `ExecutableUnreadableByAppContainer`, puis apres `repair_appcontainer_executables_in` (sans toucher
//!   au dossier parent), le vrai fils AppContainer demarre et repond.
//! - P2 : seuls les quatre executables recoivent `(RX)` sans heritage pour `S-1-15-2-1`, les droits
//!   existants sont inchanges, le dossier parent, les sous-dossiers et fichiers voisins restent
//!   strictement intacts ; jonctions, liens physiques, executables manquants et emplacements interdits
//!   sont refuses sans aucune modification.
//! - P3 : si les quatre executables sont deja lisibles, `AlreadyReadable` sans aucune modification.
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use utsushi_ipc::Peer;
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, DELIVERABLE_EXES, Policies, RefusalReason, RepairError, RepairOutcome,
    SpawnError, Timeouts, repair_appcontainer_executables, repair_appcontainer_executables_in,
};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::core::{HSTRING, PCWSTR, PWSTR};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        // Utilise `%LOCALAPPDATA%\Temp` ou `std::env::temp_dir()` : dossier local reel sans jonction.
        let base = std::env::temp_dir();
        let canonical_base = fs::canonicalize(&base).unwrap_or(base);
        let clean = canonical_base.to_string_lossy().strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(canonical_base);
        let path = clean.join(format!("ZZ-TEST-acl-repair-{tag}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("creation dossier temporaire");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Coupe l'heritage et ne garde que l'utilisateur courant (et SYSTEM) sur `dir`, sans `S-1-15-2-1`.
fn make_private_dir(dir: &Path) {
    let user = std::env::var("USERNAME").expect("USERNAME present");
    let status = Command::new("icacls")
        .arg(dir)
        .args(["/inheritance:r", "/grant:r", &format!("{user}:(OI)(CI)F"), "/grant", "SYSTEM:(OI)(CI)F"])
        .status()
        .expect("icacls");
    assert!(status.success(), "icacls prive doit reussir sur {}", dir.display());
}

/// Lit la DACL d'un chemin sous forme de chaine SDDL (lecture seule).
fn read_dacl_sddl(path: &Path) -> String {
    let wide = HSTRING::from(path.as_os_str());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY : lecture seule de la DACL d'un chemin existant ; `sd` est libere par `LocalFree`.
    unsafe {
        let err = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut sd,
        );
        assert_eq!(err.0, 0, "GetNamedSecurityInfoW a echoue : {}", err.0);
        let mut sddl = PWSTR::null();
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            1, // SDDL_REVISION_1
            DACL_SECURITY_INFORMATION,
            &mut sddl,
            None,
        )
        .expect("ConvertSecurityDescriptorToStringSecurityDescriptorW");
        let text = sddl.to_string().expect("UTF-16 valide");
        let _ = LocalFree(Some(HLOCAL(sddl.0.cast())));
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        text
    }
}

fn create_four_exes(dir: &Path) {
    for name in DELIVERABLE_EXES {
        fs::write(dir.join(name), b"ZZ-TEST-EXE").expect("creation exe fictif");
    }
}

#[test]
fn p2_et_p3_reparation_ciblee_quatre_exe_sans_heritage_ni_effet_de_bord() {
    let tmp = TempDir::new("nominal");
    make_private_dir(tmp.path());
    create_four_exes(tmp.path());

    // Fichier voisin et sous-dossier qui ne doivent JAMAIS etre touches.
    let neighbor = tmp.path().join("ZZ-TEST-voisin.txt");
    fs::write(&neighbor, b"ne pas toucher").expect("voisin");
    let subdir = tmp.path().join("sous-dossier");
    fs::create_dir(&subdir).expect("sous-dossier");

    let dir_sddl_before = read_dacl_sddl(tmp.path());
    let neighbor_sddl_before = read_dacl_sddl(&neighbor);
    let subdir_sddl_before = read_dacl_sddl(&subdir);
    let exe_sddls_before: Vec<String> = DELIVERABLE_EXES.iter().map(|n| read_dacl_sddl(&tmp.path().join(n))).collect();

    for sddl in &exe_sddls_before {
        assert!(!sddl.contains("AC"), "S-1-15-2-1 (AC) ne doit pas etre present avant reparation : {sddl}");
    }

    // Reparation nominale (sans elevation).
    let outcome = repair_appcontainer_executables(tmp.path()).expect("reparation nominale");
    assert_eq!(outcome, RepairOutcome::Repaired);

    // Dossier parent, sous-dossier et fichier voisin strictement intacts.
    assert_eq!(read_dacl_sddl(tmp.path()), dir_sddl_before, "P2 : le dossier parent ne doit pas changer");
    assert_eq!(read_dacl_sddl(&neighbor), neighbor_sddl_before, "P2 : un fichier voisin ne doit pas changer");
    assert_eq!(read_dacl_sddl(&subdir), subdir_sddl_before, "P2 : un sous-dossier ne doit pas changer");

    // Chaque exe gagne exactement l'ACE directe (sans OI/CI) pour S-1-15-2-1 (alias SDDL `AC`).
    for name in DELIVERABLE_EXES {
        let sddl = read_dacl_sddl(&tmp.path().join(name));
        assert!(
            sddl.contains("(A;;0x1200a9;;;AC)") || sddl.contains("(A;;GRGX;;;AC)"),
            "P2 : ACE (RX) sans heritage attendue pour AC sur {name}, recu : {sddl}"
        );
        assert!(!sddl.contains("(A;OI") && !sddl.contains("(A;CI"), "P2 : aucun heritage sur {name} : {sddl}");
    }

    // P3 : un second appel ne modifie plus rien et renvoie AlreadyReadable.
    let exe_sddls_after_first: Vec<String> =
        DELIVERABLE_EXES.iter().map(|n| read_dacl_sddl(&tmp.path().join(n))).collect();
    let second = repair_appcontainer_executables(tmp.path()).expect("second appel P3");
    assert_eq!(second, RepairOutcome::AlreadyReadable);
    for (idx, name) in DELIVERABLE_EXES.iter().enumerate() {
        assert_eq!(read_dacl_sddl(&tmp.path().join(name)), exe_sddls_after_first[idx]);
    }
}

#[test]
fn p2_refuse_jonction_ntfs_sans_modifier_les_droits() {
    let real_dir = TempDir::new("jonction-cible");
    make_private_dir(real_dir.path());
    create_four_exes(real_dir.path());

    let link_parent = TempDir::new("jonction-parent");
    let junction = link_parent.path().join("lien-utsushi");
    let status = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&junction)
        .arg(real_dir.path())
        .status()
        .expect("mklink /J");
    assert!(status.success(), "creation jonction de test");

    let sddl_before = read_dacl_sddl(&real_dir.path().join(DELIVERABLE_EXES[0]));

    let err = repair_appcontainer_executables(&junction).expect_err("jonction doit etre refusee");
    assert_eq!(err, RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));

    // Aucune ACL modifiee sur la cible.
    assert_eq!(read_dacl_sddl(&real_dir.path().join(DELIVERABLE_EXES[0])), sddl_before);

    // Nettoyage de la jonction avant Drop.
    let _ = Command::new("cmd").args(["/c", "rmdir"]).arg(&junction).status();
}

#[test]
fn p2_refuse_lien_physique_hardlink_et_ne_modifie_rien() {
    let tmp = TempDir::new("hardlink");
    make_private_dir(tmp.path());
    create_four_exes(tmp.path());

    // Cree un lien physique vers le dernier executable (`nNumberOfLinks == 2`).
    let alias = tmp.path().join("alias-hardlink.exe");
    fs::hard_link(tmp.path().join(DELIVERABLE_EXES[3]), &alias).expect("hard_link");

    let sddls_before: Vec<String> = DELIVERABLE_EXES.iter().map(|n| read_dacl_sddl(&tmp.path().join(n))).collect();

    let err = repair_appcontainer_executables(tmp.path()).expect_err("hardlink doit etre refuse");
    assert_eq!(err, RepairError::InvalidExecutable { name: DELIVERABLE_EXES[3].to_string() });

    // Aucun des 4 fichiers ne doit avoir ete modifie.
    for (idx, name) in DELIVERABLE_EXES.iter().enumerate() {
        assert_eq!(read_dacl_sddl(&tmp.path().join(name)), sddls_before[idx]);
    }
}

#[test]
fn p2_refuse_si_un_executable_manque_et_ne_modifie_rien() {
    let tmp = TempDir::new("manquant");
    make_private_dir(tmp.path());
    // Ne cree que les 3 premiers.
    for name in &DELIVERABLE_EXES[..3] {
        fs::write(tmp.path().join(name), b"ZZ-TEST-EXE").expect("exe");
    }
    let sddls_before: Vec<String> = DELIVERABLE_EXES[..3].iter().map(|n| read_dacl_sddl(&tmp.path().join(n))).collect();

    let err = repair_appcontainer_executables(tmp.path()).expect_err("exe manquant doit echouer");
    assert_eq!(err, RepairError::InvalidExecutable { name: DELIVERABLE_EXES[3].to_string() });

    for (idx, name) in DELIVERABLE_EXES[..3].iter().enumerate() {
        assert_eq!(read_dacl_sddl(&tmp.path().join(name)), sddls_before[idx]);
    }
}

#[test]
fn p1_v2_vrai_lancement_appcontainer_reussit_apres_reparation_sans_droit_sur_le_dossier() {
    // Prouve empiriquement (mesure V2, docs/LOT-PREVERSION-WINDOWS.md section 4) que :
    // 1. Dans un dossier prive (sans S-1-15-2-1 ni sur le dossier ni sur l'exe), le lancement
    //    AppContainer echoue avec `SpawnError::ExecutableUnreadableByAppContainer`.
    // 2. Apres `repair_appcontainer_executables_in` sur le fichier seul (dossier parent intact),
    //    le vrai processus fils AppContainer demarre, reussit la poignee de main IPC et repond.
    let tmp = TempDir::new("vrai-ac");
    make_private_dir(tmp.path());

    let src_exe = commun::example("fils_factice");
    let exe_name = "utsushi-decode.exe";
    let dst_exe = tmp.path().join(exe_name);
    fs::copy(&src_exe, &dst_exe).expect("copie binaire fils");

    let profile = AppContainerProfile::DECODE;
    let spec = ChildSpec {
        exe: dst_exe.clone(),
        args: vec!["--mode".into(), "normal".into(), "--role".into(), "decode".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(profile),
    };
    let timeouts = Timeouts::default();

    // Avant reparation : refus type sans repli.
    let err = match commun::supervisor().spawn(&spec, Peer::Decode, timeouts) {
        Ok(_) => panic!("doit refuser avant reparation"),
        Err(e) => e,
    };
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer);

    let dir_sddl_before = read_dacl_sddl(tmp.path());

    // Reparation du seul executable (aucun droit pose sur le dossier).
    let outcome = repair_appcontainer_executables_in(tmp.path(), &[exe_name]).expect("reparation");
    assert_eq!(outcome, RepairOutcome::Repaired);
    assert_eq!(read_dacl_sddl(tmp.path()), dir_sddl_before, "le dossier ne doit pas etre modifie");

    // Apres reparation : le vrai fils AppContainer demarre et reussit la poignee de main IPC (`Hello`/`HelloAck`).
    let child =
        commun::supervisor().spawn(&spec, Peer::Decode, timeouts).expect("lancement AppContainer apres reparation");
    drop(child);
}
