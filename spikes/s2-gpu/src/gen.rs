//! Generateur de videos de test : encode le motif synthetique avec l'encodeur
//! Media Foundation (materiel si disponible). Aucune source externe.
use crate::pattern::{self, Matrix};
use crate::{opt, Res};
use windows::core::{GUID, HSTRING};
use windows::Win32::Media::MediaFoundation::*;

fn pack(a: u32, b: u32) -> u64 {
    (u64::from(a) << 32) | u64::from(b)
}

/// `gen <sortie.mp4> [--codec h264|hevc] [--size 1920x1080] [--fps 60] [--frames 600] [--matrix 709|601]`
pub fn run(args: &[String]) -> Res<()> {
    let out = args.first().ok_or("fichier de sortie manquant")?;
    let hevc = opt(args, "--codec").unwrap_or("h264") == "hevc";
    let (w_, h_) = opt(args, "--size").unwrap_or("1920x1080").split_once('x').ok_or("--size LxH")?;
    let (w_, h_): (u32, u32) = (w_.parse()?, h_.parse()?);
    let fps: u32 = opt(args, "--fps").unwrap_or("60").parse()?;
    let frames: u32 = opt(args, "--frames").unwrap_or("600").parse()?;
    let m = if opt(args, "--matrix") == Some("601") { Matrix::Bt601 } else { Matrix::Bt709 };
    let bitrate = (w_ * h_ / 10 * fps / 10).max(2_000_000);

    unsafe {
        // SAFETY (tout le bloc) : appels COM/Media Foundation, parametres et tampons
        // valides le temps de l'appel ; les pointeurs de `Lock` ne servent qu'avant `Unlock`.
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.ok_or("attributs")?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(out.as_str()), None, &attrs)?;

        let colour = |t: &IMFMediaType| -> windows::core::Result<()> {
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w_, h_))?;
            t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let (matrix, prim) = match m {
                Matrix::Bt709 => (MFVideoTransferMatrix_BT709, MFVideoPrimaries_BT709),
                Matrix::Bt601 => (MFVideoTransferMatrix_BT601, MFVideoPrimaries_SMPTE170M),
            };
            t.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, prim.0 as u32)?;
            t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
        };
        let ty = MFCreateMediaType()?;
        colour(&ty)?;
        let codec: GUID = if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        ty.SetGUID(&MF_MT_SUBTYPE, &codec)?;
        ty.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        let stream = writer.AddStream(&ty)?;
        let input = MFCreateMediaType()?;
        colour(&input)?;
        input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        writer.SetInputMediaType(stream, &input, None)?;
        writer.BeginWriting()?;

        let bg = pattern::background(w_ as usize, h_ as usize, m);
        let mut frame = bg.clone();
        let dur = 10_000_000 / i64::from(fps);
        for n in 0..frames {
            frame.copy_from_slice(&bg);
            pattern::stamp(&mut frame, w_ as usize, h_ as usize, n);
            let buf = MFCreateMemoryBuffer(frame.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(frame.as_ptr(), p, frame.len());
            buf.Unlock()?;
            buf.SetCurrentLength(frame.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(i64::from(n) * dur)?;
            s.SetSampleDuration(dur)?;
            writer.WriteSample(stream, &s)?;
        }
        writer.Finalize()?;
        MFShutdown()?;
    }
    println!("{out} : {} {w_}x{h_} {fps} i/s, {frames} images, {m:?}", if hevc { "HEVC" } else { "H.264" });
    Ok(())
}
