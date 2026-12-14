//! Lancement des fils (reference 4 attributs vs AppContainer 5 attributs + env minimal),
//! gestion idempotente du profil AppContainer (sans aucune modification d'ACL) et metriques processus.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    CloseHandle, DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, ERROR_ALREADY_EXISTS, FILETIME, HANDLE,
    HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
};
use windows::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows::Win32::Security::{FreeSid, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES};
use windows::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_HANDLES, JOBOBJECT_BASIC_UI_RESTRICTIONS,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, GetProcessHandleCount, GetProcessTimes,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use crate::env_block::build_minimal_env_block;

const PIPE_BYTES: u32 = 64 * 1024;
const CHILD_PROCESS_RESTRICTED: u32 = 0x01;
const MITIGATION_CFG_ALWAYS_ON: u64 = 1 << 40;
const MITIGATION_NO_REMOTE_IMAGES: u64 = 1 << 52;

const FILE_READ_DATA: u32 = 0x0001;
const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const SYNCHRONIZE: u32 = 0x0010_0000;

/// Memes droits d'importation que `crates/utsushi-process/src/lib.rs:38-44`.
pub const SHARED_TEXTURE_READ: u32 = 0x8000_0000;
pub const SHARED_FENCE_READ: u32 = 0x8000_0000;

/// Job object identique a `crates/utsushi-process/src/job.rs` (C34).
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Self> {
        // SAFETY : creation et configuration d'un job object local ; OwnedHandle ferme la poignee en cas d'erreur.
        unsafe {
            let raw = CreateJobObjectW(None, PCWSTR::null()).map_err(io::Error::from)?;
            let owned = OwnedHandle::from_raw_handle(raw.0);
            let handle = HANDLE(owned.as_raw_handle());
            let mut ext = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            ext.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const ext).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(io::Error::from)?;
            let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: JOB_OBJECT_UILIMIT_HANDLES };
            SetInformationJobObject(
                handle,
                JobObjectBasicUIRestrictions,
                (&raw const ui).cast(),
                size_of::<JOBOBJECT_BASIC_UI_RESTRICTIONS>() as u32,
            )
            .map_err(io::Error::from)?;
            Ok(Self(owned))
        }
    }

    pub fn raw(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }
}

/// SID AppContainer possede, libere par `FreeSid`.
pub struct AppContainerSid(PSID);

impl AppContainerSid {
    /// Cree le profil de facon idempotente (`ERROR_ALREADY_EXISTS` -> `DeriveAppContainerSidFromAppContainerName`).
    pub fn ensure(profile_name: &str) -> io::Result<(Self, bool)> {
        let name = HSTRING::from(profile_name);
        // SAFETY : API Win32 d'isolation AppContainer ; le SID retourne est libere par `Drop`.
        unsafe {
            match CreateAppContainerProfile(&name, &name, &name, None) {
                Ok(sid) => Ok((Self(sid), true)),
                Err(e) if e.code() == ERROR_ALREADY_EXISTS.to_hresult() => {
                    let sid = DeriveAppContainerSidFromAppContainerName(&name).map_err(io::Error::from)?;
                    Ok((Self(sid), false))
                }
                Err(e) => Err(io::Error::from(e)),
            }
        }
    }

    pub fn raw(&self) -> PSID {
        self.0
    }
}

impl Drop for AppContainerSid {
    fn drop(&mut self) {
        // SAFETY : `self.0` provient de `CreateAppContainerProfile` ou `DeriveAppContainerSidFromAppContainerName`.
        unsafe {
            FreeSid(self.0);
        }
    }
}

pub fn delete_profile(profile_name: &str) {
    let name = HSTRING::from(profile_name);
    // SAFETY : suppression propre d'un profil de test jetable.
    unsafe {
        let _ = DeleteAppContainerProfile(&name);
    }
}

/// Dossier `AC` nativement cree par Windows pour le profil AppContainer (deja lisible/executable par ce profil,
/// sans aucune modification d'ACL).
pub fn profile_ac_dir(profile_name: &str) -> io::Result<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA absent"))?;
    Ok(PathBuf::from(local_app_data).join("Packages").join(profile_name).join("AC"))
}

#[derive(Clone, Copy)]
pub enum LaunchMode<'a> {
    /// Temoin non confine avec environnement herite (sonde securite uniquement).
    ReferenceInherited,
    /// Temoin comparable hors confinement : 4 attributs, meme bloc d'environnement minimal.
    ReferenceComparable { ac_dir: &'a Path },
    /// D10 : 5 attributs (+ SECURITY_CAPABILITIES 0 capacite), environnement minimal, dossier neutre.
    AppContainer { sid: &'a AppContainerSid, ac_dir: &'a Path },
}

pub struct Launched {
    pub process: OwnedHandle,
    pub to_child: File,
    pub from_child: File,
}

impl Launched {
    pub fn process_handle(&self) -> HANDLE {
        HANDLE(self.process.as_raw_handle())
    }

