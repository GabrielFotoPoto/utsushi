//! Création d'un processus fils avec tout ce que le principal impose à la création (C34, C35, C36) :
//!
//! - **liste explicite des poignées héritées** (`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`) : les deux extrémités
//!   des tubes du fils, rien d'autre. Le fichier arrive plus tard, par `DuplicateHandle` (voir [`duplicate_read_only`]) ;
//! - **job object** (`PROC_THREAD_ATTRIBUTE_JOB_LIST`) : le fils est dans le job dès sa première instruction ;
//! - **politiques d'atténuation** : pas de processus fils, pas de DLL distante, CFG.
//!
//! Tout le code `unsafe` de la création est ici. Les tampons passés à Windows (liste d'attributs,
//! ligne de commande, poignées) vivent jusqu'après `CreateProcessW`.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Mutex;

use windows::Win32::Foundation::{
    DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
    WAIT_OBJECT_0,
};
use windows::Win32::Security::{SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_RANDOM_ACCESS, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType, ReOpenFile,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DETACHED_PROCESS, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, GetProcessHandleCount,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use crate::appcontainer::{
    AppContainerProfile, AppContainerSid, DaclVerdict, TokenInfo, build_minimal_env_block,
    exe_readable_by_appcontainer, inspect_process_token, token_matches_appcontainer_profile,
};
use crate::job::Job;
use crate::pipe::DuplexPipeEnd;

/// Taille des tubes : bien plus que le plus gros message (260 octets), pour qu'un fils lent ne bloque
/// pas le principal sur une écriture.
const PIPE_BYTES: u32 = 64 * 1024;

/// `PROCESS_CREATION_CHILD_PROCESS_RESTRICTED` : le fils ne peut pas créer de processus.
const CHILD_PROCESS_RESTRICTED: u32 = 0x01;
/// `PROCESS_CREATION_MITIGATION_POLICY_CONTROL_FLOW_GUARD_ALWAYS_ON` (1 << 40).
const MITIGATION_CFG_ALWAYS_ON: u64 = 1 << 40;
/// `PROCESS_CREATION_MITIGATION_POLICY_IMAGE_LOAD_NO_REMOTE_ALWAYS_ON` (1 << 52).
const MITIGATION_NO_REMOTE_IMAGES: u64 = 1 << 52;

/// Droits donnés au fils sur le fichier : lire les données et les attributs (taille), attendre.
/// Ni écriture, ni suppression, ni lecture des droits (C14).
const FILE_READ_DATA: u32 = 0x0001;
/// Droit d'écriture sur un tube OS duplex du canal de paquets v1 (jamais sur un fichier disque, C14).
const FILE_WRITE_DATA: u32 = 0x0002;
const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const SYNCHRONIZE: u32 = 0x0010_0000;
/// Droit minimal d'écriture sur une section mémoire partagée (`FILE_MAP_WRITE` / `SECTION_MAP_WRITE`).
const SECTION_MAP_WRITE: u32 = 0x0002;

/// Les politiques posées à la création (C36). Tout est actif par défaut ; une politique n'est retirée
/// que par une décision écrite (une mesure avec un composant du système qui refuse de fonctionner).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policies {
    /// Création de processus fils interdite.
    pub no_child_process: bool,
    /// Chargement de DLL depuis un chemin réseau refusé.
    pub no_remote_images: bool,
    /// Control Flow Guard actif.
    pub control_flow_guard: bool,
}

impl Policies {
    pub const STRICT: Policies = Policies { no_child_process: true, no_remote_images: true, control_flow_guard: true };
}

impl Default for Policies {
    fn default() -> Self {
        Policies::STRICT
    }
}

/// Mode de confinement système d'un processus fils (lot D10).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Confinement {
    /// Sans AppContainer (tests témoins, ou en attendant D10.2 pour `utsushi-decode`).
    #[default]
    Unconfined,
    /// AppContainer Windows sans capacité (zéro capability) et bloc d'environnement minimal.
    AppContainer(AppContainerProfile),
}

/// Étape système ayant échoué lors de la création d'un processus fils (CD8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchStage {
    /// Création ou configuration des tubes anonymes.
    Pipes,
    /// Préparation de la liste d'attributs de création (`PROC_THREAD_ATTRIBUTE_*`).
    Attributes,
    /// Appel à `CreateProcessW` lui-même.
    CreateProcess,
    /// Création des fils d'exécution de lecture/écriture des tubes.
    Threads,
}

/// Erreur typée de lancement d'un fils (CD8, CD11, CD6).
///
/// Ne contient jamais de chemin, de nom de compte Windows ni de valeur d'environnement (CD6) :
/// `Display` et `Debug` peuvent être journalisés ou affichés sans fuite de donnée personnelle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnError {
    /// Chemin d'exécutable non absolu.
    InvalidExecutable,
    /// Argument réservé au lanceur (`--ring-handle`, `--ring-bytes`, `--packet-pipe`) fourni dans `ChildSpec::args`.
    ReservedArgument,
    /// Nom de profil AppContainer invalide.
    InvalidProfile,
    /// Échec d'initialisation du profil AppContainer ou de résolution du dossier `AC`.
    AppContainerProfileFailed { code: Option<i32> },
    /// En mode AppContainer (ex. dossier portable), le dossier des binaires n'accorde pas la lecture/exécution
    /// au profil ciblé (`ERROR_ACCESS_DENIED`). Aucune ACL n'est modifiée et aucun repli non confiné n'a lieu.
    ExecutableUnreadableByAppContainer,
    /// Impossible de calculer les droits effectifs sur l'exécutable (erreur Win32 de lecture/évaluation DACL) ;
    /// distinct d'un refus prouvé (`ExecutableUnreadableByAppContainer`).
    ExecutableAccessCheckFailed { code: Option<i32> },
    /// Autre échec système lors de la création des tubes, de la préparation des attributs ou de `CreateProcessW`.
    /// Distingue l'étape ayant échoué (`stage`) et ne classe jamais un `ERROR_ACCESS_DENIED` post-DACL comme un
    /// refus du dossier (`ExecutableUnreadableByAppContainer`).
    LaunchFailed { stage: LaunchStage, code: Option<i32> },
    /// Échec d'envoi de la poignée de main initiale après création.
    HandshakeFailed,
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpawnError::InvalidExecutable => write!(f, "chemin de l'exécutable invalide"),
            SpawnError::ReservedArgument => write!(f, "argument réservé au lanceur interdit dans spec.args"),
            SpawnError::InvalidProfile => write!(f, "nom de profil AppContainer invalide"),
            SpawnError::AppContainerProfileFailed { .. } => {
                write!(f, "échec d'initialisation du confinement AppContainer")
            }
            SpawnError::ExecutableUnreadableByAppContainer => write!(
                f,
                "le dossier de l'application n'est pas lisible par le confinement Windows : autorisez ce dossier depuis Utsushi ou déplacez-le dans Program Files"
            ),
            SpawnError::ExecutableAccessCheckFailed { .. } => {
                write!(f, "impossible de vérifier les droits de l'exécutable pour le confinement Windows")
            }
            SpawnError::LaunchFailed { .. } => write!(f, "échec de lancement du processus fils"),
            SpawnError::HandshakeFailed => write!(f, "poignée de main initiale impossible"),
        }
    }
}

