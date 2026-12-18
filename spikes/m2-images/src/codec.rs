//! Video de test : encodage H.264 par VideoToolbox (encodeur du systeme, aucun codec embarque), petit format de
//! fichier du spike (parametres SPS/PPS puis echantillons AVCC), et session de decodage VideoToolbox materielle qui
//! sort des CVPixelBuffer NV12 adosses a une IOSurface. Le demultiplexage MP4/MOV n'est pas l'objet de M.2 (M.5).

use std::ffi::c_void;
use std::io::{Read, Write};
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMVideoCodecType_H264, CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets, CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
};
use objc2_core_video::{
    kCVPixelBufferBytesPerRowAlignmentKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, CVImageBuffer, CVPixelBuffer, CVPixelBufferCreate,
    CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_video_toolbox::{
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTProfileLevel_H264_Main_AutoLevel,
    kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder, VTCompressionSession, VTDecodeFrameFlags,
    VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord, VTDecompressionSession, VTEncodeInfoFlags,
    VTSessionSetProperty,
};

use crate::pattern;

const MAGIC: &[u8; 6] = b"UM2V1\0";
/// Bornes du lecteur de fichier : le fichier vient du disque, il est valide avant usage.
const MAX_FRAMES: u32 = 100_000;
const MAX_SAMPLE: u32 = 16 << 20;
const MAX_PARAMETER_SET: u16 = 1024;
const MAX_SIDE: u32 = 8192;
/// Plafond cumule des echantillons charges en memoire.
const MAX_TOTAL: usize = 512 << 20;

/// Une video H.264 : parametres et echantillons AVCC (longueurs sur 4 octets), sans reordonnancement.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stream {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
    pub frames: Vec<Vec<u8>>,
}

/// En-tete d'un fichier : ce que le principal en lit (dimensions, cadence, nombre d'images), sans charger les
/// echantillons. Lu par `pread` sur le descripteur meme qui sera transmis au fils (sa position ne change pas).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub frames: u32,
}

impl Header {
    /// Taille maximale de l'en-tete (magie, dimensions, deux jeux de parametres bornes, nombre d'images).
    const MAX_LEN: usize = 6 + 12 + 2 * (2 + MAX_PARAMETER_SET as usize) + 4;

    pub fn read_at_start(file: &std::fs::File) -> Result<Header, String> {
        use std::os::unix::fs::FileExt;
        let mut bytes = vec![0u8; Self::MAX_LEN];
        let mut filled = 0;
        while filled < bytes.len() {
            match file.read_at(&mut bytes[filled..], filled as u64) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) => return Err(format!("en-tete : {e}")),
            }
        }
        bytes.truncate(filled);
        Header::parse(&bytes)
    }

    fn parse(bytes: &[u8]) -> Result<Header, String> {
        let mut input = bytes;
        let mut stream = Stream::read_header(&mut input)?;
        let mut count = [0u8; 4];
        input.read_exact(&mut count).map_err(|e| format!("en-tete : {e}"))?;
        let frames = u32::from_le_bytes(count);
        if frames > MAX_FRAMES {
            return Err("trop d'images".into());
        }
        stream.frames.clear();
        Ok(Header { width: stream.width, height: stream.height, fps: stream.fps, frames })
    }
}

impl Stream {
    pub fn write_to(&self, out: &mut impl Write) -> std::io::Result<()> {
        out.write_all(MAGIC)?;
        for v in [self.width, self.height, self.fps] {
            out.write_all(&v.to_le_bytes())?;
        }
        for set in [&self.sps, &self.pps] {
            out.write_all(&(set.len() as u16).to_le_bytes())?;
            out.write_all(set)?;
        }
        out.write_all(&(self.frames.len() as u32).to_le_bytes())?;
        for f in &self.frames {
            out.write_all(&(f.len() as u32).to_le_bytes())?;
            out.write_all(f)?;
        }
        Ok(())
    }

