//! Tests d'integration de la reparation des droits de confinement (lot pre-version Windows, V2) :
//! - P1/V2 : dans un dossier prive (sans `S-1-15-2-1`), le lancement AppContainer echoue avec
//!   `ExecutableUnreadableByAppContainer`, puis apres `repair_packaged_in_for_test` (sans toucher
//!   au dossier parent), le fils AppContainer demarre et reussit la poignee de main IPC.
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
    SpawnError, Timeouts, repair_packaged_in_for_test,
};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
use windows::core::{HSTRING, PCWSTR, PWSTR};

const PACKAGE_MARKERS: &[&str] = &["LICENSE", "README-PREVERSION.md", "THIRD-PARTY-LICENSES"];

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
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

fn create_packaged_dir(dir: &Path) {
    for name in DELIVERABLE_EXES {
        fs::write(dir.join(name), b"ZZ-TEST-EXE").expect("creation exe fictif");
    }
    for marker in PACKAGE_MARKERS {
        fs::write(dir.join(marker), b"ZZ-TEST-MARKER").expect("creation marqueur paquet");
    }
}

#[test]
fn p2_et_p3_reparation_ciblee_quatre_exe_sans_heritage_ni_effet_de_bord() {
    let tmp = TempDir::new("nominal");
    make_private_dir(tmp.path());
    create_packaged_dir(tmp.path());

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
    let outcome = repair_packaged_in_for_test(tmp.path()).expect("reparation nominale");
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
    let second = repair_packaged_in_for_test(tmp.path()).expect("second appel P3");
    assert_eq!(second, RepairOutcome::AlreadyReadable);
    for (idx, name) in DELIVERABLE_EXES.iter().enumerate() {
        assert_eq!(read_dacl_sddl(&tmp.path().join(name)), exe_sddls_after_first[idx]);
    }
}

#[test]
fn p2_refuse_jonction_ntfs_sans_modifier_les_droits() {
    let real_dir = TempDir::new("jonction-cible");
    make_private_dir(real_dir.path());
    create_packaged_dir(real_dir.path());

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

    let err = repair_packaged_in_for_test(&junction).expect_err("jonction doit etre refusee");
    assert_eq!(err, RepairError::RefusedLocation(RefusalReason::ReparsePointOrRedirected));

    // Aucune ACL modifiee sur la cible.
    assert_eq!(read_dacl_sddl(&real_dir.path().join(DELIVERABLE_EXES[0])), sddl_before);

    let _ = Command::new("cmd").args(["/c", "rmdir"]).arg(&junction).status();
}

#[test]
fn p2_refuse_lien_physique_hardlink_et_ne_modifie_rien() {
    let tmp = TempDir::new("hardlink");
    make_private_dir(tmp.path());
    create_packaged_dir(tmp.path());

    // Cree un lien physique vers le dernier executable (`nNumberOfLinks == 2`).
    let alias = tmp.path().join("alias-hardlink.exe");
    fs::hard_link(tmp.path().join(DELIVERABLE_EXES[3]), &alias).expect("hard_link");

    let sddls_before: Vec<String> = DELIVERABLE_EXES.iter().map(|n| read_dacl_sddl(&tmp.path().join(n))).collect();

    let err = repair_packaged_in_for_test(tmp.path()).expect_err("hardlink doit etre refuse");
    assert_eq!(err, RepairError::InvalidExecutable { file: DELIVERABLE_EXES[3] });

    for (idx, name) in DELIVERABLE_EXES.iter().enumerate() {
        assert_eq!(read_dacl_sddl(&tmp.path().join(name)), sddls_before[idx]);
    }
}

#[test]
fn p2_refuse_si_un_executable_manque_et_ne_modifie_rien() {
    let tmp = TempDir::new("manquant");
    make_private_dir(tmp.path());
    for marker in PACKAGE_MARKERS {
        fs::write(tmp.path().join(marker), b"ZZ-TEST-MARKER").expect("marker");
    }
    for name in &DELIVERABLE_EXES[..3] {
        fs::write(tmp.path().join(name), b"ZZ-TEST-EXE").expect("exe");
    }
    let sddls_before: Vec<String> = DELIVERABLE_EXES[..3].iter().map(|n| read_dacl_sddl(&tmp.path().join(n))).collect();

    let err = repair_packaged_in_for_test(tmp.path()).expect_err("exe manquant doit echouer");
    assert_eq!(err, RepairError::InvalidExecutable { file: DELIVERABLE_EXES[3] });

    for (idx, name) in DELIVERABLE_EXES[..3].iter().enumerate() {
        assert_eq!(read_dacl_sddl(&tmp.path().join(name)), sddls_before[idx]);
    }
}