    pub fn wait_or_kill(&self, wait_ms: u32) -> u32 {
        let h = self.process_handle();
        // SAFETY : poignee de processus valide creee par nous.
        unsafe {
            let res = WaitForSingleObject(h, wait_ms);
            if res.0 != 0 {
                let _ = TerminateProcess(h, 1);
                WaitForSingleObject(h, 2_000);
            }
            let mut code = 0u32;
            let _ = GetExitCodeProcess(h, &mut code);
            code
        }
    }
}

struct AttrListGuard {
    _storage: Vec<u8>,
    list: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl AttrListGuard {
    fn new(attr_count: u32) -> io::Result<Self> {
        let mut size = 0usize;
        // SAFETY : premiere requete pour obtenir la taille de la liste d'attributs.
        let _ = unsafe { InitializeProcThreadAttributeList(None, attr_count, None, &mut size) };
        let mut storage = vec![0u8; size];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        // SAFETY : tampon alloue a la taille exacte ; libere dans `Drop`.
        unsafe { InitializeProcThreadAttributeList(Some(list), attr_count, None, &mut size).map_err(io::Error::from)? };
        Ok(Self { _storage: storage, list })
    }
}

impl Drop for AttrListGuard {
    fn drop(&mut self) {
        // SAFETY : `self.list` a ete initialise avec succes par `InitializeProcThreadAttributeList`.
        unsafe {
            DeleteProcThreadAttributeList(self.list);
        }
    }
}

pub fn launch_child(
    job: &Job,
    exe: &Path,
    args: &[String],
    work_dir: &Path,
    mode: LaunchMode<'_>,
) -> io::Result<Launched> {
    // Toutes les poignees de pipe sont gerees par RAII (`OwnedHandle`) : aucun chemin d'erreur ne fuit.
    let (to_r, to_w) = create_pipe()?;
    let (from_r, from_w) = create_pipe()?;
    keep_private(&to_w)?;
    keep_private(&from_r)?;

    let to_r_raw = HANDLE(to_r.as_raw_handle());
    let from_w_raw = HANDLE(from_w.as_raw_handle());
    let app = wide(exe.as_os_str());
    let mut cmd = wide_string(&command_line(exe, args));
    let wd = wide(work_dir.as_os_str());
    let job_handle = job.raw();
    let inherited = [to_r_raw, from_w_raw];
    let child_policy: u32 = CHILD_PROCESS_RESTRICTED;
    let mitigation: u64 = MITIGATION_CFG_ALWAYS_ON | MITIGATION_NO_REMOTE_IMAGES;

    let is_ac = matches!(mode, LaunchMode::AppContainer { .. });
    let attr_count = if is_ac { 5 } else { 4 };
    let attr_guard = AttrListGuard::new(attr_count)?;

    let caps = match mode {
        LaunchMode::AppContainer { sid, .. } => Some(SECURITY_CAPABILITIES {
            AppContainerSid: sid.raw(),
            Capabilities: std::ptr::null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        }),
        LaunchMode::ReferenceInherited | LaunchMode::ReferenceComparable { .. } => None,
    };

    // SAFETY : toutes les valeurs pointees vivent au-dela de `CreateProcessW`.
    unsafe {
        UpdateProcThreadAttribute(
            attr_guard.list,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            Some(inherited.as_ptr().cast()),
            size_of_val(&inherited),
            None,
            None,
        )
        .map_err(|e| io::Error::other(format!("attr HANDLE_LIST: {e}")))?;
        UpdateProcThreadAttribute(
            attr_guard.list,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            Some((&raw const job_handle).cast()),
            size_of::<HANDLE>(),
            None,
            None,
        )
        .map_err(|e| io::Error::other(format!("attr JOB_LIST: {e}")))?;
        UpdateProcThreadAttribute(
            attr_guard.list,
            0,
            PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY as usize,
            Some((&raw const child_policy).cast()),
            size_of::<u32>(),
            None,
            None,
        )
        .map_err(|e| io::Error::other(format!("attr CHILD_PROCESS_POLICY: {e}")))?;
        UpdateProcThreadAttribute(
            attr_guard.list,
            0,
            PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY as usize,
            Some((&raw const mitigation).cast()),
            size_of::<u64>(),
            None,
            None,
        )
        .map_err(|e| io::Error::other(format!("attr MITIGATION_POLICY: {e}")))?;
        if let Some(ref c) = caps {
            UpdateProcThreadAttribute(
                attr_guard.list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                Some((c as *const SECURITY_CAPABILITIES).cast()),
                size_of::<SECURITY_CAPABILITIES>(),
                None,
                None,
            )
            .map_err(|e| io::Error::other(format!("attr SECURITY_CAPABILITIES: {e}")))?;
        }
    }

    let env_block = match mode {
        LaunchMode::AppContainer { ac_dir, .. } | LaunchMode::ReferenceComparable { ac_dir } => {
            Some(build_minimal_env_block(ac_dir))
        }
        LaunchMode::ReferenceInherited => None,
    };
    let env_ptr = env_block.as_ref().map(|b| b.as_ptr().cast::<c_void>());
    let mut flags = EXTENDED_STARTUPINFO_PRESENT | DETACHED_PROCESS;
    if env_ptr.is_some() {
        flags |= CREATE_UNICODE_ENVIRONMENT;
    }

    let mut startup = STARTUPINFOEXW { lpAttributeList: attr_guard.list, ..Default::default() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = to_r_raw;
    startup.StartupInfo.hStdOutput = from_w_raw;
    startup.StartupInfo.hStdError = HANDLE::default();

    let mut info = PROCESS_INFORMATION::default();
    // SAFETY : tous les tampons UTF-16, la liste d'attributs et `env_block` vivent pendant l'appel.
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            true,
            flags,
            env_ptr,
            PCWSTR(wd.as_ptr()),
            &startup.StartupInfo,
            &mut info,
        )
        .map_err(|e| io::Error::other(format!("CreateProcessW(is_ac={is_ac}): {e}")))?;
        let _ = CloseHandle(info.hThread);
        Ok(Launched {
            process: OwnedHandle::from_raw_handle(info.hProcess.0),
            to_child: File::from(to_w),
            from_child: File::from(from_r),
        })
    }
}

