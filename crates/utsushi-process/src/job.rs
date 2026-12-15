//! Job object du principal (C34) : tout fils lancé y est rangé dès sa création ; quand le principal
//! s'arrête, de lui-même ou brutalement, Windows ferme la dernière poignée du job et tue les fils.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_HANDLES,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject,
};
use windows::core::PCWSTR;

/// Job anonyme, non héritable, configuré `KILL_ON_JOB_CLOSE` et `JOB_OBJECT_UILIMIT_HANDLES`. La poignée appartient au principal seul :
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

        // Les fils ne peuvent pas manipuler les objets d'interface (fenêtres, presse-papiers, etc.) des processus
        // hors du job, donc pas ceux du principal.
        let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: JOB_OBJECT_UILIMIT_HANDLES };
        // SAFETY : structure complète qui vit pendant l'appel ; la taille est la sienne.
        unsafe {
            SetInformationJobObject(
                HANDLE(owned.as_raw_handle()),
                JobObjectBasicUIRestrictions,
                (&raw const ui).cast(),
                size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            )
        }
        .map_err(io::Error::from)?;
        Ok(Job(owned))
    }

    pub(crate) fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn accounting(&self) -> io::Result<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
        let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY : poignée de job valide que nous possédons ; `info` est une sortie locale de la taille exacte attendue.
        unsafe {
            QueryInformationJobObject(
                Some(self.raw()),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                None,
            )
        }
        .map_err(io::Error::from)?;
        Ok(info)
    }

    /// Nombre de processus encore actifs dans le job object.
    pub(crate) fn active_processes(&self) -> io::Result<u32> {
        Ok(self.accounting()?.ActiveProcesses)
    }

    /// Nombre total de processus ayant jamais été associés à ce job (lecture noyau).
    pub(crate) fn total_processes(&self) -> io::Result<u32> {
        Ok(self.accounting()?.TotalProcesses)
    }
}
