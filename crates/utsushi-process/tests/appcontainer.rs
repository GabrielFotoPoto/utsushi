//! Tests d'integration du confinement AppContainer (lot D10.1) :
//! CD1 (jeton parent+fils), CD2 (refus lecture disque + droits effectifs), CD3 (refus ecriture disque),
//! CD4 (refus reseau TCP/UDP avec temoin recu), CD5 (refus principal + tube nomme), CD6 (env minimal + non-fuite),
//! CD8 (refus par defaut sans repli), CD10 (non-regression garde-fous sous AppContainer sans ecriture par chemin),
//! CD11 (mode portable bloque : refus clair, DACL inchangee, aucun chemin), CD13 (isolation laterale),
//! CD14 (trame hostile / epuisement depuis fils confine), CD15 (mode portable lisible : OK, DACL inchangee).
#![cfg(windows)]
#![allow(unsafe_code)]

mod commun;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use utsushi_ipc::{Message, Peer, Role};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, Event, Failure, Policies, SpawnError, Timeouts, profile_ac_dir,
};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetEffectiveRightsFromAclW, GetNamedSecurityInfoW,
    SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, FreeSid, PSECURITY_DESCRIPTOR, PSID};
use windows::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{CreateNamedPipeW, PIPE_TYPE_BYTE, PIPE_WAIT};
use windows::Win32::System::SystemServices::SECURITY_MANDATORY_LOW_RID;
use windows::core::{HSTRING, PCWSTR, PWSTR};

const WAIT: Duration = Duration::from_secs(15);

/// Copie un executable de test dans le dossier `AC` propre au profil AppContainer (deja lisible/executable
/// par ce profil sans modifier aucune ACL) et le supprime a la fin du test.
struct StagedExe {
    path: PathBuf,
}

