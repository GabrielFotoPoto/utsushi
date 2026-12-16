//! Le lecteur Media Foundation : ouverture **par poignée** (jamais par chemin, C14 et C38), format de sortie
//! NV12 décodé en DXVA, taille d'affichage, matrice de couleur, plage, nom du décodeur et lecture des
//! échantillons. Un seek recrée le lecteur (`Source::open` avec la position voulue) : `SetCurrentPosition` répété
//! sur un même lecteur fuit de la mémoire en HEVC (spikes S2 et 1.2a, environ 11 à 37 Mo par seek).
//!
//! Porté de `spikes/s2-gpu/src/decode.rs` et `spikes/s12a-poignee/src/child.rs`.

use std::sync::Arc;

use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Rotation, Sar};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIBuffer, IMFMediaType, IMFSample, IMFSourceReader, IMFSourceReaderEx,
    MF_BYTESTREAM_CONTENT_TYPE, MF_E_INVALID_POSITION, MF_E_INVALIDINDEX, MF_MT_AVG_BITRATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_ROTATION, MF_MT_YUV_MATRIX, MF_SA_D3D11_AWARE, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MFCreateMFByteStreamOnStreamEx, MFCreateMediaType, MFCreateSourceReaderFromByteStream,
    MFMediaType_Video, MFNominalRange_0_255, MFT_CATEGORY_VIDEO_DECODER, MFT_FRIENDLY_NAME_Attribute,
    MFT_TRANSFORM_CLSID_Attribute, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, Interface, w};

use crate::error::{Fail, Stage};
use crate::gpu::{Gpu, Region};
use crate::handle_stream::{HandleStream, OwnedFile};

const FIRST_VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;

/// Plus grande largeur ou hauteur acceptée pour une vidéo (8K) : le pool de cinq textures en dépend.
pub const MAX_SIDE: u32 = 8192;
/// Plus grand nombre de pixels d'une image (8192 x 4608) : au-delà, `LimitExceeded` (pas de pool géant).
pub const MAX_PIXELS: u64 = 8192 * 4608;

/// Ce que le décodeur annonce au principal à propos du flux.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    /// Zone affichée de l'image décodée, rognage exclu ; dimensions paires (NV12).
    pub display: Region,
    pub matrix: ColorMatrix,
    pub full_range: bool,
    /// Rapport d'aspect des pixels déclaré par le fichier, `None` s'il est absent ou hors des bornes du contrat.
    pub sar: Option<Sar>,
    /// Rotation d'affichage déclarée par le fichier (portée, pas appliquée : lot 3).
    pub rotation: Rotation,
    /// Nom du décodeur, déjà réduit à l'alphabet du contrat.
    pub decoder: String,
    /// Débit vidéo déclaré par le conteneur, en bits par seconde (2.16) ; `0` si le fichier ne le dit pas (C75).
    pub video_bitrate_bps: u32,
}

/// Résultat d'une lecture.
pub enum Next {
    Frame(Frame),
    /// Pas d'image cette fois (trou ou marqueur de flux) : relire.
    Gap,
    EndOfStream,
}

/// Un échantillon décodé, en mémoire vidéo.
pub struct Frame {
    sample: IMFSample,
    pub pts_us: i64,
}

impl Frame {
    /// Texture NV12 du décodeur et indice de sa sous-ressource, vérifiés contre la zone `region` à copier :
    /// un échantillon qui sort de sa texture (flux hostile) est refusé avant tout `CopySubresourceRegion`.
    pub fn texture(&self, region: Region) -> Result<(ID3D11Texture2D, u32), Fail> {
        // SAFETY : COM ; `raw` est une sortie locale, `from_raw` en prend la référence que `GetResource` a ajoutée.
        unsafe {
            let buffer = self
                .sample
                .GetBufferByIndex(0)
                .map_err(|e| Fail::from_windows(Stage::ReadSample, "sample buffer", &e))?;
            // Pas de repli vers la mémoire système (D2) : un décodeur logiciel n'est pas pris en charge.
            let dxgi: IMFDXGIBuffer =
                buffer.cast().map_err(|_| Fail::new(ErrorCode::UnsupportedFormat, "sample is not a gpu buffer"))?;
            let mut raw = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)
                .map_err(|e| Fail::from_windows(Stage::ReadSample, "sample texture", &e))?;
            let texture = ID3D11Texture2D::from_raw(raw);
            let subresource =
                dxgi.GetSubresourceIndex().map_err(|e| Fail::from_windows(Stage::ReadSample, "subresource", &e))?;
            let mut desc = Default::default();
            texture.GetDesc(&mut desc);
            let inside = u64::from(region.x) + u64::from(region.width) <= u64::from(desc.Width)
                && u64::from(region.y) + u64::from(region.height) <= u64::from(desc.Height);
            if desc.Format != DXGI_FORMAT_NV12 || !inside {
                return Err(Fail::new(ErrorCode::CorruptMedia, "sample outside its texture"));
            }
            // L'indice vient du décodeur de Media Foundation, qui lit un flux hostile : jamais hors du tableau.
            if !subresource_in_bounds(subresource, desc.ArraySize, desc.MipLevels) {
                return Err(Fail::new(ErrorCode::CorruptMedia, "subresource outside its texture"));
            }
            Ok((texture, subresource))
        }
    }
}

