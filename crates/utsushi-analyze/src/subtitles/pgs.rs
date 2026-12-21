//! Decodeur PGS (Presentation Graphic Stream, Blu-ray HDMV) en Rust pur, sans dependance.
//!
//! Prend en charge :
//! - le decodage de flux `.sup` (en-tetes `"PG"` + PTS/DTS 90 kHz + segments) via [`parse_pgs_sup`] ;
//! - le decodage incremental par bloc ou segment brut (piste MKV `S_HDMV/PGS`) via [`PgsDecoder`].
//!
//! Garanties de securite (cadrage ST.5 et section 4.3) :
//! - `#![forbid(unsafe_code)]` (au niveau de la crate) ;
//! - controle des dimensions, tailles et du budget cumule de 32 Mio de pixels indexes vivants
//!   **avant** toute allocation de tampon d'image ;
//! - un ensemble d'affichage invalide est ecarte sans panique, les suivants restent lus ;
//! - aucune donnee brute du flux n'apparait dans les messages d'erreur ni dans `Debug`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::image::{
    ImageCue, MAX_IMAGE_DIM as MAX_IMAGE_DIM_U32, PalettedImage, Rgba, SubtitleRect, is_track_partially_read,
};
pub use super::image::{MAX_CUE_DURATION_MS, MAX_IMAGE_PIXELS, MAX_IMAGES_PER_CUE, MAX_PALETTE_ENTRIES, MAX_TIME_MS};

/// Taille maximale d'un bloc / ensemble d'affichage PGS (1 Mio, section 4.3).
pub const MAX_PGS_BLOCK_BYTES: usize = 1024 * 1024;
/// Volume maximal d'octets lus sur un flux / une fenetre PGS (64 Mio, section 4.3).
pub const MAX_PGS_STREAM_BYTES: usize = 64 * 1024 * 1024;
/// Budget cumule maximal d'octets de pixels indexes et palettes vivants (epoque + cues retenues, 32 Mio, section 4.3).
pub const MAX_LIVE_INDEXED_BYTES: usize = 32 * 1024 * 1024;
/// Plafond cumule maximal d'octets de pixels indexes et palettes emis sur toute la duree de vie
/// d'un [`PgsDecoder`] (64 Mio), jamais remis a zero par [`PgsDecoder::drain_cues`].
pub const MAX_TOTAL_EMITTED_BYTES: usize = 64 * 1024 * 1024;
const PALETTE_ENTRY_BYTES: usize = 4;
const EPOCH_PALETTE_BYTES: usize = MAX_PALETTE_ENTRIES * PALETTE_ENTRY_BYTES;
/// Dimension maximale (largeur ou hauteur) d'une image ou d'un canevas PGS (section 4.3).
pub const MAX_IMAGE_DIM: u16 = 4_096;
const _: () = assert!(MAX_IMAGE_DIM as u32 == MAX_IMAGE_DIM_U32);
/// Nombre maximal de fenetres dans un WDS (hors perimetre ST.5 : > 2).
pub const MAX_WINDOWS: usize = 2;
/// Nombre maximal d'objets dans un PCS.
pub const MAX_COMPOSITION_OBJECTS: usize = 8;
/// Nombre maximal d'objets stockes simultanement dans une epoque.
pub const MAX_EPOCH_OBJECTS: usize = 64;
/// Nombre maximal de palettes stockees simultanement dans une epoque.
pub const MAX_EPOCH_PALETTES: usize = 8;
/// Nombre maximal de cues d'images produites sur un flux.
pub const MAX_IMAGE_CUES: usize = 50_000;
/// Duree de repli d'une cue non fermee en fin de flux (5 secondes).
const DEFAULT_OPEN_CUE_DURATION_MS: u64 = 5_000;

/// Type de segment PGS : Palette Definition Segment.
pub const SEG_PDS: u8 = 0x14;
/// Type de segment PGS : Object Definition Segment.
pub const SEG_ODS: u8 = 0x15;
/// Type de segment PGS : Presentation Composition Segment.
pub const SEG_PCS: u8 = 0x16;
/// Type de segment PGS : Window Definition Segment.
pub const SEG_WDS: u8 = 0x17;
/// Type de segment PGS : End of Display Set Segment.
pub const SEG_END: u8 = 0x80;

const COMP_STATE_NORMAL: u8 = 0x00;
const COMP_STATE_ACQUISITION: u8 = 0x40;
const COMP_STATE_EPOCH_START: u8 = 0x80;

const ODS_FLAG_LAST: u8 = 0x40;
const ODS_FLAG_FIRST: u8 = 0x80;

/// Erreur typee du decodeur PGS. Aucun message ne contient de donnees issues du flux.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgsError {
    /// Flux au-dela de [`MAX_PGS_STREAM_BYTES`].
    StreamTooLarge,
    /// Bloc ou segment au-dela de [`MAX_PGS_BLOCK_BYTES`].
    BlockTooLarge,
    /// En-tete `.sup` invalide (signature `"PG"` absente).
    InvalidHeader,
    /// Segment tronque ou longueur depassant la fin du flux.
    TruncatedSegment,
}

impl fmt::Display for PgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            PgsError::StreamTooLarge => "le flux PGS depasse le volume maximal autorise",
            PgsError::BlockTooLarge => "un bloc PGS depasse la taille maximale autorisee",
            PgsError::InvalidHeader => "en-tete de segment PGS invalide",
            PgsError::TruncatedSegment => "segment PGS tronque",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for PgsError {}

