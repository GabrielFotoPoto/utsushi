//! Vidéos de synthèse pour les tests : encodées par le système, chaque image porte son numéro.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use objc2_core_foundation::{CFArray, CFBoolean, CFData, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
    kCMSampleAttachmentKey_NotSync, kCMTimeInvalid, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_io_surface::{IOSurfaceLockOptions, IOSurfaceRef};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty, kVTCompressionPropertyKey_AllowFrameReordering,
    kVTCompressionPropertyKey_MaxKeyFrameInterval, kVTCompressionPropertyKey_ProfileLevel,
    kVTCompressionPropertyKey_RealTime, kVTProfileLevel_H264_High_AutoLevel, kVTProfileLevel_HEVC_Main_AutoLevel,
    kVTProfileLevel_HEVC_Main10_AutoLevel,
};
use utsushi_ipc::{Codec, PixelFormat};
use utsushi_process::surface_format;

/// Une vidéo à fabriquer : `count` images, une image clé toutes les `keyframe_every` au plus.
#[derive(Debug, Clone, Copy)]
pub struct Recipe {
    pub codec: Codec,
    pub format: PixelFormat,
    pub width: usize,
    pub height: usize,
    pub count: u32,
    pub keyframe_every: u32,
    /// Autorise les images B : l'ordre du fichier n'est plus celui de l'affichage.
    pub reordered: bool,
}

/// Le flux encodé.
#[derive(Debug, Clone, Default)]
pub struct Clip {
    /// `avcC` ou `hvcC`.
    pub codec_private: Vec<u8>,
    /// Dans l'ordre du fichier.
    pub frames: Vec<Frame>,
}

#[derive(Debug, Clone)]
pub struct Frame {
    /// Unités NAL précédées de leur longueur.
    pub data: Vec<u8>,
    /// Rang d'affichage, écrit dans l'image.
    pub number: u32,
    pub is_key: bool,
}

/// Bandes verticales, claires ou sombres : les bits du numéro, poids fort à gauche.
pub const BANDS: usize = 8;
pub const BRIGHT: u8 = 200;
pub const DARK: u8 = 50;
pub const CHROMA: (u8, u8) = (90, 170);

impl Recipe {
    pub fn encode(&self) -> Clip {
        let is_hevc = self.codec == Codec::Hevc;
        // SAFETY : constantes de VideoToolbox.
        let profile = unsafe {
            match (is_hevc, self.format) {
                (false, _) => kVTProfileLevel_H264_High_AutoLevel,
                (true, PixelFormat::P010) => kVTProfileLevel_HEVC_Main10_AutoLevel,
                (true, _) => kVTProfileLevel_HEVC_Main_AutoLevel,
            }
        };
        let clip = Mutex::new(Clip::default());
        let mut session = ptr::null_mut();
        // SAFETY : arguments valides ; `clip` vit jusqu'à `complete_frames`, après lequel plus rien n'est rappelé.
        let session = unsafe {
            let status = VTCompressionSession::create(
                None,
                self.width as i32,
                self.height as i32,
                if is_hevc { kCMVideoCodecType_HEVC } else { kCMVideoCodecType_H264 },
                None,
                None,
                None,
                Some(on_encoded),
                ptr::from_ref(&clip).cast_mut().cast(),
                NonNull::from(&mut session),
            );
            assert_eq!(status, 0, "encodeur du système");
            CFRetained::from_raw(NonNull::new(session).expect("encodeur"))
        };
        let interval = CFNumber::new_i32(self.keyframe_every as i32);
        // SAFETY : session valide, propriétés et valeurs des types attendus.
        unsafe {
            let set = |key: &CFString, value: &CFType| assert_eq!(VTSessionSetProperty(&session, key, Some(value)), 0);
            set(kVTCompressionPropertyKey_RealTime, CFBoolean::new(false).as_ref());
            set(kVTCompressionPropertyKey_AllowFrameReordering, CFBoolean::new(self.reordered).as_ref());
            set(kVTCompressionPropertyKey_MaxKeyFrameInterval, interval.as_ref());
            set(kVTCompressionPropertyKey_ProfileLevel, profile.as_ref());
        }
        for number in 0..self.count {
            let picture = self.picture(number);
            // SAFETY : session et image valides ; le numéro voyage à la place d'un pointeur, jamais lu comme tel.
            let status = unsafe {
                let pts = CMTime::new(i64::from(number), 25);
                let tag = ptr::without_provenance_mut(number as usize + 1);
                session.encode_frame(&picture, pts, kCMTimeInvalid, None, tag, ptr::null_mut())
            };
            assert_eq!(status, 0, "image {number}");
        }
        // SAFETY : session valide ; attend toutes les images, puis plus aucun rappel.
        unsafe {
            assert_eq!(session.complete_frames(kCMTimeInvalid), 0);
            session.invalidate();
        }
        let clip = clip.into_inner().unwrap();
        assert_eq!(clip.frames.len(), self.count as usize);
        clip
    }

