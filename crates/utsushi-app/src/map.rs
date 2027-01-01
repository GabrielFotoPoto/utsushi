//! De ce qui s'est passé vers ce que l'utilisateur lit (C8 à C13) : une seule table, sans chemin ni valeur brute.
//!
//! Les erreurs des fils (`Failure`), du rendu (`RenderError`) et du système de fichiers (`io::Error`) deviennent un
//! [`ErrorKind`] stable ; les textes sont dans `utsushi-ui`. Le détail technique reste dans `Debug` et n'est jamais
//! affiché ni journalisé avec un chemin (C29).

#[cfg(any(windows, test))]
use std::io;

use utsushi_ipc::{Codec, Container, ErrorCode, PixelFormat, PoolInit, ProbeInfo, VideoInfo, fits_declared_size};
#[cfg(windows)]
use utsushi_process::SpawnError;
use utsushi_process::{Failure, SendError};
use utsushi_render::RenderError;
use utsushi_ui::ErrorKind;

pub fn kind_of_code(code: ErrorCode) -> ErrorKind {
    kind_of_code_for_codec(code, None)
}

/// Comme [`kind_of_code`], en tenant compte du codec vidéo ouvert : pour MPEG-4 Part 2 (décodage CPU),
/// `UnsupportedProfile` correspond à une variante non prise en charge (QPel, GMC, entrelacé) sans accuser le GPU.
pub fn kind_of_code_for_codec(code: ErrorCode, codec: Option<Codec>) -> ErrorKind {
    match code {
        ErrorCode::OpenFailed => ErrorKind::OpenFailed,
        ErrorCode::UnsupportedFormat => ErrorKind::Unsupported,
        ErrorCode::CorruptMedia => ErrorKind::Corrupt,
        ErrorCode::GpuMismatch | ErrorCode::GpuSharingUnsupported => ErrorKind::GpuUnsuitable,
        ErrorCode::LimitExceeded => ErrorKind::LimitExceeded,
        // Une commande réservée (`Rate`) que le principal ne devrait pas envoyer avant 2.14.
        ErrorCode::Internal | ErrorCode::NotSupported => ErrorKind::Internal,
        ErrorCode::SystemExtensionMissing => ErrorKind::SystemExtensionMissing,
        ErrorCode::UnsupportedProfile if codec == Some(Codec::Mpeg4Part2) => ErrorKind::UnsupportedVideoVariant,
        ErrorCode::UnsupportedProfile => ErrorKind::UnsupportedProfile,
        ErrorCode::DecoderFailed => ErrorKind::DecoderFailed,
        ErrorCode::UnsupportedAudioAc3 => ErrorKind::UnsupportedAudioAc3,
        ErrorCode::UnsupportedAudio => ErrorKind::UnsupportedAudio,
        ErrorCode::UnsupportedBitDepth => ErrorKind::UnsupportedBitDepth,
        ErrorCode::UnsupportedChroma => ErrorKind::UnsupportedChroma,
        // Avis distincts par format de sous-titres : lots d'interface suivants (ST.0 ne fait que transporter le code).
        ErrorCode::UnsupportedSubtitle => ErrorKind::Unsupported,
        ErrorCode::SubtitleTooLarge
        | ErrorCode::SubtitleEventLimit
        | ErrorCode::SubtitleTagLimit
        | ErrorCode::SubtitleElementLimit => ErrorKind::LimitExceeded,
    }
}

/// Pourquoi un fils s'est arrêté (C8, C10, C13, C15).
pub fn kind_of_failure(failure: &Failure) -> ErrorKind {
    kind_of_failure_for_codec(failure, None)
}

/// Comme [`kind_of_failure`], en précisant le codec vidéo en cours de lecture.
pub fn kind_of_failure_for_codec(failure: &Failure, codec: Option<Codec>) -> ErrorKind {
    match failure {
        // Un fils d'une autre version du protocole : composant incompatible (C44), pas des données invalides.
        Failure::IncompatibleHandshake(_) => ErrorKind::Incompatible,
        failure if failure.is_incompatible() => ErrorKind::Incompatible,
        Failure::Ipc(_) => ErrorKind::DecoderFault,
        Failure::Reported(code) => kind_of_code_for_codec(*code, codec),
        Failure::Exited(_) | Failure::Lost | Failure::Overloaded => ErrorKind::DecoderStopped,
        Failure::HandshakeTimeout
        | Failure::ProbeTimeout
        | Failure::NoFrame
        | Failure::SubtitleWindowTimeout
        | Failure::AudioMeasureTimeout => ErrorKind::Timeout,
        Failure::FenceTimeout => ErrorKind::DisplayFault,
    }
}