/// Convertit une entree de palette YCbCr (BT.709, plage studio 16..235 / 16..240) avec transparence
/// en couleur RGBA8 premultipliee (`r, g, b <= a`).
#[must_use]
pub fn ycbcr_to_rgba_premultiplied(y: u8, cr: u8, cb: u8, alpha: u8) -> Rgba {
    if alpha == 0 {
        return Rgba::default();
    }
    let y_s = (f64::from(y) - 16.0) * (255.0 / 219.0);
    let cb_s = f64::from(cb) - 128.0;
    let cr_s = f64::from(cr) - 128.0;

    // Coefficients ITU-R BT.709 (Kr = 0.2126, Kb = 0.0722) sur plage chroma 224.
    let r = (y_s + 1.792_741_071_428_571_4 * cr_s).clamp(0.0, 255.0).round() as u8;
    let g = (y_s - 0.213_248_614_273_729_63 * cb_s - 0.532_909_328_559_444 * cr_s).clamp(0.0, 255.0).round() as u8;
    let b = (y_s + 2.112_401_785_714_285_4 * cb_s).clamp(0.0, 255.0).round() as u8;

    let a = u16::from(alpha);
    let pr = ((u16::from(r) * a + 127) / 255) as u8;
    let pg = ((u16::from(g) * a + 127) / 255) as u8;
    let pb = ((u16::from(b) * a + 127) / 255) as u8;
    Rgba { r: pr, g: pg, b: pb, a: alpha }
}

#[derive(Clone)]
struct PgsPalette {
    entries: [Rgba; MAX_PALETTE_ENTRIES],
    defined: [bool; MAX_PALETTE_ENTRIES],
}

impl Default for PgsPalette {
    fn default() -> Self {
        let mut defined = [false; MAX_PALETTE_ENTRIES];
        // En PGS (HDMV Blu-ray), les index 0x00 et 0xFF sont transparents par defaut si absents de la PDS.
        defined[0] = true;
        defined[255] = true;
        Self { entries: [Rgba::default(); MAX_PALETTE_ENTRIES], defined }
    }
}

#[derive(Clone)]
struct DecodedObject {
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}

struct PendingOds {
    version: u8,
    width: u16,
    height: u16,
    expected_rle_len: usize,
    rle_data: Vec<u8>,
    complete: bool,
}

#[derive(Clone, Copy)]
struct CompositionObject {
    object_id: u16,
    window_id: u8,
    x: u16,
    y: u16,
    crop: Option<(u16, u16, u16, u16)>,
}

struct ParsedPcs {
    pts_ms: u64,
    canvas_width: u16,
    canvas_height: u16,
    state: u8,
    palette_id: u8,
    objects: Vec<CompositionObject>,
}

#[derive(Default)]
struct EpochState {
    palettes: BTreeMap<u8, PgsPalette>,
    windows: BTreeSet<u8>,
    objects: BTreeMap<u16, DecodedObject>,
    objects_bytes: usize,
}

impl EpochState {
    fn clear(&mut self) {
        self.palettes.clear();
        self.windows.clear();
        self.objects.clear();
        self.objects_bytes = 0;
    }

    fn remove_object(&mut self, obj_id: u16) {
        if let Some(old) = self.objects.remove(&obj_id) {
            self.objects_bytes = self.objects_bytes.saturating_sub(old.pixels.len());
        }
    }

    fn insert_object(&mut self, obj_id: u16, obj: DecodedObject) {
        let new_len = obj.pixels.len();
        if let Some(old) = self.objects.insert(obj_id, obj) {
            self.objects_bytes = self.objects_bytes.saturating_sub(old.pixels.len());
        }
        self.objects_bytes = self.objects_bytes.saturating_add(new_len);
    }

    fn live_bytes(&self) -> usize {
        self.objects_bytes.saturating_add(self.palettes.len().saturating_mul(EPOCH_PALETTE_BYTES))
    }
}

#[derive(Default)]
struct DisplaySetBuilder {
    active: bool,
    invalid: bool,
    bytes: usize,
    pending_rle_expected_bytes: usize,
    pcs: Option<ParsedPcs>,
    windows: BTreeSet<u8>,
    palettes: BTreeMap<u8, PgsPalette>,
    pending_ods: BTreeMap<u16, PendingOds>,
}

impl DisplaySetBuilder {
    fn reset(&mut self) {
        self.active = false;
        self.invalid = false;
        self.bytes = 0;
        self.pending_rle_expected_bytes = 0;
        self.pcs = None;
        self.windows.clear();
        self.palettes.clear();
        self.pending_ods.clear();
    }
}

fn cue_live_bytes(cue: &ImageCue) -> usize {
    cue.images
        .iter()
        .map(|img| img.pixels.len().saturating_add(img.palette.len().saturating_mul(PALETTE_ENTRY_BYTES)))
        .sum()
}

/// Decodeur PGS incremental par segments ou blocs d'ensemble d'affichage.
pub struct PgsDecoder {
    epoch: EpochState,
    ds: DisplaySetBuilder,
    cues: Vec<ImageCue>,
    cues_indexed_bytes: usize,
    total_emitted_bytes: usize,
    emitted_cues: usize,
    open_cue: Option<ImageCue>,
    open_cue_indexed_bytes: usize,
    total_bytes_read: usize,
    discarded_display_sets: u64,
    budget_discarded_display_sets: u64,
    dropped_cues: u64,
}

impl Default for PgsDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for PgsDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgsDecoder")
            .field("cues_len", &self.cues.len())
            .field("emitted_cues", &self.emitted_cues)
            .field("has_open_cue", &self.open_cue.is_some())
            .field("live_indexed_bytes", &self.live_indexed_bytes())
            .field("total_emitted_bytes", &self.total_emitted_bytes)
            .field("total_bytes_read", &self.total_bytes_read)
            .field("discarded_display_sets", &self.discarded_display_sets)
            .field("budget_discarded_display_sets", &self.budget_discarded_display_sets)
            .field("dropped_cues", &self.dropped_cues)
            .finish()
    }
}

impl PgsDecoder {
    /// Cree un decodeur PGS neuf.
    #[must_use]
    pub fn new() -> Self {
        Self {
            epoch: EpochState::default(),
            ds: DisplaySetBuilder::default(),
            cues: Vec::new(),
            cues_indexed_bytes: 0,
            total_emitted_bytes: 0,
            emitted_cues: 0,
            open_cue: None,
            open_cue_indexed_bytes: 0,
            total_bytes_read: 0,
            discarded_display_sets: 0,
            budget_discarded_display_sets: 0,
            dropped_cues: 0,
        }
    }