impl std::error::Error for SpawnError {}

/// Ce qu'il faut pour lancer un fils.
#[derive(Debug, Clone)]
pub struct ChildSpec {
    /// Chemin absolu de l'exécutable (jamais cherché dans `PATH`).
    pub exe: std::path::PathBuf,
    /// Arguments, jamais un chemin de fichier vidéo (C14).
    pub args: Vec<String>,
    /// Dossier de travail du fils ; `%SystemRoot%` par défaut sous AppContainer, sinon celui du principal.
    pub work_dir: Option<std::path::PathBuf>,
    pub policies: Policies,
    /// Confinement système à appliquer dès `CreateProcessW` (aucun repli non confiné en cas d'échec, CD8).
    pub confinement: Confinement,
}

/// Un fils lancé : sa poignée de processus et les extrémités de tube que le principal garde.
#[derive(Debug)]
pub(crate) struct Launched {
    pub process: OwnedHandle,
    pub pid: u32,
    /// Principal vers fils (entrée standard du fils).
    pub to_child: File,
    /// Fils vers principal (sortie standard du fils).
    pub from_child: File,
    /// Valeur numérique de la poignée supplémentaire héritée dans le fils, s'il y en a une.
    pub extra_handle_value: Option<u64>,
}

pub(crate) enum ExtraHandle<'a> {
    Pipe(&'a DuplexPipeEnd),
    Section { handle: BorrowedHandle<'a>, capacity_bytes: u32 },
}

/// Les poignées héritables n'existent que le temps de la création : un verrou évite qu'un autre lancement
/// du principal, en parallèle, les hérite par une autre voie.
static LAUNCH_LOCK: Mutex<()> = Mutex::new(());

#[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfinementFault {
    None,
    /// Injecte un champ `Reserved` non nul dans `SECURITY_CAPABILITIES` (échoue à `LaunchStage::Attributes`).
    InvalidSecurityCapabilities,
    /// Injecte un SID non-AppContainer (`S-1-1-0`) dans `SECURITY_CAPABILITIES` (échoue dans `CreateProcessW` : `LaunchStage::CreateProcess`).
    InvalidAppContainerSid,
}

#[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
thread_local! {
    static INJECTED_FAULT: std::cell::Cell<ConfinementFault> = const { std::cell::Cell::new(ConfinementFault::None) };
}

/// Exécute `f` sur le fil courant avec une faute AppContainer injectée dans `launch` (tests CD8 uniquement).
#[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
pub fn with_confinement_fault<R>(fault: ConfinementFault, f: impl FnOnce() -> R) -> R {
    struct Reset(ConfinementFault);
    impl Drop for Reset {
        fn drop(&mut self) {
            INJECTED_FAULT.with(|cell| cell.set(self.0));
        }
    }
    let prev = INJECTED_FAULT.with(|cell| cell.replace(fault));
    let _reset = Reset(prev);
    f()
}

pub(crate) fn launch(job: &Job, spec: &ChildSpec) -> Result<Launched, SpawnError> {
    launch_with_extra(job, spec, None)
}

pub(crate) fn launch_with_extra_pipe(
    job: &Job,
    spec: &ChildSpec,
    extra_pipe: Option<&DuplexPipeEnd>,
) -> Result<Launched, SpawnError> {
    launch_with_extra(job, spec, extra_pipe.map(ExtraHandle::Pipe))
}

pub(crate) fn launch_with_section(
    job: &Job,
    spec: &ChildSpec,
    handle: BorrowedHandle<'_>,
    capacity_bytes: u32,
) -> Result<Launched, SpawnError> {
    launch_with_extra(job, spec, Some(ExtraHandle::Section { handle, capacity_bytes }))
}

fn launch_with_extra(job: &Job, spec: &ChildSpec, extra: Option<ExtraHandle<'_>>) -> Result<Launched, SpawnError> {
    #[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
    {
        let fault = INJECTED_FAULT.with(std::cell::Cell::get);
        launch_inner(job, spec, extra, fault)
    }
    #[cfg(not(any(test, all(feature = "test-faults", debug_assertions))))]
    {
        launch_inner(job, spec, extra)
    }
}