/// L'indice de sous-ressource (`élément * niveaux + niveau`) tient dans une texture de `array_size` éléments et
/// `mip_levels` niveaux.
fn subresource_in_bounds(subresource: u32, array_size: u32, mip_levels: u32) -> bool {
    u64::from(subresource) < u64::from(array_size) * u64::from(mip_levels.max(1))
}

pub struct Source {
    reader: IMFSourceReader,
    info: StreamInfo,
    /// Premier résultat de lecture, lu à l'ouverture (le type décodé n'est exact qu'après lui) et rendu au premier appel.
    primed: Option<Next>,
    /// Le seek demandé tombe après la fin : aucune image, et `info` n'est que celle d'avant la première image.
    past_end: bool,
}

/// Trous consécutifs tolérés avant la première image : au-delà, le flux est jugé illisible.
const MAX_LEADING_GAPS: u32 = 10_000;

impl Source {
    /// Ouvre un lecteur neuf sur la poignée du fichier, le positionne à `start_us` et lit le format du flux.
    pub fn open(file: &Arc<OwnedFile>, gpu: &Gpu, start_us: i64) -> Result<Source, Fail> {
        // SAFETY : COM ; tous les objets passés vivent pendant l'appel et Media Foundation prend ses propres
        // références. Le flux sur la poignée est confié au lecteur, qui le libère avec lui.
        unsafe {
            let bytes = MFCreateMFByteStreamOnStreamEx(&HandleStream::open(file))
                .map_err(|e| Fail::from_windows(Stage::OpenReader, "byte stream", &e))?;
            // Indique le type MIME a Media Foundation d'apres les octets magiques (aucun chemin, C14/C29) :
            // l'AVI File Source exige ce type lorsque le flux provient d'un `IStream` sans nom de fichier.
            let is_avi = hint_bytestream_content_type(file, &bytes);
            let reader = MFCreateSourceReaderFromByteStream(&bytes, gpu.reader_attributes()).map_err(|e| {
                if is_avi {
                    Fail { code: ErrorCode::CorruptMedia, at: "source reader avi", hresult: Some(e.code().0) }
                } else {
                    Fail::from_windows(Stage::OpenReader, "source reader", &e)
                }
            })?;
            // Vidéo seule (lot 1) : sans cela, les autres pistes s'accumulent sans être lues.
            reader
                .SetStreamSelection(ALL_STREAMS, false)
                .and_then(|()| reader.SetStreamSelection(FIRST_VIDEO, true))
                .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "select video", &e))?;
            // CF6-4 : verifier le sous-type natif (refus fail-closed si absent, exclu ou non pris en charge).
            let codec = validate_native_video_subtype(&reader)?;
            // CF6-5 (menace 6) : pre-verifier avant activation que la MFT prioritaire appartient a la liste blanche.
            crate::mft::verify_pre_activation_source_decoder(codec)?;
            let wanted = MFCreateMediaType().map_err(|e| Fail::internal("media type", &e))?;
            wanted
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .and_then(|()| wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12))
                .map_err(|e| Fail::internal("media type", &e))?;
            reader
                .SetCurrentMediaType(FIRST_VIDEO, None, &wanted)
                .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "nv12 output", &e))?;
            // CF6-5 (menace 6) : verifier apres activation que la DLL reellement chargee est autorisee (fail-closed).
            verify_source_decoder_whitelist(&reader)?;
            let info = read_info(&reader)?;
            if start_us > 0 {
                let moved = reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(start_us.saturating_mul(10)));
                match moved {
                    Ok(()) => {}
                    // Seek après la fin de la vidéo : rien à lire, pas une erreur (le principal borne ses seeks, mais
                    // la durée annoncée par un fichier peut être fausse). Le format n'est pas encore définitif.
                    Err(e) if e.code() == MF_E_INVALID_POSITION => {
                        return Ok(Source { reader, info, primed: Some(Next::EndOfStream), past_end: true });
                    }
                    Err(e) => return Err(Fail::from_windows(Stage::ReadSample, "position", &e)),
                }
            }
            let mut source = Source { reader, info, primed: None, past_end: false };
            source.prime()?;
            Ok(source)
        }
    }

    pub fn info(&self) -> &StreamInfo {
        &self.info
    }

    /// `true` si le seek tombe après la fin de la vidéo : la fin du flux est la seule réponse.
    pub fn is_past_end(&self) -> bool {
        self.past_end
    }

    /// Lit le premier échantillon (ou la fin du flux) et en tire le format définitif : sur HEVC notamment, le type
    /// de sortie change (taille d'affichage) avec la première image décodée, donc après l'ouverture.
    fn prime(&mut self) -> Result<(), Fail> {
        for _ in 0..MAX_LEADING_GAPS {
            let (next, type_changed) = self.read_raw()?;
            if type_changed {
                self.info = read_info(&self.reader)?;
            }
            if !matches!(next, Next::Gap) {
                self.primed = Some(next);
                return Ok(());
            }
        }
        Err(Fail::new(ErrorCode::CorruptMedia, "no first frame"))
    }

    /// Lit l'échantillon suivant.
    pub fn read_next(&mut self) -> Result<Next, Fail> {
        if let Some(first) = self.primed.take() {
            return Ok(first);
        }
        let (next, type_changed) = self.read_raw()?;
        if type_changed {
            // Le pool a la taille annoncée : un changement de résolution en cours de flux n'est pas pris en charge.
            if read_info(&self.reader)?.display != self.info.display {
                return Err(Fail::new(ErrorCode::UnsupportedFormat, "frame size changed"));
            }
        }
        Ok(next)
    }

    /// Lit un échantillon ; dit aussi si le type de sortie a changé avec lui.
    fn read_raw(&mut self) -> Result<(Next, bool), Fail> {
        let (mut flags, mut timestamp, mut sample) = (0u32, 0i64, None);
        // SAFETY : sorties locales valides ; lecture synchrone (pas de rappel).
        unsafe {
            self.reader
                .ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample))
                .map_err(|e| Fail::from_windows(Stage::ReadSample, "read sample", &e))?;
        }
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(Fail::new(ErrorCode::CorruptMedia, "reader flagged an error"));
        }
        let type_changed = flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0;
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return Ok((Next::EndOfStream, type_changed));
        }
        let next = match sample {
            Some(sample) => Next::Frame(Frame { sample, pts_us: timestamp / 10 }),
            None => Next::Gap,
        };
        Ok((next, type_changed))
    }
}