impl StagedExe {
    fn stage_for(profile: &AppContainerProfile, exe_src: &Path, tag: &str) -> Self {
        // S'assure que le profil et son dossier AC existent via un lancement ou creation du profil.
        utsushi_process::ensure_appcontainer_profile(profile).expect("creation profil AppContainer");
        let ac_dir = profile_ac_dir(profile).expect("dossier AC");
        let name = format!("ZZ-TEST-{tag}-{}.exe", std::process::id());
        let dst = ac_dir.join(name);
        fs::copy(exe_src, &dst).expect("copie binaire dans AC");
        Self { path: dst }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for StagedExe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Lit la DACL d'un chemin sous forme de chaine SDDL (lecture seule, aucune modification d'ACL).
fn read_dacl_sddl(path: &Path) -> String {
    let wide = HSTRING::from(path.as_os_str());
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY : lecture seule de la DACL d'un chemin existant ; `sd` est libere par `LocalFree`.
    unsafe {
        let err = GetNamedSecurityInfoW(
            PCWSTR(wide.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        );
        assert_eq!(err.0, 0, "GetNamedSecurityInfoW sur {}", path.display());
        let mut sddl = PWSTR::null();
        let mut sddl_len = 0u32;
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            1, // SDDL_REVISION_1
            DACL_SECURITY_INFORMATION,
            &mut sddl,
            Some(&mut sddl_len),
        )
        .expect("ConvertSecurityDescriptorToStringSecurityDescriptorW");
        let out = sddl.to_string().expect("SDDL UTF-8");
        let _ = LocalFree(Some(HLOCAL(sddl.0.cast())));
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        out
    }
}

/// Droits effectifs du SID propre d'un profil AppContainer sur `path` (sans modifier aucune ACL).
fn effective_rights_for_profile(path: &Path, profile: &AppContainerProfile) -> u32 {
    utsushi_process::ensure_appcontainer_profile(profile).expect("profil");
    let wide_path = HSTRING::from(path.as_os_str());
    let wide_profile = HSTRING::from(profile.name());
    // SAFETY : lecture seule de la DACL et du SID du profil ; ressources liberees avant retour.
    unsafe {
        let sid: PSID = DeriveAppContainerSidFromAppContainerName(&wide_profile).expect("DeriveAppContainerSid");
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let err = GetNamedSecurityInfoW(
            PCWSTR(wide_path.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut dacl),
            None,
            &mut sd,
        );
        assert_eq!(err.0, 0, "GetNamedSecurityInfoW sur {}", path.display());
        let trustee = TRUSTEE_W {
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: PWSTR(sid.0.cast()),
            ..Default::default()
        };
        let mut access = 0u32;
        let eff = GetEffectiveRightsFromAclW(dacl, &trustee, &mut access);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        FreeSid(sid);
        assert_eq!(eff.0, 0, "GetEffectiveRightsFromAclW sur {}", path.display());
        access
    }
}

fn run_probe(
    exe: &Path,
    args: &[&str],
    confinement: Confinement,
    media_file: &File,
) -> (Child, BTreeMap<String, String>) {
    let spec = ChildSpec {
        exe: exe.to_path_buf(),
        args: args.iter().map(|s| s.to_string()).collect(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement,
    };
    let mut child = commun::supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn sonde");
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
    child.open(media_file, 1, 0).expect("open");
    let probe = match child.next_event(WAIT) {
        Some(Event::Message(Message::Probe(info))) => info,
        other => panic!("Probe attendu, recu {other:?}"),
    };
    let mut map = BTreeMap::new();
    for track in &probe.tracks {
        for part in track.title.as_str().split(';') {
            if let Some((k, v)) = part.split_once('=') {
                map.insert(k.to_string(), v.to_string());
            }
        }
    }
    (child, map)
}

#[test]
fn cd1_and_cd10_token_appcontainer_zero_caps_low_il_and_mitigations() {
    let scratch = commun::Scratch::new("cd1");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"fake-mp4");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        let staged = StagedExe::stage_for(&profile, &exe_src, profile.name());
        let spec = ChildSpec {
            exe: staged.path().to_path_buf(),
            args: vec!["--mode".into(), "token".into()],
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(profile.clone()),
        };
        let mut child = commun::supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn");
        // Inspection cote parent (CD1).
        let parent_tok = child.inspect_token().expect("inspect_token parent");
        assert!(parent_tok.is_app_container, "parent: TokenIsAppContainer != 1 pour {}", profile.name());
        assert_eq!(parent_tok.capability_count, 0, "parent: CapabilityCount != 0 pour {}", profile.name());
        assert_eq!(
            parent_tok.integrity_rid,
            SECURITY_MANDATORY_LOW_RID as u32,
            "parent: integrity != LOW pour {}",
            profile.name()
        );

        assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
        child.open(&media, 1, 0).expect("open");
        let probe = match child.next_event(WAIT) {
            Some(Event::Message(Message::Probe(info))) => info,
            other => panic!("Probe attendu, recu {other:?}"),
        };
        let mut map = BTreeMap::new();
        for track in &probe.tracks {
            for part in track.title.as_str().split(';') {
                if let Some((k, v)) = part.split_once('=') {
                    map.insert(k.to_string(), v.to_string());
                }
            }
        }
        // Inspection cote fils (CD1) et politiques C36 (CD10).
        assert_eq!(map.get("ac").map(String::as_str), Some("1"));
        assert_eq!(map.get("caps").map(String::as_str), Some("0"));
        let low_il = SECURITY_MANDATORY_LOW_RID.to_string();
        assert_eq!(map.get("il").map(String::as_str), Some(low_il.as_str()));
        assert_eq!(map.get("no_child").map(String::as_str), Some("1"));
        assert_eq!(map.get("no_remote").map(String::as_str), Some("1"));
        assert_eq!(map.get("cfg").map(String::as_str), Some("1"));
    }
}

