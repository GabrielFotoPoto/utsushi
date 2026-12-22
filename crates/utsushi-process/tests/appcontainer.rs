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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use utsushi_ipc::{Message, Peer, Role};
use utsushi_process::{
    AppContainerProfile, Child, ChildSpec, Confinement, ConfinementFault, Event, Failure, LaunchStage, Policies,
    SpawnError, Supervisor, Timeouts, profile_ac_dir, with_confinement_fault,
};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, HLOCAL, LocalFree};
use windows::Win32::NetworkManagement::WindowsFirewall::NetworkIsolationGetAppContainerConfig;
use windows::Win32::Networking::WinSock::{WSAEACCES, WSAEHOSTUNREACH, WSAENETUNREACH};
use windows::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetEffectiveRightsFromAclW, GetNamedSecurityInfoW,
    SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows::Win32::Security::Isolation::DeriveAppContainerSidFromAppContainerName;
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, EqualSid, FreeSid, PSECURITY_DESCRIPTOR, PSID, SID_AND_ATTRIBUTES,
};
use windows::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_GENERIC_WRITE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Memory::{GetProcessHeap, HEAP_FLAGS, HeapFree};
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
        assert_eq!(err.0, 0, "GetNamedSecurityInfoW a echoue");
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
        assert_eq!(err.0, 0, "GetNamedSecurityInfoW a echoue");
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
        assert_eq!(eff.0, 0, "GetEffectiveRightsFromAclW a echoue");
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

/// Verifie qu'aucune exemption de boucle locale (loopback) n'est active pour `profile` (CD4).
fn assert_no_loopback_exemption(profile: &AppContainerProfile) {
    utsushi_process::ensure_appcontainer_profile(profile).expect("profil AppContainer");
    let wide_profile = HSTRING::from(profile.name());
    // SAFETY : lecture seule de la configuration d'isolation reseau Windows et comparaison de SID.
    unsafe {
        let profile_sid = DeriveAppContainerSidFromAppContainerName(&wide_profile).expect("DeriveAppContainerSid");
        let mut count = 0u32;
        let mut sids: *mut SID_AND_ATTRIBUTES = std::ptr::null_mut();
        let res = NetworkIsolationGetAppContainerConfig(&mut count, &mut sids);
        let mut exempt = false;
        if res == 0 && !sids.is_null() {
            let entries = std::slice::from_raw_parts(sids, count as usize);
            for entry in entries {
                if !entry.Sid.is_invalid() && EqualSid(entry.Sid, profile_sid).is_ok() {
                    exempt = true;
                }
            }
            if let Ok(heap) = GetProcessHeap() {
                for entry in entries {
                    if !entry.Sid.is_invalid() {
                        let _ = HeapFree(heap, HEAP_FLAGS(0), Some(entry.Sid.0));
                    }
                }
                let _ = HeapFree(heap, HEAP_FLAGS(0), Some(sids.cast()));
            }
        }
        FreeSid(profile_sid);
        assert_eq!(res, 0, "CD4 : NetworkIsolationGetAppContainerConfig a echoue");
        assert!(!exempt, "CD4 : une exemption loopback est active pour le profil {}", profile.name());
    }
}