fn read_info(reader: &IMFSourceReader) -> Result<StreamInfo, Fail> {
    // SAFETY : COM ; sorties locales (tampon de 16 octets pour `MFVideoArea`) valides pendant l'appel.
    unsafe {
        let current = reader
            .GetCurrentMediaType(FIRST_VIDEO)
            .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "current type", &e))?;
        let size = current
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "frame size", &e))?;
        let frame = ((size >> 32) as u32, size as u32);
        let mut area = [0u8; 16];
        let aperture =
            current.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).ok().and_then(|()| parse_aperture(&area));
        let display = display_region(frame, aperture)?;

        // La matrice vient du type décodé, à défaut du type natif (conteneur ou VUI) ; H.264 ne l'expose
        // presque jamais : `Unknown`, et le principal applique son heuristique (C5).
        let native = reader.GetNativeMediaType(FIRST_VIDEO, 0).ok();
        let matrix = current
            .GetUINT32(&MF_MT_YUV_MATRIX)
            .ok()
            .or_else(|| native.as_ref().and_then(|ty: &IMFMediaType| ty.GetUINT32(&MF_MT_YUV_MATRIX).ok()))
            .map_or(ColorMatrix::Unknown, matrix_from_mf);
        let full_range =
            current.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|range| range as i32 == MFNominalRange_0_255.0);
        let sar = current
            .GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO)
            .ok()
            .or_else(|| native.as_ref().and_then(|ty: &IMFMediaType| ty.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok()))
            .and_then(sar_from_mf);
        let rotation = current
            .GetUINT32(&MF_MT_VIDEO_ROTATION)
            .ok()
            .or_else(|| native.as_ref().and_then(|ty: &IMFMediaType| ty.GetUINT32(&MF_MT_VIDEO_ROTATION).ok()))
            .map_or(Rotation::Deg0, rotation_from_mf);
        // Débit déclaré par le conteneur (2.16) : seul le type natif (encodé) le porte, jamais le type décodé NV12.
        // Absent pour beaucoup de fichiers (encodage à débit variable sans moyenne déclarée) : `0`, « inconnu » (C75).
        let video_bitrate_bps =
            native.as_ref().and_then(|ty: &IMFMediaType| ty.GetUINT32(&MF_MT_AVG_BITRATE).ok()).unwrap_or(0);
        Ok(StreamInfo { display, matrix, full_range, sar, rotation, decoder: decoder_name(reader), video_bitrate_bps })
    }
}