    /// Nombre d'ensembles d'affichage invalides ou hors budget ecartes depuis le debut du flux.
    #[must_use]
    pub fn discarded_display_sets(&self) -> u64 {
        self.discarded_display_sets
    }

    /// Nombre d'ensembles d'affichage ecartes pour depassement du budget memoire vivant
    /// ([`MAX_LIVE_INDEXED_BYTES`]) ou du plafond cumule global ([`MAX_TOTAL_EMITTED_BYTES`]).
    #[must_use]
    pub fn budget_discarded_display_sets(&self) -> u64 {
        self.budget_discarded_display_sets
    }

    /// Nombre de cues ignorees apres atteinte du plafond [`MAX_IMAGE_CUES`].
    #[must_use]
    pub fn dropped_cues(&self) -> u64 {
        self.dropped_cues
    }

    /// Indique si le flux n'a ete lu que partiellement (depassement de budget memoire ou de [`MAX_IMAGE_CUES`]).
    #[must_use]
    pub fn is_partially_read(&self) -> bool {
        is_track_partially_read(self.budget_discarded_display_sets, self.dropped_cues)
    }

    /// Nombre total d'octets de pixels indexes et palettes actuellement vivants (epoque + cues retenues).
    #[must_use]
    pub fn live_indexed_bytes(&self) -> usize {
        self.epoch.live_bytes().saturating_add(self.cues_indexed_bytes).saturating_add(self.open_cue_indexed_bytes)
    }

    /// Nombre cumule d'octets de pixels indexes et palettes emis sur toute la duree de vie du
    /// decodeur (jamais remis a zero par [`Self::drain_cues`]).
    #[must_use]
    pub fn total_emitted_bytes(&self) -> usize {
        self.total_emitted_bytes
    }

    /// Vide et renvoie les cues terminees deja accumulees, liberant leurs octets du budget vivant.
    ///
    /// **Contrat d'appel** : cette methode ne doit etre appelee **que si l'appelant libere aussitot**
    /// les cues livrees (par exemple apres envoi IPC ou rendu), sans les re-accumuler en memoire.
    ///
    /// La cue eventuellement encore ouverte (en attente de son instant de fin) reste dans le decodeur.
    /// Les plafonds cumules [`MAX_IMAGE_CUES`], [`MAX_PGS_STREAM_BYTES`] et [`MAX_TOTAL_EMITTED_BYTES`]
    /// (64 Mio) restent appliques sur toute la duree de vie du decodeur et ne sont jamais remis a zero
    /// par cet appel ; seul le budget vivant [`MAX_LIVE_INDEXED_BYTES`] est libere des octets des cues
    /// rendues.
    #[must_use]
    pub fn drain_cues(&mut self) -> Vec<ImageCue> {
        self.cues_indexed_bytes = 0;
        std::mem::take(&mut self.cues)
    }

    /// Injecte un segment PGS brut (tel que contenu dans un bloc MKV `S_HDMV/PGS` ou un `.sup`).
    pub fn push_segment(&mut self, pts_ms: u64, segment_type: u8, payload: &[u8]) -> Result<(), PgsError> {
        if payload.len() > MAX_PGS_BLOCK_BYTES {
            return Err(PgsError::BlockTooLarge);
        }
        let next_total = self.total_bytes_read.saturating_add(payload.len());
        if next_total > MAX_PGS_STREAM_BYTES {
            return Err(PgsError::StreamTooLarge);
        }
        self.total_bytes_read = next_total;

        if segment_type == SEG_PCS {
            if self.ds.active {
                // Un nouvel ensemble d'affichage commence sans END du precedent : on ecarte l'incomplet.
                self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
                self.ds.reset();
            }
            self.ds.active = true;
            self.ds.bytes = payload.len();
            if pts_ms > MAX_TIME_MS {
                self.ds.invalid = true;
                return Ok(());
            }
            match parse_pcs(pts_ms, payload) {
                Some(pcs) => self.ds.pcs = Some(pcs),
                None => self.ds.invalid = true,
            }
            return Ok(());
        }

        if segment_type == SEG_END {
            if !payload.is_empty() {
                self.ds.invalid = true;
            }
            self.finalize_display_set();
            return Ok(());
        }

        if !self.ds.active {
            // Segment orphelin hors d'un ensemble d'affichage (pas de PCS) : ignore.
            return Ok(());
        }

        self.ds.bytes = self.ds.bytes.saturating_add(payload.len());
        if self.ds.bytes > MAX_PGS_BLOCK_BYTES {
            self.ds.invalid = true;
            return Ok(());
        }

        if self.ds.invalid {
            return Ok(());
        }

        let Some(pcs) = self.ds.pcs.as_ref() else {
            self.ds.invalid = true;
            return Ok(());
        };
        let (canvas_w, canvas_h) = (pcs.canvas_width, pcs.canvas_height);

        match segment_type {
            SEG_WDS => {
                if !parse_wds(payload, canvas_w, canvas_h, &mut self.ds.windows) {
                    self.ds.invalid = true;
                }
            }
            SEG_PDS => {
                if !parse_pds(payload, &mut self.ds.palettes) {
                    self.ds.invalid = true;
                }
            }
            SEG_ODS => {
                if !parse_ods(payload, &mut self.ds.pending_ods, &mut self.ds.pending_rle_expected_bytes) {
                    self.ds.invalid = true;
                }
            }
            _ => {
                // Type de segment inconnu : ensemble d'affichage ecarte par prudence.
                self.ds.invalid = true;
            }
        }
        Ok(())
    }

    /// Injecte un bloc MKV `S_HDMV/PGS` contenant une suite de segments bruts `(type: u8, len: u16, payload)`
    /// associes a un meme horodatage `pts_ms`.
    pub fn push_mkv_block(&mut self, pts_ms: u64, block: &[u8]) -> Result<(), PgsError> {
        if block.len() > MAX_PGS_BLOCK_BYTES {
            return Err(PgsError::BlockTooLarge);
        }
        if self.total_bytes_read.saturating_add(block.len()) > MAX_PGS_STREAM_BYTES {
            return Err(PgsError::StreamTooLarge);
        }

        let mut pos = 0usize;
        while pos < block.len() {
            if block.len() - pos < 3 {
                self.discard_active_display_set();
                return Ok(());
            }
            let seg_type = block[pos];
            let seg_len = usize::from(u16::from_be_bytes([block[pos + 1], block[pos + 2]]));
            pos += 3;
            if block.len() - pos < seg_len {
                self.discard_active_display_set();
                return Ok(());
            }
            let payload = &block[pos..pos + seg_len];
            pos += seg_len;
            self.push_segment(pts_ms, seg_type, payload)?;
        }
        Ok(())
    }

