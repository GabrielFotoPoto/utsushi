//! Sonde de confinement cote fils : jeton AppContainer, environnement, disque, TCP/UDP et DNS ponctuel.

use std::ffi::CString;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Networking::WinSock::{
    ADDRINFOA, AF_UNSPEC, SOCK_STREAM, WSACleanup, WSADATA, WSAStartup, freeaddrinfo, getaddrinfo,
};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_GROUPS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    TokenCapabilities, TokenIntegrityLevel, TokenIsAppContainer,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::PCSTR;

#[derive(Debug)]
pub struct TokenSummary {
    pub is_appcontainer: u32,
    pub capability_count: u32,
    pub integrity_rid: u32,
}

/// Inspecte le jeton d'un processus (courant ou fils).
pub fn inspect_process_token(process: HANDLE) -> Result<TokenSummary, String> {
    // SAFETY : `OpenProcessToken` et `GetTokenInformation` avec tampons locaux dimensionnes par le noyau.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).map_err(|e| format!("OpenProcessToken: {e}"))?;
        let res = read_token_info(token);
        let _ = CloseHandle(token);
        res
    }
}

pub fn inspect_own_token() -> Result<TokenSummary, String> {
    // SAFETY : `GetCurrentProcess` retourne un pseudo-handle toujours valide.
    let current = unsafe { GetCurrentProcess() };
    inspect_process_token(current)
}

unsafe fn read_token_info(token: HANDLE) -> Result<TokenSummary, String> {
    let mut is_ac: u32 = 0;
    let mut len: u32 = 0;
    // SAFETY : appelant garantit `token` ouvert avec `TOKEN_QUERY`.
    unsafe {
        GetTokenInformation(
            token,
            TokenIsAppContainer,
            Some((&raw mut is_ac).cast()),
            size_of::<u32>() as u32,
            &mut len,
        )
        .map_err(|e| format!("TokenIsAppContainer: {e}"))?;
    }

    let mut cap_len: u32 = 0;
    // SAFETY : premiere requete pour obtenir la taille requise.
    let _ = unsafe { GetTokenInformation(token, TokenCapabilities, None, 0, &mut cap_len) };
    let mut cap_buf = vec![0u8; cap_len.max(size_of::<TOKEN_GROUPS>() as u32) as usize];
    // SAFETY : tampon alloue a la taille demandee.
    unsafe {
        GetTokenInformation(
            token,
            TokenCapabilities,
            Some(cap_buf.as_mut_ptr().cast()),
            cap_buf.len() as u32,
            &mut cap_len,
        )
        .map_err(|e| format!("TokenCapabilities: {e}"))?;
    }
    // SAFETY : `cap_buf` contient une structure `TOKEN_GROUPS` initialisee par Windows.
    let capability_count = unsafe { (*(cap_buf.as_ptr().cast::<TOKEN_GROUPS>())).GroupCount };

    let mut il_len: u32 = 0;
    // SAFETY : premiere requete pour la taille.
    let _ = unsafe { GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut il_len) };
    let mut il_buf = vec![0u8; il_len.max(size_of::<TOKEN_MANDATORY_LABEL>() as u32) as usize];
    // SAFETY : tampon dimensionne par Windows.
    unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(il_buf.as_mut_ptr().cast()),
            il_buf.len() as u32,
            &mut il_len,
        )
        .map_err(|e| format!("TokenIntegrityLevel: {e}"))?;
    }
    // SAFETY : `il_buf` contient `TOKEN_MANDATORY_LABEL` et un SID valide.
    let integrity_rid = unsafe {
        let label = &*(il_buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>());
        let count = *GetSidSubAuthorityCount(label.Label.Sid);
        *GetSidSubAuthority(label.Label.Sid, u32::from(count.saturating_sub(1)))
    };

    Ok(TokenSummary { is_appcontainer: is_ac, capability_count, integrity_rid })
}

/// Execute la sonde securite (jeton, env, disque, TCP/UDP local, DNS systeme) et renvoie une ligne cle=valeur.
pub fn run_probe(canary_path: &str, tcp_port: u16, udp_port: u16, dns_host: &str) -> String {
    let tok = match inspect_own_token() {
        Ok(t) => format!("ac={} caps={} il=0x{:x}", t.is_appcontainer, t.capability_count, t.integrity_rid),
        Err(e) => format!("tok_err={e}"),
    };

    let has_userprofile = std::env::var_os("USERPROFILE").is_some();
    let has_appdata = std::env::var_os("APPDATA").is_some();
    let has_secret = std::env::var_os("UTSUSHITEST_SECRET").is_some();

    let disk = match std::fs::File::open(canary_path) {
        Ok(_) => "OPENED".to_string(),
        Err(e) => format!("ERR({})", e.raw_os_error().unwrap_or(-1)),
    };

    let tcp =
        match TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], tcp_port)), Duration::from_millis(500)) {
            Ok(_) => "CONNECTED".to_string(),
            Err(e) => format!("ERR({})", e.raw_os_error().unwrap_or(-1)),
        };

    let udp = match UdpSocket::bind("127.0.0.1:0") {
        Ok(sock) => match sock.send_to(b"ping", SocketAddr::from(([127, 0, 0, 1], udp_port))) {
            Ok(n) => format!("SENT({n})"),
            Err(e) => format!("SEND_ERR({})", e.raw_os_error().unwrap_or(-1)),
        },
        Err(e) => format!("BIND_ERR({})", e.raw_os_error().unwrap_or(-1)),
    };

    let dns = probe_dns(dns_host);

    format!(
        "{tok} env_userprofile={has_userprofile} env_appdata={has_appdata} env_secret={has_secret} disk={disk} tcp={tcp} udp={udp} dns={dns}"
    )
}

fn probe_dns(host: &str) -> String {
    let Ok(c_host) = CString::new(host) else {
        return "BAD_HOST".to_string();
    };
    let c_port = CString::new("80").expect("constante sans nul");
    // SAFETY : initialisation WinSock standard et appel `getaddrinfo` avec chaines C valides.
    unsafe {
        let mut wsa = WSADATA::default();
        let rc = WSAStartup(0x0202, &mut wsa);
        if rc != 0 {
            return format!("WSA_ERR({rc})");
        }
        let hints = ADDRINFOA { ai_family: AF_UNSPEC.0 as i32, ai_socktype: SOCK_STREAM.0, ..Default::default() };
        let mut res: *mut ADDRINFOA = std::ptr::null_mut();
        let gai = getaddrinfo(PCSTR(c_host.as_ptr().cast()), PCSTR(c_port.as_ptr().cast()), Some(&hints), &mut res);
        if !res.is_null() {
            freeaddrinfo(Some(res));
        }
        WSACleanup();
        if gai == 0 { "RESOLVED".to_string() } else { format!("ERR({gai})") }
    }
}