fn launch_inner(
    job: &Job,
    spec: &ChildSpec,
    extra: Option<ExtraHandle<'_>>,
    #[cfg(any(test, all(feature = "test-faults", debug_assertions)))] fault: ConfinementFault,
) -> Result<Launched, SpawnError> {
    if !spec.exe.is_absolute() {
        return Err(SpawnError::InvalidExecutable);
    }
    if spec.args.iter().any(|arg| {
        matches!(arg.as_str(), "--ring-handle" | "--ring-bytes" | "--packet-pipe")
            || arg.starts_with("--ring-handle=")
            || arg.starts_with("--ring-bytes=")
            || arg.starts_with("--packet-pipe=")
    }) {
        return Err(SpawnError::ReservedArgument);
    }
    let _guard = LAUNCH_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    let to_child =
        Pipe::new().map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Pipes, code: e.raw_os_error() })?;
    let from_child =
        Pipe::new().map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Pipes, code: e.raw_os_error() })?;
    to_child
        .keep_private(Side::Write)
        .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Pipes, code: e.raw_os_error() })?;
    from_child
        .keep_private(Side::Read)
        .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Pipes, code: e.raw_os_error() })?;

    let (inherited_extra, extra_args) = match extra {
        Some(ExtraHandle::Pipe(pipe)) => {
            if !pipe.is_pipe() {
                return Err(SpawnError::LaunchFailed { stage: LaunchStage::Pipes, code: None });
            }
            let mut dup = HANDLE::default();
            // SAFETY : duplique le tube duplex en copie héritable temporaire dans le processus courant ;
            // fermé dès la fin de `launch_inner` après `CreateProcessW`.
            unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    pipe.raw_handle(),
                    GetCurrentProcess(),
                    &mut dup,
                    FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
                    true,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
            }
            .map_err(|e| SpawnError::LaunchFailed {
                stage: LaunchStage::Pipes,
                code: io::Error::from(e).raw_os_error(),
            })?;
            // SAFETY : `DuplicateHandle` a réussi ; propriété transférée à `OwnedHandle`.
            let owned = unsafe { OwnedHandle::from_raw_handle(dup.0) };
            let raw_val = owned.as_raw_handle() as usize as u64;
            (Some((owned, raw_val)), vec!["--packet-pipe".into(), raw_val.to_string()])
        }
        Some(ExtraHandle::Section { handle, capacity_bytes }) => {
            let mut dup = HANDLE::default();
            // SAFETY : duplique la section anonyme créée par le principal avec le seul droit minimal
            // `SECTION_MAP_WRITE` (`FILE_MAP_WRITE`), héritable le temps de `CreateProcessW` puis fermée.
            unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    HANDLE(handle.as_raw_handle()),
                    GetCurrentProcess(),
                    &mut dup,
                    SECTION_MAP_WRITE,
                    true,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
            }
            .map_err(|e| SpawnError::LaunchFailed {
                stage: LaunchStage::Pipes,
                code: io::Error::from(e).raw_os_error(),
            })?;
            // SAFETY : `DuplicateHandle` a réussi ; propriété transférée à `OwnedHandle`.
            let owned = unsafe { OwnedHandle::from_raw_handle(dup.0) };
            let raw_val = owned.as_raw_handle() as usize as u64;
            (
                Some((owned, raw_val)),
                vec!["--ring-handle".into(), raw_val.to_string(), "--ring-bytes".into(), capacity_bytes.to_string()],
            )
        }
        None => (None, Vec::new()),
    };

    let app = wide(spec.exe.as_os_str());
    let mut full_args = spec.args.clone();
    // Les seules poignées héritées par le fils (C35) : `stdin`, `stdout`, et éventuellement une poignée dédiée.
    let mut inherited = vec![to_child.read.as_handle(), from_child.write.as_handle()];
    let extra_handle_value = inherited_extra.as_ref().map(|(_, v)| *v);
    if let Some((extra_owned, _)) = &inherited_extra {
        full_args.extend(extra_args);
        inherited.push(HANDLE(extra_owned.as_raw_handle()));
    }
    let mut command_line = wide_string(&command_line(&spec.exe, &full_args));
    let job_handle = job.raw();
    let policy = mitigation_flags(spec.policies);
    let child_policy = if spec.policies.no_child_process { CHILD_PROCESS_RESTRICTED } else { 0 };

    // Confinement AppContainer (CD1, CD6, CD8) : aucun repli non confiné en cas d'échec.
    let (ac_sid, env_block, default_work_dir, dacl_verdict) = match &spec.confinement {
        Confinement::Unconfined => (None, None, None, None),
        Confinement::AppContainer(profile) => {
            let sid = AppContainerSid::ensure(profile)?;
            // CD11/CD15 : verifier en lecture seule que l'executable est lisible/executable par le profil
            // AppContainer (ou ALL APPLICATION PACKAGES), sans jamais modifier aucune ACL.
            let verdict = if spec.exe.exists() {
                let v = exe_readable_by_appcontainer(&spec.exe, sid.raw())?;
                if matches!(v, DaclVerdict::Denied) {
                    return Err(SpawnError::ExecutableUnreadableByAppContainer);
                }
                Some(v)
            } else {
                None
            };
            let local_app = std::env::var_os("LOCALAPPDATA")
                .map(std::path::PathBuf::from)
                .ok_or(SpawnError::AppContainerProfileFailed { code: None })?;
            let env = build_minimal_env_block(&local_app);
            let neutral_dir = std::env::var_os("SystemRoot").map(std::path::PathBuf::from);
            (Some(sid), Some(env), neutral_dir, verdict)
        }
    };
    let work_dir = spec.work_dir.as_ref().or(default_work_dir.as_ref()).map(|dir| wide(dir.as_os_str()));

    #[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
    struct InjectedSidGuard(Option<windows::Win32::Security::PSID>);
    #[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
    impl Drop for InjectedSidGuard {
        fn drop(&mut self) {
            if let Some(sid) = self.0 {
                // SAFETY : libère le SID de test alloué par `ConvertStringSidToSidW`.
                unsafe {
                    let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(sid.0)));
                }
            }
        }
    }
    #[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
    let mut _injected_sid = InjectedSidGuard(None);
    let mut sec_caps = ac_sid.as_ref().map(|sid| SECURITY_CAPABILITIES {
        AppContainerSid: sid.raw(),
        Capabilities: std::ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    });
    #[cfg(any(test, all(feature = "test-faults", debug_assertions)))]
    if let Some(caps) = sec_caps.as_mut() {
        match fault {
            ConfinementFault::None => {}
            ConfinementFault::InvalidSecurityCapabilities => caps.Reserved = 1,
            ConfinementFault::InvalidAppContainerSid => {
                let mut world = windows::Win32::Security::PSID::default();
                // SAFETY : conversion de `S-1-1-0` (Everyone, SID valide mais non-AppContainer) pour le test CD8.
                unsafe {
                    windows::Win32::Security::Authorization::ConvertStringSidToSidW(
                        windows::core::w!("S-1-1-0"),
                        &mut world,
                    )
                    .expect("S-1-1-0");
                }
                caps.AppContainerSid = world;
                _injected_sid.0 = Some(world);
            }
        }
    }

    let attr_count = if sec_caps.is_some() { 5 } else { 4 };
    let mut attributes = AttributeList::new(attr_count)
        .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: e.raw_os_error() })?;
    // SAFETY (les quatre ou cinq appels) : chaque valeur pointée (`inherited`, `job_handle`, `child_policy`,
    // `policy`, `sec_caps`) vit au-delà de `CreateProcessW` ; la taille passée est celle de la valeur.
    unsafe {
        attributes
            .set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, inherited.as_ptr().cast(), inherited.len() * size_of::<HANDLE>())
            .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: e.raw_os_error() })?;
        attributes
            .set(PROC_THREAD_ATTRIBUTE_JOB_LIST, (&raw const job_handle).cast(), size_of::<HANDLE>())
            .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: e.raw_os_error() })?;
        attributes
            .set(PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY, (&raw const child_policy).cast(), 4)
            .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: e.raw_os_error() })?;
        attributes
            .set(PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, (&raw const policy).cast(), 8)
            .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: e.raw_os_error() })?;
        if let Some(caps) = sec_caps.as_mut() {
            attributes
                .set(
                    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                    (caps as *mut SECURITY_CAPABILITIES).cast(),
                    size_of::<SECURITY_CAPABILITIES>(),
                )
                .map_err(|e| SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: e.raw_os_error() })?;
        }
    }

    let mut startup = STARTUPINFOEXW { lpAttributeList: attributes.raw(), ..Default::default() };
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = to_child.read.as_handle();
    startup.StartupInfo.hStdOutput = from_child.write.as_handle();
    // L'erreur standard n'est pas un canal : elle est fermée, rien du fils n'atteint la console du principal.
    startup.StartupInfo.hStdError = HANDLE::default();

    let mut creation_flags = EXTENDED_STARTUPINFO_PRESENT | DETACHED_PROCESS;
    let env_ptr = if let Some(block) = &env_block {
        creation_flags |= CREATE_UNICODE_ENVIRONMENT;
        Some(block.as_ptr().cast())
    } else {
        None
    };

    let mut info = PROCESS_INFORMATION::default();
    // SAFETY : `app`, `command_line`, `env_block` et `work_dir` sont des chaînes/blocs UTF-16 terminés par zéro
    // qui vivent pendant l'appel ; `startup` et sa liste d'attributs (y compris `sec_caps` et `ac_sid`) sont
    // complets ; `info` est une sortie locale. `bInheritHandles` est vrai : seule la liste explicite est héritée.
    let created = unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            true,
            creation_flags,
            env_ptr,
            work_dir.as_ref().map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
            &startup.StartupInfo,
            &mut info,
        )
    };
    if let Err(err) = created {
        let io_err = io::Error::from(err);
        let code = io_err.raw_os_error();
        return Err(classify_create_process_error(dacl_verdict, code));
    }

    // SAFETY : `CreateProcessW` a réussi : ces deux poignées sont à nous, et chacune est confiée une fois.
    let (process, _thread) =
        unsafe { (OwnedHandle::from_raw_handle(info.hProcess.0), OwnedHandle::from_raw_handle(info.hThread.0)) };
    // Les extrémités du fils sont fermées chez le principal : un fils qui meurt ferme alors le tube.
    drop((to_child.read, from_child.write, inherited_extra));
    Ok(Launched {
        process,
        pid: info.dwProcessId,
        to_child: File::from(to_child.write.into_owned()),
        from_child: File::from(from_child.read.into_owned()),
        extra_handle_value,
    })
}

