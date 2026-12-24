//! Du côté du processus d'analyse : les cues des analyseurs en messages du contrat IPC v8 (lot T.2a / ST.1 / ST.9).
//!
//! Les bornes de l'analyseur et celles du contrat sont les mêmes (10 lignes, 2 048 octets, 50 000 cues), sauf le
//! nombre de fragments de style par cue, que le contrat plafonne à `MAX_CUE_SPANS` : un excédent est fusionné dans le
//! dernier fragment gardé (le texte reste entier, seul le style de la fin se perd). Depuis ST.9, l'alignement (1 à 9) et
//! la couleur (0xRRGGBB) du fichier sont transmis ; `truncated` reste faux. Pour les sous-titres en images, la
//! sélection des images d'une fenêtre de temps respecte les plafonds que l'automate du principal fait respecter (16
//! images vivantes, 2 048 images et 32 Mio par fenêtre), puis chaque image part en un en-tête et des morceaux de 15 Kio.
//! Le principal revalide tout.

use utsushi_ipc::limits::{
    MAX_CUE_SPANS, MAX_IMAGE_CHUNK, MAX_LIVE_IMAGES, MAX_SUBTITLE_BATCHES, MAX_SUBTITLE_BYTES, MAX_SUBTITLE_CUES,
    MAX_SUBTITLE_SPANS, MAX_WINDOW_IMAGE_BYTES, MAX_WINDOW_IMAGES,
};
use utsushi_ipc::subtitle::pack_cues;
use utsushi_ipc::{ErrorCode, Message, SubtitleCue, SubtitleImageHeader, SubtitleLine, SubtitleSpan};

use super::cue::{Color, Cue};
use super::image::{ImageCue, PalettedImage};

/// Les messages à envoyer au principal pour ces cues, dans l'ordre, le dernier portant `last`.
pub fn cue_messages(cues: &[Cue]) -> Vec<Message> {
    let wire: Vec<SubtitleCue> = cues.iter().map(to_wire).collect();
    pack_cues(&wire)
}

fn to_wire(cue: &Cue) -> SubtitleCue {
    let mut spans_left = MAX_CUE_SPANS;
    let mut lines: Vec<SubtitleLine> = Vec::new();
    for line in &cue.lines {
        let mut spans: Vec<SubtitleSpan> = Vec::new();
        for span in line.spans.iter().filter(|span| !span.text.is_empty()) {
            if spans_left == 0 {
                // Plus de place : le texte s'ajoute au dernier fragment gardé, quelle que soit sa ligne.
                if let Some(last) = spans.last_mut().or_else(|| lines.last_mut().and_then(|l| l.spans.last_mut())) {
                    last.text.push_str(&span.text);
                }
                continue;
            }
            spans_left -= 1;
            spans.push(SubtitleSpan {
                text: span.text.clone(),
                bold: span.bold,
                italic: span.italic,
                underline: span.underline,
                color: span.color.map(rgb),
            });
        }
        if !spans.is_empty() {
            lines.push(SubtitleLine { spans });
        }
    }
    let mut wire = SubtitleCue::new(signed(cue.start_ms), signed(cue.end_ms), lines);
    wire.alignment = cue.alignment.map_or(0, |alignment| alignment as u8);
    wire
}

fn rgb(color: Color) -> u32 {
    u32::from(color.r) << 16 | u32::from(color.g) << 8 | u32::from(color.b)
}

fn signed(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

/// Les mêmes plafonds que [`check_wire_limits`], comptés sur les cues **avant** toute recopie en messages : un fichier
/// hostile sous les bornes de l'analyseur mais au-delà du contrat ne coûte que sa forme analysée.
pub fn check_cue_limits(cues: &[Cue]) -> Result<(), ErrorCode> {
    let (mut spans, mut bytes) = (0usize, 0usize);
    for cue in cues {
        let texts = cue.lines.iter().flat_map(|line| &line.spans).map(|span| span.text.len()).filter(|len| *len > 0);
        let (count, len) = texts.fold((0, 0), |(count, total), len| (count + 1, total + len));
        spans += count.min(MAX_CUE_SPANS);
        bytes += len;
    }
    if cues.len() > MAX_SUBTITLE_CUES || spans > MAX_SUBTITLE_SPANS || bytes > MAX_SUBTITLE_BYTES {
        return Err(ErrorCode::LimitExceeded);
    }
    Ok(())
}

/// Les plafonds **globaux** d'une session de cues que le principal fait respecter en fermant la session (lots, fragments,
/// octets de texte, cues) : contrôlés avant l'envoi pour répondre une erreur typée plutôt que de se faire couper.
pub fn check_wire_limits(messages: &[Message]) -> Result<(), ErrorCode> {
    let (mut cues, mut spans, mut bytes) = (0usize, 0usize, 0usize);
    for message in messages {
        let Message::SubtitleCues { cues: batch, .. } = message else { continue };
        cues += batch.len();
        for line in batch.iter().flat_map(|cue| &cue.lines) {
            spans += line.spans.len();
            bytes += line.spans.iter().map(|span| span.text.len()).sum::<usize>();
        }
    }
    if messages.len() > MAX_SUBTITLE_BATCHES
        || cues > MAX_SUBTITLE_CUES
        || spans > MAX_SUBTITLE_SPANS
        || bytes > MAX_SUBTITLE_BYTES
    {
        return Err(ErrorCode::LimitExceeded);
    }
    Ok(())
}

/// Une image d'un sous-titre image, avec le minutage de sa cue, choisie pour une fenêtre.
#[derive(Debug, Clone, Copy)]
pub struct WindowImage<'a> {
    pub start_ms: i64,
    pub end_ms: i64,
    pub image: &'a PalettedImage,
}

