//! Qui est qui : le compte de ce processus (nom du tube, liste de contrôle d'accès) et celui du processus qui répond
//! sur le tube (le client n'envoie jamais un chemin à un tube dont le créateur n'est pas le même compte, C55).
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::io;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::{
    GetLengthSid, GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, PSID, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenSessionId, TokenUser,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::core::PCWSTR;

/// Un SID : les octets de la structure, comparables et sans pointeur.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sid(Vec<u8>);

impl Sid {
    /// Le compte du processus courant.
    pub fn current() -> io::Result<Sid> {
        // SAFETY : pseudo-handle du processus courant, valable sans fermeture.
        let token = Token::of_process(unsafe { GetCurrentProcess() })?;
        token.user()
    }

    /// Le compte du processus `pid`, ou `None` si on ne peut pas l'interroger (autre compte, processus protégé) :
    /// dans ce cas il n'est pas de confiance.
    pub fn of_process(pid: u32) -> Option<Sid> {
        // SAFETY : handle ouvert ici, fermé par `Process`.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        let process = Owned(process);
        Token::of_process(process.0).ok()?.user().ok()
    }

    /// Lit la forme textuelle `S-1-5-...` (tests : un compte qui n'est pas le nôtre).
    pub fn parse(text: &str) -> io::Result<Sid> {
        let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let mut sid = PSID::default();
        // SAFETY : `wide` est terminé par un zéro ; Windows alloue `sid`, copié puis libéré ci-dessous.
        unsafe {
            ConvertStringSidToSidW(PCWSTR(wide.as_ptr()), &mut sid).map_err(io::Error::from)?;
            let length = usize::try_from(GetLengthSid(sid)).unwrap_or(0);
            let bytes = std::slice::from_raw_parts(sid.0.cast::<u8>(), length).to_vec();
            let _ = LocalFree(Some(HLOCAL(sid.0)));
            Ok(Sid(bytes))
        }
    }

    /// La forme textuelle `S-1-5-21-...`.
    pub fn to_text(&self) -> io::Result<String> {
        let mut text = windows::core::PWSTR::null();
        // SAFETY : `self.0` est une copie d'un SID valide ; Windows alloue `text`, libéré par `LocalFree` ci-dessous.
        unsafe {
            ConvertSidToStringSidW(self.as_psid(), &mut text).map_err(io::Error::from)?;
            let converted = text.to_string().map_err(|_| io::Error::from(io::ErrorKind::InvalidData));
            let _ = LocalFree(Some(HLOCAL(text.0.cast::<c_void>())));
            converted
        }
    }

    fn as_psid(&self) -> PSID {
        PSID(self.0.as_ptr().cast_mut().cast::<c_void>())
    }
}

/// Numéro de la session Windows du processus courant : un compte connecté dans deux sessions a une instance par session.
pub fn current_session() -> io::Result<u32> {
    // SAFETY : pseudo-handle du processus courant.
    Token::of_process(unsafe { GetCurrentProcess() })?.session()
}

/// Niveau d'intégrité « moyen » (celui d'un processus ordinaire) : le plancher de confiance, comme l'étiquette du tube.
pub const MEDIUM_INTEGRITY: u32 = 0x2000;

/// Où tourne un processus : sa session et son niveau d'intégrité (dernier sous-identifiant du SID d'étiquette).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    pub session: u32,
    pub integrity: u32,
}

impl Standing {
    /// Le processus `pid`, ou `None` s'il ne peut pas être interrogé : dans ce cas il n'est pas de confiance.
    pub fn of_process(pid: u32) -> Option<Standing> {
        // SAFETY : handle ouvert ici, fermé par `Owned`.
        let process = Owned(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
        let token = Token::of_process(process.0).ok()?;
        Some(Standing { session: token.session().ok()?, integrity: token.integrity().ok()? })
    }

    /// Un processus de cette session et de niveau au moins moyen : ni une autre session du même compte (le nom du tube
    /// porte la session), ni un processus bridé qui aurait précréé le tube.
    pub fn is_trusted_in(self, session: u32) -> bool {
        self.session == session && self.integrity >= MEDIUM_INTEGRITY
    }
}

/// Un handle fermé à la destruction.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY : handle valide possédé par cette structure.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Token(Owned);

impl Token {
    fn of_process(process: HANDLE) -> io::Result<Token> {
        let mut token = HANDLE::default();
        // SAFETY : `token` reçoit un handle que `Owned` fermera.
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(io::Error::from)?;
        Ok(Token(Owned(token)))
    }

    fn session(&self) -> io::Result<u32> {
        let mut session = 0u32;
        let mut written = 0u32;
        // SAFETY : tampon de la taille d'un `u32`, `written` reçoit la taille écrite.
        unsafe {
            GetTokenInformation(
                self.0.0,
                TokenSessionId,
                Some(std::ptr::from_mut(&mut session).cast::<c_void>()),
                u32::try_from(size_of::<u32>()).unwrap_or(4),
                &mut written,
            )
            .map_err(io::Error::from)?;
        }
        Ok(session)
    }