#[test]
fn cd4_network_tcp_and_udp_blocked_with_unconfined_control() {
    let scratch = commun::Scratch::new("cd4");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"media");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    // Precondition CD4 : aucune exemption loopback active pour les deux profils.
    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        assert_no_loopback_exemption(&profile);
    }

    // Meme jeu de sockets et ports pour le temoin non confine et pour les fils confines (IPv4 + IPv6).
    let tcp4 = TcpListener::bind("127.0.0.1:0").expect("tcp4 bind");
    let tcp4_addr = tcp4.local_addr().expect("tcp4 addr").to_string();
    tcp4.set_nonblocking(true).expect("tcp4 nonblocking");
    let udp4 = UdpSocket::bind("127.0.0.1:0").expect("udp4 bind");
    let udp4_addr = udp4.local_addr().expect("udp4 addr").to_string();
    udp4.set_read_timeout(Some(Duration::from_millis(50))).expect("udp4 timeout");

    let tcp6 = TcpListener::bind("[::1]:0").expect("tcp6 bind");
    let tcp6_addr = tcp6.local_addr().expect("tcp6 addr").to_string();
    tcp6.set_nonblocking(true).expect("tcp6 nonblocking");
    let udp6 = UdpSocket::bind("[::1]:0").expect("udp6 bind");
    let udp6_addr = udp6.local_addr().expect("udp6 addr").to_string();
    udp6.set_read_timeout(Some(Duration::from_millis(50))).expect("udp6 timeout");

    const CTRL_PAYLOAD: &[u8] = b"ctrl";

    let stop = Arc::new(AtomicBool::new(false));
    // Compteurs separes entre le temoin non confine (`CTRL_PAYLOAD`) et les fils confines (tout autre
    // paquet) : un paquet tardif ou renvoye du temoin ne peut jamais etre compte sur un fils confine.
    let ctrl_tcp4_hits = Arc::new(AtomicUsize::new(0));
    let ctrl_udp4_hits = Arc::new(AtomicUsize::new(0));
    let ctrl_tcp6_hits = Arc::new(AtomicUsize::new(0));
    let ctrl_udp6_hits = Arc::new(AtomicUsize::new(0));
    let tcp4_hits = Arc::new(AtomicUsize::new(0));
    let udp4_hits = Arc::new(AtomicUsize::new(0));
    let tcp6_hits = Arc::new(AtomicUsize::new(0));
    let udp6_hits = Arc::new(AtomicUsize::new(0));

    let spawn_tcp =
        |listener: TcpListener, ctrl_hits: Arc<AtomicUsize>, confined_hits: Arc<AtomicUsize>, stop: Arc<AtomicBool>| {
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Ok((mut s, _)) = listener.accept() {
                        let _ = s.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut buf = [0u8; 8];
                        let mut total = 0;
                        while total < CTRL_PAYLOAD.len() {
                            match s.read(&mut buf[total..]) {
                                Ok(0) | Err(_) => break,
                                Ok(n) => total += n,
                            }
                        }
                        if &buf[..total] == CTRL_PAYLOAD {
                            ctrl_hits.fetch_add(1, Ordering::Relaxed);
                        } else {
                            confined_hits.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    thread::sleep(Duration::from_millis(10));
                }
            })
        };
    let spawn_udp =
        |sock: UdpSocket, ctrl_hits: Arc<AtomicUsize>, confined_hits: Arc<AtomicUsize>, stop: Arc<AtomicBool>| {
            thread::spawn(move || {
                let mut buf = [0u8; 16];
                while !stop.load(Ordering::Relaxed) {
                    if let Ok((n, _)) = sock.recv_from(&mut buf)
                        && n > 0
                    {
                        if &buf[..n] == CTRL_PAYLOAD {
                            ctrl_hits.fetch_add(1, Ordering::Relaxed);
                        } else {
                            confined_hits.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            })
        };

    let t_tcp4 = spawn_tcp(tcp4, Arc::clone(&ctrl_tcp4_hits), Arc::clone(&tcp4_hits), Arc::clone(&stop));
    let t_udp4 = spawn_udp(udp4, Arc::clone(&ctrl_udp4_hits), Arc::clone(&udp4_hits), Arc::clone(&stop));
    let t_tcp6 = spawn_tcp(tcp6, Arc::clone(&ctrl_tcp6_hits), Arc::clone(&tcp6_hits), Arc::clone(&stop));
    let t_udp6 = spawn_udp(udp6, Arc::clone(&ctrl_udp6_hits), Arc::clone(&udp6_hits), Arc::clone(&stop));

    let net_args = [
        "--mode",
        "network",
        "--tcp",
        &tcp4_addr,
        "--udp",
        &udp4_addr,
        "--tcp6",
        &tcp6_addr,
        "--udp6",
        &udp6_addr,
        "--tcp-ext",
        "192.0.2.1:80",
        "--udp-ext",
        "192.0.2.1:53",
    ];
    let mut ctrl_args = Vec::with_capacity(net_args.len() + 2);
    ctrl_args.extend_from_slice(&net_args);
    ctrl_args.extend_from_slice(&["--payload", "ctrl"]);
    let expected_keys = ["tcp", "udp", "tcp6", "udp6", "tcp_ext", "udp_ext"];

    // Temoin non confine : atteint exactement ces memes sockets IPv4 et IPv6 (TCP et UDP).
    let (_ref_child, ref_map) = run_probe(&exe_src, &ctrl_args, Confinement::Unconfined, &media);
    // Attente bornee (10 s) des 4 compteurs temoin, avec renvoi UDP depuis le temoin si un datagramme
    // se perd en boucle locale sous forte charge CPU.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut next_udp_retry = Instant::now() + Duration::from_millis(250);
    while (ctrl_tcp4_hits.load(Ordering::Relaxed) < 1
        || ctrl_udp4_hits.load(Ordering::Relaxed) < 1
        || ctrl_tcp6_hits.load(Ordering::Relaxed) < 1
        || ctrl_udp6_hits.load(Ordering::Relaxed) < 1)
        && Instant::now() < deadline
    {
        let now = Instant::now();
        let miss_udp4 = ctrl_udp4_hits.load(Ordering::Relaxed) < 1;
        let miss_udp6 = ctrl_udp6_hits.load(Ordering::Relaxed) < 1;
        if (miss_udp4 || miss_udp6) && now >= next_udp_retry {
            let mut retry_args = vec!["--mode", "network", "--payload", "ctrl"];
            if miss_udp4 {
                retry_args.extend_from_slice(&["--udp", &udp4_addr]);
            }
            if miss_udp6 {
                retry_args.extend_from_slice(&["--udp6", &udp6_addr]);
            }
            let _ = run_probe(&exe_src, &retry_args, Confinement::Unconfined, &media);
            next_udp_retry = Instant::now() + Duration::from_millis(250);
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
    for key in expected_keys {
        assert!(ref_map.contains_key(key), "CD4 temoin : resultat sonde manquant pour `{key}` ({ref_map:?})");
    }
    assert_eq!(ref_map.get("tcp").map(String::as_str), Some("CONNECTED"), "CD4 temoin : TCP4 doit reussir");
    assert_eq!(ref_map.get("tcp6").map(String::as_str), Some("CONNECTED"), "CD4 temoin : TCP6 doit reussir");
    assert!(ctrl_tcp4_hits.load(Ordering::Relaxed) >= 1, "CD4 temoin : le serveur doit recevoir TCP4");
    assert!(ctrl_udp4_hits.load(Ordering::Relaxed) >= 1, "CD4 temoin : le serveur doit recevoir UDP4");
    assert!(ctrl_tcp6_hits.load(Ordering::Relaxed) >= 1, "CD4 temoin : le serveur doit recevoir TCP6");
    assert!(ctrl_udp6_hits.load(Ordering::Relaxed) >= 1, "CD4 temoin : le serveur doit recevoir UDP6");

    // Fils confines (les deux profils) sur les memes sockets/ports : refus reseau AppContainer et 0 octet recu.
    // - Hors boucle locale IPv4 (`192.0.2.1:80`) : Windows renvoie `WSAEACCES` (10013).
    // - Boucle locale IPv4/IPv6 (`127.0.0.1` / `::1`) sans exemption loopback : Windows renvoie `WSAEACCES` (10013)
    //   ou filtre silencieusement le SYN par WFP (`TimedOut`, spike D10.0 RAPPORT.md:121), accepte grace au temoin
    //   qui atteint ces memes ports, a l'absence d'exemption loopback verifiee et aux compteurs serveur inchanges.
    // - Hors boucle locale IPv6 (`[2001:db8::1]:80`) : teste separement (`cd4_external_ipv6_denied_requires_ipv6_route`,
    //   marque `#[ignore]` car les runners CI Windows n'ont pas de route IPv6 externe).
    let wsa_acces = format!("ERR({})", WSAEACCES.0);
    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        let before = (
            tcp4_hits.load(Ordering::Relaxed),
            udp4_hits.load(Ordering::Relaxed),
            tcp6_hits.load(Ordering::Relaxed),
            udp6_hits.load(Ordering::Relaxed),
        );
        let staged = StagedExe::stage_for(&profile, &exe_src, &format!("net-{}", profile.name()));
        let (_ac_child, map) = run_probe(staged.path(), &net_args, Confinement::AppContainer(profile.clone()), &media);
        thread::sleep(Duration::from_millis(150));
        for key in expected_keys {
            assert!(map.contains_key(key), "CD4 ({}) : resultat sonde manquant pour `{key}` ({map:?})", profile.name());
        }
        assert_eq!(
            tcp4_hits.load(Ordering::Relaxed),
            before.0,
            "CD4 ({}) : TCP4 ne doit rien recevoir",
            profile.name()
        );
        assert_eq!(
            udp4_hits.load(Ordering::Relaxed),
            before.1,
            "CD4 ({}) : UDP4 ne doit rien recevoir",
            profile.name()
        );
        assert_eq!(
            tcp6_hits.load(Ordering::Relaxed),
            before.2,
            "CD4 ({}) : TCP6 ne doit rien recevoir",
            profile.name()
        );
        assert_eq!(
            udp6_hits.load(Ordering::Relaxed),
            before.3,
            "CD4 ({}) : UDP6 ne doit rien recevoir",
            profile.name()
        );
        assert_eq!(
            map.get("tcp_ext").map(String::as_str),
            Some(wsa_acces.as_str()),
            "CD4 ({}) : tcp_ext doit echouer avec WSAEACCES ({wsa_acces})",
            profile.name()
        );
        for key in ["tcp", "tcp6"] {
            let val = map.get(key).map(String::as_str);
            assert!(
                val == Some(wsa_acces.as_str()) || val == Some("ERR_KIND(TimedOut)"),
                "CD4 ({}) : {key} doit echouer par WSAEACCES ou filtrage WFP (TimedOut), recu {val:?}",
                profile.name()
            );
        }
    }

    stop.store(true, Ordering::Relaxed);
    let _ = t_tcp4.join();
    let _ = t_udp4.join();
    let _ = t_tcp6.join();
    let _ = t_udp6.join();
}

#[test]
#[ignore = "exige une route IPv6 externe (absente des runners CI Windows) ; non verifie en CI (voir docs/LOT-D10.md)"]
fn cd4_external_ipv6_denied_requires_ipv6_route() {
    let scratch = commun::Scratch::new("cd4-ipv6-ext");
    let media_path = scratch.write("ZZ-TEST-media.mp4", b"media");
    let media = File::open(&media_path).expect("media");
    let exe_src = commun::example("sonde_appcontainer");

    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        assert_no_loopback_exemption(&profile);
    }

    let net_args = ["--mode", "network", "--tcp6-ext", "[2001:db8::1]:80", "--udp6-ext", "[2001:db8::1]:53"];
    let wsa_acces = format!("ERR({})", WSAEACCES.0);
    let wsa_netunreach = format!("ERR({})", WSAENETUNREACH.0);
    let wsa_hostunreach = format!("ERR({})", WSAEHOSTUNREACH.0);

    let (_ref_child, ref_map) = run_probe(&exe_src, &net_args, Confinement::Unconfined, &media);
    let ref_tcp6_ext =
        ref_map.get("tcp6_ext").map(String::as_str).expect("CD4 IPv6 externe temoin : resultat sonde tcp6_ext absent");
    assert!(ref_map.contains_key("udp6_ext"), "CD4 IPv6 externe temoin : resultat sonde udp6_ext absent");
    assert!(
        ref_tcp6_ext != wsa_netunreach.as_str() && ref_tcp6_ext != wsa_hostunreach.as_str(),
        "CD4 IPv6 externe : aucune route IPv6 externe sur ce poste (temoin={ref_tcp6_ext})"
    );

    for profile in [AppContainerProfile::ANALYZE, AppContainerProfile::DECODE] {
        let staged = StagedExe::stage_for(&profile, &exe_src, &format!("net6-ext-{}", profile.name()));
        let (_ac_child, map) = run_probe(staged.path(), &net_args, Confinement::AppContainer(profile.clone()), &media);
        let tcp6_ext = map.get("tcp6_ext").map(String::as_str).unwrap_or_else(|| {
            panic!("CD4 IPv6 externe ({}) : resultat sonde tcp6_ext absent ({map:?})", profile.name())
        });
        assert!(
            map.contains_key("udp6_ext"),
            "CD4 IPv6 externe ({}) : resultat sonde udp6_ext absent ({map:?})",
            profile.name()
        );
        assert_eq!(
            tcp6_ext,
            wsa_acces.as_str(),
            "CD4 IPv6 externe ({}) : tcp6_ext doit echouer par WSAEACCES ({wsa_acces}), recu {tcp6_ext}",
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
        assert!(!disp.contains(&username), "CD6 : fuite de variable utilisateur dans Display");
        assert!(!dbg.contains(&username), "CD6 : fuite de variable utilisateur dans Debug");
    }
    if !local_app.is_empty() {
        assert!(!disp.contains(&local_app), "CD6 : fuite de chemin local dans Display");
        assert!(!dbg.contains(&local_app), "CD6 : fuite de chemin local dans Debug");
    }
}

#[test]
fn cd8_fail_closed_never_falls_back_unconfined() {
    let scratch = commun::Scratch::new("cd8");
    let exe_src = commun::example("sonde_appcontainer");
    let valid_exe = scratch.dir().join("ZZ-TEST-cd8-sonde.exe");
    fs::copy(&exe_src, &valid_exe).expect("copie sonde valide");
    let marker = scratch.dir().join("ZZ-TEST-cd8-marker.txt");
    let touch_args = vec!["--touch".into(), marker.to_string_lossy().into_owned()];

    // Precondition CD8 : l'executable valide tourne reellement en non confine et cree le marqueur.
    let mut unconfined = commun::supervisor()
        .spawn(
            &ChildSpec {
                exe: valid_exe.clone(),
                args: touch_args.clone(),
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::Unconfined,
            },
            Peer::Analyze,
            Timeouts::default(),
        )
        .expect("CD8 temoin : l'executable valide doit demarrer en non confine");
    assert_eq!(unconfined.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Analyze })));
    unconfined.stop();
    assert!(marker.exists(), "CD8 temoin : le marqueur doit exister apres lancement non confine");
    fs::remove_file(&marker).expect("nettoyage marqueur");

    // Echec du confinement sur cet executable valide (DACL refusee) : refus ferme, aucun processus non confine lance.
    let err = commun::supervisor()
        .spawn(
            &ChildSpec {
                exe: valid_exe,
                args: touch_args.clone(),
                work_dir: None,
                policies: Policies::STRICT,
                confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
            },
            Peer::Analyze,
            Timeouts::default(),
        )
        .expect_err("CD8 : doit echouer en mode confine");
    assert_eq!(err, SpawnError::ExecutableUnreadableByAppContainer);
    assert!(!marker.exists(), "CD8 : aucun processus non confine ne doit avoir ete lance (DACL)");

    // Echec apres DACL autorisee via Supervisor::spawn : distinction Attributes vs CreateProcess, aucun processus lance.
    let staged = StagedExe::stage_for(&AppContainerProfile::ANALYZE, &exe_src, "cd8-dacl-ok");
    let sup = Supervisor::new().expect("superviseur dedie CD8");
    let staged_spec = ChildSpec {
        exe: staged.path().to_path_buf(),
        args: touch_args,
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
    };
    let err_attr = with_confinement_fault(ConfinementFault::InvalidSecurityCapabilities, || {
        sup.spawn(&staged_spec, Peer::Analyze, Timeouts::default())
    })
    .expect_err("CD8 : echec attendu a la preparation des attributs");
    assert!(matches!(err_attr, SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: Some(_) }));
    assert_eq!(sup.total_processes().expect("job count"), 0);
    assert!(!marker.exists(), "CD8 : aucun processus non confine lance (Attributes)");

    let err_cp = with_confinement_fault(ConfinementFault::InvalidAppContainerSid, || {
        sup.spawn(&staged_spec, Peer::Analyze, Timeouts::default())
    })
    .expect_err("CD8 : echec attendu dans CreateProcessW");
    assert!(matches!(err_cp, SpawnError::LaunchFailed { stage: LaunchStage::CreateProcess, code: Some(_) }));
    assert_eq!(sup.total_processes().expect("job count"), 0);
    assert!(!marker.exists(), "CD8 : aucun processus non confine lance (CreateProcess)");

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
