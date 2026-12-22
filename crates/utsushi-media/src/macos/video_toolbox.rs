//! Le décodeur du système (VideoToolbox), matériel seulement : aucune image n'est décodée ni copiée par le processeur.

use std::ffi::c_void;
use std::io;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime,
    CMVideoFormatDescriptionCreateFromH264ParameterSets, CMVideoFormatDescriptionCreateFromHEVCParameterSets,
    CMVideoFormatDescriptionGetDimensions, kCMBlockBufferAssureMemoryNowFlag, kCMTimeInvalid,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBuffer, CVPixelBufferGetIOSurface, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferPixelFormatTypeKey,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord, VTDecompressionSession,
    kVTCouldNotFindVideoDecoderErr as NO_DECODER, kVTInvalidSessionErr as INVALID_SESSION,
    kVTVideoDecoderBadDataErr as BAD_DATA, kVTVideoDecoderMalfunctionErr as MALFUNCTION,
    kVTVideoDecoderNotAvailableNowErr as NOT_AVAILABLE,
    kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
    kVTVideoDecoderUnsupportedDataFormatErr as UNSUPPORTED,
};
use utsushi_ipc::{Codec, ErrorCode};
use utsushi_process::child_side::ImageSender;
use utsushi_process::surface_format;

use super::parameters::Parameters;
use super::player::{Decoder, Undecoded};

pub(super) struct VideoToolbox {
    images: ImageSender,
    session: Option<Session>,
}

impl VideoToolbox {
    pub(super) fn new(images: ImageSender) -> VideoToolbox {
        VideoToolbox { images, session: None }
    }
}

impl Decoder for VideoToolbox {
    type Image = CFRetained<CVPixelBuffer>;

    fn configure(&mut self, parameters: &Parameters, full_range: bool, restart: bool) -> Result<(u32, u32), ErrorCode> {
        // Le système refuse ensemble des SPS de dimensions différentes : seul le plus récent compte alors.
        let description = describe(parameters).or_else(|_| describe(&parameters.with_latest_sps_only()))?;
        // SAFETY : description vidéo valide.
        let size = unsafe { CMVideoFormatDescriptionGetDimensions(&description) };
        let size = u32::try_from(size.width).ok().zip(u32::try_from(size.height).ok());
        let size = size.ok_or(ErrorCode::CorruptMedia)?;
        match &mut self.session {
            Some(session) if !restart && session.accepts(&description) => session.description = description,
            _ => {
                // L'ancienne session rend ses ressources avant que la nouvelle ne prenne les siennes.
                self.session = None;
                self.session = Some(Session::create(description, parameters, full_range)?);
            }
        }
        Ok(size)
    }

    fn decode(&mut self, data: &[u8], pts_us: i64) -> Result<Option<Self::Image>, Undecoded> {
        let decoded = self.session.as_ref().ok_or(Undecoded::Session)?.decode(data, pts_us);
        if matches!(decoded, Err(Undecoded::Session)) {
            self.session = None;
        }
        decoded
    }

    fn share(&self, image: &Self::Image, fence_val: u64) -> io::Result<()> {
        let surface = CVPixelBufferGetIOSurface(Some(image)).ok_or(io::ErrorKind::InvalidData)?;
        self.images.send(&surface, fence_val)
    }
}

/// Ce que le rappel du décodeur a rendu pour le dernier paquet.
type Output = Mutex<Result<Option<CFRetained<CVPixelBuffer>>, i32>>;

struct Session {
    session: CFRetained<VTDecompressionSession>,
    description: CFRetained<CMFormatDescription>,
    /// Adresse connue du rappel : elle vit autant que la session.
    output: Rc<Output>,
}

