//! Bloc d'environnement UTF-16 minimal pour les fils AppContainer (`CREATE_UNICODE_ENVIRONMENT`).
//! Ne transmet que les variables systeme strictement necessaires plus les chemins isoles du profil
//! AppContainer (`LOCALAPPDATA`, `TEMP`, `TMP` exiges par `CreateProcessW` sous AppContainer, sinon
//! `ERROR_ENVVAR_NOT_FOUND` 0x800700CB). Jamais `USERPROFILE`, `APPDATA`, ni aucune variable utilisateur.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

/// Variables systeme strictement necessaires au chargement des DLL et pilotes Windows.
const ALLOWED_VARS: &[&str] = &["ComSpec", "SystemDrive", "SystemRoot", "WINDIR"];

/// Construit un bloc d'environnement Windows UTF-16 (`KEY=VALUE\0...\0\0`), trie par nom
/// insensible a la casse comme l'exige `CreateProcessW` avec `CREATE_UNICODE_ENVIRONMENT`.
/// `ac_dir` est le dossier `AC` propre au profil AppContainer (`%LOCALAPPDATA%\Packages\<profil>\AC`).
pub fn build_minimal_env_block(ac_dir: &Path) -> Vec<u16> {
    let mut entries: Vec<(String, OsString)> =
        ALLOWED_VARS.iter().filter_map(|&name| std::env::var_os(name).map(|val| (name.to_string(), val))).collect();
    let ac_temp = ac_dir.join("Temp");
    entries.push(("LOCALAPPDATA".to_string(), ac_dir.as_os_str().to_os_string()));
    entries.push(("TEMP".to_string(), ac_temp.as_os_str().to_os_string()));
    entries.push(("TMP".to_string(), ac_temp.into_os_string()));
    encode_env_block(&entries)
}

/// Encode une liste de paires `(nom, valeur)` en bloc UTF-16 Windows valide.
pub fn encode_env_block(entries: &[(String, OsString)]) -> Vec<u16> {
    let mut sorted: Vec<(&str, &OsString)> = entries.iter().map(|(k, v)| (k.as_str(), v)).collect();
    sorted.sort_by_key(|(k, _)| k.to_ascii_uppercase());

    let mut out = Vec::new();
    for (k, v) in sorted {
        out.extend(k.encode_utf16());
        out.push(b'=' as u16);
        out.extend(v.encode_wide());
        out.push(0);
    }
    if out.is_empty() {
        out.push(0);
    }
    out.push(0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(block: &[u16]) -> Vec<String> {
        block.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }

    #[test]
    fn minimal_block_excludes_user_vars_and_isolates_ac_dirs() {
        let ac_dir = Path::new("C:\\FakeAC\\utsushi.test\\AC");
        let block = build_minimal_env_block(ac_dir);
        assert!(block.ends_with(&[0, 0]));
        let vars = decode(&block);
        assert!(vars.iter().any(|v| v.to_ascii_uppercase().starts_with("SYSTEMROOT=")));
        assert!(vars.iter().any(|v| v == "LOCALAPPDATA=C:\\FakeAC\\utsushi.test\\AC"));
        assert!(vars.iter().any(|v| v == "TEMP=C:\\FakeAC\\utsushi.test\\AC\\Temp"));
        assert!(vars.iter().any(|v| v == "TMP=C:\\FakeAC\\utsushi.test\\AC\\Temp"));
        for forbidden in ["USERPROFILE=", "APPDATA=", "PATH=", "UTSUSHITEST_SECRET="] {
            assert!(
                !vars.iter().any(|v| v.to_ascii_uppercase().starts_with(forbidden)),
                "variable interdite presente : {forbidden}"
            );
        }
    }

    #[test]
    fn encode_sorts_case_insensitively() {
        let block = encode_env_block(&[
            ("WINDIR".into(), OsString::from("C:\\Windows")),
            ("ComSpec".into(), OsString::from("C:\\Windows\\System32\\cmd.exe")),
            ("SystemRoot".into(), OsString::from("C:\\Windows")),
        ]);
        assert!(block.ends_with(&[0, 0]));
        let vars = decode(&block);
        assert_eq!(
            vars,
            vec!["ComSpec=C:\\Windows\\System32\\cmd.exe", "SystemRoot=C:\\Windows", "WINDIR=C:\\Windows",]
        );
    }
}
