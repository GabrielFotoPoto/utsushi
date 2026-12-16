//! Le lecteur Media Foundation : ouverture **par poignée** (jamais par chemin, C14 et C38), format de sortie
//! NV12 décodé en DXVA, taille d'affichage, matrice de couleur, plage, nom du décodeur et lecture des
//! échantillons. Un seek recrée le lecteur (`Source::open` avec la position voulue) : `SetCurrentPosition` répété
//! sur un même lecteur fuit de la mémoire en HEVC (spikes S2 et 1.2a, environ 11 à 37 Mo par seek).
//!
//! Porté de `spikes/s2-gpu/src/decode.rs` et `spikes/s12a-poignee/src/child.rs`.

use std::cell::OnceCell;
use std::sync::Arc;

use utsushi_ipc::{Codec, ColorMatrix, ErrorCode, Rotation, Sar};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFDXGIBuffer, IMFMediaType, IMFSample, IMFSourceReader, IMFSourceReaderEx,
    MF_BYTESTREAM_CONTENT_TYPE, MF_E_INVALID_POSITION, MF_E_INVALIDINDEX, MF_MT_AVG_BITRATE, MF_MT_FRAME_SIZE,
    MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_ROTATION, MF_MT_YUV_MATRIX, MF_READWRITE_DISABLE_CONVERTERS,
    MF_SA_D3D11_AWARE, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MFCreateAttributes, MFCreateMFByteStreamOnStreamEx, MFCreateMediaType, MFCreateSourceReaderFromByteStream,
    MFMediaType_Video, MFNominalRange_0_255, MFT_CATEGORY_VIDEO_DECODER, MFT_FRIENDLY_NAME_Attribute,
    MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoTransferMatrix_BT601,
    MFVideoTransferMatrix_BT709,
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

enum FrameBacking {
    Sample {
        // Declare avant `_sample` pour liberer la texture COM avant l'echantillon.
        texture: OnceCell<(ID3D11Texture2D, u32)>,
        _sample: IMFSample,
    },
    Mft(crate::mft::RawGpuFrame),
}

/// Un échantillon décodé, en mémoire vidéo.
pub struct Frame {
    backing: FrameBacking,
    pub pts_us: i64,
}

impl Frame {
    fn from_sample(sample: IMFSample, pts_us: i64) -> Self {
        Self { backing: FrameBacking::Sample { texture: OnceCell::new(), _sample: sample }, pts_us }
    }

    fn from_mft(raw: crate::mft::RawGpuFrame) -> Self {
        let pts_us = raw.pts_us;
        Self { backing: FrameBacking::Mft(raw), pts_us }
    }

    /// Texture NV12 du décodeur et indice de sa sous-ressource, vérifiés contre la zone `region` à copier :
    /// un échantillon qui sort de sa texture (flux hostile) est refusé avant tout `CopySubresourceRegion`.
    ///
    /// L'emprunt est lié à la durée de vie de `self` afin que la texture ne puisse pas survivre à `Frame`
    /// (et donc à son `IMFSample` ni à la DLL MFT) :
    ///
    /// ```compile_fail,E0505
    /// use utsushi_media::gpu::Region;
    /// use utsushi_media::source::Frame;
    ///
    /// fn texture_cannot_outlive_frame(frame: Frame, region: Region) {
    ///     let (texture, _subresource) = frame.texture(region).unwrap();
    ///     drop(frame);
    ///     let _ = texture;
    /// }
    /// ```
    pub fn texture(&self, region: Region) -> Result<(&ID3D11Texture2D, u32), Fail> {
        match &self.backing {
            FrameBacking::Mft(raw) => raw.texture_checked(region),
            FrameBacking::Sample { texture: cached, _sample: sample } => {
                let (texture, subresource) = match cached.get() {
                    Some(pair) => pair,
                    None => {
                        let pair = extract_sample_texture(sample)?;
                        let _ = cached.set(pair);
                        cached.get().expect("OnceCell initialized")
                    }
                };
                // SAFETY : COM ; `desc` est local et `texture` est une texture D3D11 valide.
                let mut desc = Default::default();
                unsafe { texture.GetDesc(&mut desc) };
                let inside = u64::from(region.x) + u64::from(region.width) <= u64::from(desc.Width)
                    && u64::from(region.y) + u64::from(region.height) <= u64::from(desc.Height);
                if desc.Format != DXGI_FORMAT_NV12 || !inside {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "sample outside its texture"));
                }
                // L'indice vient du décodeur de Media Foundation, qui lit un flux hostile : jamais hors du tableau.
                if !subresource_in_bounds(*subresource, desc.ArraySize, desc.MipLevels) {
                    return Err(Fail::new(ErrorCode::CorruptMedia, "subresource outside its texture"));
                }
                Ok((texture, *subresource))
            }
        }
    }
}