    /// Termine le flux et renvoie les cues d'images restantes (non encore videes par [`Self::drain_cues`]).
    #[must_use]
    pub fn finish(mut self) -> Vec<ImageCue> {
        if let Some(mut cue) = self.open_cue.take() {
            let cue_bytes = self.open_cue_indexed_bytes;
            self.open_cue_indexed_bytes = 0;
            let fallback_end = cue.start_ms.saturating_add(DEFAULT_OPEN_CUE_DURATION_MS).min(MAX_TIME_MS);
            if fallback_end > cue.start_ms {
                if self.emitted_cues < MAX_IMAGE_CUES {
                    cue.end_ms = fallback_end;
                    self.cues.push(cue);
                    self.emitted_cues = self.emitted_cues.saturating_add(1);
                    self.cues_indexed_bytes = self.cues_indexed_bytes.saturating_add(cue_bytes);
                    self.total_emitted_bytes = self.total_emitted_bytes.saturating_add(cue_bytes);
                } else {
                    self.dropped_cues = self.dropped_cues.saturating_add(1);
                }
            }
        }
        self.cues
    }

    fn discard_active_display_set(&mut self) {
        if self.ds.active {
            self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
            self.ds.reset();
        }
    }

    fn discard_budget_display_set(&mut self) {
        if self.ds.active {
            self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
            self.budget_discarded_display_sets = self.budget_discarded_display_sets.saturating_add(1);
            self.ds.reset();
        }
    }

    fn close_open_cue(&mut self, end_ms: u64) {
        let Some(mut cue) = self.open_cue.take() else {
            return;
        };
        let cue_bytes = self.open_cue_indexed_bytes;
        self.open_cue_indexed_bytes = 0;
        if end_ms <= cue.start_ms {
            // Horodatage non croissant : la cue precedente n'a pas de duree positive, on l'ecarte.
            return;
        }
        let clamped_end = end_ms.min(cue.start_ms.saturating_add(MAX_CUE_DURATION_MS)).min(MAX_TIME_MS);
        if clamped_end <= cue.start_ms {
            return;
        }
        if self.emitted_cues >= MAX_IMAGE_CUES {
            self.dropped_cues = self.dropped_cues.saturating_add(1);
            return;
        }
        cue.end_ms = clamped_end;
        self.cues.push(cue);
        self.emitted_cues = self.emitted_cues.saturating_add(1);
        self.cues_indexed_bytes = self.cues_indexed_bytes.saturating_add(cue_bytes);
        self.total_emitted_bytes = self.total_emitted_bytes.saturating_add(cue_bytes);
    }