#[test]
fn p1_v2_vrai_lancement_appcontainer_reussit_apres_reparation_sans_droit_sur_le_dossier() {
    // Prouve empiriquement (mesure V2, docs/LOT-PREVERSION-WINDOWS.md section 4) que :
    // 1. Dans un dossier prive (sans S-1-15-2-1 ni sur le dossier ni sur les exe), le lancement
    //    AppContainer echoue avec `SpawnError::ExecutableUnreadableByAppContainer`.
    // 2. Apres `repair_packaged_in_for_test` (dossier parent intact), le fils AppContainer demarre
    //    et reussit la poignee de main IPC (`Hello`/`HelloAck`).
    let tmp = TempDir::new("vrai-ac");
    make_private_dir(tmp.path());
    create_packaged_dir(tmp.path());

    let src_fake = commun::example("fils_factice");
    let dst_decode = tmp.path().join("utsushi-decode.exe");
    fs::copy(&src_fake, &dst_decode).expect("copie binaire fils factice");

    let timeouts = Timeouts::default();
    let spec_decode = ChildSpec {
        exe: dst_decode.clone(),
        args: vec!["--mode".into(), "normal".into(), "--role".into(), "decode".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::DECODE),
    };

    // Avant reparation : refus type sans repli.
    let err = match commun::supervisor().spawn(&spec_decode, Peer::Decode, timeouts) {
        Ok(_) => panic!("doit refuser avant reparation"),
        Err(e) => e,
    };
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer);

    let dir_sddl_before = read_dacl_sddl(tmp.path());

    // Reparation du paquet (aucun droit pose sur le dossier).
    let outcome = repair_packaged_in_for_test(tmp.path()).expect("reparation");
    assert_eq!(outcome, RepairOutcome::Repaired);
    assert_eq!(read_dacl_sddl(tmp.path()), dir_sddl_before, "le dossier ne doit pas etre modifie");

    // Apres reparation : fils AppContainer demarre et reussit la poignee de main IPC.
    let child = commun::supervisor()
        .spawn(&spec_decode, Peer::Decode, timeouts)
        .expect("lancement AppContainer apres reparation");
    drop(child);
}

#[test]
#[ignore = "exige utsushi-analyze-child.exe construit (lance par scripts/verify.ps1 apres construction des fils)"]
fn p1_v2_vrai_binaire_analyze_child_appcontainer_apres_reparation() {
    // Test inconditionnel avec le vrai binaire produit `utsushi-analyze-child.exe` : echoue si absent.
    let real_analyze_src = std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.ancestors()
                .find(|d| d.join("utsushi-analyze-child.exe").is_file())
                .map(|d| d.join("utsushi-analyze-child.exe"))
        })
        .expect("utsushi-analyze-child.exe introuvable : lancer `cargo build --workspace --locked` avant ce test");

    let tmp = TempDir::new("vrai-analyze-ac");
    make_private_dir(tmp.path());
    create_packaged_dir(tmp.path());

    let dst_analyze = tmp.path().join("utsushi-analyze-child.exe");
    fs::copy(&real_analyze_src, &dst_analyze).expect("copie vrai utsushi-analyze-child.exe");

    let timeouts = Timeouts::default();
    let spec_real_analyze = ChildSpec {
        exe: dst_analyze,
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };

    // Avant reparation : refus type sans repli.
    let err = match commun::supervisor().spawn(&spec_real_analyze, Peer::Analyze, timeouts) {
        Ok(_) => panic!("doit refuser avant reparation"),
        Err(e) => e,
    };
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer);

    let dir_sddl_before = read_dacl_sddl(tmp.path());
    let outcome = repair_packaged_in_for_test(tmp.path()).expect("reparation");
    assert_eq!(outcome, RepairOutcome::Repaired);
    assert_eq!(read_dacl_sddl(tmp.path()), dir_sddl_before, "le dossier ne doit pas etre modifie");

    let real_child = commun::supervisor()
        .spawn(&spec_real_analyze, Peer::Analyze, timeouts)
        .expect("lancement du vrai utsushi-analyze-child.exe en AppContainer apres reparation");
    drop(real_child);
}