fn extract_sample_texture(sample: &IMFSample) -> Result<(ID3D11Texture2D, u32), Fail> {
    // SAFETY : COM ; `raw` est une sortie locale, `from_raw` en prend la référence que `GetResource` a ajoutée.
    unsafe {
        let buffer =
            sample.GetBufferByIndex(0).map_err(|e| Fail::from_windows(Stage::ReadSample, "sample buffer", &e))?;
        // Pas de repli vers la mémoire système (D2) : un décodeur logiciel n'est pas pris en charge.
        let dxgi: IMFDXGIBuffer =
            buffer.cast().map_err(|_| Fail::new(ErrorCode::UnsupportedFormat, "sample is not a gpu buffer"))?;
        let mut raw = std::ptr::null_mut();
        dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)
            .map_err(|e| Fail::from_windows(Stage::ReadSample, "sample texture", &e))?;
        let texture = ID3D11Texture2D::from_raw(raw);
        let subresource =
            dxgi.GetSubresourceIndex().map_err(|e| Fail::from_windows(Stage::ReadSample, "subresource", &e))?;
        Ok((texture, subresource))
    }
}

/// L'indice de sous-ressource (`élément * niveaux + niveau`) tient dans une texture de `array_size` éléments et
/// `mip_levels` niveaux.
fn subresource_in_bounds(subresource: u32, array_size: u32, mip_levels: u32) -> bool {
    u64::from(subresource) < u64::from(array_size) * u64::from(mip_levels.max(1))
}

enum SourceKind {
    /// Chemin MP4 inchange : `IMFSourceReader` demultiplexe et decode directement en NV12.
    MediaFoundation { reader: IMFSourceReader },
    /// Chemin AVI (F.6a, CF6-5) : `IMFSourceReader` demultiplexe uniquement en sortie compressee
    /// (`MF_READWRITE_DISABLE_CONVERTERS = 1`, aucune MFT decodeur chargee), puis alimente
    /// `MftDecoder` (liste blanche verifiee avant activation).
    AviMft {
        reader: IMFSourceReader,
        decoder: Box<crate::mft::MftDecoder>,
        aperture: Option<Region>,
        draining: bool,
        pending_packet: Option<(Vec<u8>, i64)>,
    },
}