    fn finalize_display_set(&mut self) {
        if !self.ds.active {
            return;
        }

        if self.ds.invalid {
            self.discard_active_display_set();
            return;
        }

        let Some(pcs) = self.ds.pcs.take() else {
            self.discard_active_display_set();
            return;
        };

        let is_epoch_start = pcs.state == COMP_STATE_EPOCH_START;

        // Phase 1 (atomique, sans mutation ni allocation) : verifier toutes les bornes, le RLE et le budget 32 Mio.
        let final_windows = if is_epoch_start {
            self.ds.windows.len()
        } else {
            let added = self.ds.windows.iter().filter(|id| !self.epoch.windows.contains(id)).count();
            self.epoch.windows.len().saturating_add(added)
        };
        if final_windows > MAX_WINDOWS {
            self.discard_active_display_set();
            return;
        }

        let final_palettes = if is_epoch_start {
            self.ds.palettes.len()
        } else {
            let added = self.ds.palettes.keys().filter(|id| !self.epoch.palettes.contains_key(id)).count();
            self.epoch.palettes.len().saturating_add(added)
        };
        if final_palettes > MAX_EPOCH_PALETTES {
            self.discard_active_display_set();
            return;
        }

        let final_objects = if is_epoch_start {
            self.ds.pending_ods.len()
        } else {
            let added = self.ds.pending_ods.keys().filter(|id| !self.epoch.objects.contains_key(id)).count();
            self.epoch.objects.len().saturating_add(added)
        };
        if final_objects > MAX_EPOCH_OBJECTS {
            self.discard_active_display_set();
            return;
        }

        let mut new_ods_bytes = 0usize;
        for pending in self.ds.pending_ods.values() {
            if !pending.complete || pending.rle_data.len() != pending.expected_rle_len {
                self.discard_active_display_set();
                return;
            }
            let Some(area) = check_dimensions(pending.width, pending.height) else {
                self.discard_active_display_set();
                return;
            };
            if !validate_rle(&pending.rle_data, pending.width, pending.height) {
                self.discard_active_display_set();
                return;
            }
            let Some(next) = new_ods_bytes.checked_add(area) else {
                self.discard_budget_display_set();
                return;
            };
            new_ods_bytes = next;
        }

        let kept_epoch_bytes = if is_epoch_start {
            0
        } else {
            let replaced: usize = self
                .ds
                .pending_ods
                .keys()
                .filter_map(|id| self.epoch.objects.get(id))
                .map(|obj| obj.pixels.len())
                .sum();
            self.epoch.objects_bytes.saturating_sub(replaced)
        };
        let projected_epoch_palettes_bytes = final_palettes.saturating_mul(EPOCH_PALETTE_BYTES);
        let Some(projected_epoch_bytes) =
            kept_epoch_bytes.checked_add(new_ods_bytes).and_then(|v| v.checked_add(projected_epoch_palettes_bytes))
        else {
            self.discard_budget_display_set();
            return;
        };

        let will_keep_open_cue = self.open_cue.as_ref().is_some_and(|cue| {
            if pcs.pts_ms <= cue.start_ms || self.emitted_cues >= MAX_IMAGE_CUES {
                return false;
            }
            let clamped_end = pcs.pts_ms.min(cue.start_ms.saturating_add(MAX_CUE_DURATION_MS)).min(MAX_TIME_MS);
            clamped_end > cue.start_ms
        });
        let projected_emitted_cues = self.emitted_cues.saturating_add(usize::from(will_keep_open_cue));
        let projected_cues_bytes = if will_keep_open_cue {
            self.cues_indexed_bytes.saturating_add(self.open_cue_indexed_bytes)
        } else {
            self.cues_indexed_bytes
        };

        let composed_cue_bytes = if pcs.objects.is_empty() || projected_emitted_cues >= MAX_IMAGE_CUES {
            0
        } else {
            estimate_composed_cue_bytes(&pcs, &self.ds.pending_ods, &self.epoch, is_epoch_start)
                .map(|area| area.saturating_add(EPOCH_PALETTE_BYTES))
                .unwrap_or(0)
        };

        let Some(projected_total) =
            projected_cues_bytes.checked_add(projected_epoch_bytes).and_then(|v| v.checked_add(composed_cue_bytes))
        else {
            self.discard_budget_display_set();
            return;
        };
        if projected_total > MAX_LIVE_INDEXED_BYTES {
            self.discard_budget_display_set();
            return;
        }

        // Controle du plafond cumule global (64 Mio, jamais remis a zero par `drain_cues()`) avant toute allocation.
        let open_cue_to_commit = if will_keep_open_cue { self.open_cue_indexed_bytes } else { 0 };
        let Some(projected_emitted_bytes) =
            self.total_emitted_bytes.checked_add(open_cue_to_commit).and_then(|v| v.checked_add(composed_cue_bytes))
        else {
            self.discard_budget_display_set();
            return;
        };
        if projected_emitted_bytes > MAX_TOTAL_EMITTED_BYTES {
            self.discard_budget_display_set();
            return;
        }

        // Phase 2 : toutes les bornes et le budget sont valides ; fermer la cue ouverte puis appliquer l'epoque.
        self.close_open_cue(pcs.pts_ms);

        let ds_windows = std::mem::take(&mut self.ds.windows);
        let ds_palettes = std::mem::take(&mut self.ds.palettes);
        let ds_pending_ods = std::mem::take(&mut self.ds.pending_ods);
        self.ds.reset();

        if is_epoch_start {
            self.epoch.clear();
        } else {
            // Liberer les objets remplaces avant d'allouer les nouveaux pour rester sous 32 Mio en pointe.
            for &obj_id in ds_pending_ods.keys() {
                self.epoch.remove_object(obj_id);
            }
        }

        for win_id in ds_windows {
            self.epoch.windows.insert(win_id);
        }
        for (pal_id, pal) in ds_palettes {
            self.epoch.palettes.insert(pal_id, pal);
        }
        for (obj_id, pending) in ds_pending_ods {
            let remaining = MAX_LIVE_INDEXED_BYTES.saturating_sub(self.live_indexed_bytes());
            let Some(pixels) = decode_rle(&pending.rle_data, pending.width, pending.height, remaining) else {
                self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
                self.budget_discarded_display_sets = self.budget_discarded_display_sets.saturating_add(1);
                return;
            };
            self.epoch.insert_object(obj_id, DecodedObject { width: pending.width, height: pending.height, pixels });
        }

        if pcs.objects.is_empty() {
            // Effacement d'ecran (critere 5.2).
            return;
        }

        if self.emitted_cues >= MAX_IMAGE_CUES {
            self.dropped_cues = self.dropped_cues.saturating_add(1);
            return;
        }

        let remaining_live = MAX_LIVE_INDEXED_BYTES.saturating_sub(self.live_indexed_bytes());
        let remaining_total = MAX_TOTAL_EMITTED_BYTES.saturating_sub(self.total_emitted_bytes);
        let remaining = remaining_live.min(remaining_total);
        match compose_cue(&pcs, &self.epoch, remaining) {
            ComposeResult::Ok(cue) => {
                self.open_cue_indexed_bytes = cue_live_bytes(&cue);
                self.open_cue = Some(cue);
            }
            ComposeResult::BudgetExceeded => {
                self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
                self.budget_discarded_display_sets = self.budget_discarded_display_sets.saturating_add(1);
            }
            ComposeResult::Invalid => {
                self.discarded_display_sets = self.discarded_display_sets.saturating_add(1);
            }
        }
    }
}

/// Analyse un flux PGS complet au format `.sup` (segments prefixes par `"PG"`, PTS, DTS).
///
/// Le budget cumule de 32 Mio ([`MAX_LIVE_INDEXED_BYTES`]) s'applique a tout ce qui est garde en
/// memoire d'un seul coup. Pour un flux long depassant ce volume d'images decodees, utiliser
/// [`PgsDecoder`] et appeler [`PgsDecoder::drain_cues`] au fil de l'eau afin de liberer les cues
/// deja livrees du budget vivant.
pub fn parse_pgs_sup(data: &[u8]) -> Result<Vec<ImageCue>, PgsError> {
    if data.len() > MAX_PGS_STREAM_BYTES {
        return Err(PgsError::StreamTooLarge);
    }
    if data.is_empty() {
        return Ok(Vec::new());
    }

    let mut decoder = PgsDecoder::new();
    let mut pos = 0usize;
    while pos < data.len() {
        if data.len() - pos < 13 {
            decoder.discard_active_display_set();
            if pos == 0 {
                return Err(PgsError::TruncatedSegment);
            }
            break;
        }
        if &data[pos..pos + 2] != b"PG" {
            decoder.discard_active_display_set();
            return Err(PgsError::InvalidHeader);
        }
        let pts_90k = u32::from_be_bytes([data[pos + 2], data[pos + 3], data[pos + 4], data[pos + 5]]);
        // DTS (octets 6..10) ignore pour le minutage d'affichage.
        let seg_type = data[pos + 10];
        let seg_len = usize::from(u16::from_be_bytes([data[pos + 11], data[pos + 12]]));
        pos += 13;

        if data.len() - pos < seg_len {
            decoder.discard_active_display_set();
            break;
        }

        let pts_ms = u64::from(pts_90k) / 90;
        let payload = &data[pos..pos + seg_len];
        pos += seg_len;

        decoder.push_segment(pts_ms, seg_type, payload)?;
    }

    Ok(decoder.finish())
}