/// `MF_MT_PIXEL_ASPECT_RATIO` : numérateur dans les 32 bits de poids fort, dénominateur dans les 32 de poids faible.
/// Un rapport nul ou hors des bornes du contrat est ignoré (`None`) : un SAR douteux ne fait pas échouer la lecture.
pub fn sar_from_mf(packed: u64) -> Option<Sar> {
    Sar::from_ratio((packed >> 32) as u32, packed as u32)
}

/// `MF_MT_VIDEO_ROTATION` : un nombre de degrés (0, 90, 180 ou 270) ; toute autre valeur est ignorée (`Deg0`).
pub fn rotation_from_mf(degrees: u32) -> Rotation {
    match degrees {
        90 => Rotation::Deg90,
        180 => Rotation::Deg180,
        270 => Rotation::Deg270,
        _ => Rotation::Deg0,
    }
}

fn matrix_from_mf(value: u32) -> ColorMatrix {
    match value as i32 {
        v if v == MFVideoTransferMatrix_BT709.0 => ColorMatrix::Bt709,
        v if v == MFVideoTransferMatrix_BT601.0 => ColorMatrix::Bt601,
        _ => ColorMatrix::Unknown,
    }
}

/// Lit une `MFVideoArea` (16 octets : décalages x et y en `MFOffset`, puis taille).
pub fn parse_aperture(bytes: &[u8; 16]) -> Option<Region> {
    let offset = |at: usize| i16::from_le_bytes([bytes[at + 2], bytes[at + 3]]);
    let size = |at: usize| i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let (x, y, width, height) = (offset(0), offset(4), size(8), size(12));
    if x < 0 || y < 0 || width <= 0 || height <= 0 {
        return None;
    }
    Some(Region { x: x as u32, y: y as u32, width: width as u32, height: height as u32 })
}

/// Zone affichée : l'ouverture d'affichage si elle tient dans l'image, sinon l'image entière ; ramenée à des
/// bords pairs (NV12) en restant à l'intérieur ; refusée si elle dépasse les bornes du lot (`LimitExceeded`)
/// ou n'a plus de surface (`UnsupportedFormat`).
pub fn display_region(frame: (u32, u32), aperture: Option<Region>) -> Result<Region, Fail> {
    let (frame_width, frame_height) = frame;
    if frame_width == 0 || frame_height == 0 {
        return Err(Fail::new(ErrorCode::UnsupportedFormat, "empty frame size"));
    }
    if frame_width > MAX_SIDE
        || frame_height > MAX_SIDE
        || u64::from(frame_width) * u64::from(frame_height) > MAX_PIXELS
    {
        return Err(Fail::new(ErrorCode::LimitExceeded, "frame too large"));
    }
    let full = Region { x: 0, y: 0, width: frame_width, height: frame_height };
    let wanted = aperture
        .filter(|a| {
            u64::from(a.x) + u64::from(a.width) <= u64::from(frame_width)
                && u64::from(a.y) + u64::from(a.height) <= u64::from(frame_height)
        })
        .unwrap_or(full);
    let (left, top) = (wanted.x.next_multiple_of(2), wanted.y.next_multiple_of(2));
    let (right, bottom) = ((wanted.x + wanted.width) & !1, (wanted.y + wanted.height) & !1);
    if right <= left || bottom <= top {
        return Err(Fail::new(ErrorCode::UnsupportedFormat, "empty display area"));
    }
    Ok(Region { x: left, y: top, width: right - left, height: bottom - top })
}

