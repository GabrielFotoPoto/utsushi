//! Débit vidéo courant (C74), mesuré sur les derniers paquets reçus : les conteneurs ne l'annoncent pas toujours.

use std::collections::VecDeque;

/// Assez pour lisser une image clé, bien plus lourde que les autres.
const WINDOW_US: i64 = 2_000_000;
/// Borne la mémoire quelles que soient les heures annoncées par le fichier.
const MAX_PACKETS: usize = 512;

#[derive(Debug, Default)]
pub struct Bitrate {
    /// Heure et taille en octets de chaque paquet, dans l'ordre d'arrivée.
    packets: VecDeque<(i64, u64)>,
}

impl Bitrate {
    pub fn add(&mut self, pts_us: i64, bytes: usize) {
        self.packets.push_back((pts_us, bytes as u64));
        while self.packets.len() > MAX_PACKETS
            || self.packets.front().is_some_and(|(oldest, _)| pts_us.saturating_sub(*oldest) > WINDOW_US)
        {
            self.packets.pop_front();
        }
    }

    /// En bits par seconde ; `None` tant qu'il est inconnu (C75).
    pub fn bits_per_second(&self) -> Option<u32> {
        let times = || self.packets.iter().map(|(pts_us, _)| *pts_us);
        let span_us = u128::try_from(times().max()?.saturating_sub(times().min()?)).ok().filter(|span| *span > 0)?;
        let bits = self.packets.iter().map(|(_, bytes)| u128::from(*bytes) * 8).sum::<u128>();
        // `n` images couvrent `n - 1` intervalles entre la première et la dernière.
        let count = self.packets.len() as u128;
        u32::try_from(bits * 1_000_000 * (count - 1) / (span_us * count)).ok().filter(|rate| *rate > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steady_stream_has_its_exact_rate_in_any_order() {
        let mut bitrate = Bitrate::default();
        assert_eq!(bitrate.bits_per_second(), None);
        bitrate.add(0, 5_000);
        assert_eq!(bitrate.bits_per_second(), None, "une image seule n'a pas de durée");
        for pts_us in [120_000, 40_000, 80_000, 160_000] {
            bitrate.add(pts_us, 5_000);
        }
        // 5 000 octets toutes les 40 ms.
        assert_eq!(bitrate.bits_per_second(), Some(1_000_000));
    }

    #[test]
    fn the_rate_follows_the_film_and_memory_stays_bounded() {
        let mut bitrate = Bitrate::default();
        (0..100).for_each(|n| bitrate.add(n * 40_000, 50_000));
        (100..200).for_each(|n| bitrate.add(n * 40_000, 5_000));
        assert_eq!(bitrate.bits_per_second(), Some(1_000_000));
        (0..2_000).for_each(|_| bitrate.add(0, 1));
        assert_eq!((bitrate.packets.len(), bitrate.bits_per_second()), (MAX_PACKETS, None));
        bitrate.add(i64::MIN, usize::MAX);
        bitrate.add(i64::MAX, usize::MAX);
        let _ = bitrate.bits_per_second();
    }
}
