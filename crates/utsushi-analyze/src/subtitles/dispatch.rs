//! Choix du format de sous-titres par le **contenu** (jamais par l'extension, menace 1) et branchement des analyseurs
//! disponibles (lots ST.9 et ST.14) : SRT, WebVTT, ASS/SSA et PGS (`.sup`) pour un fichier externe ; SRT, WebVTT, ASS,
//! tx3g, PGS et VobSub pour les blocs d'une piste de conteneur (le lecteur de blocs est ST.7 pour MKV, ST.8 pour MP4 :
//! ici une [`TrackData`] déjà lue).
//!
//! Aucune erreur ne porte d'extrait du fichier : un `ErrorCode` seulement.

use utsushi_ipc::limits::MAX_ASS_TRACK_TAGS;
use utsushi_ipc::{Codec, ErrorCode};

use super::ass::{AssError, parse_ass, parse_ass_header, parse_mkv_ass_block};
use super::cue::{Cue, MAX_CUE_DURATION_MS, MAX_CUES, MAX_TIME_MS};
use super::image::ImageCue;
use super::pgs::{MAX_PGS_STREAM_BYTES, PgsDecoder, PgsError, parse_pgs_sup};
use super::srt::{SrtError, parse_srt};
use super::text::{MAX_TAGS_PER_FILE, MAX_TEXT_BYTES, decode_text};
use super::tx3g;
use super::vobsub::{MAX_SUB_BYTES, VobSubDecoder, VobSubError};
use super::webvtt::{WebVttError, parse_webvtt};

/// Octets du début du fichier examinés pour reconnaître le format.
const DETECT_BYTES: usize = 4_096;
/// Lignes du début examinées pour reconnaître un SRT.
const DETECT_LINES: usize = 64;

/// Les formats que le fils sait lire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtitleFormat {
    Srt,
    WebVtt,
    Ass,
    /// Flux PGS au format `.sup` (images à palette).
    Pgs,
}

impl SubtitleFormat {
    /// Vrai pour un format dont les sous-titres sont des images (session en fenêtres de temps).
    pub fn is_image(self) -> bool {
        matches!(self, SubtitleFormat::Pgs)
    }
}

/// Reconnaît le format d'après le début du contenu : signature `PG` d'un `.sup`, `WEBVTT`, première section ASS, ou une
/// ligne de minutage SRT (`00:00:01,000 --> ...`). `None` : contenu inconnu (binaire, texte quelconque, vide).
pub fn detect_format(bytes: &[u8]) -> Option<SubtitleFormat> {
    let head = &bytes[..bytes.len().min(DETECT_BYTES)];
    if is_sup_header(head) {
        return Some(SubtitleFormat::Pgs);
    }
    // WebVTT : exactement ce que `parse_webvtt` accepte (UTF-8, BOM optionnel, `WEBVTT` en tout premier).
    let raw = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    if let Some(rest) = raw.strip_prefix(b"WEBVTT")
        && (rest.is_empty() || matches!(rest[0], b' ' | b'\t' | b'\n' | b'\r'))
    {
        return Some(SubtitleFormat::WebVtt);
    }
    let text = decode_text(head, DETECT_BYTES).ok()?;
    let text = text.trim_start_matches('\u{FEFF}').trim_start();
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    // Un script ASS commence par sa section (des commentaires `;` peuvent la précéder).
    let first = lines.clone().find(|line| !line.starts_with(';'));
    if let Some(line) = first
        && ["[Script Info]", "[V4+ Styles]", "[V4 Styles]", "[Events]"].iter().any(|h| line.eq_ignore_ascii_case(h))
    {
        return Some(SubtitleFormat::Ass);
    }
    if lines.by_ref().take(DETECT_LINES).any(is_srt_timing) {
        return Some(SubtitleFormat::Srt);
    }
    None
}