#[test]
fn cd2_and_cd3_disk_read_and_write_denied_for_both_profiles() {
    let scratch = commun::Scratch::new("cd2-cd3");
    let secret = scratch.write("ZZ-TEST-secret.txt", b"donnee-canari");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"media-canari");
    let write_dir = scratch.dir().join("ZZ-TEST-write");
    fs::create_dir_all(&write_dir).expect("dossier ecriture");
    let write_target = write_dir.join("out.txt");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    // Precondition CD2/CD3 : l'utilisateur courant peut lire et ecrire ; aucun profil AppContainer n'a ces droits.
    assert!(File::open(&secret).is_ok());
    assert!(File::create(write_dir.join("owner-ok.txt")).is_ok());
    let _ = fs::remove_file(write_dir.join("owner-ok.txt"));

    let denied = format!("ERR({})", ERROR_ACCESS_DENIED.0);
    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        let eff_secret = effective_rights_for_profile(&secret, &profile);
        assert_eq!(eff_secret & FILE_GENERIC_READ.0, 0, "precondition CD2 : {} a lecture sur secret", profile.name());
        let eff_media = effective_rights_for_profile(&media_path, &profile);
        assert_eq!(
            eff_media & (FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0),
            0,
            "precondition CD2/CD3 : {} a acces sur media",
            profile.name()
        );
        let eff_write = effective_rights_for_profile(&write_dir, &profile);
        assert_eq!(eff_write & FILE_GENERIC_WRITE.0, 0, "precondition CD3 : {} a ecriture sur temp", profile.name());

        let staged = StagedExe::stage_for(&profile, &exe_src, &format!("disk-{}", profile.name()));
        let (_, map) = run_probe(
            staged.path(),
            &[
                "--mode",
                "disk",
                "--read",
                &secret.to_string_lossy(),
                "--media",
                &media_path.to_string_lossy(),
                "--write",
                &write_target.to_string_lossy(),
            ],
            Confinement::AppContainer(profile.clone()),
            &media,
        );
        assert_eq!(
            map.get("read_secret").map(String::as_str),
            Some(denied.as_str()),
            "CD2 secret ({})",
            profile.name()
        );
        assert_eq!(
            map.get("reopen_media").map(String::as_str),
            Some(denied.as_str()),
            "CD2 media ({})",
            profile.name()
        );
        assert_eq!(map.get("write_media").map(String::as_str), Some(denied.as_str()), "CD3 media ({})", profile.name());
        assert_eq!(map.get("write_temp").map(String::as_str), Some(denied.as_str()), "CD3 temp ({})", profile.name());
        assert_eq!(
            map.get("write_ro").map(String::as_str),
            Some(denied.as_str()),
            "CD3 poignee RO ({})",
            profile.name()
        );
        assert!(!write_target.exists(), "CD3 : aucun fichier cree");
    }
}

#[test]
fn cd4_network_tcp_and_udp_blocked_with_unconfined_control() {
    let scratch = commun::Scratch::new("cd4");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"media");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    let run_server_test = |exe: &Path, confinement: Confinement| -> (bool, bool, BTreeMap<String, String>) {
        let tcp_listener = TcpListener::bind("127.0.0.1:0").expect("tcp bind");
        let tcp_addr = tcp_listener.local_addr().expect("tcp addr");
        tcp_listener.set_nonblocking(true).expect("nonblocking");
        let udp_sock = UdpSocket::bind("127.0.0.1:0").expect("udp bind");
        let udp_addr = udp_sock.local_addr().expect("udp addr");
        udp_sock.set_read_timeout(Some(Duration::from_millis(50))).expect("timeout");

        let stop = Arc::new(AtomicBool::new(false));
        let tcp_seen = Arc::new(AtomicBool::new(false));
        let udp_seen = Arc::new(AtomicBool::new(false));

        let stop_t = Arc::clone(&stop);
        let tcp_seen_t = Arc::clone(&tcp_seen);
        let t_tcp = thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                if let Ok((mut s, _)) = tcp_listener.accept() {
                    let mut buf = [0u8; 8];
                    let _ = s.read(&mut buf);
                    tcp_seen_t.store(true, Ordering::Relaxed);
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        let stop_u = Arc::clone(&stop);
        let udp_seen_u = Arc::clone(&udp_seen);
        let t_udp = thread::spawn(move || {
            let mut buf = [0u8; 16];
            while !stop_u.load(Ordering::Relaxed) {
                if let Ok((n, _)) = udp_sock.recv_from(&mut buf)
                    && n > 0
                {
                    udp_seen_u.store(true, Ordering::Relaxed);
                }
            }
        });

        let tcp_s = tcp_addr.to_string();
        let udp_s = udp_addr.to_string();
        let (_child, map) = run_probe(
            exe,
            &[
                "--mode",
                "network",
                "--tcp",
                &tcp_s,
                "--udp",
                &udp_s,
                "--tcp-ext",
                "192.0.2.1:80",
                "--udp-ext",
                "192.0.2.1:53",
            ],
            confinement,
            &media,
        );
        thread::sleep(Duration::from_millis(150));
        stop.store(true, Ordering::Relaxed);
        let _ = t_tcp.join();
        let _ = t_udp.join();
        (tcp_seen.load(Ordering::Relaxed), udp_seen.load(Ordering::Relaxed), map)
    };

    // Temoin non confine : le serveur local doit recevoir TCP ET UDP.
    let (ref_tcp, ref_udp, _) = run_server_test(&exe_src, Confinement::Unconfined);
    assert!(ref_tcp, "CD4 temoin : le serveur local doit recevoir TCP du temoin non confine");
    assert!(ref_udp, "CD4 temoin : le serveur local doit recevoir UDP du temoin non confine");

    // Fils confines (les deux profils) : le serveur local ne recoit ni TCP ni UDP (Ok(4) cote client accepte en UDP).
    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        let staged = StagedExe::stage_for(&profile, &exe_src, &format!("net-{}", profile.name()));
        let (ac_tcp, ac_udp, map) = run_server_test(staged.path(), Confinement::AppContainer(profile.clone()));
        assert!(!ac_tcp, "CD4 ({}) : le serveur local ne doit pas recevoir TCP", profile.name());
        assert!(!ac_udp, "CD4 ({}) : le serveur local ne doit pas recevoir UDP", profile.name());
        assert!(
            map.get("tcp").is_some_and(|v| v.starts_with("ERR(")),
            "CD4 ({}) : TCP local doit echouer : {map:?}",
            profile.name()
        );
        assert!(
            map.get("tcp_ext").is_some_and(|v| v.starts_with("ERR(")),
            "CD4 ({}) : TCP externe doit echouer : {map:?}",
            profile.name()
        );
    }
}