fn check_dimensions(width: u16, height: u16) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    let area = usize::from(width).checked_mul(usize::from(height))?;
    if area > MAX_IMAGE_PIXELS {
        return None;
    }
    Some(area)
}

fn parse_pcs(pts_ms: u64, payload: &[u8]) -> Option<ParsedPcs> {
    if payload.len() < 11 {
        return None;
    }
    let canvas_width = u16::from_be_bytes([payload[0], payload[1]]);
    let canvas_height = u16::from_be_bytes([payload[2], payload[3]]);
    check_dimensions(canvas_width, canvas_height)?;

    // payload[4] = frame rate, payload[5..7] = composition_number
    let state = payload[7];
    if state != COMP_STATE_NORMAL && state != COMP_STATE_ACQUISITION && state != COMP_STATE_EPOCH_START {
        return None;
    }
    let palette_update_flag = payload[8];
    if palette_update_flag != 0x00 && palette_update_flag != 0x80 {
        return None;
    }
    let palette_id = payload[9];
    let num_objects = usize::from(payload[10]);
    if num_objects > MAX_COMPOSITION_OBJECTS {
        return None;
    }

    let mut pos = 11usize;
    let mut objects = Vec::with_capacity(num_objects);
    for _ in 0..num_objects {
        if payload.len() - pos < 8 {
            return None;
        }
        let object_id = u16::from_be_bytes([payload[pos], payload[pos + 1]]);
        let window_id = payload[pos + 2];
        let cropped_flag = payload[pos + 3];
        let x = u16::from_be_bytes([payload[pos + 4], payload[pos + 5]]);
        let y = u16::from_be_bytes([payload[pos + 6], payload[pos + 7]]);
        pos += 8;

        let crop = match cropped_flag {
            0x00 => None,
            0x40 => {
                if payload.len() - pos < 8 {
                    return None;
                }
                let cx = u16::from_be_bytes([payload[pos], payload[pos + 1]]);
                let cy = u16::from_be_bytes([payload[pos + 2], payload[pos + 3]]);
                let cw = u16::from_be_bytes([payload[pos + 4], payload[pos + 5]]);
                let ch = u16::from_be_bytes([payload[pos + 6], payload[pos + 7]]);
                pos += 8;
                check_dimensions(cw, ch)?;
                Some((cx, cy, cw, ch))
            }
            _ => return None,
        };

        objects.push(CompositionObject { object_id, window_id, x, y, crop });
    }

    if pos != payload.len() {
        return None;
    }

    Some(ParsedPcs { pts_ms, canvas_width, canvas_height, state, palette_id, objects })
}

fn parse_wds(payload: &[u8], canvas_w: u16, canvas_h: u16, out: &mut BTreeSet<u8>) -> bool {
    if payload.is_empty() {
        return false;
    }
    let count = usize::from(payload[0]);
    if count > MAX_WINDOWS || payload.len() != 1 + count * 9 {
        return false;
    }
    let mut pos = 1usize;
    for _ in 0..count {
        let win_id = payload[pos];
        let x = u16::from_be_bytes([payload[pos + 1], payload[pos + 2]]);
        let y = u16::from_be_bytes([payload[pos + 3], payload[pos + 4]]);
        let width = u16::from_be_bytes([payload[pos + 5], payload[pos + 6]]);
        let height = u16::from_be_bytes([payload[pos + 7], payload[pos + 8]]);
        pos += 9;

        if x.checked_add(width).is_none_or(|end| end > canvas_w)
            || y.checked_add(height).is_none_or(|end| end > canvas_h)
        {
            return false;
        }
        if !out.contains(&win_id) && out.len() >= MAX_WINDOWS {
            return false;
        }
        out.insert(win_id);
    }
    true
}

fn parse_pds(payload: &[u8], out: &mut BTreeMap<u8, PgsPalette>) -> bool {
    if payload.len() < 2 || !(payload.len() - 2).is_multiple_of(5) {
        return false;
    }
    let palette_id = payload[0];
    // payload[1] = palette_version
    if !out.contains_key(&palette_id) && out.len() >= MAX_EPOCH_PALETTES {
        return false;
    }

    let mut palette = PgsPalette::default();
    for &[id, y, cr, cb, alpha] in payload[2..].as_chunks::<5>().0 {
        let idx = usize::from(id);
        palette.entries[idx] = ycbcr_to_rgba_premultiplied(y, cr, cb, alpha);
        palette.defined[idx] = true;
    }
    out.insert(palette_id, palette);
    true
}