/// Indique `MF_BYTESTREAM_CONTENT_TYPE` d'apres les premiers octets du fichier (sans jamais exposer de chemin).
/// Retourne `true` si la signature `RIFF....AVI ` a ete reconnue.
fn hint_bytestream_content_type(
    file: &Arc<OwnedFile>,
    bytes: &windows::Win32::Media::MediaFoundation::IMFByteStream,
) -> bool {
    let mut head = [0u8; 12];
    if file.read_at(0, &mut head).unwrap_or(0) < 12 {
        return false;
    }
    if &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        if let Ok(attrs) = bytes.cast::<IMFAttributes>() {
            // SAFETY : COM ; chaine constante statique `video/avi`, aucun chemin utilisateur (C14/C29).
            unsafe {
                let _ = attrs.SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/avi"));
            }
        }
        return true;
    }
    false
}

/// Base GUID des sous-types video FourCC dans Media Foundation (`{XXXXXXXX-0000-0010-8000-00AA00389B71}`).
const FOURCC_GUID_DATA2: u16 = 0x0000;
const FOURCC_GUID_DATA3: u16 = 0x0010;
const FOURCC_GUID_DATA4: [u8; 8] = [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71];

/// Construit le GUID Media Foundation correspondant a un FourCC ASCII (ex. `b"DIVX"`).
pub const fn fourcc_guid(fourcc: [u8; 4]) -> GUID {
    GUID::from_values(u32::from_le_bytes(fourcc), FOURCC_GUID_DATA2, FOURCC_GUID_DATA3, FOURCC_GUID_DATA4)
}

/// `true` si le sous-type video est un codec MPEG-4 Part 2 exclu en v1 (DivX/Xvid, CF6-4).
pub fn is_excluded_video_subtype(guid: &GUID) -> bool {
    if guid.data2 != FOURCC_GUID_DATA2 || guid.data3 != FOURCC_GUID_DATA3 || guid.data4 != FOURCC_GUID_DATA4 {
        return false;
    }
    let raw = guid.data1.to_le_bytes();
    let upper = [
        raw[0].to_ascii_uppercase(),
        raw[1].to_ascii_uppercase(),
        raw[2].to_ascii_uppercase(),
        raw[3].to_ascii_uppercase(),
    ];
    matches!(
        &upper,
        b"DIVX"
            | b"DX50"
            | b"XVID"
            | b"MP4V"
            | b"FMP4"
            | b"3IV2"
            | b"MP43"
            | b"MP42"
            | b"MPG4"
            | b"DIV3"
            | b"DIV4"
            | b"DIV5"
    )
}

/// `true` si la DLL qui implemente une MFT de decodage video dans `IMFSourceReader` est un composant
/// Microsoft autorise (vrai `System32\msmpeg2vdec.dll` via `FOLDERID_System` ou extension Store Microsoft
/// HEVC verifiee via `FOLDERID_ProgramFiles` et `GetPackagePathByFullName`, menace 6).
pub fn is_allowed_source_decoder_module(module_path: &std::path::Path) -> bool {
    crate::mft::is_allowed_system_h264_dll(module_path) || crate::mft::is_allowed_hevc_store_dll(module_path)
}

/// `true` si la MFT de decodage video selectionnee par `IMFSourceReader` figure dans la liste blanche (menace 6, CF6-5).
/// Fail-closed : un chemin de module absent (`None`) est toujours refuse.
pub fn is_allowed_source_decoder_mft(
    friendly_name: &str,
    clsid: Option<GUID>,
    module_path: Option<&std::path::Path>,
) -> bool {
    let Some(path) = module_path else {
        return false;
    };
    if let Some(id) = clsid
        && id != crate::mft::ALLOWED_H264_MFT_CLSID
        && id != crate::mft::ALLOWED_HEVC_MFT_CLSID
    {
        return false;
    }
    if !friendly_name.is_empty()
        && !matches!(
            friendly_name,
            crate::mft::ALLOWED_H264_MFT | crate::mft::ALLOWED_HEVC_MFT | "Microsoft H265 Video Decoder MFT"
        )
    {
        return false;
    }
    is_allowed_source_decoder_module(path)
}