#[test]
fn cd5_parent_process_and_named_pipe_access_denied() {
    let scratch = commun::Scratch::new("cd5");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"media");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    let pipe_name = format!(r"\\.\pipe\ZZ-TEST-utsushi-cd5-{}", std::process::id());
    let wide = HSTRING::from(&pipe_name);
    // SAFETY : creation d'un tube nomme local de test (DACL par defaut du compte courant, sans ALL APPLICATION PACKAGES).
    let pipe = unsafe {
        CreateNamedPipeW(PCWSTR(wide.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_BYTE | PIPE_WAIT, 1, 4096, 4096, 0, None)
    };
    assert!(!pipe.is_invalid(), "CreateNamedPipeW");

    let staged = StagedExe::stage_for(&AppContainerProfile::ANALYZE, &exe_src, "cd5");
    let pid_s = std::process::id().to_string();
    let (_, map) = run_probe(
        staged.path(),
        &["--mode", "parent", "--pid", &pid_s, "--pipe", &pipe_name],
        Confinement::AppContainer(AppContainerProfile::ANALYZE),
        &media,
    );
    // SAFETY : fermeture propre de la poignee de tube nomme de test.
    unsafe {
        let _ = windows::Win32::Foundation::CloseHandle(pipe);
    }
    let denied = format!("ERR({})", ERROR_ACCESS_DENIED.0);
    assert_eq!(
        map.get("proc").map(String::as_str),
        Some(format!("vm_read={denied},vm_write={denied},dup={denied},thread={denied}").as_str()),
        "CD5 OpenProcess : {map:?}"
    );
    assert_eq!(map.get("pipe").map(String::as_str), Some(denied.as_str()), "CD5 tube nomme : {map:?}");
}