fn parse_ods(
    payload: &[u8],
    pending_map: &mut BTreeMap<u16, PendingOds>,
    pending_rle_expected_bytes: &mut usize,
) -> bool {
    if payload.len() < 4 {
        return false;
    }
    let object_id = u16::from_be_bytes([payload[0], payload[1]]);
    let version = payload[2];
    let flags = payload[3];
    if flags & !(ODS_FLAG_FIRST | ODS_FLAG_LAST) != 0 {
        return false;
    }
    let is_first = (flags & ODS_FLAG_FIRST) != 0;
    let is_last = (flags & ODS_FLAG_LAST) != 0;

    if is_first {
        if payload.len() < 11 {
            return false;
        }
        if pending_map.contains_key(&object_id) {
            // Fragments en double / chevauchants pour le meme objet dans le meme display set.
            return false;
        }
        if pending_map.len() >= MAX_EPOCH_OBJECTS {
            return false;
        }
        let data_len = ((usize::from(payload[4])) << 16) | ((usize::from(payload[5])) << 8) | usize::from(payload[6]);
        if !(4..=MAX_PGS_BLOCK_BYTES).contains(&data_len) {
            return false;
        }
        let width = u16::from_be_bytes([payload[7], payload[8]]);
        let height = u16::from_be_bytes([payload[9], payload[10]]);
        // Controle des dimensions AVANT toute allocation.
        if check_dimensions(width, height).is_none() {
            return false;
        }
        let expected_rle_len = data_len - 4;
        let Some(next_expected) = pending_rle_expected_bytes.checked_add(expected_rle_len) else {
            return false;
        };
        if next_expected > MAX_PGS_BLOCK_BYTES {
            return false;
        }
        let frag = &payload[11..];
        if frag.len() > expected_rle_len {
            return false;
        }
        if is_last && frag.len() != expected_rle_len {
            return false;
        }

        // Ne jamais pre-reserver `expected_rle_len` sur la seule foi de l'en-tete ODS.
        let mut rle_data = Vec::new();
        rle_data.extend_from_slice(frag);
        *pending_rle_expected_bytes = next_expected;
        pending_map
            .insert(object_id, PendingOds { version, width, height, expected_rle_len, rle_data, complete: is_last });
        true
    } else {
        let Some(entry) = pending_map.get_mut(&object_id) else {
            return false;
        };
        if entry.complete || entry.version != version {
            return false;
        }
        let frag = &payload[4..];
        let Some(new_len) = entry.rle_data.len().checked_add(frag.len()) else {
            return false;
        };
        if new_len > entry.expected_rle_len {
            // Fragments chevauchants / depassant la longueur annoncee.
            return false;
        }
        entry.rle_data.extend_from_slice(frag);
        if is_last {
            if entry.rle_data.len() != entry.expected_rle_len {
                return false;
            }
            entry.complete = true;
        }
        true
    }
}

/// Parcourt un tampon RLE PGS ; si `out` est `None`, valide sans allouer de memoire.
fn run_rle(rle: &[u8], width: u16, height: u16, mut out: Option<&mut [u8]>) -> bool {
    if check_dimensions(width, height).is_none() {
        return false;
    }
    let w = usize::from(width);
    let h = usize::from(height);

    let mut i = 0usize;
    let mut row = 0usize;
    let mut col = 0usize;

    while i < rle.len() {
        let b0 = rle[i];
        i += 1;
        if b0 != 0 {
            if row >= h || col >= w {
                return false;
            }
            if let Some(pixels) = out.as_deref_mut() {
                pixels[row * w + col] = b0;
            }
            col += 1;
            continue;
        }

        if i >= rle.len() {
            return false;
        }
        let b1 = rle[i];
        i += 1;
        if b1 == 0 {
            // Fin de ligne (EOL).
            if row >= h || col != w {
                return false;
            }
            row += 1;
            col = 0;
            continue;
        }

        let (run_len, color) = match b1 >> 6 {
            0 => (usize::from(b1 & 0x3F), 0u8),
            1 => {
                if i >= rle.len() {
                    return false;
                }
                let b2 = rle[i];
                i += 1;
                (((usize::from(b1 & 0x3F)) << 8) | usize::from(b2), 0u8)
            }
            2 => {
                if i >= rle.len() {
                    return false;
                }
                let color = rle[i];
                i += 1;
                (usize::from(b1 & 0x3F), color)
            }
            _ => {
                if i + 1 >= rle.len() {
                    return false;
                }
                let b2 = rle[i];
                let color = rle[i + 1];
                i += 2;
                (((usize::from(b1 & 0x3F)) << 8) | usize::from(b2), color)
            }
        };

        if run_len == 0 || row >= h {
            return false;
        }
        let Some(end_col) = col.checked_add(run_len) else {
            return false;
        };
        if end_col > w {
            return false;
        }
        if let Some(pixels) = out.as_deref_mut() {
            let start = row * w + col;
            pixels[start..start + run_len].fill(color);
        }
        col = end_col;
    }

    // Exactement width * height pixels decodes (avec ou sans EOL final sur la derniere ligne).
    (row == h && col == 0) || (row == h - 1 && col == w)
}

fn validate_rle(rle: &[u8], width: u16, height: u16) -> bool {
    run_rle(rle, width, height, None)
}

/// Decompresse un tampon RLE PGS en une image 8 bits indexee de taille `width * height`.
/// Verifie les bornes et le budget memoire restant avant toute allocation.
fn decode_rle(rle: &[u8], width: u16, height: u16, max_bytes: usize) -> Option<Vec<u8>> {
    let total = check_dimensions(width, height)?;
    if total > max_bytes {
        return None;
    }
    let mut pixels = vec![0u8; total];
    run_rle(rle, width, height, Some(&mut pixels)).then_some(pixels)
}

fn estimate_composed_cue_bytes(
    pcs: &ParsedPcs,
    pending_ods: &BTreeMap<u16, PendingOds>,
    epoch: &EpochState,
    is_epoch_start: bool,
) -> Option<usize> {
    if pcs.objects.is_empty() {
        return Some(0);
    }
    let mut min_x = u16::MAX;
    let mut min_y = u16::MAX;
    let mut max_x = 0u16;
    let mut max_y = 0u16;

    for comp in &pcs.objects {
        let (obj_w, obj_h) = if let Some(pending) = pending_ods.get(&comp.object_id) {
            (pending.width, pending.height)
        } else if !is_epoch_start {
            let obj = epoch.objects.get(&comp.object_id)?;
            (obj.width, obj.height)
        } else {
            return None;
        };
        let (width, height) = match comp.crop {
            None => (obj_w, obj_h),
            Some((cx, cy, cw, ch)) => {
                if cx.checked_add(cw).is_none_or(|end| end > obj_w) || cy.checked_add(ch).is_none_or(|end| end > obj_h)
                {
                    return None;
                }
                (cw, ch)
            }
        };
        let end_x = comp.x.checked_add(width)?;
        let end_y = comp.y.checked_add(height)?;
        if end_x > pcs.canvas_width || end_y > pcs.canvas_height {
            return None;
        }
        min_x = min_x.min(comp.x);
        min_y = min_y.min(comp.y);
        max_x = max_x.max(end_x);
        max_y = max_y.max(end_y);
    }

    let out_w = max_x.checked_sub(min_x)?;
    let out_h = max_y.checked_sub(min_y)?;
    check_dimensions(out_w, out_h)
}

