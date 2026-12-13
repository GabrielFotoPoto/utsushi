//! Icône de `utsushi.exe` : ressource Windows compilée par `rc.exe` (kit de développement Windows, déjà exigé par
//! l'éditeur de liens MSVC) et passée à l'éditeur de liens, sans crate de plus. L'icône est `assets/icone/utsushi.ico`
//! (logo 2B Prune, régénérée par `scripts/icone.ps1`), ressource d'identifiant 1 : c'est celle que l'Explorateur, la
//! barre des tâches et la barre de titre lisent.
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const ICON: &str = "../../assets/icone/utsushi.ico";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-env-changed=RC");
    let target_windows_msvc = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows")
        && env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|e| e == "msvc");
    if !target_windows_msvc {
        return;
    }
    if !cfg!(windows) {
        println!(
            "cargo:warning=construction croisee : l'icone de utsushi.exe n'est pas integree (rc.exe est un outil Windows)"
        );
        return;
    }
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let icon = manifest.join(ICON).canonicalize().unwrap_or_else(|e| panic!("icone introuvable ({ICON}) : {e}"));
    // `canonicalize` rend un chemin `\\?\` que rc.exe ne lit pas : on le retire, et l'on écrit des barres obliques.
    let icon = icon.to_string_lossy().trim_start_matches(r"\\?\").replace('\\', "/");
    let script = out.join("utsushi.rc");
    std::fs::write(&script, format!("1 ICON \"{icon}\"\n")).expect("ecriture du script de ressources");
    let resource = out.join("utsushi.res");
    let rc = find_rc();
    let status = Command::new(&rc)
        .args(["/nologo", "/fo"])
        .arg(&resource)
        .arg(&script)
        .status()
        .unwrap_or_else(|e| panic!("lancement de {} impossible : {e}", rc.display()));
    assert!(status.success(), "rc.exe a echoue ({status}) sur {}", script.display());
    println!("cargo:rustc-link-arg-bins={}", resource.display());
}

/// `rc.exe` : variable `RC`, sinon le kit Windows 10 ou 11 le plus récent pour l'architecture visée, sinon le `PATH`.
fn find_rc() -> PathBuf {
    if let Some(rc) = env::var_os("RC").filter(|v| !v.is_empty()) {
        return PathBuf::from(rc);
    }
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86") => "x86",
        Ok("aarch64") => "arm64",
        _ => "x64",
    };
    let kits = env::var_os("ProgramFiles(x86)").or_else(|| env::var_os("ProgramFiles")).map(PathBuf::from);
    kits.and_then(|k| newest_kit(&k.join("Windows Kits").join("10").join("bin"), arch))
        .unwrap_or_else(|| PathBuf::from("rc.exe"))
}

/// Le dossier `10.x.y.z` au numéro le plus haut qui contient `<arch>\rc.exe`.
fn newest_kit(bin: &Path, arch: &str) -> Option<PathBuf> {
    let version = |name: &str| -> Vec<u32> { name.split('.').map_while(|part| part.parse().ok()).collect() };
    let mut kits: Vec<(Vec<u32>, PathBuf)> = std::fs::read_dir(bin)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let rc = entry.path().join(arch).join("rc.exe");
            let numbers = version(&entry.file_name().to_string_lossy());
            (!numbers.is_empty() && rc.is_file()).then_some((numbers, rc))
        })
        .collect();
    kits.sort();
    kits.pop().map(|(_, rc)| rc)
}