fn codec_from_native_subtype(guid: &GUID) -> Option<Codec> {
    if *guid == MFVideoFormat_H264 {
        return Some(Codec::H264);
    }
    if *guid == MFVideoFormat_HEVC {
        return Some(Codec::Hevc);
    }
    if guid.data2 == FOURCC_GUID_DATA2 && guid.data3 == FOURCC_GUID_DATA3 && guid.data4 == FOURCC_GUID_DATA4 {
        let raw = guid.data1.to_le_bytes();
        let upper = [
            raw[0].to_ascii_uppercase(),
            raw[1].to_ascii_uppercase(),
            raw[2].to_ascii_uppercase(),
            raw[3].to_ascii_uppercase(),
        ];
        return match &upper {
            b"H264" | b"AVC1" | b"X264" | b"DAVC" | b"VSSH" => Some(Codec::H264),
            b"HEVC" | b"HVC1" | b"HEV1" => Some(Codec::Hevc),
            _ => None,
        };
    }
    None
}

fn validate_native_video_subtype(reader: &IMFSourceReader) -> Result<Codec, Fail> {
    // SAFETY : COM ; lecture seule du type natif de la piste video. Fail-closed si indisponible (CF6-4).
    let native = unsafe { reader.GetNativeMediaType(FIRST_VIDEO, 0) }
        .map_err(|_| Fail::new(ErrorCode::UnsupportedFormat, "native video media type unavailable"))?;
    let guid = unsafe { native.GetGUID(&MF_MT_SUBTYPE) }
        .map_err(|_| Fail::new(ErrorCode::UnsupportedFormat, "native video subtype unavailable"))?;
    if is_excluded_video_subtype(&guid) {
        return Err(Fail::new(ErrorCode::UnsupportedFormat, "excluded mpeg4 part 2 codec"));
    }
    codec_from_native_subtype(&guid)
        .ok_or_else(|| Fail::new(ErrorCode::UnsupportedFormat, "unsupported native video subtype"))
}

fn verify_source_decoder_whitelist(reader: &IMFSourceReader) -> Result<(), Fail> {
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else {
        return Err(Fail::new(ErrorCode::UnsupportedFormat, "source reader ex unavailable"));
    };
    let mut found_video_decoder = false;
    for index in 0u32..16 {
        let (mut category, mut transform) = (GUID::zeroed(), None);
        // SAFETY : COM ; sorties locales valides pendant l'appel.
        let res = unsafe { ex.GetTransformForStream(FIRST_VIDEO, index, Some(&mut category), &mut transform) };
        match res {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_INVALIDINDEX => break,
            Err(e) => return Err(Fail::from_windows(Stage::SelectDecoder, "get transform", &e)),
        }
        if category != MFT_CATEGORY_VIDEO_DECODER {
            continue;
        }
        found_video_decoder = true;
        let Some(mft) = transform else {
            return Err(Fail::new(ErrorCode::UnsupportedFormat, "missing video decoder mft"));
        };
        // SAFETY : COM ; lecture des attributs et du chemin DLL reel de la MFT active.
        let (friendly_name, clsid, module_path) = unsafe {
            let attrs = mft.GetAttributes().ok();
            let mut buffer = [0u16; 128];
            let mut length = 0u32;
            let name = attrs
                .as_ref()
                .filter(|a| a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, Some(&mut length)).is_ok())
                .map(|_| String::from_utf16_lossy(&buffer[..(length as usize).min(buffer.len())]))
                .unwrap_or_default();
            let clsid = attrs.as_ref().and_then(|a| a.GetGUID(&MFT_TRANSFORM_CLSID_Attribute).ok());
            let module_path = crate::mft::com_object_module_path(&mft);
            (name, clsid, module_path)
        };
        if !is_allowed_source_decoder_mft(&friendly_name, clsid, module_path.as_deref()) {
            return Err(Fail::new(ErrorCode::UnsupportedFormat, "decoder mft not whitelisted"));
        }
    }
    if !found_video_decoder {
        return Err(Fail::new(ErrorCode::UnsupportedFormat, "no whitelisted video decoder mft"));
    }
    Ok(())
}