/// Classe un échec de `CreateProcessW` après passage du pré-contrôle DACL (CD8, CD11, CD15).
///
/// Un `ERROR_ACCESS_DENIED` de `CreateProcessW` survenant après un verdict DACL `Allowed` (ou sans
/// pré-contrôle) ne doit jamais être attribué au dossier (`ExecutableUnreadableByAppContainer`) : il est
/// classé en cause indéterminée à l'étape `LaunchStage::CreateProcess`.
fn classify_create_process_error(_dacl_verdict: Option<DaclVerdict>, code: Option<i32>) -> SpawnError {
    SpawnError::LaunchFailed { stage: LaunchStage::CreateProcess, code }
}

/// Inspecte le jeton d'un processus fils lancé (CD1).
pub(crate) fn inspect_token(process: &OwnedHandle) -> io::Result<TokenInfo> {
    inspect_process_token(HANDLE(process.as_raw_handle()))
}

/// Vérifie sur le jeton noyau d'un processus fils lancé qu'il tourne dans l'AppContainer exact `profile`.
pub(crate) fn matches_profile(process: &OwnedHandle, profile: &AppContainerProfile) -> io::Result<bool> {
    token_matches_appcontainer_profile(HANDLE(process.as_raw_handle()), profile)
}

fn mitigation_flags(policies: Policies) -> u64 {
    let mut flags = 0;
    if policies.control_flow_guard {
        flags |= MITIGATION_CFG_ALWAYS_ON;
    }
    if policies.no_remote_images {
        flags |= MITIGATION_NO_REMOTE_IMAGES;
    }
    flags
}

fn ensure_disk_file(file: &File) -> io::Result<()> {
    // SAFETY : `GetFileType` n'a pas d'effet de bord sur une poignee valide.
    if unsafe { GetFileType(HANDLE(file.as_raw_handle())) } != FILE_TYPE_DISK {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "poignee non disque refusee (FILE_TYPE_DISK requis)"));
    }
    Ok(())
}

/// Ouvre un `FILE_OBJECT` independant (sans chemin, via `ReOpenFile`) en **lecture seule** (C14),
/// apres avoir verifie que la poignee source est bien un fichier disque (`FILE_TYPE_DISK`) et dispose
/// deja des droits demandes.
///
/// A appeler **avant** toute barriere courte (par exemple sur le fil pilote audio) pour preparer une
/// poignee independante transmise ensuite sans I/O synchrone via [`crate::Child::open_nowait`].
pub fn reopen_read_only(file: &File) -> io::Result<File> {
    reopen_read_only_with_flags(file, FILE_FLAGS_AND_ATTRIBUTES(0))
}

/// Comme [`reopen_read_only`], avec `FILE_FLAG_RANDOM_ACCESS` en indice de cache pour la sonde uniquement.
/// En cas d'echec de `ReOpenFile` avec cet indicateur, l'appelant peut se replier sur [`reopen_read_only`].
pub fn reopen_read_only_random_access(file: &File) -> io::Result<File> {
    reopen_read_only_with_flags(file, FILE_FLAG_RANDOM_ACCESS)
}

#[cfg(test)]
fn reopen_read_only_random_access_or(
    file: &File,
    open_random: impl FnOnce(&File) -> io::Result<File>,
) -> io::Result<File> {
    match open_random(file) {
        Ok(reopened) => Ok(reopened),
        Err(_) => reopen_read_only(file),
    }
}

fn reopen_read_only_with_flags(file: &File, flags: FILE_FLAGS_AND_ATTRIBUTES) -> io::Result<File> {
    ensure_disk_file(file)?;
    const ACCESS: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

    // Verifie que la poignee source dispose deja des droits demandes : `ReOpenFile` reevalue la DACL du
    // fichier et pourrait sinon elargir une poignee ouverte sans droit de lecture (ex. ecriture seule).
    let mut ro_probe = HANDLE::default();
    // SAFETY : `file` est une poignee valide ; `DuplicateHandle` ne peut jamais elargir ses droits.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(file.as_raw_handle()),
            GetCurrentProcess(),
            &mut ro_probe,
            ACCESS,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
    }
    .map_err(io::Error::from)?;
    // SAFETY : poignee valide obtenue ci-dessus, fermee automatiquement au `Drop`.
    let ro_probe = unsafe { OwnedHandle::from_raw_handle(ro_probe.0) };

    // SAFETY : `ro_probe` est une poignee valide en lecture seule ; `ReOpenFile` ouvre un nouveau
    // `FILE_OBJECT` independant avec les memes droits strictement en lecture seule (C14), sans chemin.
    let reopened =
        unsafe { ReOpenFile(HANDLE(ro_probe.as_raw_handle()), ACCESS, share, flags) }.map_err(io::Error::from)?;
    // SAFETY : poignee valide ouverte ci-dessus, confiee aussitot a `File` qui la fermera au `Drop`.
    Ok(unsafe { File::from_raw_handle(reopened.0) })
}

