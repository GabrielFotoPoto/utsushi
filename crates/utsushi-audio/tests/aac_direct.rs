//! Tests TDD de l'issue #168 (T2) : chargement direct du decodeur AAC Microsoft depuis
//! `System32\MSAudDecMFT.dll` sans `MFTEnumEx` ni `ActivateObject`.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use utsushi_audio::mft_aac::{
    ALLOWED_AAC_MFT_DLL, MftAacDecoder, is_allowed_system_aac_dll, is_allowed_system_aac_dll_opt,
};
use utsushi_audio::{AudioDecoderSession, PcmRingReader};
use utsushi_ipc::{ErrorCode, Message, Peer, Role, SeekMode};
use utsushi_process::{
    AppContainerProfile, ChildSpec, Confinement, Event, Policies, Supervisor, Timeouts, ensure_appcontainer_profile,
    profile_ac_dir,
};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_NOINTERFACE, S_OK};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_Float, MFMediaType_Audio, MFSTARTUP_NOSOCKET, MFShutdown,
    MFStartup, MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_REGISTER_TYPE_INFO, MFT_TRANSFORM_CLSID_Attribute, MFTEnumEx, MFTRegisterLocal, MFTUnregisterLocal,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize, IClassFactory, IClassFactory_Vtbl,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, w};

const WAIT: Duration = Duration::from_secs(20);
const RING_CAPACITY_BYTES: u32 = 256 * 1024;
/// AudioSpecificConfig standard AAC-LC 48 kHz stereo (2 octets).
const AAC_LC_48K_STEREO_ASC: [u8; 2] = [0x11, 0x90];

fn handle_measure_lock() -> &'static RwLock<()> {
    static LOCK: OnceLock<RwLock<()>> = OnceLock::new();
    LOCK.get_or_init(|| RwLock::new(()))
}

// Le verrou ne protege aucune donnee partagee (seulement l'exclusion pendant la mesure de
// poignees) : un panic dans un test ne doit donc jamais empoisonner les autres tests.
fn lock_handle_measure_exclusive() -> RwLockWriteGuard<'static, ()> {
    handle_measure_lock().write().unwrap_or_else(PoisonError::into_inner)
}

fn lock_handle_measure_shared() -> RwLockReadGuard<'static, ()> {
    handle_measure_lock().read().unwrap_or_else(PoisonError::into_inner)
}

fn fixture_path(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name);
    assert!(path.is_file(), "fixture audio manquante : {}", path.display());
    path
}

fn current_handle_count() -> u32 {
    let mut count = 0u32;
    // SAFETY : lecture du compteur de poignees du processus courant.
    let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
    assert!(ok.is_ok(), "GetProcessHandleCount a echoue");
    count
}

struct MfTestGuard {
    com_inited: bool,
}

impl MfTestGuard {
    fn start() -> Self {
        // SAFETY : initialisation COM MTA et Media Foundation sans socket pour le test.
        let com_inited = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.expect("MFStartup");
        Self { com_inited }
    }
}

impl Drop for MfTestGuard {
    fn drop(&mut self) {
        // SAFETY : appariement MFShutdown / CoUninitialize.
        unsafe {
            let _ = MFShutdown();
            if self.com_inited {
                CoUninitialize();
            }
        }
    }
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ZZ-TEST-aac-direct-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("creation dossier temporaire");
        Self { path }
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct JunctionGuard {
    path: PathBuf,
}

impl Drop for JunctionGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.path);
    }
}

struct StagedExe {
    path: PathBuf,
}

impl StagedExe {
    fn stage_audio(tag: &str) -> Self {
        let exe_src = PathBuf::from(env!("CARGO_BIN_EXE_utsushi-audio"));
        ensure_appcontainer_profile(&AppContainerProfile::AUDIO).expect("profil AppContainer utsushi.audio");
        let ac_dir = profile_ac_dir(&AppContainerProfile::AUDIO).expect("dossier AC utsushi.audio");
        let dst = ac_dir.join(format!("ZZ-TEST-audio-168-{tag}-{}.exe", std::process::id()));
        fs::copy(&exe_src, &dst).expect("copie utsushi-audio dans dossier AC");
        Self { path: dst }
    }
}