pub struct Source {
    /// Premier résultat de lecture, lu à l'ouverture (le type décodé n'est exact qu'après lui) et rendu au premier appel.
    /// Déclaré avant `kind` pour libérer tout `IMFSample`/`RawGpuFrame` en attente avant la destruction du décodeur
    /// et le `FreeLibrary` de sa DLL.
    primed: Option<Next>,
    kind: SourceKind,
    info: StreamInfo,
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
            if hint_bytestream_content_type(file, &bytes)? {
                return Self::open_avi(&bytes, gpu, start_us);
            }
            let reader = MFCreateSourceReaderFromByteStream(&bytes, gpu.reader_attributes())
                .map_err(|e| Fail::from_windows(Stage::OpenReader, "source reader", &e))?;
            // Vidéo seule (lot 1) : sans cela, les autres pistes s'accumulent sans être lues.
            reader
                .SetStreamSelection(ALL_STREAMS, false)
                .and_then(|()| reader.SetStreamSelection(FIRST_VIDEO, true))
                .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "select video", &e))?;
            let wanted = MFCreateMediaType().map_err(|e| Fail::internal("media type", &e))?;
            wanted
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .and_then(|()| wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12))
                .map_err(|e| Fail::internal("media type", &e))?;
            reader
                .SetCurrentMediaType(FIRST_VIDEO, None, &wanted)
                .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "nv12 output", &e))?;
            let info = read_info(&reader)?;
            if start_us > 0 {
                let moved = reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(start_us.saturating_mul(10)));
                match moved {
                    Ok(()) => {}
                    // Seek après la fin de la vidéo : rien à lire, pas une erreur (le principal borne ses seeks, mais
                    // la durée annoncée par un fichier peut être fausse). Le format n'est pas encore définitif.
                    Err(e) if e.code() == MF_E_INVALID_POSITION => {
                        return Ok(Source {
                            kind: SourceKind::MediaFoundation { reader },
                            info,
                            primed: Some(Next::EndOfStream),
                            past_end: true,
                        });
                    }
                    Err(e) => return Err(Fail::from_windows(Stage::ReadSample, "position", &e)),
                }
            }
            let mut source =
                Source { kind: SourceKind::MediaFoundation { reader }, info, primed: None, past_end: false };
            source.prime(gpu)?;
            Ok(source)
        }
    }

    /// Ouvre un fichier AVI : `IMFSourceReader` en demultiplexage pur (sortie compressee native,
    /// `MF_READWRITE_DISABLE_CONVERTERS = 1`, sans aucun decodeur), couple a `MftDecoder` (CF6-5).
    unsafe fn open_avi(
        bytes: &windows::Win32::Media::MediaFoundation::IMFByteStream,
        gpu: &Gpu,
        start_us: i64,
    ) -> Result<Source, Fail> {
        let mut attrs = None;
        unsafe { MFCreateAttributes(&mut attrs, 1) }.map_err(|e| Fail::internal("avi reader attributes", &e))?;
        let attrs = attrs.ok_or_else(|| Fail::new(ErrorCode::Internal, "avi reader attributes missing"))?;
        unsafe { attrs.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1) }
            .map_err(|e| Fail::internal("avi disable converters", &e))?;

        let reader = unsafe { MFCreateSourceReaderFromByteStream(bytes, &attrs) }.map_err(|e| Fail {
            code: ErrorCode::CorruptMedia,
            at: "source reader avi",
            hresult: Some(e.code().0),
        })?;
        unsafe {
            reader.SetStreamSelection(ALL_STREAMS, false).and_then(|()| reader.SetStreamSelection(FIRST_VIDEO, true))
        }
        .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "select video", &e))?;

        // CF6-4 : verifier le sous-type natif (refus DivX/Xvid et tout sous-type indisponible ou non H.264).
        let codec = validate_native_video_subtype(&reader)?;
        if codec != Codec::H264 {
            return Err(Fail::new(ErrorCode::UnsupportedFormat, "avi non-h264 codec"));
        }
        // CF6-5 : confirmer qu'aucune MFT decodeur n'a ete chargee dans `IMFSourceReader`.
        assert_no_reader_decoder_transform(&reader)?;

        let (mut info, aperture) = read_native_info(&reader)?;
        let decoder =
            Box::new(crate::mft::MftDecoder::open(gpu, Codec::H264, info.display.width, info.display.height)?);
        info.decoder = sanitize_decoder_name(&format!("{} (D3D11)", decoder.friendly_name()));

        if start_us > 0 {
            let moved =
                unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(start_us.saturating_mul(10))) };
            match moved {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_INVALID_POSITION => {
                    return Ok(Source {
                        kind: SourceKind::AviMft { reader, decoder, aperture, draining: false, pending_packet: None },
                        info,
                        primed: Some(Next::EndOfStream),
                        past_end: true,
                    });
                }
                Err(e) => return Err(Fail::from_windows(Stage::ReadSample, "position", &e)),
            }
        }
        let mut source = Source {
            kind: SourceKind::AviMft { reader, decoder, aperture, draining: false, pending_packet: None },
            info,
            primed: None,
            past_end: false,
        };
        source.prime(gpu)?;
        Ok(source)
    }

    pub fn info(&self) -> &StreamInfo {
        &self.info
    }

    /// `true` si le seek tombe après la fin de la vidéo : la fin du flux est la seule réponse.
    pub fn is_past_end(&self) -> bool {
        self.past_end
    }

    /// Repositionne le lecteur sur place pour AVI (`MFT_MESSAGE_COMMAND_FLUSH` sur `MftDecoder` +
    /// `SetCurrentPosition` sur le demultiplexeur `IMFSourceReader`, zero poignee supplementaire).
    /// Retourne `Ok(false)` sur le chemin MP4 afin de conserver sa recreation intacte.
    pub fn seek_in_place(&mut self, gpu: &Gpu, target_us: i64) -> Result<bool, Fail> {
        let SourceKind::AviMft { reader, decoder, draining, pending_packet, .. } = &mut self.kind else {
            return Ok(false);
        };
        self.primed = None;
        self.past_end = false;
        *draining = false;
        *pending_packet = None;

        decoder.reset_for_seek_fixed_pool(gpu)?;
        let pos_hns = target_us.max(0).saturating_mul(10);
        // SAFETY : COM ; position en unites de 100 ns sur le demultiplexeur AVI seul (sans decodeur).
        let moved = unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(pos_hns)) };
        match moved {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_INVALID_POSITION => {
                assert_no_reader_decoder_transform(reader)?;
                self.primed = Some(Next::EndOfStream);
                self.past_end = true;
                return Ok(true);
            }
            Err(e) => return Err(Fail::from_windows(Stage::ReadSample, "position", &e)),
        }
        assert_no_reader_decoder_transform(reader)?;
        self.prime(gpu)?;
        if let SourceKind::AviMft { reader, .. } = &self.kind {
            assert_no_reader_decoder_transform(reader)?;
        }
        Ok(true)
    }

    /// Lit le premier échantillon (ou la fin du flux) et en tire le format définitif : sur HEVC notamment, le type
    /// de sortie change (taille d'affichage) avec la première image décodée, donc après l'ouverture.
    fn prime(&mut self, gpu: &Gpu) -> Result<(), Fail> {
        for _ in 0..MAX_LEADING_GAPS {
            let (next, type_changed) = self.read_raw(gpu, true)?;
            if type_changed && let SourceKind::MediaFoundation { reader } = &self.kind {
                self.info = read_info(reader)?;
            }
            if let SourceKind::AviMft { decoder, aperture, .. } = &self.kind {
                let updated = display_region((decoder.width(), decoder.height()), *aperture)?;
                self.info.display = updated;
            }
            if !matches!(next, Next::Gap) {
                self.primed = Some(next);
                return Ok(());
            }
        }
        Err(Fail::new(ErrorCode::CorruptMedia, "no first frame"))
    }

    /// Lit l'échantillon suivant.
    pub fn read_next(&mut self, gpu: &Gpu) -> Result<Next, Fail> {
        if let Some(first) = self.primed.take() {
            return Ok(first);
        }
        let (next, type_changed) = self.read_raw(gpu, false)?;
        if type_changed && let SourceKind::MediaFoundation { reader } = &self.kind {
            // Le pool a la taille annoncée : un changement de résolution en cours de flux n'est pas pris en charge.
            if read_info(reader)?.display != self.info.display {
                return Err(Fail::new(ErrorCode::UnsupportedFormat, "frame size changed"));
            }
        }
        Ok(next)
    }

    /// Lit un échantillon ; dit aussi si le type de sortie a changé avec lui.
    fn read_raw(&mut self, gpu: &Gpu, allow_resize: bool) -> Result<(Next, bool), Fail> {
        match &mut self.kind {
            SourceKind::MediaFoundation { reader } => {
                let (mut flags, mut timestamp, mut sample) = (0u32, 0i64, None);
                // SAFETY : sorties locales valides ; lecture synchrone (pas de rappel).
                unsafe {
                    reader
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
                    Some(sample) => Next::Frame(Frame::from_sample(sample, timestamp / 10)),
                    None => Next::Gap,
                };
                Ok((next, type_changed))
            }
            SourceKind::AviMft { reader, decoder, draining, pending_packet, .. } => {
                loop {
                    if let Some(raw) = decoder.pull_one_output_raw(gpu, allow_resize)? {
                        return Ok((Next::Frame(Frame::from_mft(raw)), false));
                    }
                    if *draining {
                        return Ok((Next::EndOfStream, false));
                    }
                    if let Some((data, pts_us)) = pending_packet.take() {
                        if !decoder.try_push_input(&data, pts_us)? {
                            return Err(Fail::new(ErrorCode::DecoderFailed, "mft not accepting without output"));
                        }
                        continue;
                    }
                    let (mut flags, mut timestamp, mut sample) = (0u32, 0i64, None);
                    // SAFETY : sorties locales valides ; lecture synchrone d'un paquet compresse (aucun decodeur).
                    unsafe {
                        reader
                            .ReadSample(FIRST_VIDEO, 0, None, Some(&mut flags), Some(&mut timestamp), Some(&mut sample))
                            .map_err(|e| Fail::from_windows(Stage::ReadSample, "read sample", &e))?;
                    }
                    if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                        return Err(Fail::new(ErrorCode::CorruptMedia, "reader flagged an error"));
                    }
                    if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                        *draining = true;
                        decoder.begin_drain()?;
                        continue;
                    }
                    let Some(sample) = sample else {
                        return Ok((Next::Gap, false));
                    };
                    // SAFETY : lecture du tampon compresse retourne par `ReadSample`.
                    let data = unsafe { copy_sample_bytes(&sample)? };
                    if data.is_empty() {
                        return Ok((Next::Gap, false));
                    }
                    let pts_us = timestamp / 10;
                    if !decoder.try_push_input(&data, pts_us)? {
                        *pending_packet = Some((data, pts_us));
                    }
                }
            }
        }
    }
}