/// Duplique une poignee de fichier **deja preparee** (typiquement issue de [`reopen_read_only`]) dans
/// `process` en **lecture seule** et sans heritage, sans aucun `ReOpenFile` synchrone (C14).
pub(crate) fn duplicate_existing_read_only(file: &File, process: &OwnedHandle) -> io::Result<u64> {
    ensure_disk_file(file)?;
    const ACCESS: u32 = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
    let mut duplicate = HANDLE::default();
    // SAFETY : `file` et `process` (droit `PROCESS_DUP_HANDLE`, accorde par `CreateProcessW`) sont
    // valides ; `duplicate` est une sortie locale, sans heritage.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(file.as_raw_handle()),
            HANDLE(process.as_raw_handle()),
            &mut duplicate,
            ACCESS,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
    }
    .map_err(io::Error::from)?;
    Ok(duplicate.0 as usize as u64)
}

/// Ouvre un `FILE_OBJECT` independant (sans chemin, via [`reopen_read_only`]) en **lecture seule** et le
/// duplique dans `process` sans heritage ; renvoie sa valeur dans ce processus (C14).
///
/// Un `FILE_OBJECT` independant garantit a chaque fils son propre `CurrentByteOffset` noyau : un fils lisant
/// par `ReadFile` + `OVERLAPPED` sur poignee synchrone ne deplace jamais le curseur d'un autre fils lisant par
/// `Read` / `Seek`.
pub(crate) fn duplicate_read_only(file: &File, process: &OwnedHandle) -> io::Result<u64> {
    let independent = reopen_read_only(file)?;
    duplicate_existing_read_only(&independent, process)
}

/// Duplique une poignée de tube OS (`FILE_TYPE_PIPE`) dans `process` en mode duplex lecture/écriture
/// sans héritage, pour le canal de paquets v1 (`--packet-ipc`, CF2d.3-4).
///
/// Refuse tout objet qui n'est pas un tube OS (`FILE_TYPE_PIPE`) afin de préserver l'invariant C14
/// (`duplicate_read_only` reste l'unique voie pour les fichiers disque, strictement en lecture seule).
pub(crate) fn duplicate_pipe_duplex(pipe: &DuplexPipeEnd, process: &OwnedHandle) -> io::Result<u64> {
    duplicate_raw_pipe_duplex(pipe.raw_handle(), process)
}

fn duplicate_raw_pipe_duplex(handle: HANDLE, process: &OwnedHandle) -> io::Result<u64> {
    // SAFETY : `GetFileType` n'a pas d'effet de bord.
    if unsafe { GetFileType(handle) } != FILE_TYPE_PIPE {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut duplicate = HANDLE::default();
    // SAFETY : `handle` est un tube OS valide et `process` dispose de `PROCESS_DUP_HANDLE`.
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle,
            HANDLE(process.as_raw_handle()),
            &mut duplicate,
            FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
    }
    .map_err(io::Error::from)?;
    Ok(duplicate.0 as usize as u64)
}

/// Plus grande valeur de poignée acceptée d'un fils : une poignée Windows tient sur 32 bits, 0 et
/// 0xFFFF_FFFF (`INVALID_HANDLE_VALUE` tronquée) n'en sont pas (même borne que `utsushi-ipc`).
const MAX_CHILD_HANDLE: u64 = 0xFFFF_FFFE;