/// Nom du décodeur pour le diagnostic, réduit à l'alphabet du contrat (lettres, chiffres, espace, `. _ - ( ) +`,
/// 64 octets au plus) ; « inconnu » si Media Foundation ne le dit pas.
fn decoder_name(reader: &IMFSourceReader) -> String {
    let lookup = || -> windows::core::Result<String> {
        let ex: IMFSourceReaderEx = reader.cast()?;
        let (mut category, mut transform) = (GUID::zeroed(), None);
        // SAFETY : COM ; sorties locales valides pendant l'appel.
        let attributes = unsafe {
            ex.GetTransformForStream(FIRST_VIDEO, 0, Some(&mut category), &mut transform)?;
            transform.ok_or_else(windows::core::Error::empty)?.GetAttributes()?
        };
        let mut buffer = [0u16; 128];
        let mut length = 0u32;
        // SAFETY : le tampon est local et sa taille est celle passée ; `length` en dit la partie écrite.
        let name = unsafe {
            if attributes.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buffer, Some(&mut length)).is_ok() {
                String::from_utf16_lossy(&buffer[..(length as usize).min(buffer.len())])
            } else {
                String::new()
            }
        };
        // SAFETY : COM.
        let aware = unsafe { attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) } == 1;
        let name = if name.trim().is_empty() { "Media Foundation".to_string() } else { name };
        Ok(if aware { format!("{name} (D3D11)") } else { name })
    };
    sanitize_decoder_name(&lookup().unwrap_or_default())
}