unsafe fn copy_sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, Fail> {
    let buffer = unsafe {
        sample
            .ConvertToContiguousBuffer()
            .map_err(|e| Fail::from_windows(Stage::ReadSample, "contiguous buffer", &e))?
    };
    let mut ptr = std::ptr::null_mut();
    let mut cur_len = 0u32;
    unsafe {
        buffer
            .Lock(&mut ptr, None, Some(&mut cur_len))
            .map_err(|e| Fail::from_windows(Stage::ReadSample, "lock sample buffer", &e))?;
    }
    if cur_len as usize > utsushi_ipc::packet::MAX_VIDEO_PACKET_LEN {
        unsafe {
            let _ = buffer.Unlock();
        }
        return Err(Fail::new(ErrorCode::LimitExceeded, "avi packet too large"));
    }
    let data = if cur_len == 0 || ptr.is_null() {
        Vec::new()
    } else {
        // SAFETY : `buffer.Lock` garantit `ptr` valide sur `cur_len` octets jusqu'a `Unlock`.
        unsafe { std::slice::from_raw_parts(ptr, cur_len as usize).to_vec() }
    };
    unsafe {
        buffer.Unlock().map_err(|e| Fail::from_windows(Stage::ReadSample, "unlock sample buffer", &e))?;
    }
    Ok(data)
}