impl Drop for StagedExe {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn supervisor() -> &'static Supervisor {
    static SUP: OnceLock<Supervisor> = OnceLock::new();
    SUP.get_or_init(|| Supervisor::new().expect("creation Supervisor"))
}

// Fabrique COM minimale (`IClassFactory`) en Rust pur pour enregistrer une MFT AAC locale
// prioritaire via `MFTRegisterLocal` sans ajouter de dependance `windows-core`.
#[repr(C)]
struct FakePriorityAacFactory {
    vtbl: &'static IClassFactory_Vtbl,
    ref_count: AtomicU32,
    activations: Arc<AtomicUsize>,
}

static FAKE_FACTORY_VTBL: IClassFactory_Vtbl = IClassFactory_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: fake_query_interface, AddRef: fake_add_ref, Release: fake_release },
    CreateInstance: fake_create_instance,
    LockServer: fake_lock_server,
};

unsafe extern "system" fn fake_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    interface: *mut *mut c_void,
) -> HRESULT {
    if interface.is_null() || iid.is_null() {
        return E_NOINTERFACE;
    }
    // SAFETY : pointeurs valides passes par COM.
    let target = unsafe { *iid };
    if target == IUnknown::IID || target == IClassFactory::IID {
        unsafe {
            fake_add_ref(this);
            *interface = this;
        }
        S_OK
    } else {
        unsafe { *interface = ptr::null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn fake_add_ref(this: *mut c_void) -> u32 {
    // SAFETY : `this` est un pointeur `FakePriorityAacFactory` alloue par `Box::into_raw`.
    let obj = unsafe { &*(this.cast::<FakePriorityAacFactory>()) };
    obj.ref_count.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn fake_release(this: *mut c_void) -> u32 {
    // SAFETY : `this` est un pointeur `FakePriorityAacFactory` alloue par `Box::into_raw`.
    let obj = unsafe { &*(this.cast::<FakePriorityAacFactory>()) };
    let prev = obj.ref_count.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        unsafe {
            drop(Box::from_raw(this.cast::<FakePriorityAacFactory>()));
        }
    }
    prev - 1
}

unsafe extern "system" fn fake_create_instance(
    this: *mut c_void,
    _punkouter: *mut c_void,
    _riid: *const GUID,
    ppvobject: *mut *mut c_void,
) -> HRESULT {
    // SAFETY : `this` est un pointeur `FakePriorityAacFactory` valide.
    let obj = unsafe { &*(this.cast::<FakePriorityAacFactory>()) };
    obj.activations.fetch_add(1, Ordering::SeqCst);
    if !ppvobject.is_null() {
        unsafe { *ppvobject = ptr::null_mut() };
    }
    CLASS_E_CLASSNOTAVAILABLE
}

unsafe extern "system" fn fake_lock_server(_this: *mut c_void, _flock: BOOL) -> HRESULT {
    S_OK
}

impl FakePriorityAacFactory {
    fn new_com(activations: Arc<AtomicUsize>) -> IClassFactory {
        let raw = Box::into_raw(Box::new(Self { vtbl: &FAKE_FACTORY_VTBL, ref_count: AtomicU32::new(1), activations }));
        // SAFETY : layout COM standard (`#[repr(C)]`, vtable en tete, ref_count = 1).
        unsafe { IClassFactory::from_raw(raw.cast()) }
    }
}

struct LocalMftGuard(IClassFactory);

impl Drop for LocalMftGuard {
    fn drop(&mut self) {
        // SAFETY : desenregistre la fabrique locale enregistree pour ce test.
        unsafe {
            let _ = MFTUnregisterLocal(&self.0);
        }
    }
}

/// Enumere les CLSID des decodeurs AAC visibles par `MFTEnumEx` (uniquement en test, pour prouver
/// que la MFT factice enregistree par `MFTRegisterLocal` sort bien en position 0).
fn enumerate_aac_mft_clsids_for_test() -> Vec<Option<GUID>> {
    let input_type = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
    let mut activates: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    // SAFETY : enumeration lecture seule dans le test ; tous les pointeurs sont liberes avant retour.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_DECODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input_type),
            None,
            &mut activates,
            &mut count,
        )
        .expect("MFTEnumEx AAC");
        let mut out = Vec::new();
        if !activates.is_null() && count > 0 {
            let slice = std::slice::from_raw_parts_mut(activates, count as usize);
            for slot in slice.iter_mut() {
                if let Some(act) = slot.take() {
                    out.push(act.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok());
                }
            }
            CoTaskMemFree(Some(activates.cast()));
        }
        out
    }
}

/// GIVEN un flux AAC valide dans `utsushi-audio` (y compris processus confine AppContainer)
/// WHEN ouvert, decode et deplace (seek)
/// THEN le decodage reussit depuis la DLL Microsoft System32 canonique, sans `ActivateObject`
/// et sans fuite de poignee.
#[test]
fn given_valid_aac_when_decoded_and_sought_then_uses_system32_dll_without_handle_leak() {
    let _exclusive = lock_handle_measure_exclusive();
    // 1) Controle direct sur MftAacDecoder : chemin DLL System32 canonique + 0 fuite de poignee.
    // On chauffe COM / Media Foundation / le pool de threads Windows sur plusieurs cycles complets,
    // puis on mesure sur 4 paliers de 16 cycles (64 cycles) : un bruit ponctuel du runtime Windows
    // (ex. +7 poignees en CI) ne croit pas avec les cycles, alors qu'une vraie fuite >= 1 poignee
    // par cycle depasse largement les seuils sur le total (+64 vs 16) et sur les 3 derniers paliers
    // (+48 vs 12).
    {
        const WARMUP_CYCLES: usize = 4;
        const STAGES: usize = 4;
        const CYCLES_PER_STAGE: usize = 16;
        const MAX_TOTAL_NOISE: u32 = 16;
        const MAX_TAIL_NOISE: u32 = 12;

        let run_cycle = || {
            let mut dec = MftAacDecoder::new(48_000, 2, &AAC_LC_48K_STEREO_ASC).expect("cycle MftAacDecoder");
            assert!(
                is_allowed_system_aac_dll(dec.loaded_module_path()),
                "DLL chargee hors System32 autorise : {}",
                dec.loaded_module_path().display()
            );
            dec.reset().expect("reset MftAacDecoder");
            drop(dec);
        };

        for _ in 0..WARMUP_CYCLES {
            run_cycle();
        }

        let baseline = current_handle_count();
        let mut stages = [0u32; STAGES];
        for stage in &mut stages {
            for _ in 0..CYCLES_PER_STAGE {
                run_cycle();
            }
            *stage = current_handle_count();
        }

        let last = stages[STAGES - 1];
        let total_growth = last.saturating_sub(baseline);
        let tail_growth = last.saturating_sub(stages[0]);
        assert!(
            total_growth <= MAX_TOTAL_NOISE && tail_growth <= MAX_TAIL_NOISE,
            "fuite de poignee detectee sur {} cycles MftAacDecoder : baseline={baseline}, paliers={stages:?}, total=+{total_growth} (max {MAX_TOTAL_NOISE}), fin=+{tail_growth} (max {MAX_TAIL_NOISE})",
            STAGES * CYCLES_PER_STAGE
        );
    }

    // 2) Decodage + seek dans le processus fils confine AppContainer `utsushi.audio`.
    let staged = StagedExe::stage_audio("valid");
    let mut reader = PcmRingReader::create(RING_CAPACITY_BYTES).expect("section PCM");
    let spec = ChildSpec {
        exe: staged.path.clone(),
        args: Vec::new(),
        work_dir: None,
        policies: Policies::STRICT,
        confinement: Confinement::AppContainer(AppContainerProfile::AUDIO),
    };
    let (mut child, expected_handle) = supervisor()
        .spawn_with_section(&spec, Peer::Audio, reader.section_handle(), reader.capacity_bytes(), Timeouts::default())
        .expect("spawn_with_section utsushi-audio");
    let token = child.inspect_token().expect("inspect_token");
    assert!(token.is_app_container && token.capability_count == 0, "confinement AppContainer D10 requis");
    assert_eq!(child.next_event(WAIT), Some(Event::Message(Message::Hello { role: Role::Audio })));

    let file = File::open(fixture_path("ZZ-TEST-s2-sine-aac.mp4")).expect("ouverture fixture AAC");
    child.open(&file, 1, 0).expect("open AAC");

    let ring_init = match child.next_event(WAIT) {
        Some(Event::Message(Message::AudioRingInit(init))) => init,
        other => panic!("AudioRingInit attendu en AppContainer, recu : {other:?}"),
    };
    let format = reader.accept_init(&ring_init, expected_handle).expect("validation AudioRingInit");
    assert_eq!(ring_init.decoder, "mft-aac");
    assert!(format.sample_rate() >= 44_100);
    assert_eq!(format.channels(), 2);

    let mut block = Vec::new();
    let mut decoded_blocks = 0usize;
    let mut loud = false;
    while decoded_blocks < 4 {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch: 1, offset_bytes, frames, pts_us })) => {
                let validated = reader.read_validated_block(offset_bytes, frames, pts_us, &mut block).expect("bloc");
                loud |= validated.samples().iter().any(|s| s.abs() > 0.1);
                decoded_blocks += 1;
                child.send(Message::AudioBlockRelease { epoch: 1, offset_bytes, frames }).expect("release");
            }
            Some(Event::Message(Message::Eos { epoch: 1 })) => break,
            other => panic!("message inattendu pendant decodage AppContainer : {other:?}"),
        }
    }
    assert!(decoded_blocks >= 2 && loud, "decodage AAC en AppContainer muet ou vide");

    // Seek en AppContainer.
    child.send(Message::Seek { epoch: 2, mode: SeekMode::Precise, target_us: 200_000 }).expect("Seek AAC");
    let mut after_seek_loud = false;
    for _ in 0..16 {
        match child.next_event(WAIT) {
            Some(Event::Message(Message::AudioBlockReady { epoch: 2, offset_bytes, frames, pts_us })) => {
                let validated =
                    reader.read_validated_block(offset_bytes, frames, pts_us, &mut block).expect("bloc seek");
                after_seek_loud |= validated.samples().iter().any(|s| s.abs() > 0.1);
                child.send(Message::AudioBlockRelease { epoch: 2, offset_bytes, frames }).expect("release seek");
                if after_seek_loud {
                    break;
                }
            }
            Some(Event::Message(Message::AudioBlockReady { epoch: 1, offset_bytes, frames, .. })) => {
                child.send(Message::AudioBlockRelease { epoch: 1, offset_bytes, frames }).expect("release old");
            }
            Some(Event::Message(Message::Eos { .. })) => break,
            other => panic!("message inattendu apres Seek : {other:?}"),
        }
    }
    assert!(after_seek_loud, "decodage AAC apres Seek en AppContainer muet");

    child.stop();
}