    /// Lit l'en-tete jusqu'aux jeux de parametres inclus (le nombre d'images suit).
    fn read_header(input: &mut impl Read) -> Result<Stream, String> {
        let mut magic = [0u8; 6];
        input.read_exact(&mut magic).map_err(|e| format!("en-tete : {e}"))?;
        if &magic != MAGIC {
            return Err("format inconnu".into());
        }
        let u32_ = |input: &mut dyn Read| -> Result<u32, String> {
            let mut b = [0u8; 4];
            input.read_exact(&mut b).map_err(|e| format!("lecture : {e}"))?;
            Ok(u32::from_le_bytes(b))
        };
        let (width, height, fps) = (u32_(input)?, u32_(input)?, u32_(input)?);
        if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || fps == 0 || fps > 240 {
            return Err("dimensions ou cadence hors bornes".into());
        }
        let mut sets = Vec::new();
        for _ in 0..2 {
            let mut b = [0u8; 2];
            input.read_exact(&mut b).map_err(|e| format!("lecture : {e}"))?;
            let len = u16::from_le_bytes(b);
            if len == 0 || len > MAX_PARAMETER_SET {
                return Err("parametres H.264 hors bornes".into());
            }
            let mut set = vec![0; len as usize];
            input.read_exact(&mut set).map_err(|e| format!("lecture : {e}"))?;
            sets.push(set);
        }
        let pps = sets.pop().unwrap_or_default();
        let sps = sets.pop().unwrap_or_default();
        Ok(Stream { width, height, fps, sps, pps, frames: Vec::new() })
    }

    pub fn read_from(input: &mut impl Read) -> Result<Stream, String> {
        let mut stream = Stream::read_header(input)?;
        let u32_ = |input: &mut dyn Read| -> Result<u32, String> {
            let mut b = [0u8; 4];
            input.read_exact(&mut b).map_err(|e| format!("lecture : {e}"))?;
            Ok(u32::from_le_bytes(b))
        };
        let count = u32_(input)?;
        if count > MAX_FRAMES {
            return Err("trop d'images".into());
        }
        let mut frames = Vec::with_capacity(count as usize);
        let mut total = 0usize;
        for _ in 0..count {
            let len = u32_(input)?;
            if len == 0 || len > MAX_SAMPLE {
                return Err("echantillon hors bornes".into());
            }
            total += len as usize;
            if total > MAX_TOTAL {
                return Err("fichier trop volumineux".into());
            }
            let mut f = vec![0; len as usize];
            input.read_exact(&mut f).map_err(|e| format!("lecture : {e}"))?;
            frames.push(f);
        }
        stream.frames = frames;
        Ok(stream)
    }
}

fn number(v: i64) -> CFRetained<CFNumber> {
    CFNumber::new_i64(v)
}

fn as_type<T: AsRef<CFType> + ?Sized>(v: &T) -> &CFType {
    v.as_ref()
}

/// Attributs de CVPixelBuffer adosse a une IOSurface : format, et alignement du pas de ligne si demande.
pub fn iosurface_attributes(format: u32, row_alignment: Option<i64>) -> CFRetained<CFDictionary> {
    let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    let format = number(format as i64);
    // SAFETY : cles statiques de CoreVideo, valeurs CF valides.
    let (k_format, k_iosurface, k_align) = unsafe {
        (kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferBytesPerRowAlignmentKey)
    };
    let align = row_alignment.map(number);
    let mut keys = vec![k_format, k_iosurface];
    let mut values = vec![as_type(&*format), as_type(&*empty)];
    if let Some(a) = &align {
        keys.push(k_align);
        values.push(as_type(&**a));
    }
    let dict = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    // SAFETY : un CFDictionary type est un CFDictionary.
    unsafe { CFRetained::cast_unchecked(dict) }
}

fn nv12_iosurface_attributes() -> CFRetained<CFDictionary> {
    iosurface_attributes(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, None)
}

#[derive(Default)]
struct EncodeOut {
    sps: Vec<u8>,
    pps: Vec<u8>,
    frames: Vec<Vec<u8>>,
    error: Option<i32>,
}