fn read_native_info(reader: &IMFSourceReader) -> Result<(StreamInfo, Option<Region>), Fail> {
    // SAFETY : COM ; lecture seule du type natif compresse de la piste video.
    unsafe {
        let native = reader
            .GetNativeMediaType(FIRST_VIDEO, 0)
            .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "native type", &e))?;
        let size = native
            .GetUINT64(&MF_MT_FRAME_SIZE)
            .map_err(|e| Fail::from_windows(Stage::SelectDecoder, "frame size", &e))?;
        let frame = ((size >> 32) as u32, size as u32);
        let mut area = [0u8; 16];
        let aperture =
            native.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None).ok().and_then(|()| parse_aperture(&area));
        let display = display_region(frame, aperture)?;
        let matrix = native.GetUINT32(&MF_MT_YUV_MATRIX).ok().map_or(ColorMatrix::Unknown, matrix_from_mf);
        let full_range =
            native.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE).is_ok_and(|range| range as i32 == MFNominalRange_0_255.0);
        let sar = native.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO).ok().and_then(sar_from_mf);
        let rotation = native.GetUINT32(&MF_MT_VIDEO_ROTATION).ok().map_or(Rotation::Deg0, rotation_from_mf);
        let video_bitrate_bps = native.GetUINT32(&MF_MT_AVG_BITRATE).unwrap_or(0);
        Ok((
            StreamInfo { display, matrix, full_range, sar, rotation, decoder: String::new(), video_bitrate_bps },
            aperture,
        ))
    }
}