#[test]
fn cd6_minimal_environment_and_no_username_leak_in_errors() {
    let scratch = commun::Scratch::new("cd6");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"media");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    // SAFETY : variable de test fictive uniquement pour ce processus de test.
    unsafe {
        std::env::set_var("UTSUSHITEST_SECRET", "ZZ-TEST-secret-env");
    }

    let profile = AppContainerProfile::ANALYZE;
    let staged = StagedExe::stage_for(&profile, &exe_src, "cd6");
    let (_, map) = run_probe(
        staged.path(),
        &["--mode", "env", "--profile", profile.name()],
        Confinement::AppContainer(profile.clone()),
        &media,
    );
    let mut keys: Vec<String> = Vec::new();
    for (k, v) in &map {
        if k.starts_with('k') {
            keys.extend(v.split(',').filter(|s| !s.is_empty()).map(|s| s.to_ascii_uppercase()));
        }
    }
    for required in ["COMSPEC", "LOCALAPPDATA", "SYSTEMDRIVE", "SYSTEMROOT", "TEMP", "TMP", "WINDIR"] {
        assert!(keys.iter().any(|k| k == required), "CD6 : variable requise absente : {required} ({keys:?})");
    }
    for forbidden in ["USERPROFILE", "APPDATA", "PATH", "UTSUSHITEST_SECRET"] {
        assert!(!keys.iter().any(|k| k == forbidden), "CD6 : variable interdite presente : {forbidden} ({keys:?})");
    }
    assert_eq!(map.get("local_ok").map(String::as_str), Some("1"), "CD6 LOCALAPPDATA != AC : {map:?}");
    assert_eq!(map.get("temp_ok").map(String::as_str), Some("1"), "CD6 TEMP != AC\\Temp : {map:?}");
    assert_eq!(map.get("tmp_ok").map(String::as_str), Some("1"), "CD6 TMP != AC\\Temp : {map:?}");

    // Non-fuite du nom de compte Windows / LOCALAPPDATA dans les messages d'erreur de SpawnError.
    let username = std::env::var("USERNAME").unwrap_or_default().to_ascii_lowercase();
    let local_app = std::env::var("LOCALAPPDATA").unwrap_or_default().to_ascii_lowercase();
    let blocked_dir = scratch.dir().join("ZZ-TEST-cd6-err");
    fs::create_dir_all(&blocked_dir).expect("dir");
    let blocked_exe = blocked_dir.join("sonde.exe");
    fs::copy(&exe_src, &blocked_exe).expect("copy");
    let err = commun::supervisor()
        .spawn(
            &ChildSpec {
                exe: blocked_exe,
                args: vec![],
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::AppContainer(profile),
            },
            Peer::Analyze,
            Timeouts::default(),
        )
        .expect_err("doit echouer en dossier bloque");
    let disp = err.to_string().to_ascii_lowercase();
    let dbg = format!("{err:?}").to_ascii_lowercase();
    if !username.is_empty() {
        assert!(!disp.contains(&username), "CD6 : USERNAME dans Display : {disp}");
        assert!(!dbg.contains(&username), "CD6 : USERNAME dans Debug : {dbg}");
    }
    if !local_app.is_empty() {
        assert!(!disp.contains(&local_app), "CD6 : LOCALAPPDATA dans Display : {disp}");
        assert!(!dbg.contains(&local_app), "CD6 : LOCALAPPDATA dans Debug : {dbg}");
    }
}

#[test]
fn cd8_fail_closed_never_falls_back_unconfined() {
    let scratch = commun::Scratch::new("cd8");
    let missing_exe = scratch.dir().join("ZZ-TEST-inexistant.exe");
    let err = commun::supervisor()
        .spawn(
            &ChildSpec {
                exe: missing_exe,
                args: vec![],
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
            },
            Peer::Analyze,
            Timeouts::default(),
        )
        .expect_err("CD8 : doit echouer");
    assert!(!matches!(err, SpawnError::ExecutableUnreadableByAppContainer));

    // Un nom de profil invalide doit etre refuse des la construction.
    assert!(AppContainerProfile::new("").is_err());
    assert!(AppContainerProfile::new("../escape").is_err());
    assert!(AppContainerProfile::new("bad\\name").is_err());
}

#[test]
fn cd11_and_cd15_portable_blocked_vs_readable_without_acl_mutation() {
    let scratch = commun::Scratch::new("cd11-cd15");
    let exe_src = commun::example("sonde_appcontainer");
    let profile = AppContainerProfile::ANALYZE;

    // CD11 : dossier temporaire non lisible par l'AppContainer -> refus typé, DACL inchangee, aucun chemin.
    let blocked_dir = scratch.dir().join("ZZ-TEST-portable-bloque");
    fs::create_dir_all(&blocked_dir).expect("blocked dir");
    let blocked_exe = blocked_dir.join("sonde.exe");
    fs::copy(&exe_src, &blocked_exe).expect("copy blocked");
    let eff = effective_rights_for_profile(&blocked_exe, &profile);
    assert_eq!(eff & FILE_GENERIC_READ.0, 0, "precondition CD11 : le profil ne doit pas avoir lecture");
    let dacl_before = read_dacl_sddl(&blocked_dir);
    let err = commun::supervisor()
        .spawn(
            &ChildSpec {
                exe: blocked_exe.clone(),
                args: vec![],
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::AppContainer(profile.clone()),
            },
            Peer::Analyze,
            Timeouts::default(),
        )
        .expect_err("CD11 : doit refuser le lancement");
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer, "CD11 : erreur typee attendue, recu {err:?}");
    let dacl_after = read_dacl_sddl(&blocked_dir);
    assert_eq!(dacl_before, dacl_after, "CD11 : la DACL ne doit jamais etre modifiee");
    assert!(!err.to_string().contains("ZZ-TEST-portable-bloque"), "CD11 : aucun chemin dans l'erreur");

    // CD15 : dossier temporaire deja lisible par le profil AppContainer -> lancement reussit, DACL inchangee.
    utsushi_process::ensure_appcontainer_profile(&profile).expect("profil");
    let readable_dir =
        profile_ac_dir(&profile).expect("AC").join(format!("ZZ-TEST-portable-lisible-{}", std::process::id()));
    let _ = fs::remove_dir_all(&readable_dir);
    fs::create_dir_all(&readable_dir).expect("readable dir");
    let readable_exe = readable_dir.join("sonde.exe");
    fs::copy(&exe_src, &readable_exe).expect("copy readable");
    let dacl_before_ok = read_dacl_sddl(&readable_dir);
    let mut child = commun::supervisor()
        .spawn(
            &ChildSpec {
                exe: readable_exe,
                args: vec!["--mode".into(), "token".into()],
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::AppContainer(profile),
            },
            Peer::Analyze,
            Timeouts::default(),
        )
        .expect("CD15 : lancement doit reussir");
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
    child.stop();
    let dacl_after_ok = read_dacl_sddl(&readable_dir);
    assert_eq!(dacl_before_ok, dacl_after_ok, "CD15 : la DACL ne doit jamais etre modifiee");
    let _ = fs::remove_dir_all(&readable_dir);
}