/// GIVEN une MFT AAC factice prioritaire enregistree localement (`MFTRegisterLocal`, avec preuve
/// prealable via `MFTEnumEx` qu'elle sort en position 0)
/// WHEN le decodeur AAC est ouvert
/// THEN la MFT factice n'est jamais activee (`activations == 0`).
#[test]
fn given_local_priority_fake_aac_mft_when_opening_and_seeking_then_never_activated() {
    let _shared = lock_handle_measure_shared();
    let _mf = MfTestGuard::start();
    let activations = Arc::new(AtomicUsize::new(0));
    let before = enumerate_aac_mft_clsids_for_test();

    let factory = FakePriorityAacFactory::new_com(Arc::clone(&activations));
    let input = [MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC }];
    let output = [MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_Float }];
    // SAFETY : enregistrement MFT local au processus uniquement (aucune ecriture registre), retire dans Drop.
    unsafe {
        MFTRegisterLocal(
            &factory,
            &MFT_CATEGORY_AUDIO_DECODER,
            w!("ZZ-TEST Fake Priority AAC Decoder"),
            MFT_ENUM_FLAG_SYNCMFT.0 as u32,
            Some(&input),
            Some(&output),
        )
        .expect("MFTRegisterLocal AAC");
    }
    let _guard = LocalMftGuard(factory);

    // Preuve de l'hypothese : la MFT factice est en position 0 de MFTEnumEx, devant les MFT existantes.
    let after = enumerate_aac_mft_clsids_for_test();
    assert_eq!(after.len(), before.len() + 1, "MFTRegisterLocal doit ajouter exactement 1 candidat AAC");
    assert!(after[0].is_none(), "la MFT locale factice doit sortir en position 0 : {:?}", after[0]);
    assert_eq!(&after[1..], before.as_slice());

    // Ouverture directe + session complete sur fixture AAC + seek.
    let dec = MftAacDecoder::new(48_000, 2, &AAC_LC_48K_STEREO_ASC).expect("MftAacDecoder::new");
    assert!(is_allowed_system_aac_dll(dec.loaded_module_path()));
    drop(dec);

    let file = File::open(fixture_path("ZZ-TEST-s2-sine-aac.mp4")).expect("ouverture fixture AAC");
    let mut session = AudioDecoderSession::open(file, 0).expect("AudioDecoderSession::open AAC");
    assert_eq!(session.decoder_name(), "mft-aac");
    let mut pcm = Vec::new();
    let (frames, _) = session.next_block(&mut pcm).expect("next_block").expect("bloc PCM attendu");
    assert!(frames > 0);
    session.seek(100_000).expect("seek AAC");
    let (frames_after, _) = session.next_block(&mut pcm).expect("next_block seek").expect("bloc apres seek");
    assert!(frames_after > 0);

    assert_eq!(activations.load(Ordering::SeqCst), 0, "la MFT AAC locale prioritaire ne doit jamais etre activee");
}