/// Une ligne de minutage SRT : `HH:MM:SS,mmm --> HH:MM:SS,mmm` (jamais une ligne de HTML ou de prose qui contient `-->`).
fn is_srt_timing(line: &str) -> bool {
    fn clock(token: &str) -> bool {
        let Some((hms, millis)) = token.split_once(',') else { return false };
        let parts: Vec<&str> = hms.split(':').collect();
        parts.len() == 3
            && parts.iter().all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
            && !millis.is_empty()
            && millis.len() <= 3
            && millis.bytes().all(|b| b.is_ascii_digit())
    }
    let Some((left, right)) = line.split_once("-->") else { return false };
    clock(left.trim()) && right.split_whitespace().next().is_some_and(clock)
}

/// `PG`, puis PTS et DTS (8 octets), puis un type de segment connu.
fn is_sup_header(head: &[u8]) -> bool {
    head.len() >= 13 && head.starts_with(b"PG") && matches!(head[10], 0x14 | 0x15 | 0x16 | 0x17 | 0x80)
}

/// Analyse un fichier texte déjà reconnu. Dépassement d'une borne : `LimitExceeded` ; tout le reste : `CorruptMedia`.
pub fn parse_text(format: SubtitleFormat, bytes: &[u8]) -> Result<Vec<Cue>, ErrorCode> {
    match format {
        SubtitleFormat::Srt => parse_srt(bytes).map_err(|e| srt_code(&e)),
        SubtitleFormat::WebVtt => parse_webvtt(bytes).map_err(|e| webvtt_code(&e)),
        SubtitleFormat::Ass => parse_ass(bytes).map_err(|e| ass_code(&e)),
        SubtitleFormat::Pgs => Err(ErrorCode::UnsupportedSubtitle),
    }
}

/// Analyse un flux `.sup` complet.
pub fn parse_images(bytes: &[u8]) -> Result<Vec<ImageCue>, ErrorCode> {
    parse_pgs_sup(bytes).map_err(|e| pgs_code(&e))
}

fn srt_code(error: &SrtError) -> ErrorCode {
    match error {
        SrtError::TooLarge
        | SrtError::TooManyCues
        | SrtError::CueTooLarge
        | SrtError::TooManyTags
        | SrtError::TagNestingTooDeep => ErrorCode::LimitExceeded,
        _ => ErrorCode::CorruptMedia,
    }
}

fn webvtt_code(error: &WebVttError) -> ErrorCode {
    match error {
        WebVttError::TooLarge
        | WebVttError::TooManyCues
        | WebVttError::CueTooLarge
        | WebVttError::TooManyTags
        | WebVttError::TagNestingTooDeep => ErrorCode::LimitExceeded,
        _ => ErrorCode::CorruptMedia,
    }
}

fn ass_code(error: &AssError) -> ErrorCode {
    match error {
        AssError::TooLarge
        | AssError::TooManyEvents
        | AssError::TooManyStyles
        | AssError::CueTooLarge
        | AssError::BraceNestingTooDeep
        | AssError::TooManyTags => ErrorCode::LimitExceeded,
        _ => ErrorCode::CorruptMedia,
    }
}

fn pgs_code(error: &PgsError) -> ErrorCode {
    match error {
        PgsError::StreamTooLarge | PgsError::BlockTooLarge => ErrorCode::LimitExceeded,
        PgsError::InvalidHeader | PgsError::TruncatedSegment => ErrorCode::CorruptMedia,
    }
}

fn vobsub_code(error: &VobSubError) -> ErrorCode {
    match error {
        VobSubError::IdxTooLarge | VobSubError::SubTooLarge | VobSubError::SpuTooLarge => ErrorCode::LimitExceeded,
        VobSubError::InvalidIdx => ErrorCode::CorruptMedia,
    }
}

// ---- Pistes de conteneur ---------------------------------------------------------------------------------------

