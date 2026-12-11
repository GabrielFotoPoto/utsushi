//! De ce qui s'est passé vers ce que l'utilisateur lit (C8 à C13) : une seule table, sans chemin ni valeur brute.
//!
//! Les erreurs des fils (`Failure`), du rendu (`RenderError`) et du système de fichiers (`io::Error`) deviennent un
//! [`ErrorKind`] stable ; les textes sont dans `utsushi-ui`. Le détail technique reste dans `Debug` et n'est jamais
//! affiché ni journalisé avec un chemin (C29).

use std::io;

use utsushi_ipc::{Codec, ErrorCode, ProbeInfo};
use utsushi_process::{Failure, SendError};
use utsushi_render::RenderError;
use utsushi_ui::ErrorKind;

pub fn kind_of_code(code: ErrorCode) -> ErrorKind {
    match code {
        ErrorCode::OpenFailed => ErrorKind::OpenFailed,
        ErrorCode::UnsupportedFormat => ErrorKind::Unsupported,
        ErrorCode::CorruptMedia => ErrorKind::Corrupt,
        ErrorCode::GpuMismatch | ErrorCode::GpuSharingUnsupported => ErrorKind::GpuUnsuitable,
        ErrorCode::LimitExceeded => ErrorKind::LimitExceeded,
        ErrorCode::Internal => ErrorKind::Internal,
    }
}

/// Pourquoi un fils s'est arrêté (C8, C10, C13, C15).
pub fn kind_of_failure(failure: &Failure) -> ErrorKind {
    match failure {
        Failure::Ipc(_) => ErrorKind::DecoderFault,
        Failure::Reported(code) => kind_of_code(*code),
        Failure::Exited(_) | Failure::Lost | Failure::Overloaded => ErrorKind::DecoderStopped,
        Failure::HandshakeTimeout | Failure::ProbeTimeout | Failure::NoFrame => ErrorKind::Timeout,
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

/// Ouverture du fichier par le principal (C11) : introuvable, refusé, ou autre cause.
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

/// Le principal revalide la sonde avant d'en rien afficher (C19) et refuse ce que le lot ne lit pas (C11).
pub fn check_probe(info: &ProbeInfo) -> Result<(), ErrorKind> {
    if info.tracks == 0 || info.width == 0 || info.height == 0 || info.codec != Codec::H264 {
        return Err(ErrorKind::Unsupported);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use utsushi_ipc::IpcError;

    fn probe(codec: Codec, width: u32, height: u32, tracks: u8) -> ProbeInfo {
        ProbeInfo { duration_ms: 10_000, width, height, codec, tracks }
    }

    #[test]
    fn given_every_failure_when_mapped_then_each_cause_has_the_right_kind() {
        use ErrorKind::*;
        let cases = [
            (Failure::Ipc(IpcError::Truncated), DecoderFault),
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
        assert_eq!(kind_of_failure(&Failure::Reported(ErrorCode::CorruptMedia)), ErrorKind::Corrupt);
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
            probe(Codec::Av1, 1920, 1080, 1),
            probe(Codec::Unknown, 1920, 1080, 1),
            probe(Codec::H264, 0, 0, 1),
            probe(Codec::H264, 1920, 1080, 0),
        ] {
            assert_eq!(check_probe(&bad), Err(ErrorKind::Unsupported), "{bad:?}");
        }
    }

    #[test]
    fn given_a_failed_send_when_mapped_then_the_kind_follows_the_cause() {
        assert_eq!(kind_of_send(&SendError::Dead(Failure::Lost)), ErrorKind::DecoderStopped);
        assert_eq!(kind_of_send(&SendError::Handoff(io::Error::other("x"))), ErrorKind::OpenFailed);
        assert_eq!(kind_of_send(&SendError::Refused(IpcError::Truncated)), ErrorKind::Internal);
    }
}