unsafe extern "C-unwind" fn on_encoded(
    refcon: *mut c_void,
    _frame: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY : `refcon` est le Mutex<EncodeOut> d'`encode`, vivant jusqu'a `complete_frames`.
    let out = unsafe { &*(refcon as *const Mutex<EncodeOut>) };
    let mut out = out.lock().unwrap();
    if status != 0 || sample.is_null() {
        out.error.get_or_insert(status);
        return;
    }
    // SAFETY : VideoToolbox passe un CMSampleBuffer valide pendant l'appel.
    let sample = unsafe { &*sample };
    if out.sps.is_empty() {
        // SAFETY : description H.264 rendue par l'encodeur ; pointeurs de sortie valides.
        if let Some(desc) = unsafe { sample.format_description() } {
            for (i, slot) in [0usize, 1].into_iter().zip([&mut out.sps as *mut Vec<u8>, &mut out.pps]) {
                let (mut p, mut n, mut header) = (ptr::null::<u8>(), 0usize, 0i32);
                let st = unsafe {
                    CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        &desc,
                        i,
                        &mut p,
                        &mut n,
                        ptr::null_mut(),
                        &mut header,
                    )
                };
                if st == 0 && !p.is_null() {
                    // SAFETY : `p`/`n` designent le jeu de parametres, garde par `desc`.
                    unsafe { *slot = std::slice::from_raw_parts(p, n).to_vec() };
                }
            }
        }
    }
    // SAFETY : tampon de donnees de l'echantillon, copie avant la fin du rappel.
    if let Some(data) = unsafe { sample.data_buffer() } {
        let len = unsafe { data.data_length() };
        let mut bytes = vec![0u8; len];
        let st = unsafe { data.copy_data_bytes(0, len, NonNull::new(bytes.as_mut_ptr().cast()).unwrap()) };
        if st == 0 {
            out.frames.push(bytes);
        } else {
            out.error.get_or_insert(st);
        }
    }
}

/// Encode `count` images du motif en H.264 (encodeur VideoToolbox du systeme).
pub fn encode(width: u32, height: u32, fps: u32, count: u32) -> Result<Stream, String> {
    let out = Box::new(Mutex::new(EncodeOut::default()));
    let mut session: *mut VTCompressionSession = ptr::null_mut();
    // SAFETY : arguments valides ; `out` vit jusqu'a la fin de la fonction, apres `complete_frames`.
    let st = unsafe {
        VTCompressionSession::create(
            None,
            width as i32,
            height as i32,
            kCMVideoCodecType_H264,
            None,
            None,
            None,
            Some(on_encoded),
            &*out as *const Mutex<EncodeOut> as *mut c_void,
            NonNull::from(&mut session),
        )
    };
    if st != 0 || session.is_null() {
        return Err(format!("VTCompressionSessionCreate : {st}"));
    }
    // SAFETY : session creee ci-dessus, prise en charge par CFRetained.
    let session = unsafe { CFRetained::from_raw(NonNull::new(session).unwrap()) };
    let set = |key: &CFString, value: &CFType| {
        // SAFETY : cle et valeur CF valides.
        let st = unsafe { VTSessionSetProperty(&session, key, Some(value)) };
        if st != 0 {
            eprintln!("avertissement : propriete d'encodage refusee ({st})");
        }
    };
    // SAFETY : cles statiques de VideoToolbox.
    unsafe {
        set(kVTCompressionPropertyKey_RealTime, CFBoolean::new(false));
        set(kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(false));
        set(kVTCompressionPropertyKey_MaxKeyFrameInterval, &number(fps as i64 * 2));
        set(kVTCompressionPropertyKey_ProfileLevel, kVTProfileLevel_H264_Main_AutoLevel);
        set(kVTCompressionPropertyKey_AverageBitRate, &number(width as i64 * height as i64 * fps as i64 / 4));
    }
    let attrs = nv12_iosurface_attributes();
    for n in 0..count {
        let buffer = create_pixel_buffer(
            width as usize,
            height as usize,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            &attrs,
        )?;
        write_pattern(&buffer, n)?;
        let pts = unsafe { CMTime::new(n as i64, fps as i32) };
        let duration = unsafe { CMTime::new(1, fps as i32) };
        // SAFETY : session et tampon valides.
        let st = unsafe { session.encode_frame(&buffer, pts, duration, None, ptr::null_mut(), ptr::null_mut()) };
        if st != 0 {
            return Err(format!("VTCompressionSessionEncodeFrame : {st}"));
        }
    }
    // SAFETY : session valide ; `kCMTimeInvalid` termine toutes les images.
    let st = unsafe { session.complete_frames(objc2_core_media::kCMTimeInvalid) };
    unsafe { session.invalidate() };
    if st != 0 {
        return Err(format!("VTCompressionSessionCompleteFrames : {st}"));
    }
    let out = out.into_inner().unwrap();
    if let Some(e) = out.error {
        return Err(format!("encodage : {e}"));
    }
    if out.sps.is_empty() || out.pps.is_empty() || out.frames.len() != count as usize {
        return Err(format!("encodage incomplet : {} images sur {count}", out.frames.len()));
    }
    Ok(Stream { width, height, fps, sps: out.sps, pps: out.pps, frames: out.frames })
}