/// Un bloc (MKV) ou un échantillon (MP4) d'une piste de sous-titres, tel que le lecteur de conteneur le rend : le
/// minutage vient du conteneur, jamais du texte.
#[derive(Clone, PartialEq, Eq)]
pub struct TrackBlock {
    pub start_ms: u64,
    /// 0 : le conteneur ne donne pas de durée (la cue est alors ignorée : le fils n'en invente pas).
    pub duration_ms: u64,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for TrackBlock {
    /// Sans le contenu du bloc (texte ou image venus du fichier, C29).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackBlock")
            .field("start_ms", &self.start_ms)
            .field("duration_ms", &self.duration_ms)
            .field("data_len", &self.data.len())
            .finish()
    }
}

/// Une piste lue par le conteneur : son codec, son en-tête de codec (le `CodecPrivate` MKV, l'en-tête ASS) et ses blocs
/// dans l'ordre du fichier.
#[derive(Clone, PartialEq, Eq)]
pub struct TrackData {
    pub codec: Codec,
    pub codec_private: Vec<u8>,
    pub blocks: Vec<TrackBlock>,
}

impl std::fmt::Debug for TrackData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackData")
            .field("codec", &self.codec)
            .field("codec_private_len", &self.codec_private.len())
            .field("blocks", &self.blocks.len())
            .finish()
    }
}

/// Ce qu'une piste donne : des cues texte, ou des cues image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrackCues {
    Text(Vec<Cue>),
    Images(Vec<ImageCue>),
}

/// Convertit les blocs d'une piste selon son codec. Un bloc invalide est ignoré sans empêcher les suivants.
pub fn track_cues(track: &TrackData) -> Result<TrackCues, ErrorCode> {
    let total: usize = track.blocks.iter().map(|b| b.data.len()).fold(0, usize::saturating_add);
    match track.codec {
        Codec::Pgs => {
            if total > MAX_PGS_STREAM_BYTES {
                return Err(ErrorCode::LimitExceeded);
            }
            // Pas de `drain_cues` en cours de route : il remettrait à zéro le budget d'octets vivants (32 Mio) et laisserait
            // une piste hostile en allouer plusieurs Gio. Le décodeur garde tout et écarte lui-même ce qui dépasse.
            let mut decoder = PgsDecoder::new();
            for block in &track.blocks {
                decoder.push_mkv_block(block.start_ms, &block.data).map_err(|e| pgs_code(&e))?;
            }
            Ok(TrackCues::Images(decoder.finish()))
        }
        Codec::VobSub => {
            if total > MAX_SUB_BYTES {
                return Err(ErrorCode::LimitExceeded);
            }
            let mut decoder = VobSubDecoder::from_codec_private(&track.codec_private).map_err(|e| vobsub_code(&e))?;
            for block in &track.blocks {
                decoder.push_mkv_block(block.start_ms, &block.data).map_err(|e| vobsub_code(&e))?;
            }
            Ok(TrackCues::Images(decoder.finish()))
        }
        Codec::Srt | Codec::WebVtt => {
            check_text_caps(track, total, MAX_CUES, b'<')?;
            Ok(TrackCues::Text(text_blocks(track)))
        }
        Codec::Ass => {
            check_ass_caps(track, total)?;
            let header = parse_ass_header(&track.codec_private).map_err(|e| ass_code(&e))?;
            let mut cues = Vec::new();
            for block in &track.blocks {
                let Some((start, end)) = block_span(block) else { continue };
                if let Ok(Some(cue)) = parse_mkv_ass_block(&block.data, start, end, &header) {
                    cues.push(cue);
                }
            }
            Ok(TrackCues::Text(cues))
        }
        Codec::Tx3g => {
            check_text_caps(track, total, MAX_CUES, 0)?;
            let cues = track
                .blocks
                .iter()
                .filter_map(|block| {
                    let (start, end) = block_span(block)?;
                    tx3g::parse_sample(&block.data, start, end)
                })
                .collect();
            Ok(TrackCues::Text(cues))
        }
        _ => Err(ErrorCode::UnsupportedSubtitle),
    }
}