enum ComposeResult {
    Ok(ImageCue),
    BudgetExceeded,
    Invalid,
}

struct ResolvedRect<'a> {
    dst_x: u16,
    dst_y: u16,
    src_x: u16,
    src_y: u16,
    width: u16,
    height: u16,
    obj: &'a DecodedObject,
}

fn compose_cue(pcs: &ParsedPcs, epoch: &EpochState, max_bytes: usize) -> ComposeResult {
    let Some(palette) = epoch.palettes.get(&pcs.palette_id) else {
        return ComposeResult::Invalid;
    };

    let mut rects: Vec<ResolvedRect<'_>> = Vec::with_capacity(pcs.objects.len());
    let mut min_x = u16::MAX;
    let mut min_y = u16::MAX;
    let mut max_x = 0u16;
    let mut max_y = 0u16;

    for comp in &pcs.objects {
        let Some(obj) = epoch.objects.get(&comp.object_id) else {
            return ComposeResult::Invalid;
        };
        // Si des fenetres sont definies dans l'epoque, verifier que la fenetre referencee existe.
        if !epoch.windows.is_empty() && !epoch.windows.contains(&comp.window_id) {
            return ComposeResult::Invalid;
        }
        let (src_x, src_y, width, height) = match comp.crop {
            None => (0, 0, obj.width, obj.height),
            Some((cx, cy, cw, ch)) => {
                if cx.checked_add(cw).is_none_or(|end| end > obj.width)
                    || cy.checked_add(ch).is_none_or(|end| end > obj.height)
                {
                    return ComposeResult::Invalid;
                }
                (cx, cy, cw, ch)
            }
        };
        let Some(end_x) = comp.x.checked_add(width) else {
            return ComposeResult::Invalid;
        };
        let Some(end_y) = comp.y.checked_add(height) else {
            return ComposeResult::Invalid;
        };
        if end_x > pcs.canvas_width || end_y > pcs.canvas_height {
            return ComposeResult::Invalid;
        }

        // Verifier que tous les pixels utilises referent une entree definie de la palette (critere 5.3).
        let obj_w = usize::from(obj.width);
        for dy in 0..usize::from(height) {
            let row_start = (usize::from(src_y) + dy) * obj_w + usize::from(src_x);
            for &idx in &obj.pixels[row_start..row_start + usize::from(width)] {
                if !palette.defined[usize::from(idx)] {
                    return ComposeResult::Invalid;
                }
            }
        }

        min_x = min_x.min(comp.x);
        min_y = min_y.min(comp.y);
        max_x = max_x.max(end_x);
        max_y = max_y.max(end_y);
        rects.push(ResolvedRect { dst_x: comp.x, dst_y: comp.y, src_x, src_y, width, height, obj });
    }

    if rects.is_empty() {
        return ComposeResult::Invalid;
    }

    let Some(out_w) = max_x.checked_sub(min_x) else {
        return ComposeResult::Invalid;
    };
    let Some(out_h) = max_y.checked_sub(min_y) else {
        return ComposeResult::Invalid;
    };
    let Some(out_area) = check_dimensions(out_w, out_h) else {
        return ComposeResult::Invalid;
    };
    if out_area.saturating_add(EPOCH_PALETTE_BYTES) > max_bytes {
        return ComposeResult::BudgetExceeded;
    }

    let mut out_palette: Vec<Rgba> = palette.entries.to_vec();
    let mut pixels: Vec<u8>;

    if rects.len() == 1
        && rects[0].src_x == 0
        && rects[0].src_y == 0
        && rects[0].width == rects[0].obj.width
        && rects[0].height == rects[0].obj.height
    {
        pixels = rects[0].obj.pixels.clone();
    } else {
        // Choisir un index transparent (alpha == 0) pour le fond de la boite englobante.
        let Some(bg_idx) = (0..MAX_PALETTE_ENTRIES)
            .find(|&i| palette.defined[i] && palette.entries[i].a == 0)
            .or_else(|| (0..MAX_PALETTE_ENTRIES).find(|&i| !palette.defined[i]))
        else {
            return ComposeResult::Invalid;
        };
        out_palette[bg_idx] = Rgba::default();

        pixels = vec![bg_idx as u8; out_area];
        let out_w_u = usize::from(out_w);
        for (layer, rect) in rects.iter().enumerate() {
            let obj_w = usize::from(rect.obj.width);
            let off_x = usize::from(rect.dst_x - min_x);
            let off_y = usize::from(rect.dst_y - min_y);
            for dy in 0..usize::from(rect.height) {
                let src_row = (usize::from(rect.src_y) + dy) * obj_w + usize::from(rect.src_x);
                let dst_row = (off_y + dy) * out_w_u + off_x;
                for dx in 0..usize::from(rect.width) {
                    let px = rect.obj.pixels[src_row + dx];
                    // Sur les couches suivantes, un pixel transparent ne masque pas la couche inferieure.
                    if layer == 0 || palette.entries[usize::from(px)].a != 0 {
                        pixels[dst_row + dx] = px;
                    }
                }
            }
        }
    }

    // Compacter la palette jusqu'au plus grand index reellement present dans `pixels` (au moins 1 entree).
    let max_idx = pixels.iter().copied().max().unwrap_or(0);
    out_palette.truncate(usize::from(max_idx) + 1);

    ComposeResult::Ok(ImageCue {
        start_ms: pcs.pts_ms,
        end_ms: pcs.pts_ms,
        images: vec![PalettedImage {
            canvas_width: u32::from(pcs.canvas_width),
            canvas_height: u32::from(pcs.canvas_height),
            rect: SubtitleRect {
                x: u32::from(min_x),
                y: u32::from(min_y),
                width: u32::from(out_w),
                height: u32::from(out_h),
            },
            palette: out_palette,
            pixels,
        }],
    })
}