pub fn create_pixel_buffer(
    width: usize,
    height: usize,
    format: u32,
    attrs: &CFDictionary,
) -> Result<CFRetained<CVPixelBuffer>, String> {
    let mut buffer: *mut CVPixelBuffer = ptr::null_mut();
    // SAFETY : arguments valides, pointeur de sortie valide.
    let st = unsafe { CVPixelBufferCreate(None, width, height, format, Some(attrs), NonNull::from(&mut buffer)) };
    if st != 0 || buffer.is_null() {
        return Err(format!("CVPixelBufferCreate : {st}"));
    }
    // SAFETY : tampon cree ci-dessus.
    Ok(unsafe { CFRetained::from_raw(NonNull::new(buffer).unwrap()) })
}

/// Acces CPU aux deux plans d'un CVPixelBuffer NV12 (verrouille pendant `f`).
pub fn with_planes<R>(
    buffer: &CVPixelBuffer,
    read_only: bool,
    f: impl FnOnce(&mut [u8], usize, &mut [u8], usize) -> R,
) -> Result<R, String> {
    let flags = if read_only { CVPixelBufferLockFlags::ReadOnly } else { CVPixelBufferLockFlags(0) };
    // SAFETY : tampon valide ; deverrouille ci-dessous avec les memes drapeaux.
    let st = unsafe { CVPixelBufferLockBaseAddress(buffer, flags) };
    if st != 0 {
        return Err(format!("CVPixelBufferLockBaseAddress : {st}"));
    }
    let height = objc2_core_video::CVPixelBufferGetHeight(buffer);
    let (l, ls) = (CVPixelBufferGetBaseAddressOfPlane(buffer, 0), CVPixelBufferGetBytesPerRowOfPlane(buffer, 0));
    let (c, cs) = (CVPixelBufferGetBaseAddressOfPlane(buffer, 1), CVPixelBufferGetBytesPerRowOfPlane(buffer, 1));
    let result = if l.is_null() || c.is_null() {
        Err("plans NV12 absents".to_string())
    } else {
        // SAFETY : plans verrouilles, tailles derivees du pas de ligne et de la hauteur de chaque plan.
        let luma = unsafe { std::slice::from_raw_parts_mut(l.cast::<u8>(), ls * height) };
        let chroma = unsafe { std::slice::from_raw_parts_mut(c.cast::<u8>(), cs * height / 2) };
        Ok(f(luma, ls, chroma, cs))
    };
    unsafe { CVPixelBufferUnlockBaseAddress(buffer, flags) };
    result
}

pub fn write_pattern(buffer: &CVPixelBuffer, n: u32) -> Result<(), String> {
    let (w, h) = (objc2_core_video::CVPixelBufferGetWidth(buffer), objc2_core_video::CVPixelBufferGetHeight(buffer));
    with_planes(buffer, false, |luma, ls, chroma, cs| pattern::fill_nv12(w, h, n, luma, ls, chroma, cs))
}

/// Description de format H.264 a partir des parametres du fichier.
pub fn format_description(stream: &Stream) -> Result<CFRetained<CMFormatDescription>, String> {
    let pointers =
        [NonNull::new(stream.sps.as_ptr() as *mut u8).unwrap(), NonNull::new(stream.pps.as_ptr() as *mut u8).unwrap()];
    let sizes = [stream.sps.len(), stream.pps.len()];
    let mut desc: *const CMFormatDescription = ptr::null();
    // SAFETY : tableaux de deux elements valides pendant l'appel ; la description copie les parametres.
    let st = unsafe {
        CMVideoFormatDescriptionCreateFromH264ParameterSets(
            None,
            2,
            NonNull::new(pointers.as_ptr() as *mut NonNull<u8>).unwrap(),
            NonNull::new(sizes.as_ptr() as *mut usize).unwrap(),
            4,
            NonNull::from(&mut desc),
        )
    };
    if st != 0 || desc.is_null() {
        return Err(format!("CMVideoFormatDescriptionCreateFromH264ParameterSets : {st}"));
    }
    // SAFETY : description creee ci-dessus.
    Ok(unsafe { CFRetained::from_raw(NonNull::new(desc as *mut CMFormatDescription).unwrap()) })
}