/// Plafonds **cumulés sur toute la piste**, comme ceux d'un fichier externe : les analyseurs de bloc repartent de zéro à
/// chaque bloc, le total se contrôle donc ici. Octets de texte (8 Mio), nombre de blocs (`max_blocks`) et nombre de balises (au plus `MAX_TAGS_PER_FILE` ; `marker` est l'octet qui ouvre une balise
/// du format, compté largement : un octet de plus que de balises, jamais moins). Dépassement : `LimitExceeded`.
fn check_text_caps(track: &TrackData, total: usize, max_blocks: usize, marker: u8) -> Result<(), ErrorCode> {
    if total > MAX_TEXT_BYTES || track.blocks.len() > max_blocks {
        return Err(ErrorCode::LimitExceeded);
    }
    if marker != 0 {
        let markers: usize = track.blocks.iter().map(|b| b.data.iter().filter(|&&byte| byte == marker).count()).sum();
        if markers > MAX_TAGS_PER_FILE {
            return Err(ErrorCode::LimitExceeded);
        }
    }
    Ok(())
}

/// Plafonds cumulés d'une piste ASS intégrée. Les effets image par image d'un épisode dépassent ceux d'un fichier externe
/// ([`super::ass::MAX_EVENTS`], [`MAX_TAGS_PER_FILE`]) : le nombre d'événements est celui des cues du contrat.
fn check_ass_caps(track: &TrackData, total: usize) -> Result<(), ErrorCode> {
    if total > MAX_TEXT_BYTES {
        return Err(ErrorCode::LimitExceeded);
    }
    if track.blocks.len() > MAX_CUES {
        return Err(ErrorCode::SubtitleEventLimit);
    }
    let tags: usize = track.blocks.iter().map(|b| b.data.iter().filter(|&&byte| byte == b'\\').count()).sum();
    if tags > MAX_ASS_TRACK_TAGS {
        return Err(ErrorCode::SubtitleTagLimit);
    }
    Ok(())
}

/// Début et fin d'un bloc, ou `None` s'il n'a pas de durée ou sort des bornes (7 jours, 1 heure).
fn block_span(block: &TrackBlock) -> Option<(u64, u64)> {
    let end = block.start_ms.checked_add(block.duration_ms)?;
    (block.duration_ms > 0 && block.duration_ms <= MAX_CUE_DURATION_MS && end <= MAX_TIME_MS)
        .then_some((block.start_ms, end))
}

/// SRT et WebVTT d'un conteneur : chaque bloc est le texte d'une cue. Il est rejoué comme un fichier d'une seule cue
/// pour que le texte passe par les mêmes bornes, balises et assainissement que les fichiers externes.
fn text_blocks(track: &TrackData) -> Vec<Cue> {
    let vtt = track.codec == Codec::WebVtt;
    let mut cues = Vec::new();
    for block in &track.blocks {
        let Some((start, end)) = block_span(block) else { continue };
        let text = String::from_utf8_lossy(&block.data);
        // Une ligne vide terminerait la cue : elle est retirée (une ligne qui contient `-->` reste du texte).
        let body: Vec<&str> = text.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).collect();
        if body.is_empty() {
            continue;
        }
        let body = body.join("\n");
        let parsed = if vtt {
            parse_webvtt(format!("WEBVTT\n\n{} --> {}\n{body}\n", clock(start, '.'), clock(end, '.')).as_bytes())
                .map_err(drop)
        } else {
            parse_srt(format!("1\n{} --> {}\n{body}\n", clock(start, ','), clock(end, ',')).as_bytes()).map_err(drop)
        };
        if let Ok(found) = parsed {
            cues.extend(found.into_iter().take(1));
        }
    }
    cues
}

/// `HH:MM:SS<sep>mmm`.
fn clock(ms: u64, separator: char) -> String {
    format!("{:02}:{:02}:{:02}{separator}{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1_000 % 60, ms % 1_000)
}