/// Pourquoi le rendu a refusé ou échoué (C12, C13, C16).
pub fn kind_of_render(error: &RenderError) -> ErrorKind {
    match error {
        RenderError::GpuSharingUnsupported(_) | RenderError::AdapterMismatch { .. } => ErrorKind::GpuUnsuitable,
        RenderError::DeviceLost(_) | RenderError::Gpu(_) => ErrorKind::DisplayFault,
        RenderError::FenceTimeout { .. } => ErrorKind::DisplayFault,
        RenderError::HandleRejected { .. }
        | RenderError::TextureMismatch { .. }
        | RenderError::SlotOutOfPool { .. }
        | RenderError::InvalidAnnouncement(_)
        | RenderError::PoolAlreadyImported => ErrorKind::DecoderFault,
        RenderError::NothingToShow => ErrorKind::Internal,
    }
}

pub fn kind_of_send(error: &SendError) -> ErrorKind {
    match error {
        SendError::Refused(_) => ErrorKind::Internal,
        SendError::Dead(failure) => kind_of_failure(failure),
        SendError::Handoff(_) => ErrorKind::OpenFailed,
    }
}

/// Pourquoi un processus fils n'a pas pu démarrer (D10, CD8, CD11).
#[cfg(windows)]
pub fn kind_of_spawn(error: &SpawnError) -> ErrorKind {
    match error {
        SpawnError::ExecutableUnreadableByAppContainer => ErrorKind::SandboxFolderUnreadable,
        SpawnError::InvalidExecutable
        | SpawnError::ReservedArgument
        | SpawnError::InvalidProfile
        | SpawnError::AppContainerProfileFailed { .. }
        | SpawnError::ExecutableAccessCheckFailed { .. }
        | SpawnError::LaunchFailed { .. }
        | SpawnError::HandshakeFailed => ErrorKind::DecoderStopped,
    }
}

/// Ouverture du fichier par le principal (C11) : introuvable, refusé, ou autre cause.
#[cfg(windows)]
pub fn kind_of_io(error: &io::Error) -> ErrorKind {
    // ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_BAD_NETPATH, ERROR_INVALID_NAME, ERROR_BAD_PATHNAME.
    const MISSING: [i32; 5] = [2, 3, 53, 123, 161];
    // ERROR_ACCESS_DENIED, ERROR_PRIVILEGE_NOT_HELD.
    const DENIED: [i32; 2] = [5, 1314];
    match (error.kind(), error.raw_os_error()) {
        (_, Some(code)) if MISSING.contains(&code) => ErrorKind::Missing,
        (_, Some(code)) if DENIED.contains(&code) => ErrorKind::Denied,
        (io::ErrorKind::NotFound, _) => ErrorKind::Missing,
        (io::ErrorKind::PermissionDenied, _) => ErrorKind::Denied,
        _ => ErrorKind::OpenFailed,
    }
}

/// Le principal revalide la sonde avant d'en rien afficher (C19) et refuse ce que le lot ne lit pas (C11, F.1, F.2d.3).
pub fn check_probe(info: &ProbeInfo) -> Result<(), ErrorKind> {
    // Un fichier sans image (audio seul) est une sonde valide du contrat ; il n'est lu qu'au lot son.
    let Some(video) = &info.video else {
        return Err(ErrorKind::Unsupported);
    };
    if info.tracks.is_empty() {
        return Err(ErrorKind::Unsupported);
    }
    // Seul HEVC Main 10 4:2:0 est pris en charge en 10 bits (lot A) ; H.264 10 bits reste refusé avant tout décodeur.
    if video.pixel_format == PixelFormat::P010 && video.codec != Codec::Hevc {
        return Err(ErrorKind::UnsupportedBitDepth);
    }
    match (info.container, video.codec) {
        // MP4 reste limité à H.264 dans F.2d (MP4 HEVC est dans F.2e, arbitrage Q1 du 2026-12-15).
        (Container::Mp4, Codec::H264) => Ok(()),
        // F.2d.3 : MOV et MKV en H.264 et HEVC sont orchestrés par le moteur via le canal de paquets v1.
        (Container::Mov | Container::Mkv, Codec::H264 | Codec::Hevc) => Ok(()),
        // F.6a : AVI en H.264 via IMFSourceReader confiné (D10, liste blanche MFT).
        // F.6b.4 : AVI en MPEG-4 Part 2 (Xvid/DivX) via canal de paquets v2 + Mpeg4s Decoder MFT confiné.
        (Container::Avi, Codec::H264) => Ok(()),
        // VideoToolbox ne décode pas Xvid et DivX : refus dès la sonde sur macOS.
        (Container::Avi, Codec::Mpeg4Part2) if cfg!(windows) => Ok(()),
        _ => Err(ErrorKind::Unsupported),
    }
}