/// Echantillon CoreMedia (copie des octets AVCC) pour le decodeur.
pub fn sample(desc: &CMFormatDescription, data: &[u8], n: u32, fps: u32) -> Result<CFRetained<CMSampleBuffer>, String> {
    let mut block: *mut CMBlockBuffer = ptr::null_mut();
    // SAFETY : bloc alloue par CoreMedia (memoire nulle, allocateur par defaut), rempli juste apres.
    let st = unsafe {
        CMBlockBuffer::create_with_memory_block(
            None,
            ptr::null_mut(),
            data.len(),
            None,
            ptr::null(),
            0,
            data.len(),
            objc2_core_media::kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        )
    };
    if st != 0 || block.is_null() {
        return Err(format!("CMBlockBufferCreateWithMemoryBlock : {st}"));
    }
    let block = unsafe { CFRetained::from_raw(NonNull::new(block).unwrap()) };
    let st = unsafe {
        CMBlockBuffer::replace_data_bytes(NonNull::new(data.as_ptr() as *mut c_void).unwrap(), &block, 0, data.len())
    };
    if st != 0 {
        return Err(format!("CMBlockBufferReplaceDataBytes : {st}"));
    }
    let timing = CMSampleTimingInfo {
        duration: unsafe { CMTime::new(1, fps as i32) },
        presentationTimeStamp: unsafe { CMTime::new(n as i64, fps as i32) },
        decodeTimeStamp: unsafe { objc2_core_media::kCMTimeInvalid },
    };
    let size = data.len();
    let mut out: *mut CMSampleBuffer = ptr::null_mut();
    // SAFETY : bloc et description valides ; un echantillon, une entree de temps et de taille.
    let st = unsafe {
        CMSampleBuffer::create_ready(None, Some(&block), Some(desc), 1, 1, &timing, 1, &size, NonNull::from(&mut out))
    };
    if st != 0 || out.is_null() {
        return Err(format!("CMSampleBufferCreateReady : {st}"));
    }
    Ok(unsafe { CFRetained::from_raw(NonNull::new(out).unwrap()) })
}

/// Image decodee rendue par le rappel du decodeur.
pub struct Decoded {
    pub number: u32,
    pub buffer: CFRetained<CVPixelBuffer>,
}

type DecodeSink = Mutex<Result<Vec<Decoded>, i32>>;

unsafe extern "C-unwind" fn on_decoded(
    refcon: *mut c_void,
    frame: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    // SAFETY : `refcon` est le DecodeSink du Decoder, vivant tant que la session existe.
    let sink = unsafe { &*(refcon as *const DecodeSink) };
    let mut sink = sink.lock().unwrap();
    let Ok(list) = sink.as_mut() else { return };
    if status != 0 || image.is_null() {
        *sink = Err(if status != 0 { status } else { -1 });
        return;
    }
    // SAFETY : image valide pendant le rappel ; on la retient.
    let buffer = unsafe { CFRetained::retain(NonNull::new(image).unwrap()) };
    list.push(Decoded { number: frame as usize as u32, buffer });
}

/// Session de decodage VideoToolbox, decodeur materiel exige (aucun repli logiciel).
pub struct Decoder {
    session: CFRetained<VTDecompressionSession>,
    desc: CFRetained<CMFormatDescription>,
    sink: Box<DecodeSink>,
    fps: u32,
}

