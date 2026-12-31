//! Ressources de `utsushi.exe` (icône et informations de version) : script Windows compilé par `rc.exe` (kit de
//! développement Windows, déjà exigé par l'éditeur de liens MSVC) et passé à l'éditeur de liens, sans crate de plus.
//! L'icône est `assets/icone/utsushi.ico` (logo 2B Prune, régénérée par `scripts/icone.ps1`), ressource d'identifiant
//! 1 : c'est celle que l'Explorateur, la barre des tâches et la barre de titre lisent. Les informations de version
//! donnent à Windows un nom affiché (« Utsushi ») quand il n'y a pas de nom convivial dans le registre.
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

const ICON: &str = "../../assets/icone/utsushi.ico";

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={ICON}");
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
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
    let version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION absent");
    let script_text = resource_script(&icon, &version).unwrap_or_else(|e| panic!("{e}"));
    let script = out.join("utsushi.rc");
    std::fs::write(&script, script_text).expect("ecriture du script de ressources");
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

struct PackageVersion {
    major: u16,
    minor: u16,
    patch: u16,
    text: String,
}

/// Version du paquet au format `major.minor.patch` avec suffixe de pré-version facultatif (`-rc.N`, etc.).
/// Tout autre format arrête la construction : mieux vaut échouer que graver une version fausse dans le binaire.
fn parse_package_version(version: &str) -> Result<PackageVersion, String> {
    let invalid = || {
        format!(
            "version de paquet inattendue « {version} » : attendu major.minor.patch avec suffixe de pre-version facultatif (chiffres sur 16 bits)"
        )
    };
    if version.is_empty() || version.chars().any(|c| c == '"' || c.is_control()) {
        return Err(invalid());
    }
    let (core, suffix) = match version.split_once('-') {
        Some((core, suffix)) => (core, Some(suffix)),
        None => (version, None),
    };
    let valid_suffix = suffix.is_none_or(|suffix| {
        suffix.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
    });
    if !valid_suffix {
        return Err(invalid());
    }
    let numbers: Vec<&str> = core.split('.').collect();
    if numbers.len() != 3 || numbers.iter().any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit())) {
        return Err(invalid());
    }
    let number = |part: &str| part.parse::<u16>().map_err(|_| invalid());
    Ok(PackageVersion {
        major: number(numbers[0])?,
        minor: number(numbers[1])?,
        patch: number(numbers[2])?,
        text: version.to_string(),
    })
}

fn resource_script(icon: &str, version: &str) -> Result<String, String> {
    let version = parse_package_version(version)?;
    let PackageVersion { major, minor, patch, text } = version;
    Ok(format!(
        "1 ICON \"{icon}\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {major},{minor},{patch},0\n\
         PRODUCTVERSION {major},{minor},{patch},0\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         BEGIN\n\
           BLOCK \"StringFileInfo\"\n\
           BEGIN\n\
             BLOCK \"040904B0\"\n\
             BEGIN\n\
               VALUE \"FileDescription\", \"Utsushi\"\n\
               VALUE \"ProductName\", \"Utsushi\"\n\
               VALUE \"OriginalFilename\", \"utsushi.exe\"\n\
               VALUE \"FileVersion\", \"{text}\"\n\
               VALUE \"ProductVersion\", \"{text}\"\n\
             END\n\
           END\n\
           BLOCK \"VarFileInfo\"\n\
           BEGIN\n\
             VALUE \"Translation\", 0x409, 1200\n\
           END\n\
         END\n"
    ))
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