/// GIVEN un chemin DLL hors `System32` (vrais fichiers temporaires nettoyes, variantes de casse,
/// jonction NTFS `mklink /J`) ou `module_path: None`
/// WHEN controle
/// THEN refuse fail-closed avant chargement.
#[test]
fn given_dll_path_outside_system32_or_none_when_checked_then_rejected_fail_closed() {
    let _shared = lock_handle_measure_shared();
    let temp = TempDirGuard::create("dll-path");
    let fake_dir = temp.path.join("System32");
    fs::create_dir_all(&fake_dir).expect("creation faux System32");
    let fake_dll = fake_dir.join(ALLOWED_AAC_MFT_DLL);
    fs::write(&fake_dll, b"ZZ-TEST-not-a-dll").expect("creation fausse DLL");

    // 1) Faux fichier portant exactement le meme nom dans un dossier temporaire.
    assert!(!is_allowed_system_aac_dll(&fake_dll), "fausse DLL dans %TEMP% doit etre refusee");
    assert!(
        !is_allowed_system_aac_dll(&fake_dir.join("msauddecmft.dll")),
        "variante de casse hors System32 doit etre refusee"
    );

    // 2) Jonction NTFS (`mklink /J`) pointant vers le faux System32 temporaire.
    let junction_path = temp.path.join("ZZ-TEST-junction-sys32");
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction_path)
        .arg(&fake_dir)
        .status()
        .expect("execution mklink /J");
    assert!(status.success(), "mklink /J a echoue");
    let _jguard = JunctionGuard { path: junction_path.clone() };
    assert!(
        !is_allowed_system_aac_dll(&junction_path.join(ALLOWED_AAC_MFT_DLL)),
        "DLL derriere une jonction NTFS hors vrai System32 doit etre refusee"
    );

    // 3) Chemin inexistant, chemin relatif (meme pointant vers le vrai System32) et `None` -> refus fail-closed.
    assert!(!is_allowed_system_aac_dll(&temp.path.join("inexistant.dll")), "chemin inexistant doit etre refuse");
    assert!(!is_allowed_system_aac_dll(Path::new(ALLOWED_AAC_MFT_DLL)), "nom relatif seul doit etre refuse");
    assert!(!is_allowed_system_aac_dll(Path::new("msauddecmft.dll")), "nom relatif minuscule doit etre refuse");
    assert!(!is_allowed_system_aac_dll_opt(None), "module_path None doit etre refuse fail-closed");

    // 4) Temoin positif : la vraie DLL dans System32 (casse exacte et variantes de casse).
    let real_sys32 = Path::new(r"C:\Windows\System32").join(ALLOWED_AAC_MFT_DLL);
    assert!(real_sys32.is_file(), "DLL Microsoft AAC attendue presente : {}", real_sys32.display());
    assert!(is_allowed_system_aac_dll(&real_sys32), "vraie DLL System32 doit etre acceptee");
    assert!(
        is_allowed_system_aac_dll(Path::new(r"C:\Windows\System32\msauddecmft.dll")),
        "variante minuscule dans vrai System32 doit etre acceptee"
    );
    assert!(is_allowed_system_aac_dll_opt(Some(&real_sys32)), "Some(vraie DLL System32) doit etre acceptee");

    // 5) Chemin relatif resolvant vers le vrai System32\MSAudDecMFT.dll (ex. ..\..\Windows\System32\MSAudDecMFT.dll) :
    // doit etre refuse explicitement car non absolu (!path.is_absolute()).
    let cwd = std::env::current_dir().expect("current_dir");
    let depth = cwd.components().filter(|c| matches!(c, std::path::Component::Normal(_))).count();
    let mut rel_to_real = PathBuf::new();
    for _ in 0..depth {
        rel_to_real.push("..");
    }
    rel_to_real.push("Windows");
    rel_to_real.push("System32");
    rel_to_real.push(ALLOWED_AAC_MFT_DLL);
    assert!(!rel_to_real.is_absolute(), "le chemin de test doit etre relatif : {}", rel_to_real.display());
    if rel_to_real.is_file() {
        assert!(
            !is_allowed_system_aac_dll(&rel_to_real),
            "un chemin relatif pointant vers le vrai System32 doit etre refuse : {}",
            rel_to_real.display()
        );
        assert!(
            !is_allowed_system_aac_dll_opt(Some(&rel_to_real)),
            "Some(chemin relatif) doit etre refuse : {}",
            rel_to_real.display()
        );
    }
}