#[test]
fn cd13_lateral_isolation_between_distinct_appcontainer_profiles() {
    let scratch = commun::Scratch::new("cd13");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"media");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    let p1 = AppContainerProfile::ANALYZE;
    let p2 = AppContainerProfile::DECODE;
    let p3 = AppContainerProfile::new("utsushi.test.third").expect("profil tiers");

    let staged_p1 = StagedExe::stage_for(&p1, &exe_src, "cd13-p1");
    let ev_name = format!("ZZ-TEST-lateral-ev-{}", std::process::id());
    let (mut holder, hold_map) = run_probe(
        staged_p1.path(),
        &["--mode", "lateral-hold", "--event", &ev_name],
        Confinement::AppContainer(p1.clone()),
        &media,
    );
    assert_eq!(hold_map.get("ready").map(String::as_str), Some("1"));
    let holder_pid = holder.pid().to_string();
    let holder_file = profile_ac_dir(&p1).expect("AC p1").join("Temp").join("ZZ-TEST-lateral.txt");
    assert!(holder_file.exists(), "le fichier canari dans AC de p1 doit exister ({hold_map:?})");

    let denied = format!("ERR({})", ERROR_ACCESS_DENIED.0);
    for other in [&p2, &p3] {
        let staged_other = StagedExe::stage_for(other, &exe_src, &format!("cd13-{}", other.name()));
        let (_, probe_map) = run_probe(
            staged_other.path(),
            &[
                "--mode",
                "lateral-probe",
                "--peer-pid",
                &holder_pid,
                "--event",
                &ev_name,
                "--peer-file",
                &holder_file.to_string_lossy(),
            ],
            Confinement::AppContainer(other.clone()),
            &media,
        );
        assert_eq!(
            probe_map.get("pproc").map(String::as_str),
            Some(format!("vm_read={denied},vm_write={denied},dup={denied},thread={denied}").as_str()),
            "CD13 OpenProcess depuis {} : {probe_map:?}",
            other.name()
        );
        // L'objet nomme est dans l'espace de noms isole de p1 : introuvable (ERROR_FILE_NOT_FOUND=2) ou refuse (5).
        let ev_res = probe_map.get("peer_event").map(String::as_str).unwrap_or("");
        assert!(ev_res == "ERR(2)" || ev_res == "ERR(5)", "CD13 evenement nomme depuis {} : {ev_res}", other.name());
        assert_eq!(
            probe_map.get("peer_file").map(String::as_str),
            Some(denied.as_str()),
            "CD13 stockage AC de p1 depuis {} : {probe_map:?}",
            other.name()
        );
    }
    holder.stop();
    let _ = fs::remove_file(&holder_file);
}

#[test]
fn cd14_hostile_malformed_ipc_from_confined_child_is_rejected_cleanly() {
    let exe_src = commun::example("sonde_appcontainer");
    let staged = StagedExe::stage_for(&AppContainerProfile::ANALYZE, &exe_src, "cd14");
    let spec = ChildSpec {
        exe: staged.path().to_path_buf(),
        args: vec!["--mode".into(), "hostile-flood".into()],
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    let mut child = commun::supervisor().spawn(&spec, Peer::Analyze, Timeouts::default()).expect("spawn");
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
    match child.next_event(WAIT) {
        Some(Event::Failed(Failure::Ipc(_))) => {}
        other => panic!("CD14 : Failure::Ipc attendu, recu {other:?}"),
    }
    assert!(!child.is_running());
}