impl Session {
    fn create(
        description: CFRetained<CMFormatDescription>,
        parameters: &Parameters,
        full_range: bool,
    ) -> Result<Session, ErrorCode> {
        let (format, _) = surface_format(parameters.format, full_range).ok_or(ErrorCode::UnsupportedFormat)?;
        let format = CFNumber::new_i64(i64::from(format));
        let no_properties = dictionary(&[]);
        // SAFETY : clés constantes de VideoToolbox et de CoreVideo.
        let (hardware, pixel_format, surface) = unsafe {
            (
                kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder,
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            )
        };
        let specification = dictionary(&[(hardware, CFBoolean::new(true).as_ref())]);
        let attributes = dictionary(&[(pixel_format, format.as_ref()), (surface, no_properties.as_ref())]);
        let output: Rc<Output> = Rc::new(Mutex::new(Ok(None)));
        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(on_decoded),
            decompressionOutputRefCon: Rc::as_ptr(&output).cast_mut().cast(),
        };
        let mut session = ptr::null_mut();
        // SAFETY : arguments valides ; `output` vit autant que la session, invalidée avant lui (`Drop`).
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &description,
                Some(&specification),
                Some(&attributes),
                &callback,
                NonNull::from(&mut session),
            )
        };
        match (status, NonNull::new(session)) {
            // SAFETY : session créée ci-dessus, dont la référence nous revient.
            (0, Some(session)) => {
                Ok(Session { session: unsafe { CFRetained::from_raw(session) }, description, output })
            }
            _ => Err(creation_error(status)),
        }
    }

    fn accepts(&self, description: &CMFormatDescription) -> bool {
        // SAFETY : session et description valides.
        unsafe { self.session.can_accept_format_description(description) }
    }

    fn decode(&self, data: &[u8], pts_us: i64) -> Result<Option<CFRetained<CVPixelBuffer>>, Undecoded> {
        let sample = sample(&self.description, data, pts_us)?;
        // SAFETY : session et échantillon valides. Sans drapeau, l'appel ne rend la main qu'après le rappel.
        let status = unsafe {
            let status = self.session.decode_frame(&sample, VTDecodeFrameFlags(0), ptr::null_mut(), ptr::null_mut());
            self.session.wait_for_asynchronous_frames();
            status
        };
        let output = std::mem::replace(&mut *self.output.lock().unwrap_or_else(PoisonError::into_inner), Ok(None));
        if status != 0 {
            return Err(decoding_error(status));
        }
        output.map_err(decoding_error)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY : session valide ; plus aucun rappel après l'invalidation.
        unsafe { self.session.invalidate() };
    }
}

/// Rappel de VideoToolbox : garde l'image, ou la cause de son absence.
unsafe extern "C-unwind" fn on_decoded(
    output: *mut c_void,
    _frame: *mut c_void,
    status: i32,
    _info: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: CMTime,
    _duration: CMTime,
) {
    // SAFETY : `output` appartient à `Session`, vivant jusqu'à l'invalidation de la session.
    let output = unsafe { &*output.cast_const().cast::<Output>() };
    let mut output = output.lock().unwrap_or_else(PoisonError::into_inner);
    *output = if status == 0 {
        // SAFETY : image valide pendant le rappel ; la référence prise ici la garde ensuite.
        Ok(NonNull::new(image).map(|image| unsafe { CFRetained::retain(image) }))
    } else {
        Err(status)
    };
}

fn creation_error(status: i32) -> ErrorCode {
    match status {
        BAD_DATA => ErrorCode::CorruptMedia,
        MALFUNCTION | NOT_AVAILABLE => ErrorCode::DecoderFailed,
        // Aucun décodeur matériel pour ce profil : pas de repli logiciel.
        _ => ErrorCode::UnsupportedProfile,
    }
}

fn decoding_error(status: i32) -> Undecoded {
    match status {
        // Le matériel s'arrête parfois sur des données abîmées ; le système peut aussi le reprendre.
        INVALID_SESSION | MALFUNCTION | NOT_AVAILABLE => Undecoded::Session,
        NO_DECODER | UNSUPPORTED => Undecoded::Stream(ErrorCode::UnsupportedProfile),
        // Données fausses, image de référence absente...
        _ => Undecoded::Image,
    }
}