/// Réduit un texte à l'alphabet du nom de décodeur du contrat ; rien d'autre ne sort du processus.
pub fn sanitize_decoder_name(name: &str) -> String {
    let mut clean: String = name
        .chars()
        .map(
            |c| if c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-' | '(' | ')' | '+') { c } else { '_' },
        )
        .take(utsushi_ipc::limits::MAX_DECODER_NAME)
        .collect();
    if clean.trim_matches(['_', ' ']).is_empty() {
        clean = "inconnu".to_string();
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    fn aperture_bytes(x: i16, y: i16, width: i32, height: i32) -> [u8; 16] {
        let mut bytes = [0u8; 16];
        bytes[2..4].copy_from_slice(&x.to_le_bytes());
        bytes[6..8].copy_from_slice(&y.to_le_bytes());
        bytes[8..12].copy_from_slice(&width.to_le_bytes());
        bytes[12..16].copy_from_slice(&height.to_le_bytes());
        bytes
    }

    #[test]
    fn given_an_aperture_blob_when_parsed_then_offsets_and_size_are_read() {
        let region = parse_aperture(&aperture_bytes(2, 4, 1920, 1080)).unwrap();
        assert_eq!(region, Region { x: 2, y: 4, width: 1920, height: 1080 });
    }

    #[test]
    fn given_a_nonsense_aperture_blob_when_parsed_then_none() {
        assert_eq!(parse_aperture(&aperture_bytes(-2, 0, 1920, 1080)), None);
        assert_eq!(parse_aperture(&aperture_bytes(0, 0, 0, 1080)), None);
        assert_eq!(parse_aperture(&aperture_bytes(0, 0, 1920, -1)), None);
    }

    #[test]
    fn given_1088_coded_lines_cropped_to_1080_when_displayed_then_1080_lines() {
        // C6 : l'image codée fait 1088 lignes, le rognage dit 1080.
        let aperture = Region { x: 0, y: 0, width: 1920, height: 1080 };
        let region = display_region((1920, 1088), Some(aperture)).unwrap();
        assert_eq!(region, Region { x: 0, y: 0, width: 1920, height: 1080 });
    }

    #[test]
    fn given_no_aperture_when_displayed_then_the_whole_frame() {
        let region = display_region((1920, 1088), None).unwrap();
        assert_eq!(region, Region { x: 0, y: 0, width: 1920, height: 1088 });
    }

    #[test]
    fn given_an_aperture_outside_the_frame_when_displayed_then_the_whole_frame() {
        let aperture = Region { x: 100, y: 0, width: 1920, height: 1080 };
        let region = display_region((1920, 1088), Some(aperture)).unwrap();
        assert_eq!(region, Region { x: 0, y: 0, width: 1920, height: 1088 });
    }

    #[test]
    fn given_odd_edges_when_displayed_then_rounded_inward_to_even_edges() {
        let aperture = Region { x: 1, y: 1, width: 1919, height: 1079 };
        let region = display_region((1920, 1080), Some(aperture)).unwrap();
        assert_eq!(region, Region { x: 2, y: 2, width: 1918, height: 1078 });
    }

    #[test]
    fn given_hostile_sizes_when_displayed_then_refused_with_the_right_code() {
        assert_eq!(display_region((0, 1080), None).unwrap_err().code, ErrorCode::UnsupportedFormat);
        assert_eq!(display_region((1, 1), None).unwrap_err().code, ErrorCode::UnsupportedFormat);
        assert_eq!(display_region((16_384, 16_384), None).unwrap_err().code, ErrorCode::LimitExceeded);
        assert_eq!(display_region((8192, 8192), None).unwrap_err().code, ErrorCode::LimitExceeded);
        assert!(display_region((7680, 4320), None).is_ok(), "8K tient dans la borne");
    }

    #[test]
    fn given_a_decoder_name_with_foreign_characters_when_sanitized_then_it_fits_the_contract() {
        let name = sanitize_decoder_name("Décodeur H264: vidéo, \\chemin/ (D3D11)");
        assert!(name.len() <= 64 && name.bytes().all(|b| b.is_ascii()), "{name}");
        assert!(!name.contains(['\\', '/', ':', ',']));
        assert_eq!(sanitize_decoder_name(""), "inconnu");
        assert_eq!(sanitize_decoder_name("::"), "inconnu");
        assert_eq!(sanitize_decoder_name(&"a".repeat(200)).len(), 64);
    }

    #[test]
    fn given_a_subresource_index_when_checked_against_the_texture_then_out_of_range_is_refused() {
        assert!(subresource_in_bounds(0, 1, 1));
        assert!(subresource_in_bounds(7, 8, 1), "dernier élément d'un tableau de 8");
        assert!(!subresource_in_bounds(8, 8, 1), "un de trop");
        assert!(!subresource_in_bounds(u32::MAX, 8, 1));
        assert!(!subresource_in_bounds(0, 0, 1), "texture sans élément");
        assert!(subresource_in_bounds(3, 2, 2), "indice = élément x niveaux + niveau");
        assert!(!subresource_in_bounds(4, 2, 2));
    }
    #[test]
    fn given_matrix_values_when_mapped_then_only_601_and_709_are_known() {
        assert_eq!(matrix_from_mf(MFVideoTransferMatrix_BT709.0 as u32), ColorMatrix::Bt709);
        assert_eq!(matrix_from_mf(MFVideoTransferMatrix_BT601.0 as u32), ColorMatrix::Bt601);
        assert_eq!(matrix_from_mf(0), ColorMatrix::Unknown);
        assert_eq!(matrix_from_mf(99), ColorMatrix::Unknown);
    }
}

#[cfg(test)]
mod display_tests {
    use super::*;

    #[test]
    fn given_a_packed_aspect_ratio_when_read_then_it_is_reduced_and_bounded() {
        let pack = |num: u32, den: u32| (u64::from(num) << 32) | u64::from(den);
        assert_eq!(sar_from_mf(pack(4, 3)), Sar::new(4, 3));
        assert_eq!(sar_from_mf(pack(1, 1)), Sar::new(1, 1));
        assert_eq!(sar_from_mf(pack(16, 12)), Sar::new(4, 3));
        assert_eq!(sar_from_mf(pack(0, 1)), None);
        assert_eq!(sar_from_mf(pack(1, 0)), None);
        assert_eq!(sar_from_mf(0), None);
        assert_eq!(sar_from_mf(pack(1000, 1)), None, "hors des bornes du contrat : ignoré");
        assert_eq!(sar_from_mf(u64::MAX), Sar::new(1, 1), "deux fois 4294967295 se réduit à 1:1");
        assert_eq!(sar_from_mf(pack(u32::MAX, u32::MAX - 1)), None);
    }

    #[test]
    fn given_a_rotation_in_degrees_when_read_then_only_quarter_turns_are_kept() {
        assert_eq!(rotation_from_mf(0), Rotation::Deg0);
        assert_eq!(rotation_from_mf(90), Rotation::Deg90);
        assert_eq!(rotation_from_mf(180), Rotation::Deg180);
        assert_eq!(rotation_from_mf(270), Rotation::Deg270);
        for odd in [1, 45, 91, 360, 450, u32::MAX] {
            assert_eq!(rotation_from_mf(odd), Rotation::Deg0, "{odd}");
        }
    }
}