    fn picture(&self, number: u32) -> CFRetained<CVPixelBuffer> {
        let (format, bytes) = surface_format(self.format, false).expect("format");
        let mut picture = ptr::null_mut();
        // SAFETY : arguments valides ; la référence nous revient.
        let picture = unsafe {
            let out = NonNull::from(&mut picture);
            assert_eq!(CVPixelBufferCreate(None, self.width, self.height, format, None, out), 0);
            CFRetained::from_raw(NonNull::new(picture).expect("image"))
        };
        // SAFETY : image verrouillée pendant l'écriture ; chaque ligne tient dans le pas de son plan.
        unsafe {
            CVPixelBufferLockBaseAddress(&picture, CVPixelBufferLockFlags(0));
            for (plane, rows) in [(0, self.height), (1, self.height / 2)] {
                let base = CVPixelBufferGetBaseAddressOfPlane(&picture, plane).cast::<u8>();
                let stride = CVPixelBufferGetBytesPerRowOfPlane(&picture, plane);
                let row = self.row(number, plane, bytes);
                (0..rows).for_each(|y| base.add(y * stride).copy_from_nonoverlapping(row.as_ptr(), row.len()));
            }
            CVPixelBufferUnlockBaseAddress(&picture, CVPixelBufferLockFlags(0));
        }
        picture
    }

    /// Une ligne du motif : toutes sont identiques. Les échantillons de 10 bits sont calés à gauche.
    fn row(&self, number: u32, plane: usize, bytes: usize) -> Vec<u8> {
        let value = |x: usize| match (plane, x % 2) {
            (0, _) if number >> (BANDS - 1 - x * BANDS / self.width) & 1 == 1 => BRIGHT,
            (0, _) => DARK,
            (_, 0) => CHROMA.0,
            _ => CHROMA.1,
        };
        (0..self.width).flat_map(|x| [0, value(x)].into_iter().skip(2 - bytes)).collect()
    }
}

unsafe extern "C-unwind" fn on_encoded(
    clip: *mut c_void,
    tag: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    assert_eq!(status, 0, "encodage");
    // SAFETY : `clip` est le `Mutex<Clip>` d'`encode`, vivant ; `sample` est valide pendant le rappel.
    let (clip, sample) = unsafe { (&*clip.cast_const().cast::<Mutex<Clip>>(), &*sample) };
    let mut clip = clip.lock().unwrap();
    // SAFETY : échantillon valide, dont les octets sont copiés à la bonne taille.
    let data = unsafe {
        let block = sample.data_buffer().expect("données");
        let mut data = vec![0u8; block.data_length()];
        assert_eq!(block.copy_data_bytes(0, data.len(), NonNull::from(&mut data[..]).cast()), 0);
        data
    };
    if clip.codec_private.is_empty() {
        // SAFETY : échantillon valide.
        clip.codec_private = codec_private(&unsafe { sample.format_description() }.expect("format"));
    }
    let number = tag.addr() as u32 - 1;
    clip.frames.push(Frame { is_key: is_key(sample), data, number });
}

/// Une image qui ne porte pas la marque « dépend d'une autre ».
fn is_key(sample: &CMSampleBuffer) -> bool {
    // SAFETY : types documentés par CoreMedia : un dictionnaire par échantillon.
    let not_sync = unsafe {
        let all = sample.sample_attachments_array(false);
        let all = all.map(|all| CFRetained::cast_unchecked::<CFArray<CFDictionary<CFString, CFType>>>(all));
        all.and_then(|all| all.get(0)).and_then(|first| first.get(kCMSampleAttachmentKey_NotSync))
    };
    not_sync.is_none_or(|value| !value.downcast_ref::<CFBoolean>().is_some_and(CFBoolean::value))
}

fn codec_private(description: &CMFormatDescription) -> Vec<u8> {
    // SAFETY : extensions documentées par CoreMedia : un dictionnaire de blocs `CFData` par nom de boîte.
    unsafe {
        let atoms = description.extension(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms);
        let atoms = CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(atoms.expect("extensions"));
        let atom = ["avcC", "hvcC"].iter().find_map(|name| atoms.get(&CFString::from_str(name))).expect("en-tête");
        atom.downcast_ref::<CFData>().expect("octets").to_vec()
    }
}

/// Le numéro écrit dans une image décodée, ou `None` si une bande ou la couleur ne ressemble pas au motif.
pub fn number(surface: &IOSurfaceRef) -> Option<u32> {
    let bytes = surface.bytes_per_element_of_plane(0);
    // Octet de poids fort de l'échantillon `x` de la ligne `y`.
    let at = |plane: usize, x: usize, y: usize| {
        let offset = y * surface.bytes_per_row_of_plane(plane) + x * bytes + bytes - 1;
        // SAFETY : appelé sous verrou, pour une position dans le plan. Le fils peut encore y écrire.
        unsafe { surface.base_address_of_plane(plane).cast::<u8>().add(offset).read_volatile() }
    };
    let near = |value: u8, expected: u8| value.abs_diff(expected) <= 16;
    let (width, height) = (surface.width(), surface.height());
    // SAFETY : verrou de lecture, rendu ci-dessous.
    unsafe { surface.lock(IOSurfaceLockOptions::ReadOnly, ptr::null_mut()) };
    let mut number = Some(0);
    for band in 0..BANDS {
        let x = (2 * band + 1) * width / (2 * BANDS);
        // Haut, milieu et bas : une image coupée ou à moitié décodée ne passe pas.
        let samples = [4, height / 2, height - 4].map(|y| at(0, x, y));
        let bit = samples.iter().all(|luma| near(*luma, BRIGHT));
        let is_plain = bit || samples.iter().all(|luma| near(*luma, DARK));
        number = number.filter(|_| is_plain).map(|number| number << 1 | u32::from(bit));
    }
    let middle = width / 4 * 2;
    let is_colored = near(at(1, middle, height / 4), CHROMA.0) && near(at(1, middle + 1, height / 4), CHROMA.1);
    // SAFETY : verrou pris ci-dessus.
    unsafe { surface.unlock(IOSurfaceLockOptions::ReadOnly, ptr::null_mut()) };
    number.filter(|_| is_colored)
}