/// Duplique dans ce processus la poignée `value` du **fils** (`process`), sans héritage et avec **exactement**
/// l'accès `access` : jamais `DUPLICATE_SAME_ACCESS`, parce que la valeur vient du fils (compromettable) et
/// qu'elle ne doit pas décider des droits obtenus. Windows refuse un accès que la poignée source n'a pas.
///
/// On passe par la poignée de processus que le principal a reçue à la création, pas par un PID : un PID
/// peut être réutilisé par un autre processus.
pub(crate) fn import_handle(process: &OwnedHandle, value: u64, access: u32) -> io::Result<OwnedHandle> {
    if value == 0 || value > MAX_CHILD_HANDLE {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let mut duplicate = HANDLE::default();
    // SAFETY : la poignée du processus (droit `PROCESS_DUP_HANDLE`, accordé par `CreateProcessW`) est valide ;
    // `value` est une valeur du fils : Windows refuse une valeur qui n'est pas une de ses poignées, sans effet
    // dans le fils ; `duplicate` est une sortie locale, confiée aussitôt à un `OwnedHandle`.
    unsafe {
        DuplicateHandle(
            HANDLE(process.as_raw_handle()),
            HANDLE(value as usize as *mut c_void),
            GetCurrentProcess(),
            &mut duplicate,
            access,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
    }
    .map_err(io::Error::from)?;
    // SAFETY : `DuplicateHandle` vient de réussir : la poignée est valide et n'appartient qu'à nous.
    Ok(unsafe { OwnedHandle::from_raw_handle(duplicate.0) })
}

/// Arrête le processus (sans effet s'il est déjà arrêté) et attend sa fin, au plus `wait_ms` (`0` = sans attente).
pub(crate) fn terminate(process: &OwnedHandle, wait_ms: u32) {
    let handle = HANDLE(process.as_raw_handle());
    // SAFETY : poignée de processus valide avec le droit de terminer (créée par nous). Une erreur
    // (processus déjà arrêté) est sans conséquence.
    unsafe {
        let _ = TerminateProcess(handle, 1);
        if wait_ms > 0 {
            WaitForSingleObject(handle, wait_ms);
        }
    }
}

/// Attend la signalisation réelle de la poignée de processus (fin OS effective), au plus `wait_ms`.
pub(crate) fn wait_exited(process: &OwnedHandle, wait_ms: u32) -> bool {
    let handle = HANDLE(process.as_raw_handle());
    // SAFETY : poignée de processus valide que nous possédons (droit `SYNCHRONIZE` inclus).
    unsafe { WaitForSingleObject(handle, wait_ms) == WAIT_OBJECT_0 }
}

/// Code de sortie si le processus s'arrête dans les `wait_ms` ms, sinon `None`.
pub(crate) fn exit_code(process: &OwnedHandle, wait_ms: u32) -> Option<u32> {
    let handle = HANDLE(process.as_raw_handle());
    // SAFETY : poignée de processus valide ; `code` est une sortie locale.
    unsafe {
        if WaitForSingleObject(handle, wait_ms) != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0;
        GetExitCodeProcess(handle, &mut code).ok()?;
        Some(code)
    }
}

/// Nombre de poignées NT actuellement ouvertes dans `process`.
pub(crate) fn handle_count(process: &OwnedHandle) -> io::Result<u32> {
    let mut count = 0u32;
    // SAFETY : poignée de processus valide que nous possédons ; `count` est une sortie locale.
    unsafe { GetProcessHandleCount(HANDLE(process.as_raw_handle()), &mut count) }.map_err(io::Error::from)?;
    Ok(count)
}

/// Un tube anonyme dont les deux extrémités sont héritables à la création ; le principal rend privée
/// l'extrémité qu'il garde.
struct Pipe {
    read: End,
    write: End,
}

enum Side {
    Read,
    Write,
}

/// Une extrémité de tube, fermée à la destruction.
struct End(OwnedHandle);

impl End {
    fn as_handle(&self) -> HANDLE {
        HANDLE(self.0.as_raw_handle())
    }

    fn into_owned(self) -> OwnedHandle {
        self.0
    }
}

impl Pipe {
    fn new() -> io::Result<Pipe> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            bInheritHandle: true.into(),
            ..Default::default()
        };
        let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
        // SAFETY : sorties locales ; `attributes` vit pendant l'appel.
        unsafe { CreatePipe(&mut read, &mut write, Some(&attributes), PIPE_BYTES) }.map_err(io::Error::from)?;
        // SAFETY : les deux poignées viennent d'être créées et sont confiées une fois chacune.
        let (read, write) = unsafe { (OwnedHandle::from_raw_handle(read.0), OwnedHandle::from_raw_handle(write.0)) };
        Ok(Pipe { read: End(read), write: End(write) })
    }

    /// L'extrémité gardée par le principal ne doit pas être héritée.
    fn keep_private(&self, side: Side) -> io::Result<()> {
        let end = match side {
            Side::Read => &self.read,
            Side::Write => &self.write,
        };
        // SAFETY : poignée valide que nous possédons.
        unsafe { SetHandleInformation(end.as_handle(), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
            .map_err(io::Error::from)
    }
}

/// Liste d'attributs de création, alignée et libérée à la destruction.
struct AttributeList {
    /// `u64` pour l'alignement : Windows range des pointeurs dans ce tampon.
    storage: Vec<u64>,
}

impl AttributeList {
    fn new(count: u32) -> io::Result<AttributeList> {
        let mut size = 0usize;
        // SAFETY : premier appel de dimensionnement, sans liste : l'échec « tampon trop petit » est attendu.
        let _ = unsafe { InitializeProcThreadAttributeList(None, count, None, &mut size) };
        let mut storage = vec![0u64; size.div_ceil(8)];
        let list = LPPROC_THREAD_ATTRIBUTE_LIST(storage.as_mut_ptr().cast());
        // SAFETY : `storage` fait au moins `size` octets, alignés sur 8.
        unsafe { InitializeProcThreadAttributeList(Some(list), count, None, &mut size) }.map_err(io::Error::from)?;
        Ok(AttributeList { storage })
    }

    fn raw(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        LPPROC_THREAD_ATTRIBUTE_LIST(self.storage.as_mut_ptr().cast())
    }

    /// # Safety
    /// `value` doit pointer vers `size` octets valides qui vivent jusqu'après `CreateProcessW`.
    unsafe fn set(&mut self, attribute: u32, value: *const c_void, size: usize) -> io::Result<()> {
        // SAFETY : la liste est initialisée ; `value` et `size` sont garantis par l'appelant.
        unsafe { UpdateProcThreadAttribute(self.raw(), 0, attribute as usize, Some(value), size, None, None) }
            .map_err(io::Error::from)
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY : la liste a été initialisée par `new` et n'est plus utilisée.
        unsafe { DeleteProcThreadAttributeList(self.raw()) };
    }
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

fn wide_string(text: &str) -> Vec<u16> {
    wide(OsStr::new(text))
}

/// Ligne de commande : l'exécutable puis les arguments, protégés selon les règles de `CommandLineToArgvW`.
pub(crate) fn command_line(exe: &Path, args: &[String]) -> String {
    let mut line = quote_arg(&exe.to_string_lossy());
    for arg in args {
        line.push(' ');
        line.push_str(&quote_arg(arg));
    }
    line
}

/// Entoure d'apostrophes doubles si besoin ; les barres obliques inverses avant une apostrophe double
/// (ou avant la fermeture) sont doublées.
pub(crate) fn quote_arg(arg: &str) -> String {
    let plain = !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\x0b', '"']);
    if plain {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(ch);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_arguments_are_left_alone() {
        assert_eq!(quote_arg("--mode"), "--mode");
        assert_eq!(quote_arg("C:\\dir\\fichier"), "C:\\dir\\fichier");
    }

    #[test]
    fn spaces_quotes_and_trailing_backslashes_are_protected() {
        assert_eq!(quote_arg(""), "\"\"");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(quote_arg("C:\\mon dossier\\"), "\"C:\\mon dossier\\\\\"");
    }

    #[test]
    fn command_line_starts_with_the_quoted_executable() {
        let line = command_line(Path::new("C:\\Program Files\\utsushi\\fils.exe"), &["--mode".into(), "a b".into()]);
        assert_eq!(line, "\"C:\\Program Files\\utsushi\\fils.exe\" --mode \"a b\"");
    }

    #[test]
    fn mitigation_flags_follow_the_policies() {
        assert_eq!(mitigation_flags(Policies::STRICT), (1 << 40) | (1 << 52));
        let relaxed = Policies { no_remote_images: false, ..Policies::STRICT };
        assert_eq!(mitigation_flags(relaxed), 1 << 40);
    }

    #[test]
    fn a_relative_executable_is_refused() {
        let job = Job::new().expect("job");
        let spec = ChildSpec {
            exe: "fils.exe".into(),
            args: vec![],
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::Unconfined,
        };
        let error = launch(&job, &spec).expect_err("chemin relatif");
        assert_eq!(error, SpawnError::InvalidExecutable);
    }

    #[test]
    fn cd8_distinguishes_attributes_vs_create_process_failure_and_never_launches_unconfined() {
        let job_control = Job::new().expect("job temoin");
        let comspec = std::path::PathBuf::from(std::env::var_os("ComSpec").expect("ComSpec"));
        let marker = std::env::temp_dir().join(format!("ZZ-TEST-cd8-unit-{}.txt", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        let cmd_args = vec!["/C".into(), "break".into(), ">".into(), marker.to_string_lossy().into_owned()];

        // Temoin non confine : l'executable valide demarre et cree reellement le marqueur.
        let unconfined_spec = ChildSpec {
            exe: comspec.clone(),
            args: cmd_args.clone(),
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::Unconfined,
        };
        let launched = launch(&job_control, &unconfined_spec).expect("temoin non confine");
        assert_eq!(exit_code(&launched.process, 5_000), Some(0));
        assert!(marker.exists(), "CD8 temoin : le marqueur doit exister en non confine");
        std::fs::remove_file(&marker).expect("nettoyage marqueur");

        // Job dedie pour prouver qu'aucun processus n'est cree en cas d'echec.
        let job = Job::new().expect("job confine");
        let confined_spec = ChildSpec {
            exe: comspec,
            args: cmd_args,
            work_dir: None,
            policies: Policies::STRICT,
            confinement: Confinement::AppContainer(AppContainerProfile::ANALYZE),
        };

        // 1) Echec a la preparation des attributs (Reserved != 0 rejete par UpdateProcThreadAttribute).
        let err =
            with_confinement_fault(ConfinementFault::InvalidSecurityCapabilities, || launch(&job, &confined_spec))
                .expect_err("CD8 : doit echouer a la preparation des attributs");
        assert!(
            matches!(err, SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: Some(_) }),
            "CD8 : LaunchStage::Attributes attendu, recu {err:?}"
        );
        assert_eq!(job.total_processes().expect("job count"), 0, "CD8 : aucun processus cree (Attributes)");
        assert!(!marker.exists(), "CD8 : aucun processus non confine ne doit avoir ete lance");

        // 2) Echec dans CreateProcessW lui-meme (SID non-AppContainer accepte par UpdateProcThreadAttribute mais rejete par CreateProcessW).
        let err_sid = with_confinement_fault(ConfinementFault::InvalidAppContainerSid, || launch(&job, &confined_spec))
            .expect_err("CD8 : doit echouer dans CreateProcessW");
        assert!(
            matches!(err_sid, SpawnError::LaunchFailed { stage: LaunchStage::CreateProcess, code: Some(_) }),
            "CD8 : LaunchStage::CreateProcess attendu, recu {err_sid:?}"
        );
        assert_eq!(job.total_processes().expect("job count"), 0, "CD8 : aucun processus cree (CreateProcess)");
        assert!(!marker.exists(), "CD8 : aucun processus non confine ne doit avoir ete lance (SID invalide)");
    }

    #[test]
    fn cd11_create_process_access_denied_after_dacl_allowed_is_not_folder_unreadable() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        let denied = ERROR_ACCESS_DENIED.0 as i32;
        let err = classify_create_process_error(Some(DaclVerdict::Allowed), Some(denied));
        assert_eq!(err, SpawnError::LaunchFailed { stage: LaunchStage::CreateProcess, code: Some(denied) });
        assert_ne!(err, SpawnError::ExecutableUnreadableByAppContainer);
    }

    #[test]
    fn cf2d3_4_duplicate_pipe_duplex_rejects_disk_file() {
        let path = std::env::temp_dir().join(format!("ZZ-TEST-duplex-reject-{}.bin", std::process::id()));
        std::fs::write(&path, b"test").expect("write temp");
        let file = File::open(&path).expect("open temp");
        let mut self_proc = HANDLE::default();
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut self_proc,
                0,
                false,
                windows::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
            .expect("dup self");
        }
        let proc_owned = unsafe { OwnedHandle::from_raw_handle(self_proc.0) };
        let err = duplicate_raw_pipe_duplex(HANDLE(file.as_raw_handle()), &proc_owned)
            .expect_err("un fichier disque doit être refusé par duplicate_pipe_duplex (C14)");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        drop(file);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn duplicate_read_only_gives_independent_file_objects() {
        use std::io::{Read, Seek};
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
        use windows::Win32::System::IO::OVERLAPPED;

        struct RemoveOnDrop(std::path::PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let path = std::env::temp_dir().join(format!("ZZ-TEST-file-object-offset-{}.bin", std::process::id()));
        let _cleanup = RemoveOnDrop(path.clone());
        let data: Vec<u8> = (0..(128 * 1024usize)).map(|i| ((i / 4096) ^ (i & 0xff)) as u8).collect();
        std::fs::write(&path, &data).expect("ecriture fichier test");

        let file = File::open(&path).expect("ouverture fichier test");
        let mut self_proc = HANDLE::default();
        // SAFETY : duplication de la pseudo-poignee du processus courant pour tester duplicate_read_only.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut self_proc,
                0,
                false,
                windows::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
            .expect("dup self");
        }
        // SAFETY : poignee valide obtenue ci-dessus.
        let proc_owned = unsafe { OwnedHandle::from_raw_handle(self_proc.0) };

        let h1 = duplicate_read_only(&file, &proc_owned).expect("premier duplicate_read_only");
        let h2 = duplicate_read_only(&file, &proc_owned).expect("second duplicate_read_only");
        // SAFETY : poignees valides dupliquees dans ce processus.
        let f1 = unsafe { File::from_raw_handle(h1 as usize as *mut c_void) };
        let mut f2 = unsafe { File::from_raw_handle(h2 as usize as *mut c_void) };

        // f2 lit 16 octets au debut -> position attendue = 16.
        let mut head = [0u8; 16];
        f2.read_exact(&mut head).expect("lecture initiale f2");
        assert_eq!(head, data[0..16]);
        assert_eq!(f2.stream_position().expect("pos f2 initiale"), 16);

        // f1 lit a un offset lointain via ReadFile + OVERLAPPED (comme handle_stream.rs).
        let mut far_buf = [0u8; 4096];
        let mut done = 0u32;
        let mut overlapped = OVERLAPPED::default();
        overlapped.Anonymous.Anonymous.Offset = 98_304;
        // SAFETY : poignee valide et tampons vivants pendant l'appel synchrone.
        unsafe {
            ReadFile(HANDLE(f1.as_raw_handle()), Some(&mut far_buf), Some(&mut done), Some(&mut overlapped))
                .expect("ReadFile OVERLAPPED sur f1");
        }
        assert_eq!(done as usize, far_buf.len());
        assert_eq!(far_buf.as_slice(), &data[98_304..(98_304 + 4096)]);

        // La position de f2 doit etre inchangee (FILE_OBJECT independant).
        assert_eq!(
            f2.stream_position().expect("pos f2 apres lecture lointaine f1"),
            16,
            "CurrentByteOffset partage entre les deux poignees"
        );
        let mut next = [0u8; 16];
        f2.read_exact(&mut next).expect("lecture suivante f2");
        assert_eq!(next, data[16..32]);

        // Garantie C14 : la poignee dupliquee reste strictement en lecture seule.
        let mut written = 0u32;
        // SAFETY : tentative d'ecriture sur une poignee RO.
        let write_res = unsafe { WriteFile(HANDLE(f1.as_raw_handle()), Some(b"X"), Some(&mut written), None) };
        let err = write_res.expect_err("ecriture doit etre refusee (C14)");
        assert_eq!(err.code(), ERROR_ACCESS_DENIED.to_hresult());
    }

    #[test]
    fn duplicate_read_only_fails_when_reopen_is_denied() {
        use std::os::windows::fs::OpenOptionsExt;

        struct RemoveOnDrop(std::path::PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        // Un fichier ouvert en mode exclusif (share_mode = 0) fait echouer ReOpenFile
        // (ERROR_SHARING_VIOLATION), meme si DuplicateHandle aurait reussi.
        let path = std::env::temp_dir().join(format!("ZZ-TEST-reopen-denied-{}.bin", std::process::id()));
        let _cleanup = RemoveOnDrop(path.clone());
        std::fs::write(&path, b"contenu fictif").expect("ecriture fichier test");
        let file = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).expect("ouverture exclusive");

        let mut self_proc = HANDLE::default();
        // SAFETY : duplication de la pseudo-poignee du processus courant.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut self_proc,
                0,
                false,
                windows::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
            .expect("dup self");
        }
        // SAFETY : poignee valide obtenue ci-dessus.
        let proc_owned = unsafe { OwnedHandle::from_raw_handle(self_proc.0) };

        let err = duplicate_read_only(&file, &proc_owned)
            .expect_err("ReOpenFile doit echouer sur un fichier ouvert sans partage");
        assert_eq!(
            err.raw_os_error(),
            Some(windows::Win32::Foundation::ERROR_SHARING_VIOLATION.to_hresult().0),
            "ERROR_SHARING_VIOLATION attendu : {err:?}"
        );
    }

    #[test]
    fn reopen_and_duplicate_read_only_reject_non_disk_handle() {
        let (pipe_reader, _pipe_writer) = std::io::pipe().expect("creation tube anonyme");
        let pipe_as_file = File::from(OwnedHandle::from(pipe_reader));

        let mut self_proc = HANDLE::default();
        // SAFETY : duplication de la pseudo-poignee du processus courant pour tester duplicate_*_read_only.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetCurrentProcess(),
                GetCurrentProcess(),
                &mut self_proc,
                0,
                false,
                windows::Win32::Foundation::DUPLICATE_SAME_ACCESS,
            )
            .expect("dup self");
        }
        // SAFETY : poignee valide obtenue ci-dessus.
        let proc_owned = unsafe { OwnedHandle::from_raw_handle(self_proc.0) };

        let err = reopen_read_only(&pipe_as_file).expect_err("reopen_read_only doit refuser un tube");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "InvalidInput attendu : {err:?}");

        let err =
            duplicate_read_only(&pipe_as_file, &proc_owned).expect_err("duplicate_read_only doit refuser un tube");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "InvalidInput attendu : {err:?}");

        let err = duplicate_existing_read_only(&pipe_as_file, &proc_owned)
            .expect_err("duplicate_existing_read_only doit refuser un tube");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "InvalidInput attendu : {err:?}");
    }

    #[test]
    fn reopen_read_only_random_access_keeps_ro_independent_offset_and_rejects_pipe() {
        use std::io::{Read, Seek};
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        use windows::Win32::Storage::FileSystem::WriteFile;

        struct RemoveOnDrop(std::path::PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let path = std::env::temp_dir().join(format!("ZZ-TEST-reopen-random-access-{}.bin", std::process::id()));
        let _cleanup = RemoveOnDrop(path.clone());
        let data: Vec<u8> = (0..(64 * 1024usize)).map(|i| ((i / 1024) ^ (i & 0xff)) as u8).collect();
        std::fs::write(&path, &data).expect("ecriture fichier test");

        let mut normal = File::open(&path).expect("ouverture fichier test");
        let mut head = [0u8; 16];
        normal.read_exact(&mut head).expect("lecture initiale normal");
        assert_eq!(head, data[0..16]);

        let mut random = reopen_read_only_random_access(&normal).expect("reopen_read_only_random_access ok");
        let mut far = [0u8; 32];
        random.seek(io::SeekFrom::Start(40_000)).expect("seek random ok");
        random.read_exact(&mut far).expect("read random ok");
        assert_eq!(far.as_slice(), &data[40_000..40_032]);

        // La poignee normale reste exactement a la position 16 (FILE_OBJECT independant).
        assert_eq!(normal.stream_position().expect("pos normal"), 16);
        let mut next = [0u8; 16];
        normal.read_exact(&mut next).expect("lecture suivante normal");
        assert_eq!(next, data[16..32]);

        // Lecture seule stricte (C14) : l'ecriture est refusee.
        let mut written = 0u32;
        // SAFETY : tentative d'ecriture sur une poignee RO.
        let write_res = unsafe { WriteFile(HANDLE(random.as_raw_handle()), Some(b"X"), Some(&mut written), None) };
        let err = write_res.expect_err("ecriture doit etre refusee (C14)");
        assert_eq!(err.code(), ERROR_ACCESS_DENIED.to_hresult());

        // Refuse un tube.
        let (pipe_reader, _pipe_writer) = std::io::pipe().expect("creation tube anonyme");
        let pipe_as_file = File::from(OwnedHandle::from(pipe_reader));
        let err = reopen_read_only_random_access(&pipe_as_file)
            .expect_err("reopen_read_only_random_access doit refuser un tube");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn reopen_read_only_random_access_refused_falls_back_cleanly_to_standard_reopen() {
        struct RemoveOnDrop(std::path::PathBuf);
        impl Drop for RemoveOnDrop {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let path = std::env::temp_dir().join(format!("ZZ-TEST-reopen-fallback-{}.bin", std::process::id()));
        let _cleanup = RemoveOnDrop(path.clone());
        std::fs::write(&path, b"donnees de repli").expect("ecriture fichier test");
        let normal = File::open(&path).expect("ouverture fichier test");

        // Simule un refus de ReOpenFile(FILE_FLAG_RANDOM_ACCESS) -> repli sur reopen_read_only standard.
        let fallback = reopen_read_only_random_access_or(&normal, |_| Err(io::Error::from(io::ErrorKind::Unsupported)))
            .expect("repli vers poignee normale");
        let mut buf = Vec::new();
        let mut fallback = fallback;
        std::io::Read::read_to_end(&mut fallback, &mut buf).expect("lecture repli ok");
        assert_eq!(buf.as_slice(), b"donnees de repli");
    }
}
