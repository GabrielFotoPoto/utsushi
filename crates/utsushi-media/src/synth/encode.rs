//! Encodage du motif de synthèse en MP4 par l'encodeur de Media Foundation (matériel si disponible).
//! Porté de `spikes/s2-gpu/src/gen.rs`.

use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_VIDEO_ROTATION,
    MF_MT_YUV_MATRIX, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SINK_WRITER_DISABLE_THROTTLING, MF_VERSION,
    MFCreateAttributes, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFMediaType_Video, MFNominalRange_16_235, MFSTARTUP_FULL, MFStartup, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoPrimaries_SMPTE170M,
    MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
};
use windows::core::HSTRING;

use super::pattern::{self, Matrix};
use super::{Spec, VideoCodec};

fn pack(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

/// Écrit la vidéo décrite par `spec` dans `path`. Le fichier est créé (ou remplacé) ; Media Foundation doit
/// être démarré par l'appelant (`utsushi_media::Runtime`).
pub fn generate(path: &Path, spec: &Spec) -> Result<(), String> {
    write(path, spec).map_err(|e| format!("encodage de {spec} : {e}"))
}

fn write(path: &Path, spec: &Spec) -> windows::core::Result<()> {
    let Spec { width, height, fps, frames, matrix, tagged, sar, rotation_degrees, .. } = *spec;
    let bitrate = (width * height / 10 * fps / 10).max(2_000_000);
    // SAFETY : appels COM / Media Foundation ; paramètres et tampons valides le temps de l'appel ; le pointeur
    // de `Lock` ne sert qu'entre `Lock` et `Unlock`, et la copie reste dans la taille du tampon alloué.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 2)?;
        let attributes = attributes.ok_or_else(windows::core::Error::empty)?;
        attributes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attributes.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attributes)?;

        let colour = |ty: &IMFMediaType| -> windows::core::Result<()> {
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            ty.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            ty.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            ty.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(sar.0, sar.1))?;
            ty.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let (matrix_value, primaries) = match matrix {
                Matrix::Bt709 => (MFVideoTransferMatrix_BT709, MFVideoPrimaries_BT709),
                Matrix::Bt601 => (MFVideoTransferMatrix_BT601, MFVideoPrimaries_SMPTE170M),
            };
            if tagged {
                ty.SetUINT32(&MF_MT_YUV_MATRIX, matrix_value.0 as u32)?;
                ty.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries.0 as u32)?;
            }
            ty.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
        };
        let output = MFCreateMediaType()?;
        colour(&output)?;
        let codec = match spec.codec {
            VideoCodec::H264 => MFVideoFormat_H264,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
        };
        output.SetGUID(&MF_MT_SUBTYPE, &codec)?;
        output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        if rotation_degrees != 0 {
            output.SetUINT32(&MF_MT_VIDEO_ROTATION, rotation_degrees)?;
        }
        let stream = writer.AddStream(&output)?;
        let input = MFCreateMediaType()?;
        colour(&input)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        writer.SetInputMediaType(stream, &input, None)?;
        writer.BeginWriting()?;

        let background = pattern::background(width as usize, height as usize, matrix);
        let mut frame = background.clone();
        let duration = 10_000_000 / i64::from(fps);
        for n in 0..frames {
            frame.copy_from_slice(&background);
            pattern::stamp(&mut frame, width as usize, height as usize, n);
            let buffer = MFCreateMemoryBuffer(frame.len() as u32)?;
            let mut destination = std::ptr::null_mut();
            buffer.Lock(&mut destination, None, None)?;
            std::ptr::copy_nonoverlapping(frame.as_ptr(), destination, frame.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(frame.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(i64::from(n) * duration)?;
            sample.SetSampleDuration(duration)?;
            writer.WriteSample(stream, &sample)?;
        }
        writer.Finalize()?;
    }
    Ok(())
}
