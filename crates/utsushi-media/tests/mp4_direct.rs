//! Tests TDD de l'issue #165 : MP4 suit le meme mecanisme que AVI (F.6a) :
//! `IMFSourceReader` demultiplexe seul (sortie compressee native, aucun decodeur charge par le lecteur), le decodage
//! passe par `MftDecoder` (H.264 depuis `System32\msmpeg2vdec.dll`, HEVC depuis l'extension Store verifiee).
#![cfg(windows)]

mod commun;

use std::fs::{self, File};
use std::os::windows::io::IntoRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use commun::{default_luid, video};
use utsushi_ipc::{Codec, ErrorCode};
use utsushi_media::Runtime;
use utsushi_media::gpu::Gpu;
use utsushi_media::handle_stream::OwnedFile;
use utsushi_media::mft::{ALLOWED_H264_MFT, enumerate_mft_descriptors};
use utsushi_media::source::{Next, Source};
use utsushi_media::synth::{Spec, VideoCodec};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, HANDLE};
use windows::Win32::Media::MediaFoundation::{
    MFMediaType_Video, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MFTRegisterLocal,
    MFTUnregisterLocal, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
use windows::core::{BOOL, GUID, IUnknown, implement, w};

#[implement(IClassFactory)]
struct FakePriorityH264Factory {
    activations: Arc<AtomicUsize>,
}

impl IClassFactory_Impl for FakePriorityH264Factory_Impl {
    fn CreateInstance(
        &self,
        _punkouter: windows::core::Ref<'_, IUnknown>,
        _riid: *const GUID,
        ppvobject: *mut *mut std::ffi::c_void,
    ) -> windows::core::Result<()> {
        self.activations.fetch_add(1, Ordering::SeqCst);
        if !ppvobject.is_null() {
            // SAFETY : pointeur de sortie COM valide fourni par l'appelant.
            unsafe { *ppvobject = std::ptr::null_mut() };
        }
        Err(CLASS_E_CLASSNOTAVAILABLE.into())
    }

    fn LockServer(&self, _flock: BOOL) -> windows::core::Result<()> {
        Ok(())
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

fn open_source(path: &Path, gpu: &Gpu, start_us: i64) -> (Result<Source, utsushi_media::error::Fail>, Arc<OwnedFile>) {
    let file = File::open(path).expect("ouverture du fichier de test");
    let owned = OwnedFile::new(HANDLE(file.into_raw_handle()));
    (Source::open(&owned, gpu, start_us), owned)
}

fn read_frames(source: &mut Source, gpu: &Gpu, max: usize) -> usize {
    let mut frames = 0;
    for _ in 0..max {
        match source.read_next(gpu).expect("read_next") {
            Next::Frame(_) => frames += 1,
            Next::Gap => {}
            Next::EndOfStream => break,
        }
    }
    frames
}

fn temp_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}.mp4", std::process::id()))
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn mp4_given_local_priority_fake_h264_mft_when_opening_and_seeking_then_never_activated_and_playback_succeeds() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let path = video(Spec::new(VideoCodec::H264, 320, 240, 30, 60));

    let activations = Arc::new(AtomicUsize::new(0));
    let before = enumerate_mft_descriptors(Codec::H264).expect("MFTEnumEx avant");
    let factory: IClassFactory = FakePriorityH264Factory { activations: Arc::clone(&activations) }.into();
    let input = [MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 }];
    let output = [MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 }];
    // SAFETY : enregistrement MFT local au processus uniquement (aucune ecriture registre), retire dans Drop.
    unsafe {
        MFTRegisterLocal(
            &factory,
            &MFT_CATEGORY_VIDEO_DECODER,
            w!("ZZ-TEST Fake Priority H264 Decoder"),
            MFT_ENUM_FLAG_SYNCMFT.0 as u32,
            Some(&input),
            Some(&output),
        )
        .expect("MFTRegisterLocal");
    }
    let _guard = LocalMftGuard(factory);

    // Preuve de l'hypothese : la fabrique locale est bien en position 0 de MFTEnumEx, devant les MFT existantes.
    let after = enumerate_mft_descriptors(Codec::H264).expect("MFTEnumEx apres");
    assert_eq!(after.len(), before.len() + 1, "MFTRegisterLocal doit ajouter exactement un candidat");
    assert!(after[0].identity.clsid.is_none(), "la MFT locale factice doit etre en position 0 : {:?}", after[0]);
    assert_eq!(&after[1..], before.as_slice());

    let (source, owned) = open_source(&path, &gpu, 0);
    let mut source = source.expect("Source::open MP4");
    assert!(
        source.info().decoder.contains(ALLOWED_H264_MFT),
        "le decodeur MP4 doit etre {ALLOWED_H264_MFT} : {}",
        source.info().decoder
    );
    assert!(read_frames(&mut source, &gpu, 10) >= 5, "la lecture MP4 doit reussir malgre la MFT locale");
    source.seek_in_place(&gpu, 500_000).expect("seek_in_place MP4");
    assert!(read_frames(&mut source, &gpu, 10) >= 3, "la lecture doit reprendre apres le seek");
    assert_eq!(activations.load(Ordering::SeqCst), 0, "la MFT locale prioritaire ne doit jamais etre activee");
    drop(source);
    drop(owned);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn mp4_given_hevc_when_opened_then_appx_direct_path_or_typed_refusal() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let path = video(Spec::new(VideoCodec::Hevc, 320, 240, 30, 60));
    let (source, owned) = open_source(&path, &gpu, 0);
    match source {
        Ok(mut source) => {
            assert!(
                source.info().decoder.contains("HEVC"),
                "le decodeur HEVC doit etre l'extension Store verifiee : {}",
                source.info().decoder
            );
            assert!(read_frames(&mut source, &gpu, 10) >= 5, "la lecture HEVC doit produire des images");
            source.seek_in_place(&gpu, 500_000).expect("seek_in_place HEVC");
            assert!(read_frames(&mut source, &gpu, 10) >= 3, "la lecture HEVC doit reprendre apres le seek");
        }
        Err(err) => assert_eq!(err.code, ErrorCode::SystemExtensionMissing, "refus type attendu : {err}"),
    }
    drop(owned);
}

#[test]
#[ignore = "GPU requis : test local (scripts/verify.ps1), le runner de la CI n'en a pas"]
fn mp4_given_truncated_or_corrupt_file_when_opened_then_corrupt_media_before_nv12() {
    let _rt = Runtime::start().expect("MF runtime");
    let gpu = Gpu::new(default_luid()).expect("GPU D3D11");
    let full = fs::read(video(Spec::new(VideoCodec::H264, 320, 240, 30, 60))).expect("lecture mp4");
    for (name, bytes) in
        [("tronque-moitie", full[..full.len() / 2].to_vec()), ("tronque-en-tete", full[..40.min(full.len())].to_vec())]
    {
        let path = temp_path(&format!("ZZ-TEST-mp4-{name}"));
        fs::write(&path, &bytes).expect("ecriture du fichier de test");
        let (source, owned) = open_source(&path, &gpu, 0);
        let err = match source {
            Ok(_) => panic!("{name} : un MP4 tronque ou corrompu ne doit pas s'ouvrir"),
            Err(err) => err,
        };
        drop(owned);
        let _ = fs::remove_file(&path);
        assert_eq!(err.code, ErrorCode::CorruptMedia, "{name} : CorruptMedia attendu : {err}");
        assert!(!err.at.contains("nv12"), "{name} : l'echec doit preceder toute negociation NV12 : {err}");
    }
}