pub(super) fn dictionary(pairs: &[(&CFString, &CFType)]) -> CFRetained<CFDictionary> {
    let (keys, values): (Vec<&CFString>, Vec<&CFType>) = pairs.iter().copied().unzip();
    let dictionary = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);
    // SAFETY : même objet, dont on oublie seulement le type des clés et des valeurs.
    unsafe { CFRetained::cast_unchecked(dictionary) }
}

/// Description du format d'après les jeux de paramètres, que le système copie et vérifie.
fn describe(parameters: &Parameters) -> Result<CFRetained<CMFormatDescription>, ErrorCode> {
    let mut pointers: Vec<NonNull<u8>> = parameters.sets.iter().map(|set| NonNull::from(&set[..]).cast()).collect();
    let mut sizes: Vec<usize> = parameters.sets.iter().map(Vec::len).collect();
    let (count, length_size) = (sizes.len(), parameters.length_size as i32);
    let mut description = ptr::null();
    let out = NonNull::from(&mut description);
    let (pointers, sizes) = (NonNull::from(&mut pointers[..]).cast(), NonNull::from(&mut sizes[..]).cast());
    // SAFETY : tableaux de `count` éléments, valides pendant l'appel, qui ne fait que les lire.
    let status = unsafe {
        if parameters.codec == Codec::H264 {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(None, count, pointers, sizes, length_size, out)
        } else {
            CMVideoFormatDescriptionCreateFromHEVCParameterSets(None, count, pointers, sizes, length_size, None, out)
        }
    };
    let description = NonNull::new(description.cast_mut()).filter(|_| status == 0).ok_or(ErrorCode::CorruptMedia)?;
    // SAFETY : description créée ci-dessus, dont la référence nous revient.
    Ok(unsafe { CFRetained::from_raw(description) })
}

/// Un paquet sous la forme attendue par VideoToolbox : `data` est copié.
fn sample(
    description: &CMFormatDescription,
    data: &[u8],
    pts_us: i64,
) -> Result<CFRetained<CMSampleBuffer>, Undecoded> {
    const REFUSED: Undecoded = Undecoded::Stream(ErrorCode::Internal);
    let bytes = NonNull::from(data).cast::<c_void>();
    let mut block = ptr::null_mut();
    // SAFETY : bloc alloué par CoreMedia à la taille de `data`, puis rempli ; sa référence nous revient.
    let block = unsafe {
        let status = CMBlockBuffer::create_with_memory_block(
            None,
            ptr::null_mut(),
            data.len(),
            None,
            ptr::null(),
            0,
            data.len(),
            kCMBlockBufferAssureMemoryNowFlag,
            NonNull::from(&mut block),
        );
        let block = NonNull::new(block).filter(|_| status == 0).ok_or(REFUSED)?;
        let block = CFRetained::from_raw(block);
        if CMBlockBuffer::replace_data_bytes(bytes, &block, 0, data.len()) != 0 {
            return Err(REFUSED);
        }
        block
    };
    let mut sample = ptr::null_mut();
    let size = data.len();
    // SAFETY : bloc et description valides ; un échantillon, avec un temps et une taille. Sa référence nous revient.
    unsafe {
        let timing = CMSampleTimingInfo {
            duration: kCMTimeInvalid,
            presentationTimeStamp: CMTime::new(pts_us, 1_000_000),
            decodeTimeStamp: kCMTimeInvalid,
        };
        let out = NonNull::from(&mut sample);
        let status = CMSampleBuffer::create_ready(None, Some(&block), Some(description), 1, 1, &timing, 1, &size, out);
        let sample = NonNull::new(sample).filter(|_| status == 0).ok_or(REFUSED)?;
        Ok(CFRetained::from_raw(sample))
    }
}
