//! Heure d'affichage des images : AVI n'en stocke pas.

#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects
)]

use utsushi_ipc::h264::{PictureOrder, picture_order, slice_order_lsb};

use super::nal::{NAL_IDR, NAL_SLICE, NAL_SPS, nal_type};

/// Rang d'affichage de chaque image, déduit de son compteur d'ordre (`pic_order_cnt_lsb`, H.264 8.2.1.1) : les images B
/// sont rangées avant leur référence. Un flux qui ne le permet pas s'affiche dans l'ordre du fichier.
pub(super) struct DisplayOrder {
    /// Le SPS de l'en-tête, puis celui des images si elles en portent un.
    header: Option<PictureOrder>,
    info: Option<PictureOrder>,
    /// Image de départ et son compteur : la dernière IDR, ou la première image après un saut.
    anchor: Option<(i64, i64)>,
    /// Compteur complet de la dernière image de référence.
    previous: i64,
    /// Plus grand compteur complet depuis le départ, et images répétées depuis.
    last: i64,
    repeated: i64,
    /// Avance du compteur par image : 2 le plus souvent (un par trame), 1 chez certains encodeurs.
    step: i64,
    /// Images observées depuis leur IDR, et celles dont l'écart du compteur est impair.
    seen: u32,
    odd: u32,
}

impl DisplayOrder {
    pub(super) fn new(sps: Option<&[u8]>) -> DisplayOrder {
        DisplayOrder::start(sps.and_then(|sps| picture_order(sps).ok()))
    }

    fn start(header: Option<PictureOrder>) -> DisplayOrder {
        DisplayOrder { header, info: header, anchor: None, previous: 0, last: 0, repeated: 0, step: 2, seen: 0, odd: 0 }
    }

    /// Suit le SPS d'une image, s'il y en a un.
    pub(super) fn adopt(&mut self, nals: &[&[u8]]) {
        let sps = nals.iter().find(|nal| nal_type(nal) == NAL_SPS);
        if let Some(info) = sps.and_then(|sps| picture_order(sps).ok()) {
            self.info = Some(info);
        }
    }

    /// La prochaine image servira-t-elle de départ ?
    pub(super) fn needs_start(&self) -> bool {
        self.anchor.is_none()
    }

    pub(super) fn restart(&mut self) {
        *self = DisplayOrder { step: self.step, ..DisplayOrder::start(self.header) };
    }

    /// Déduit l'avance du compteur des premières images : comptées une par une, la moitié des écarts sont impairs ;
    /// comptées deux par deux, aucun, sauf image abîmée. D'où le seuil d'un quart.
    pub(super) fn observe(&mut self, nals: &[&[u8]]) {
        self.adopt(nals);
        let Some((lsb, idr)) = self.position(nals) else { return };
        let (_, first) = *self.anchor.get_or_insert((0, lsb));
        if idr {
            self.anchor = Some((0, lsb));
        } else if self.info.as_ref().is_some_and(PictureOrder::is_frames_only) {
            self.seen = self.seen.saturating_add(1);
            self.odd = self.odd.saturating_add(u32::from(lsb.abs_diff(first) % 2 == 1));
            self.step = if self.odd > 0 && self.odd.saturating_mul(4) >= self.seen { 1 } else { 2 };
        }
    }

    /// Le compteur d'ordre d'une image, et si c'est une IDR. `None` si le flux ne l'écrit pas.
    pub(super) fn position(&self, nals: &[&[u8]]) -> Option<(i64, bool)> {
        let slice = nals.iter().find(|nal| matches!(nal_type(nal), NAL_SLICE | NAL_IDR))?;
        let lsb = slice_order_lsb(slice, self.info.as_ref()?).ok()??;
        Some((i64::from(lsb), nal_type(slice) == NAL_IDR))
    }

    /// `lsb` précède-t-il `first`, à moins d'un demi-tour de compteur ?
    pub(super) fn is_before(&self, lsb: i64, first: i64) -> bool {
        let range = self.info.as_ref().map_or(1, PictureOrder::lsb_range);
        lsb.saturating_sub(first).rem_euclid(range) > range.checked_div(2).unwrap_or(range)
    }

    /// Une image répétée occupe un rang, mais le compteur du flux l'ignore : elle prolonge la dernière image affichée.
    pub(super) fn repeat(&mut self) {
        self.repeated = self.repeated.saturating_add(1);
    }

    /// `leading` : nombre d'images qui suivent celle-ci dans le fichier et s'affichent avant elle, si elle sert de départ.
    pub(super) fn rank(&mut self, frame: i64, nals: &[&[u8]], leading: i64) -> i64 {
        let Some((lsb, idr)) = self.position(nals) else { return frame };
        let range = self.info.as_ref().map_or(1, PictureOrder::lsb_range);
        let count = if idr { lsb } else { self.unwrap_count(lsb, range) };
        let is_reference = |nal: &&[u8]| {
            matches!(nal_type(nal), NAL_SLICE | NAL_IDR) && nal.first().is_some_and(|header| header & 0x60 != 0)
        };
        if nals.iter().any(is_reference) {
            self.previous = count;
        }
        let (start, base) = match &mut self.anchor {
            Some((start, base)) if !idr => {
                // Les images B qui s'affichent avant celle qui est prolongée gardent leur rang.
                if count > self.last {
                    self.last = count;
                    *start = start.saturating_add(std::mem::take(&mut self.repeated));
                }
                (*start, *base)
            }
            _ => {
                (self.last, self.repeated) = (count, 0);
                *self.anchor.insert((frame.saturating_add(leading), count))
            }
        };
        count.saturating_sub(base).checked_div(self.step).unwrap_or(0).saturating_add(start)
    }

    /// Le compteur complet le plus proche du précédent : `lsb` repart de 0 tous les `range`.
    fn unwrap_count(&self, lsb: i64, range: i64) -> i64 {
        let previous_lsb = self.previous.rem_euclid(range);
        let candidate = self.previous.saturating_sub(previous_lsb).saturating_add(lsb);
        let half = range.checked_div(2).unwrap_or(range);
        if lsb < previous_lsb && previous_lsb.saturating_sub(lsb) >= half {
            candidate.saturating_add(range)
        } else if lsb > previous_lsb && lsb.saturating_sub(previous_lsb) > half {
            candidate.saturating_sub(range)
        } else {
            candidate
        }
    }
}