/// Verifie qu'aucune MFT de decodage video n'est presente dans le pipeline du `IMFSourceReader` (CF6-5).
fn assert_no_reader_decoder_transform(reader: &IMFSourceReader) -> Result<(), Fail> {
    let Ok(ex) = reader.cast::<IMFSourceReaderEx>() else {
        return Err(Fail::new(ErrorCode::UnsupportedFormat, "source reader ex unavailable"));
    };
    for index in 0u32..16 {
        let (mut category, mut transform) = (GUID::zeroed(), None);
        // SAFETY : COM ; sorties locales valides pendant l'appel.
        let res = unsafe { ex.GetTransformForStream(FIRST_VIDEO, index, Some(&mut category), &mut transform) };
        match res {
            Ok(()) => {
                if category == MFT_CATEGORY_VIDEO_DECODER {
                    return Err(Fail::new(ErrorCode::UnsupportedFormat, "unexpected decoder in avi source reader"));
                }
            }
            Err(e) if e.code() == MF_E_INVALIDINDEX => break,
            Err(e) => return Err(Fail::from_windows(Stage::SelectDecoder, "get transform", &e)),
        }
    }
    Ok(())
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
/// Retourne `Ok(true)` si la signature `RIFF....AVI ` a ete reconnue, `Ok(false)` pour un autre conteneur
/// d'au moins 12 octets, ou propage une erreur typee (`OpenFailed` / `CorruptMedia`) en cas d'echec de lecture
/// ou d'en-tete trop court (avant toute negociation NV12).
fn hint_bytestream_content_type(
    file: &Arc<OwnedFile>,
    bytes: &windows::Win32::Media::MediaFoundation::IMFByteStream,
) -> Result<bool, Fail> {
    let mut head = [0u8; 12];
    let read =
        file.read_at(0, &mut head).map_err(|e| Fail::from_windows(Stage::OpenReader, "read magic header", &e))?;
    if read < 12 {
        return Err(Fail::new(ErrorCode::CorruptMedia, "short file header"));
    }
    if &head[0..4] == b"RIFF" && &head[8..12] == b"AVI " {
        let attrs = bytes
            .cast::<IMFAttributes>()
            .map_err(|e| Fail::from_windows(Stage::OpenReader, "bytestream attributes", &e))?;
        // SAFETY : COM ; chaine constante statique `video/avi`, aucun chemin utilisateur (C14/C29).
        unsafe {
            attrs
                .SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/avi"))
                .map_err(|e| Fail::from_windows(Stage::OpenReader, "bytestream content type", &e))?;
        }
        return Ok(true);
    }
    Ok(false)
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