impl Decoder {
    pub fn new(stream: &Stream) -> Result<Decoder, String> {
        let desc = format_description(stream)?;
        // SAFETY : cle statique de VideoToolbox.
        let key = unsafe { kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder };
        let spec = CFDictionary::<CFString, CFType>::from_slices(&[key], &[as_type(CFBoolean::new(true))]);
        let attrs = nv12_iosurface_attributes();
        let sink: Box<DecodeSink> = Box::new(Mutex::new(Ok(Vec::new())));
        let record = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(on_decoded),
            decompressionOutputRefCon: &*sink as *const DecodeSink as *mut c_void,
        };
        let mut session: *mut VTDecompressionSession = ptr::null_mut();
        // SAFETY : arguments valides ; `sink` (boite) vit autant que la session.
        let st = unsafe {
            VTDecompressionSession::create(
                None,
                &desc,
                Some(spec.as_opaque()),
                Some(&attrs),
                &record,
                NonNull::from(&mut session),
            )
        };
        if st != 0 || session.is_null() {
            return Err(format!("VTDecompressionSessionCreate : {st} (decodeur materiel exige)"));
        }
        let session = unsafe { CFRetained::from_raw(NonNull::new(session).unwrap()) };
        Ok(Decoder { session, desc, sink, fps: stream.fps })
    }

    /// Decode un echantillon (synchrone) et rend les images sorties.
    pub fn decode(&mut self, data: &[u8], n: u32) -> Result<Vec<Decoded>, String> {
        let sample = sample(&self.desc, data, n, self.fps)?;
        let mut info = VTDecodeInfoFlags(0);
        // SAFETY : session et echantillon valides ; decodage synchrone (aucun drapeau asynchrone).
        let st =
            unsafe { self.session.decode_frame(&sample, VTDecodeFrameFlags(0), n as usize as *mut c_void, &mut info) };
        if st != 0 {
            return Err(format!("VTDecompressionSessionDecodeFrame : {st}"));
        }
        let st = unsafe { self.session.wait_for_asynchronous_frames() };
        if st != 0 {
            return Err(format!("VTDecompressionSessionWaitForAsynchronousFrames : {st}"));
        }
        let mut sink = self.sink.lock().unwrap();
        match sink.as_mut() {
            Ok(list) => Ok(std::mem::take(list)),
            Err(e) => Err(format!("rappel du decodeur : {e}")),
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY : session valide ; plus aucun rappel apres l'invalidation.
        unsafe { self.session.invalidate() };
    }
}

/// Classe une image decodee par relecture CPU (verification seulement, hors chemin d'affichage).
pub fn classify_buffer(buffer: &CVPixelBuffer) -> Result<pattern::Seen, String> {
    let (w, h) = (objc2_core_video::CVPixelBufferGetWidth(buffer), objc2_core_video::CVPixelBufferGetHeight(buffer));
    with_planes(buffer, true, |luma, ls, chroma, cs| pattern::classify_nv12(w, h, luma, ls, chroma, cs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_a_stream_when_written_and_read_back_then_it_is_identical() {
        let s = Stream {
            width: 64,
            height: 32,
            fps: 30,
            sps: vec![1, 2, 3],
            pps: vec![4],
            frames: vec![vec![9; 10], vec![8; 3]],
        };
        let mut bytes = Vec::new();
        s.write_to(&mut bytes).unwrap();
        assert_eq!(Stream::read_from(&mut bytes.as_slice()).unwrap(), s);
    }

    #[test]
    fn given_a_corrupt_header_when_read_then_it_is_refused() {
        let s = Stream { width: 64, height: 32, fps: 30, sps: vec![1], pps: vec![4], frames: vec![vec![9; 10]] };
        let mut bytes = Vec::new();
        s.write_to(&mut bytes).unwrap();
        let mut huge = bytes.clone();
        huge[6..10].copy_from_slice(&100_000u32.to_le_bytes());
        assert!(Stream::read_from(&mut huge.as_slice()).is_err());
        let mut truncated = bytes.clone();
        truncated.truncate(bytes.len() - 2);
        assert!(Stream::read_from(&mut truncated.as_slice()).is_err());
        assert!(Stream::read_from(&mut &b"XXXX"[..]).is_err());
    }

    #[test]
    fn given_a_stream_when_only_its_header_is_parsed_then_samples_are_not_needed() {
        let s = Stream { width: 64, height: 32, fps: 30, sps: vec![1], pps: vec![4], frames: vec![vec![9; 10]; 3] };
        let mut bytes = Vec::new();
        s.write_to(&mut bytes).unwrap();
        let header_len = 6 + 12 + 3 + 3 + 4;
        assert_eq!(Header::parse(&bytes[..header_len]), Ok(Header { width: 64, height: 32, fps: 30, frames: 3 }));
        assert!(Header::parse(&bytes[..header_len - 1]).is_err());
    }
}
