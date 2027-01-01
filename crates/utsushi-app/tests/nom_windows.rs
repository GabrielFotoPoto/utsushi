//! Nom affiché d'Utsushi dans Windows : informations de version de `utsushi.exe`, refus d'une version de paquet
//! inattendue par le script de ressources, et FriendlyAppName des quatre ProgIDs dans l'installeur.
use std::path::Path;

fn installer_source() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../installer/utsushi.iss");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("lecture de {} : {e}", path.display()))
}

#[test]
fn given_the_install_script_when_read_then_the_four_formats_have_friendly_app_name_utsushi() {
    let source = installer_source();
    let lines: Vec<&str> = source.lines().map(str::trim).collect();
    for ext in ["mp4", "mov", "mkv", "avi"] {
        let expected = format!(
            r#"Root: HKCU; Subkey: "Software\Classes\Utsushi.Media.{ext}\shell\open"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "Utsushi"; Flags: uninsdeletekey"#
        );
        assert!(lines.contains(&expected.as_str()), "ligne absente pour .{ext} : {expected}");
    }
    let count = lines.iter().filter(|line| line.contains(r#"ValueName: "FriendlyAppName""#)).count();
    assert_eq!(count, 4, "FriendlyAppName doit être déclaré pour les quatre formats seulement");
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::process::{Command, Output};

    const RT_ICON: u32 = 3;
    const RT_GROUP_ICON: u32 = 14;
    const RT_VERSION: u32 = 16;
    const LOAD_LIBRARY_AS_DATAFILE: u32 = 0x2;
    type VersionParts = (u32, u32, u32, u32);

    #[link(name = "version")]
    unsafe extern "system" {
        fn GetFileVersionInfoSizeW(filename: *const u16, handle: *mut u32) -> u32;
        fn GetFileVersionInfoW(filename: *const u16, handle: u32, len: u32, data: *mut c_void) -> i32;
        fn VerQueryValueW(block: *const c_void, sub_block: *const u16, buffer: *mut *mut c_void, len: *mut u32) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(filename: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn FindResourceW(module: *mut c_void, name: *const u16, kind: *const u16) -> *mut c_void;
        fn SizeofResource(module: *mut c_void, resource: *mut c_void) -> u32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn path_wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn version_value<'a>(data: &'a [u8], query: &str, unit_size: usize) -> Option<&'a [u8]> {
        let query = wide(query);
        let mut buffer: *mut c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let ok = unsafe { VerQueryValueW(data.as_ptr().cast(), query.as_ptr(), &mut buffer, &mut len) };
        if ok == 0 || len == 0 {
            return None;
        }
        let start = (buffer as usize).checked_sub(data.as_ptr() as usize)?;
        let bytes = (len as usize).checked_mul(unit_size)?;
        data.get(start..start.checked_add(bytes)?)
    }

    fn version_strings(path: &Path) -> BTreeMap<String, String> {
        let file = path_wide(path);
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(file.as_ptr(), &mut handle) };
        assert!(size > 0, "aucune information de version dans {}", path.display());
        let mut data = vec![0u8; size as usize];
        let ok = unsafe { GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr().cast()) };
        assert!(ok != 0, "lecture des informations de version impossible");

        let translation = version_value(&data, r"\VarFileInfo\Translation", 1).expect("table de traduction absente");
        assert!(translation.len() >= 4, "table de traduction absente");
        let language = u16::from_le_bytes([translation[0], translation[1]]);
        let code_page = u16::from_le_bytes([translation[2], translation[3]]);
        let block = format!(r"\StringFileInfo\{language:04x}{code_page:04x}");

        let mut values = BTreeMap::new();
        for key in ["FileDescription", "ProductName", "OriginalFilename", "FileVersion", "ProductVersion"] {
            let bytes = version_value(&data, &format!(r"{block}\{key}"), 2)
                .unwrap_or_else(|| panic!("champ {key} absent des informations de version"));
            let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
            let text = String::from_utf16_lossy(&units[..units.iter().position(|&u| u == 0).unwrap_or(units.len())]);
            values.insert(key.to_string(), text);
        }
        values
    }

    fn package_numbers(version: &str) -> (u16, u16, u16) {
        let core = version.split(['-', '+']).next().expect("partie numerique");
        let parts: Vec<u16> = core.split('.').map(|p| p.parse().expect("nombre de version")).collect();
        assert_eq!(parts.len(), 3, "version du paquet inattendue : {version}");
        (parts[0], parts[1], parts[2])
    }

    fn fixed_version_parts(path: &Path) -> (VersionParts, VersionParts) {
        let file = path_wide(path);
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(file.as_ptr(), &mut handle) };
        assert!(size > 0, "aucune information de version dans {}", path.display());
        let mut data = vec![0u8; size as usize];
        let ok = unsafe { GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr().cast()) };
        assert!(ok != 0, "lecture des informations de version impossible");
        let fixed = version_value(&data, r"\", 1).expect("VS_FIXEDFILEINFO absent");
        assert!(fixed.len() >= 52, "VS_FIXEDFILEINFO absent");
        let fields: Vec<u32> =
            fixed.as_chunks::<4>().0.iter().take(6).map(|field| u32::from_le_bytes(*field)).collect();
        let parts = |high: u32, low: u32| (high >> 16, high & 0xffff, low >> 16, low & 0xffff);
        (parts(fields[2], fields[3]), parts(fields[4], fields[5]))
    }

    fn resource_size(module: *mut c_void, name: usize, kind: u32) -> u32 {
        let handle = unsafe { FindResourceW(module, name as *const u16, kind as *const u16) };
        if handle.is_null() {
            return 0;
        }
        unsafe { SizeofResource(module, handle) }
    }

    fn build_script(label: &str, package_version: &str) -> (Output, PathBuf) {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
        let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("ZZ-TEST-nom-windows-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        let out = scratch.join("out");
        std::fs::create_dir_all(&out).expect("dossier de sortie");
        let exe = scratch.join("build-script.exe");
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let compiled = Command::new(rustc)
            .args(["--edition=2024", "--crate-name", "nom_windows_build_script", "-o"])
            .arg(&exe)
            .arg(manifest.join("build.rs"))
            .output()
            .expect("compilation de build.rs");
        assert!(
            compiled.status.success(),
            "compilation de build.rs impossible : {}",
            String::from_utf8_lossy(&compiled.stderr)
        );
        let output = Command::new(&exe)
            .env("CARGO_CFG_TARGET_OS", "windows")
            .env("CARGO_CFG_TARGET_ENV", "msvc")
            .env("CARGO_CFG_TARGET_ARCH", "x64")
            .env("CARGO_MANIFEST_DIR", manifest)
            .env("OUT_DIR", &out)
            .env("CARGO_PKG_VERSION", package_version)
            .output()
            .expect("lancement du script de construction");
        (output, out)
    }

    #[test]
    fn given_built_utsushi_exe_when_reading_version_info_then_description_and_package_version_match() {
        let exe = Path::new(env!("CARGO_BIN_EXE_utsushi"));
        let values = version_strings(exe);
        assert_eq!(values.get("FileDescription").map(String::as_str), Some("Utsushi"));
        assert_eq!(values.get("ProductName").map(String::as_str), Some("Utsushi"));
        assert_eq!(values.get("OriginalFilename").map(String::as_str), Some("utsushi.exe"));
        let package = env!("CARGO_PKG_VERSION");
        assert_eq!(values.get("FileVersion").map(String::as_str), Some(package));
        assert_eq!(values.get("ProductVersion").map(String::as_str), Some(package));
        let (major, minor, patch) = package_numbers(package);
        let expected = (u32::from(major), u32::from(minor), u32::from(patch), 0);
        let (file_version, product_version) = fixed_version_parts(exe);
        assert_eq!(file_version, expected, "partie numerique de FileVersion");
        assert_eq!(product_version, expected, "partie numerique de ProductVersion");
    }

    #[test]
    fn given_an_unknown_version_query_when_reading_it_then_version_value_returns_none() {
        let exe = Path::new(env!("CARGO_BIN_EXE_utsushi"));
        let file = path_wide(exe);
        let mut handle = 0u32;
        let size = unsafe { GetFileVersionInfoSizeW(file.as_ptr(), &mut handle) };
        assert!(size > 0, "aucune information de version dans {}", exe.display());
        let mut data = vec![0u8; size as usize];
        let ok = unsafe { GetFileVersionInfoW(file.as_ptr(), 0, size, data.as_mut_ptr().cast()) };
        assert!(ok != 0, "lecture des informations de version impossible");
        assert!(version_value(&data, r"\StringFileInfo\00000000\ZZ-TEST", 2).is_none());
    }

    #[test]
    fn given_the_built_exe_when_reading_resources_then_the_icon_stays_resource_one() {
        let exe = Path::new(env!("CARGO_BIN_EXE_utsushi"));
        let module = unsafe { LoadLibraryExW(path_wide(exe).as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_DATAFILE) };
        assert!(!module.is_null(), "chargement de {} impossible", exe.display());
        let icon = resource_size(module, 1, RT_ICON);
        let group = resource_size(module, 1, RT_GROUP_ICON);
        let version = resource_size(module, 1, RT_VERSION);
        unsafe { FreeLibrary(module) };
        assert!(icon > 0, "icone RT_ICON 1 absente");
        assert!(group > 0, "groupe d'icones RT_GROUP_ICON 1 absent");
        assert!(version > 0, "ressource VERSIONINFO 1 absente");
    }

    #[test]
    fn given_a_prerelease_package_version_when_building_resources_then_the_text_keeps_the_suffix() {
        let (output, out) = build_script("prerelease", "0.6.0-rc.3");
        assert!(
            output.status.success(),
            "construction des ressources en pre-version echouee : {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let script = std::fs::read_to_string(out.join("utsushi.rc")).expect("script de ressources");
        assert!(script.contains("1 ICON "), "l'icone doit rester la ressource 1 : {script}");
        assert!(script.contains("FILEVERSION 0,6,0,0"), "{script}");
        assert!(script.contains("PRODUCTVERSION 0,6,0,0"), "{script}");
        assert!(script.contains(r#"VALUE "FileDescription", "Utsushi""#), "{script}");
        assert!(script.contains(r#"VALUE "ProductName", "Utsushi""#), "{script}");
        assert!(script.contains(r#"VALUE "OriginalFilename", "utsushi.exe""#), "{script}");
        assert!(script.contains(r#"VALUE "FileVersion", "0.6.0-rc.3""#), "{script}");
        assert!(script.contains(r#"VALUE "ProductVersion", "0.6.0-rc.3""#), "{script}");
    }

    #[test]
    fn given_an_unexpected_package_version_when_building_resources_then_build_fails_without_a_wrong_version() {
        for version in ["0.6", "v0.6.0", "0.6.0.1", "0.6.x", ""] {
            let (output, out) = build_script("invalide", version);
            assert!(!output.status.success(), "la construction aurait du echouer pour {version:?}");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("version de paquet inattendue"), "message peu clair pour {version:?} : {stderr}");
            assert!(!out.join("utsushi.rc").exists(), "script de ressources ecrit pour {version:?}");
            assert!(!out.join("utsushi.res").exists(), "ressource compilee ecrite pour {version:?}");
        }
    }
}