    fn integrity(&self) -> io::Result<u32> {
        let mut needed = 0u32;
        // SAFETY : premier appel sans tampon : Windows donne la taille nécessaire (l'erreur attendue est ignorée).
        let _ = unsafe { GetTokenInformation(self.0.0, TokenIntegrityLevel, None, 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        // Aligné sur 8 octets : `TOKEN_MANDATORY_LABEL` contient un pointeur.
        let mut buffer = vec![0u64; usize::try_from(needed).unwrap_or(0).div_ceil(8)];
        // SAFETY : le tampon fait au moins `needed` octets et est aligné ; Windows y écrit l'étiquette et son SID.
        unsafe {
            GetTokenInformation(
                self.0.0,
                TokenIntegrityLevel,
                Some(buffer.as_mut_ptr().cast::<c_void>()),
                needed,
                &mut needed,
            )
            .map_err(io::Error::from)?;
            let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
            let sid = label.Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            Ok(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }
    }

    fn user(&self) -> io::Result<Sid> {
        let mut needed = 0u32;
        // SAFETY : premier appel sans tampon : Windows donne la taille nécessaire (l'erreur attendue est ignorée).
        let _ = unsafe { GetTokenInformation(self.0.0, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return Err(io::Error::last_os_error());
        }
        // Aligné sur 8 octets : `TOKEN_USER` contient un pointeur.
        let mut buffer = vec![0u64; usize::try_from(needed).unwrap_or(0).div_ceil(8)];
        // SAFETY : le tampon fait au moins `needed` octets et est aligné ; Windows y écrit un `TOKEN_USER` suivi du SID.
        unsafe {
            GetTokenInformation(self.0.0, TokenUser, Some(buffer.as_mut_ptr().cast::<c_void>()), needed, &mut needed)
                .map_err(io::Error::from)?;
            let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
            let sid = user.User.Sid;
            let length = usize::try_from(GetLengthSid(sid)).unwrap_or(0);
            if length == 0 {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            Ok(Sid(std::slice::from_raw_parts(sid.0.cast::<u8>(), length).to_vec()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_an_sddl_alias_when_parsed_then_it_is_the_account_it_names_like_its_text_form() {
        // `LA` : l'administrateur local, que Windows écrit ainsi dans une liste d'accès relue (poste d'intégration continue).
        let alias = Sid::parse("LA").unwrap();
        assert!(alias.to_text().unwrap().ends_with("-500"));
        assert_eq!(Sid::parse(&alias.to_text().unwrap()).unwrap(), alias);
    }

    #[test]
    fn given_the_current_process_when_its_account_is_read_then_it_is_a_user_sid_and_stable() {
        let sid = Sid::current().unwrap();
        let text = sid.to_text().unwrap();
        assert!(text.starts_with("S-1-5-"), "{text}");
        assert_eq!(Sid::current().unwrap(), sid);
        assert_eq!(Sid::of_process(std::process::id()), Some(sid));
    }

    #[test]
    fn given_a_sid_text_when_parsed_then_it_round_trips_and_differs_from_the_current_account() {
        let system = Sid::parse("S-1-5-18").unwrap();
        assert_eq!(system.to_text().unwrap(), "S-1-5-18");
        assert_ne!(system, Sid::current().unwrap());
        assert!(Sid::parse("pas un sid").is_err());
    }

    #[test]
    fn given_a_process_that_does_not_exist_when_its_account_is_asked_then_it_is_not_trusted() {
        assert_eq!(Sid::of_process(u32::MAX - 3), None);
    }

    #[test]
    fn given_the_current_process_when_its_session_is_read_then_it_is_a_number() {
        assert!(current_session().is_ok());
    }

    #[test]
    fn given_the_current_process_when_its_standing_is_read_then_it_is_trusted_in_its_own_session() {
        let own = Standing::of_process(std::process::id()).expect("niveau du processus courant");
        assert_eq!(own.session, current_session().unwrap());
        assert!(own.integrity >= MEDIUM_INTEGRITY, "un test ordinaire tourne au moins au niveau moyen : {own:?}");
        assert!(own.is_trusted_in(own.session));
    }

    #[test]
    fn given_a_peer_in_another_session_or_of_lower_integrity_when_judged_then_it_is_not_trusted() {
        let medium = Standing { session: 1, integrity: MEDIUM_INTEGRITY };
        assert!(medium.is_trusted_in(1));
        assert!(
            Standing { session: 1, integrity: 0x3000 }.is_trusted_in(1),
            "un processus élevé du même compte reste de confiance"
        );
        assert!(!medium.is_trusted_in(2), "autre session du même compte");
        assert!(!Standing { session: 1, integrity: 0x1000 }.is_trusted_in(1), "niveau bas : processus bridé");
        assert!(!Standing { session: 1, integrity: 0 }.is_trusted_in(1), "niveau nul");
    }

    #[test]
    fn given_a_process_that_does_not_exist_when_its_standing_is_asked_then_it_is_not_trusted() {
        assert_eq!(Standing::of_process(u32::MAX - 3), None);
    }
}