/// GIVEN un flux AAC corrompu / tronque
/// WHEN decode
/// THEN erreur propre sans plantage.
#[test]
fn given_corrupt_or_truncated_aac_when_decoded_then_clean_error_without_crash() {
    let _shared = lock_handle_measure_shared();
    // 1) Fichier MP4 AAC tronque (fichier temporaire ZZ-TEST-* nettoye par TempDirGuard).
    let temp = TempDirGuard::create("corrupt");
    let full = fs::read(fixture_path("ZZ-TEST-s2-sine-aac.mp4")).expect("lecture fixture AAC");
    let truncated_path = temp.path.join("ZZ-TEST-truncated-aac.mp4");
    {
        let mut f = File::create(&truncated_path).expect("creation fichier tronque");
        f.write_all(&full[..full.len().min(512)]).expect("ecriture fichier tronque");
    }
    let file = File::open(&truncated_path).expect("ouverture fichier tronque");
    let res = AudioDecoderSession::open(file, 0);
    match res {
        Err(code) => assert!(
            matches!(code, ErrorCode::CorruptMedia | ErrorCode::DecoderFailed | ErrorCode::UnsupportedAudio),
            "code d'erreur inattendu sur MP4 AAC tronque : {code:?}"
        ),
        Ok(mut session) => {
            let mut out = Vec::new();
            let mut saw_err = false;
            for _ in 0..64 {
                match session.next_block(&mut out) {
                    Ok(Some(_)) => {}
                    Ok(None) => break,
                    Err(code) => {
                        assert!(matches!(code, ErrorCode::CorruptMedia | ErrorCode::DecoderFailed));
                        saw_err = true;
                        break;
                    }
                }
            }
            assert!(saw_err || out.is_empty(), "un MP4 AAC tronque a 512 octets ne doit pas decoder normalement");
        }
    }

    // 2) Paquets AAC corrompus soumis directement a MftAacDecoder : aucune panique ni plantage.
    let mut dec = MftAacDecoder::new(48_000, 2, &AAC_LC_48K_STEREO_ASC).expect("MftAacDecoder::new");
    let mut out = Vec::new();
    let garbage = [0xFFu8; 64];
    let mut saw_error = false;
    for _ in 0..8 {
        if let Err(code) = dec.decode_packet(&garbage, &mut out) {
            assert!(matches!(code, ErrorCode::CorruptMedia | ErrorCode::DecoderFailed));
            saw_error = true;
            break;
        }
    }
    let _ = dec.finish(&mut out);
    assert!(saw_error || out.is_empty(), "des octets aleatoires ne doivent pas produire de signal valide sans erreur");
}