pub fn duplicate_file_read_only(file: &File, target_process: &OwnedHandle) -> io::Result<u64> {
    let mut dup = HANDLE::default();
    // SAFETY : poignees valides ; droits strictement bornes en lecture seule (C14).
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(file.as_raw_handle()),
            HANDLE(target_process.as_raw_handle()),
            &mut dup,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
        .map_err(io::Error::from)?;
    }
    Ok(dup.0 as usize as u64)
}

pub fn import_child_handle(child_process: &OwnedHandle, raw: u64, access: u32) -> io::Result<OwnedHandle> {
    if raw == 0 || raw > 0xFFFF_FFFE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "handle hors bornes"));
    }
    let mut dup = HANDLE::default();
    // SAFETY : duplication depuis le fils avec droits explicites (jamais `DUPLICATE_SAME_ACCESS`).
    unsafe {
        DuplicateHandle(
            HANDLE(child_process.as_raw_handle()),
            HANDLE(raw as usize as *mut c_void),
            GetCurrentProcess(),
            &mut dup,
            access,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
        .map_err(io::Error::from)?;
        Ok(OwnedHandle::from_raw_handle(dup.0))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProcMetrics {
    pub working_set_bytes: usize,
    pub private_bytes: usize,
    pub handles: u32,
    pub cpu_100ns: u64,
}

pub fn read_proc_metrics(process: HANDLE) -> io::Result<ProcMetrics> {
    let mut mem = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    let mut handles = 0u32;
    let (mut creation, mut exit, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY : structures locales dimensionnees pour les API Win32 de consultation.
    unsafe {
        GetProcessMemoryInfo(process, &mut mem, size_of::<PROCESS_MEMORY_COUNTERS>() as u32)
            .map_err(io::Error::from)?;
        GetProcessHandleCount(process, &mut handles).map_err(io::Error::from)?;
        GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user).map_err(io::Error::from)?;
    }
    let k = (u64::from(kernel.dwHighDateTime) << 32) | u64::from(kernel.dwLowDateTime);
    let u = (u64::from(user.dwHighDateTime) << 32) | u64::from(user.dwLowDateTime);
    Ok(ProcMetrics {
        working_set_bytes: mem.WorkingSetSize,
        private_bytes: mem.PagefileUsage,
        handles,
        cpu_100ns: k.saturating_add(u),
    })
}

pub fn current_process_cpu_100ns() -> io::Result<u64> {
    // SAFETY : pseudo-handle courant toujours valide.
    let current = unsafe { GetCurrentProcess() };
    Ok(read_proc_metrics(current)?.cpu_100ns)
}

fn create_pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: true.into(),
        ..Default::default()
    };
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    // SAFETY : sorties locales, `sa` vit pendant l'appel ; les deux poignees sont immediatement possedees.
    unsafe {
        CreatePipe(&mut r, &mut w, Some(&sa), PIPE_BYTES).map_err(io::Error::from)?;
        Ok((OwnedHandle::from_raw_handle(r.0), OwnedHandle::from_raw_handle(w.0)))
    }
}

fn keep_private(h: &OwnedHandle) -> io::Result<()> {
    // SAFETY : poignee valide tout juste creee.
    unsafe {
        SetHandleInformation(HANDLE(h.as_raw_handle()), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).map_err(io::Error::from)
    }
}

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn wide_string(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn command_line(exe: &Path, args: &[String]) -> String {
    let mut out = format!("\"{}\"", exe.display());
    for arg in args {
        out.push(' ');
        if arg.contains(' ') || arg.contains('"') {
            out.push('"');
            out.push_str(&arg.replace('"', "\\\""));
            out.push('"');
        } else {
            out.push_str(arg);
        }
    }
    out
}