/// Le principal revalide l'annonce du pool avant de l'importer (#215). La profondeur doit suivre la sonde : sans
/// format (`Unknown`), elle décrit une image sur 8 bits, car le HEVC 10 bits donne toujours `P010`. Une image plus
/// grande que déclarée n'est refusée que là où elle serait rognée : MKV et MOV sous Windows, dont le pool suit le
/// conteneur. Ailleurs il suit le vrai flux, et un fichier mal étiqueté se lit.
pub fn check_pool(pool: &PoolInit, container: Container, video: &VideoInfo) -> Result<(), ErrorKind> {
    let expected = if video.pixel_format == PixelFormat::P010 { PixelFormat::P010 } else { PixelFormat::Nv12 };
    let is_cropped = cfg!(windows) && matches!(container, Container::Mkv | Container::Mov);
    let fits = !is_cropped || fits_declared_size((pool.width, pool.height), (video.width, video.height));
    if pool.pixel_format == expected && fits { Ok(()) } else { Err(ErrorKind::Unsupported) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use utsushi_ipc::{IpcError, Message, Rotation, Title, TrackInfo, TrackKind};

    /// Une sonde à `tracks` pistes ; sans vidéo si `width` est nul.
    fn probe(codec: Codec, width: u32, height: u32, tracks: u8) -> ProbeInfo {
        let video = (width > 0).then_some(VideoInfo {
            width,
            height,
            codec,
            pixel_format: PixelFormat::Unknown,
            sar: None,
            rotation: Rotation::Deg0,
        });
        let track = TrackInfo::basic(TrackKind::Video, None, Title::default());
        ProbeInfo {
            container: Container::Mp4,
            duration_ms: 10_000,
            video,
            tracks: vec![track; usize::from(tracks)],
            chapters: Vec::new(),
        }
    }

    fn pool(pixel_format: PixelFormat) -> PoolInit {
        PoolInit {
            epoch: 1,
            luid: 1,
            width: 64,
            height: 64,
            matrix: utsushi_ipc::ColorMatrix::Bt709,
            full_range: false,
            pixel_format,
            sar: None,
            rotation: Rotation::Deg0,
            handles: vec![1, 2],
            fence: 3,
            decoder: "Test".into(),
        }
    }

    #[test]
    fn given_a_10_bit_probe_when_checked_then_the_bit_depth_error_replaces_the_generic_unsupported_one() {
        for (container, codec) in
            [(Container::Mkv, Codec::H264), (Container::Mp4, Codec::H264), (Container::Mov, Codec::H264)]
        {
            let mut info = probe(codec, 640, 360, 1);
            info.container = container;
            info.video.as_mut().expect("vidéo").pixel_format = PixelFormat::P010;
            assert_eq!(check_probe(&info), Err(ErrorKind::UnsupportedBitDepth), "{container:?}");
        }
        let mut eight_bit = probe(Codec::H264, 640, 360, 1);
        eight_bit.container = Container::Mkv;
        assert_eq!(check_probe(&eight_bit), Ok(()));
    }

    #[test]
    fn given_an_avi_probe_when_checked_then_h264_and_mpeg4_part2_are_accepted_and_unknown_is_unsupported() {
        let mut h264 = probe(Codec::H264, 640, 360, 1);
        h264.container = Container::Avi;
        assert_eq!(check_probe(&h264), Ok(()));

        let mut xvid = probe(Codec::Mpeg4Part2, 640, 360, 1);
        xvid.container = Container::Avi;
        let expected = if cfg!(windows) { Ok(()) } else { Err(ErrorKind::Unsupported) };
        assert_eq!(check_probe(&xvid), expected);

        // DIV3, MP43, MPG4 sont sondes en Codec::Unknown et restent refuses.
        let mut div3 = probe(Codec::Unknown, 640, 360, 1);
        div3.container = Container::Avi;
        assert_eq!(check_probe(&div3), Err(ErrorKind::Unsupported));

        // MPEG-4 Part 2 en dehors d'AVI (ex. MP4/MKV/MOV) reste refuse.
        for other in [Container::Mp4, Container::Mkv, Container::Mov] {
            let mut info = probe(Codec::Mpeg4Part2, 640, 360, 1);
            info.container = other;
            assert_eq!(check_probe(&info), Err(ErrorKind::Unsupported), "{other:?}");
        }

        for codec in [Codec::H264, Codec::Mpeg4Part2] {
            let mut p010 = probe(codec, 640, 360, 1);
            p010.container = Container::Avi;
            p010.video.as_mut().expect("vidéo").pixel_format = PixelFormat::P010;
            assert_eq!(check_probe(&p010), Err(ErrorKind::UnsupportedBitDepth), "{codec:?}");
        }
    }

    #[test]
    fn given_an_hevc_10_bit_mkv_or_mov_probe_when_checked_then_accepted_for_main10_p010() {
        for container in [Container::Mkv, Container::Mov] {
            let mut info = probe(Codec::Hevc, 1916, 1080, 1);
            info.container = container;
            info.video.as_mut().expect("vidéo").pixel_format = PixelFormat::P010;
            assert_eq!(check_probe(&info), Ok(()), "{container:?}");
        }
    }

    #[test]
    fn given_the_video_refusal_codes_when_mapped_then_each_has_its_own_kind() {
        assert_eq!(kind_of_code(ErrorCode::UnsupportedBitDepth), ErrorKind::UnsupportedBitDepth);
        assert_eq!(kind_of_code(ErrorCode::UnsupportedChroma), ErrorKind::UnsupportedChroma);
        assert_eq!(kind_of_failure(&Failure::Reported(ErrorCode::UnsupportedBitDepth)), ErrorKind::UnsupportedBitDepth);
        assert_eq!(
            utsushi_ui::UserError::new(ErrorKind::UnsupportedBitDepth).title(),
            "Vidéo 10 bits non prise en charge"
        );
        // F.6b.4 : QPel/GMC/entrelacé en MPEG-4 Part 2 -> variante vidéo non prise en charge (sans accuser le GPU).
        assert_eq!(
            kind_of_code_for_codec(ErrorCode::UnsupportedProfile, Some(Codec::Mpeg4Part2)),
            ErrorKind::UnsupportedVideoVariant
        );
        assert_eq!(
            kind_of_failure_for_codec(&Failure::Reported(ErrorCode::UnsupportedProfile), Some(Codec::Mpeg4Part2)),
            ErrorKind::UnsupportedVideoVariant
        );
        // Les autres codecs matériels gardent UnsupportedProfile (message GPU).
        for codec in [None, Some(Codec::H264), Some(Codec::Hevc), Some(Codec::Mpeg2)] {
            assert_eq!(
                kind_of_code_for_codec(ErrorCode::UnsupportedProfile, codec),
                ErrorKind::UnsupportedProfile,
                "{codec:?}"
            );
            assert_eq!(
                kind_of_failure_for_codec(&Failure::Reported(ErrorCode::UnsupportedProfile), codec),
                ErrorKind::UnsupportedProfile,
                "{codec:?}"
            );
        }
    }

    #[test]
    fn given_every_failure_when_mapped_then_each_cause_has_the_right_kind() {
        use ErrorKind::*;
        let cases = [
            (Failure::Ipc(IpcError::Truncated), DecoderFault),
            // C44 : un composant d'une autre version du protocole est « incompatible », pas « données invalides ».
            (Failure::Ipc(IpcError::UnsupportedVersion(1)), Incompatible),
            (Failure::Ipc(IpcError::UnsupportedVersion(3)), Incompatible),
            (Failure::Ipc(IpcError::BadMagic), Incompatible),
            (Failure::Exited(1), DecoderStopped),
            (Failure::Lost, DecoderStopped),
            (Failure::Overloaded, DecoderStopped),
            (Failure::HandshakeTimeout, Timeout),
            (Failure::ProbeTimeout, Timeout),
            (Failure::NoFrame, Timeout),
            (Failure::FenceTimeout, DisplayFault),
        ];
        for (failure, kind) in cases {
            assert_eq!(kind_of_failure(&failure), kind, "{failure:?}");
        }
    }

    #[test]
    fn given_every_error_code_of_a_child_when_mapped_then_the_kind_is_distinct_where_the_user_must_act_differently() {
        let kinds: Vec<_> = ErrorCode::ALL.iter().map(|code| kind_of_code(*code)).collect();
        assert_eq!(kind_of_code(ErrorCode::CorruptMedia), ErrorKind::Corrupt);
        assert_eq!(kind_of_code(ErrorCode::UnsupportedFormat), ErrorKind::Unsupported);
        assert_eq!(kind_of_code(ErrorCode::GpuSharingUnsupported), ErrorKind::GpuUnsuitable);
        assert_eq!(kind_of_code(ErrorCode::GpuMismatch), ErrorKind::GpuUnsuitable);
        assert_eq!(kinds.len(), ErrorCode::ALL.len());
        assert_eq!(kind_of_code(ErrorCode::NotSupported), ErrorKind::Internal);
        assert_eq!(kind_of_code(ErrorCode::SystemExtensionMissing), ErrorKind::SystemExtensionMissing);
        assert_eq!(kind_of_code(ErrorCode::UnsupportedProfile), ErrorKind::UnsupportedProfile);
        assert_eq!(kind_of_code(ErrorCode::DecoderFailed), ErrorKind::DecoderFailed);
        assert_eq!(kind_of_code(ErrorCode::UnsupportedAudioAc3), ErrorKind::UnsupportedAudioAc3);
        assert_eq!(kind_of_code(ErrorCode::UnsupportedAudio), ErrorKind::UnsupportedAudio);
        assert_eq!(kind_of_failure(&Failure::Reported(ErrorCode::CorruptMedia)), ErrorKind::Corrupt);
        assert_eq!(kind_of_failure(&Failure::Reported(ErrorCode::UnsupportedAudioAc3)), ErrorKind::UnsupportedAudioAc3);
        assert_eq!(kind_of_failure(&Failure::Reported(ErrorCode::UnsupportedAudio)), ErrorKind::UnsupportedAudio);
    }

    #[test]
    fn given_render_errors_when_mapped_then_the_gpu_that_does_not_fit_is_told_apart_from_a_lying_child() {
        use utsushi_render::SharedObject;
        assert_eq!(kind_of_render(&RenderError::GpuSharingUnsupported("WARP".into())), ErrorKind::GpuUnsuitable);
        assert_eq!(kind_of_render(&RenderError::AdapterMismatch { announced: 1, own: 2 }), ErrorKind::GpuUnsuitable);
        assert_eq!(kind_of_render(&RenderError::DeviceLost("x".into())), ErrorKind::DisplayFault);
        assert_eq!(
            kind_of_render(&RenderError::FenceTimeout { fence_val: 1, waited: Duration::from_secs(2) }),
            ErrorKind::DisplayFault
        );
        assert_eq!(
            kind_of_render(&RenderError::HandleRejected { object: SharedObject::Fence, detail: "x".into() }),
            ErrorKind::DecoderFault
        );
        assert_eq!(kind_of_render(&RenderError::SlotOutOfPool { slot: 9, pool_len: 5 }), ErrorKind::DecoderFault);
    }

    #[cfg(windows)]
    #[test]
    fn given_io_errors_when_mapped_then_missing_denied_and_other_are_told_apart() {
        assert_eq!(kind_of_io(&io::Error::from(io::ErrorKind::NotFound)), ErrorKind::Missing);
        assert_eq!(kind_of_io(&io::Error::from_raw_os_error(2)), ErrorKind::Missing);
        assert_eq!(kind_of_io(&io::Error::from_raw_os_error(3)), ErrorKind::Missing);
        assert_eq!(kind_of_io(&io::Error::from_raw_os_error(123)), ErrorKind::Missing);
        assert_eq!(kind_of_io(&io::Error::from(io::ErrorKind::PermissionDenied)), ErrorKind::Denied);
        assert_eq!(kind_of_io(&io::Error::from_raw_os_error(5)), ErrorKind::Denied);
        // Violation de partage : le fichier est utilisé ailleurs, ni absent ni interdit.
        assert_eq!(kind_of_io(&io::Error::from_raw_os_error(32)), ErrorKind::OpenFailed);
        assert_eq!(kind_of_io(&io::Error::other("x")), ErrorKind::OpenFailed);
    }

    #[test]
    fn given_a_probe_when_checked_then_only_h264_with_a_video_track_is_accepted() {
        assert_eq!(check_probe(&probe(Codec::H264, 1920, 1080, 1)), Ok(()));
        for bad in [
            probe(Codec::Hevc, 1920, 1080, 1),
            probe(Codec::Hevc, 1920, 1080, 1),
            probe(Codec::Av1, 1920, 1080, 1),
            probe(Codec::Vp9, 1920, 1080, 1),
            probe(Codec::Vp8, 1920, 1080, 1),
            probe(Codec::Unknown, 1920, 1080, 1),
            probe(Codec::H264, 0, 0, 1),
            probe(Codec::H264, 1920, 1080, 0),
            ProbeInfo { container: Container::Mkv, ..probe(Codec::Av1, 1920, 1080, 1) },
            ProbeInfo { container: Container::Mkv, ..probe(Codec::Vp9, 1920, 1080, 1) },
            ProbeInfo { container: Container::Mkv, ..probe(Codec::H264, 1920, 1080, 0) },
            ProbeInfo { container: Container::Mov, ..probe(Codec::Av1, 1920, 1080, 1) },
            ProbeInfo { container: Container::Mov, ..probe(Codec::Vp9, 1920, 1080, 1) },
            ProbeInfo { container: Container::Mov, ..probe(Codec::H264, 1920, 1080, 0) },
            ProbeInfo { container: Container::Flac, ..probe(Codec::Unknown, 0, 0, 1) },
        ] {
            assert_eq!(check_probe(&bad), Err(ErrorKind::Unsupported), "{bad:?}");
        }
        // F.2d.3 : MOV et MKV en H.264 et HEVC sont acceptés.
        for ok in [
            ProbeInfo { container: Container::Mov, ..probe(Codec::H264, 1920, 1080, 1) },
            ProbeInfo { container: Container::Mov, ..probe(Codec::Hevc, 1920, 1080, 1) },
            ProbeInfo { container: Container::Mkv, ..probe(Codec::H264, 1920, 1080, 1) },
            ProbeInfo { container: Container::Mkv, ..probe(Codec::Hevc, 1920, 1080, 1) },
        ] {
            assert_eq!(check_probe(&ok), Ok(()), "{ok:?}");
        }
    }

    #[test]
    fn given_an_audio_only_probe_when_checked_then_unsupported_for_now_and_not_an_error_of_the_contract() {
        let audio = ProbeInfo { video: None, ..probe(Codec::Unknown, 0, 0, 1) };
        assert_eq!(Message::Probe(audio.clone()).validate(), Ok(()), "le contrat accepte la sonde sans vidéo");
        assert_eq!(check_probe(&audio), Err(ErrorKind::Unsupported), "le lecteur ne lit pas encore le son seul");
    }

    #[test]
    fn given_valid_multi_cluster_mkv_when_probed_and_checked_then_unsupported_not_limit_exceeded() {
        let mut mkv = vec![
            0x1A, 0x45, 0xDF, 0xA3, 0x8B, // EBML (11 octets)
            0x42, 0x82, 0x88, b'm', b'a', b't', b'r', b'o', b's', b'k', b'a', // DocType = "matroska"
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, // Segment inconnu
        ];
        // 2 500 Clusters (> MAX_EBML_ELEMENTS = 2048), comme un MKV courant.
        for _ in 0..2_500 {
            mkv.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x84, 0xE7, 0x81, 0x00, 0x00]);
        }
        let info = utsushi_analyze::probe(io::Cursor::new(&mkv)).expect("sonde MKV courant");
        let kind = check_probe(&info).unwrap_err();
        assert_eq!(kind, ErrorKind::Unsupported);
        assert_eq!(kind.texts().0, "Format non pris en charge");

        // Cas d'erreur : MKV vraiment hors bornes (> 2048 éléments métadonnées) garde son refus LimitExceeded.
        let mut oob = mkv[..28].to_vec();
        for _ in 0..2_100 {
            oob.extend_from_slice(&[0xEC, 0x80]);
        }
        let err = utsushi_analyze::probe(io::Cursor::new(&oob)).unwrap_err();
        let oob_kind = kind_of_code(err.code());
        assert_eq!(oob_kind, ErrorKind::LimitExceeded);
        assert_eq!(oob_kind.texts().0, "Fichier hors limites");
    }

    fn video(codec: Codec, pixel_format: PixelFormat, width: u32, height: u32) -> VideoInfo {
        VideoInfo { width, height, codec, pixel_format, sar: None, rotation: Rotation::Deg0 }
    }

    /// #215. GIVEN un pool dont la profondeur contredit la sonde WHEN le principal le revalide THEN refus, dans les
    /// deux sens ; un pool sans format reste refusé.
    #[test]
    fn given_a_pool_whose_depth_contradicts_the_probe_when_checked_then_it_is_refused() {
        let eight_bits = video(Codec::Hevc, PixelFormat::Unknown, 64, 64);
        let ten_bits = video(Codec::Hevc, PixelFormat::P010, 64, 64);
        let check = |format, video: &VideoInfo| check_pool(&pool(format), Container::Mkv, video);
        assert_eq!(check(PixelFormat::Nv12, &eight_bits), Ok(()));
        assert_eq!(check(PixelFormat::P010, &ten_bits), Ok(()));
        assert_eq!(check(PixelFormat::P010, &eight_bits), Err(ErrorKind::Unsupported));
        assert_eq!(check(PixelFormat::Nv12, &ten_bits), Err(ErrorKind::Unsupported));
        for probed in [&eight_bits, &ten_bits] {
            assert_eq!(check(PixelFormat::Unknown, probed), Err(ErrorKind::Unsupported));
        }
        assert_eq!(Message::PoolInit(pool(PixelFormat::P010)).validate(), Ok(()), "le contrat porte P010");
    }

    /// #215. GIVEN un pool plus grand que l'image sondée, au-delà de l'alignement d'un décodeur WHEN le principal le
    /// revalide THEN refus pour MKV et MOV sous Windows, où elle serait rognée ; ailleurs le pool suit le vrai flux et
    /// un fichier mal étiqueté se lit. L'alignement et le recadrage d'un fichier valide passent partout.
    #[test]
    fn given_a_pool_larger_than_the_probed_image_when_checked_then_only_decoder_alignment_is_accepted() {
        let check = |container, probed: (u32, u32), pooled: (u32, u32)| {
            let pool = PoolInit { width: pooled.0, height: pooled.1, ..pool(PixelFormat::Nv12) };
            check_pool(&pool, container, &video(Codec::H264, PixelFormat::Unknown, probed.0, probed.1))
        };
        for (probed, pooled) in [
            ((1920, 1080), (1920, 1080)),
            ((1920, 1080), (1920, 1088)),
            ((1916, 1080), (1920, 1088)),
            ((853, 480), (854, 480)),
            ((1920, 1088), (1920, 800)),
            ((1920, 1080), (1440, 1080)),
        ] {
            for container in [Container::Mkv, Container::Mov, Container::Mp4, Container::Avi] {
                assert_eq!(check(container, probed, pooled), Ok(()), "{container:?} {probed:?} puis {pooled:?}");
            }
        }
        for (probed, pooled) in [
            ((320, 180), (640, 360)),
            ((1920, 1080), (1922, 1080)),
            ((1920, 1080), (1920, 1090)),
            ((640, 360), (640, 720)),
            ((640, 360), (u32::MAX, 360)),
        ] {
            let cropped = if cfg!(windows) { Err(ErrorKind::Unsupported) } else { Ok(()) };
            for container in [Container::Mkv, Container::Mov] {
                assert_eq!(check(container, probed, pooled), cropped, "{container:?} {probed:?} puis {pooled:?}");
            }
            for container in [Container::Mp4, Container::Avi] {
                assert_eq!(check(container, probed, pooled), Ok(()), "{container:?} {probed:?} puis {pooled:?}");
            }
        }
    }

    #[test]
    fn given_a_failed_send_when_mapped_then_the_kind_follows_the_cause() {
        assert_eq!(kind_of_send(&SendError::Dead(Failure::Lost)), ErrorKind::DecoderStopped);
        assert_eq!(kind_of_send(&SendError::Handoff(io::Error::other("x"))), ErrorKind::OpenFailed);
        assert_eq!(kind_of_send(&SendError::Refused(IpcError::Truncated)), ErrorKind::Internal);
    }

    /// CF2b-2 (C104 / C29) : les MOV fragmentés, `edts` complexes ou codecs hors H.264/HEVC
    /// produisent `UnsupportedFormat` -> `ErrorKind::Unsupported`, traduit en FR et EN sans chemin.
    #[test]
    fn cf2b_2_given_mov_refuse_when_traduit_c104_then_message_fr_et_en_sans_chemin() {
        use std::io::Cursor;
        use utsushi_analyze::MovDemuxer;
        use utsushi_analyze::corpus_mov::{
            edts_multi_segment_mov, edts_rate_change_mov, fragmented_mov_moof, fragmented_mov_mvex,
            unsupported_codec_mov,
        };
        use utsushi_ui::UserError;

        let po_en = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../utsushi-ui/translations/en/LC_MESSAGES/utsushi-ui.po"),
        )
        .expect("lecture du catalogue EN C104")
        .replace("\r\n", "\n");

        for (label, bytes) in [
            ("ZZ-TEST-frag-moof.mov", fragmented_mov_moof()),
            ("ZZ-TEST-frag-mvex.mov", fragmented_mov_mvex()),
            ("ZZ-TEST-edts-multi.mov", edts_multi_segment_mov()),
            ("ZZ-TEST-edts-rate.mov", edts_rate_change_mov()),
            ("ZZ-TEST-prores.mov", unsupported_codec_mov()),
        ] {
            let err = MovDemuxer::open(Cursor::new(bytes)).err().unwrap_or_else(|| panic!("{label} devait échouer"));
            assert_eq!(err.code(), ErrorCode::UnsupportedFormat, "{label}");
            let kind = kind_of_code(err.code());
            assert_eq!(kind, ErrorKind::Unsupported, "{label}");

            let user_err = UserError::new(kind);
            let title_fr = user_err.title();
            let detail_fr = user_err.detail();
            assert!(!title_fr.is_empty() && !detail_fr.is_empty(), "{label}");
            for text in [title_fr, detail_fr] {
                assert!(!text.contains("ZZ-TEST") && !text.contains('\\') && !text.contains('/'), "{text}");
            }

            // Vérifie la présence d'une traduction EN complète (titre + détail) dans le catalogue C104.
            for (part, fr) in [("titre", title_fr), ("détail", detail_fr)] {
                let expected_msgid = format!("msgid \"{fr}\"\nmsgstr \"");
                let rest = po_en
                    .split(&expected_msgid)
                    .nth(1)
                    .unwrap_or_else(|| panic!("traduction EN ({part}) C104 absente pour {fr}"));
                let en = rest.split('"').next().unwrap_or("");
                assert!(!en.is_empty() && en != fr, "traduction EN ({part}) manquante pour {fr}");
                assert!(!en.contains("ZZ-TEST") && !en.contains('\\') && !en.contains('/'), "{en}");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn given_spawn_errors_when_mapped_then_unreadable_folder_is_distinct_and_never_leaks_user_account() {
        assert_eq!(kind_of_spawn(&SpawnError::ExecutableUnreadableByAppContainer), ErrorKind::SandboxFolderUnreadable);
        assert_eq!(
            kind_of_spawn(&SpawnError::ExecutableAccessCheckFailed { code: Some(1332) }),
            ErrorKind::DecoderStopped
        );
        assert_eq!(kind_of_spawn(&SpawnError::AppContainerProfileFailed { code: Some(5) }), ErrorKind::DecoderStopped);
        use utsushi_process::LaunchStage;
        assert_eq!(
            kind_of_spawn(&SpawnError::LaunchFailed { stage: LaunchStage::CreateProcess, code: Some(2) }),
            ErrorKind::DecoderStopped
        );
        // CD11/CD15 : ERROR_ACCESS_DENIED (5) de CreateProcessW apres DACL Allowed ne doit pas devenir SandboxFolderUnreadable.
        assert_eq!(
            kind_of_spawn(&SpawnError::LaunchFailed { stage: LaunchStage::CreateProcess, code: Some(5) }),
            ErrorKind::DecoderStopped
        );
        assert_eq!(
            kind_of_spawn(&SpawnError::LaunchFailed { stage: LaunchStage::Attributes, code: Some(87) }),
            ErrorKind::DecoderStopped
        );
        let (title, detail) = ErrorKind::SandboxFolderUnreadable.texts();
        let combined = format!("{title} {detail}").to_ascii_lowercase();
        assert!(!combined.contains('\\') && !combined.contains(":/"));
        let username = std::env::var("USERNAME").unwrap_or_default().to_ascii_lowercase();
        if !username.is_empty() {
            assert!(!combined.contains(&username), "CD6 : fuite de variable utilisateur dans le message UI");
        }
    }
}