impl WindowImage<'_> {
    /// Octets à envoyer : la palette RGBA (4 octets par entrée) puis un indice par pixel.
    pub fn data_len(&self) -> usize {
        self.image.palette.len() * 4 + self.image.pixels.len()
    }

    /// L'en-tête du contrat, ou `None` si l'image sort des bornes du contrat (le principal la refuserait).
    pub fn header(&self, epoch: u32) -> Option<SubtitleImageHeader> {
        let image = self.image;
        let header = SubtitleImageHeader {
            epoch,
            start_ms: self.start_ms,
            end_ms: self.end_ms,
            x: u16::try_from(image.rect.x).ok()?,
            y: u16::try_from(image.rect.y).ok()?,
            width: u16::try_from(image.rect.width).ok()?,
            height: u16::try_from(image.rect.height).ok()?,
            canvas_width: u16::try_from(image.canvas_width).ok()?,
            canvas_height: u16::try_from(image.canvas_height).ok()?,
            palette_len: u16::try_from(image.palette.len()).ok()?,
            data_len: u32::try_from(self.data_len()).ok()?,
        };
        Message::SubtitleImage(header.clone()).validate().ok()?;
        Some(header)
    }
}

/// Les images à envoyer pour la fenêtre `[from_ms, to_ms[` : celles dont l'affichage rencontre la fenêtre, par début
/// croissant, dans les limites que le principal fait respecter (au plus `MAX_LIVE_IMAGES` affichées en même temps,
/// `MAX_WINDOW_IMAGES` images et `MAX_WINDOW_IMAGE_BYTES` octets). Une image au-delà d'une limite est écartée (la
/// limite de simultanéité) ou arrête la sélection (les totaux) : le fils n'envoie jamais ce qui ferait fermer la session.
pub fn select_window_images(cues: &[ImageCue], from_ms: i64, to_ms: i64) -> Vec<WindowImage<'_>> {
    let mut candidates: Vec<(i64, i64, &ImageCue)> = cues
        .iter()
        .map(|cue| (signed(cue.start_ms), signed(cue.end_ms), cue))
        .filter(|(start, end, _)| *start < to_ms && *end > from_ms)
        .collect();
    candidates.sort_by_key(|(start, _, _)| *start);
    let mut selected: Vec<WindowImage<'_>> = Vec::new();
    let mut live_ends: Vec<i64> = Vec::new();
    let mut bytes = 0usize;
    for (start, end, cue) in candidates {
        for image in &cue.images {
            let candidate = WindowImage { start_ms: start, end_ms: end, image };
            if candidate.header(0).is_none() {
                continue;
            }
            live_ends.retain(|live_end| *live_end > start);
            if live_ends.len() >= MAX_LIVE_IMAGES {
                continue;
            }
            let len = candidate.data_len();
            if selected.len() >= MAX_WINDOW_IMAGES || bytes.saturating_add(len) > MAX_WINDOW_IMAGE_BYTES {
                return selected;
            }
            bytes += len;
            live_ends.push(end);
            selected.push(candidate);
        }
    }
    selected
}

/// Les messages d'une image : l'en-tête, puis les morceaux numérotés de 0 (tous pleins sauf le dernier).
pub fn image_messages(epoch: u32, image: &WindowImage<'_>) -> Vec<Message> {
    let Some(header) = image.header(epoch) else { return Vec::new() };
    let mut data = Vec::with_capacity(image.data_len());
    for entry in &image.image.palette {
        data.extend_from_slice(&[entry.r, entry.g, entry.b, entry.a]);
    }
    data.extend_from_slice(&image.image.pixels);
    let mut messages = vec![Message::SubtitleImage(header)];
    for (index, chunk) in data.chunks(MAX_IMAGE_CHUNK).enumerate() {
        let Ok(index) = u16::try_from(index) else { return Vec::new() };
        messages.push(Message::SubtitleImageData { epoch, index, bytes: chunk.to_vec() });
    }
    messages
}
