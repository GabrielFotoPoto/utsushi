//! Job object du principal (C34) : tout fils lancé y est rangé dès sa création ; quand le principal
//! s'arrête, de lui-même ou brutalement, Windows ferme la dernière poignée du job et tue les fils.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::core::PCWSTR;

/// Job anonyme, non héritable, configuré `KILL_ON_JOB_CLOSE`. La poignée appartient au principal seul :
/// un fils ne la reçoit jamais (elle n'est pas dans sa liste de poignées héritées).
#[derive(Debug)]
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Job> {
        // SAFETY : création d'un objet noyau anonyme ; la poignée renvoyée est valide et confiée à
        // `OwnedHandle`, qui la ferme une seule fois.
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(io::Error::from)?;
        // SAFETY : `handle` vient d'être créée et personne d'autre ne la possède.
        let owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY : `limits` est une structure complète qui vit pendant l'appel ; la taille est la sienne.
        unsafe {
            SetInformationJobObject(
                HANDLE(owned.as_raw_handle()),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(io::Error::from)?;
        Ok(Job(owned))
    }

    pub(crate) fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }
}
