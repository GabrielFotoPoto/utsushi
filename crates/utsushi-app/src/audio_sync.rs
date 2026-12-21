//! Horloge de la lecture quand il y a du son : la position réellement entendue, ou son repli sur l'horloge du système quand
//! le son manque ou se fige. Commun aux moteurs Windows et macOS.

use crate::audio::AudioControl;

/// Délai maximal sans progrès de l'horloge audio pendant la lecture avant de passer au repli mural.
const AUDIO_CLOCK_STALL_TIMEOUT_US: u64 = 500_000;

#[derive(Default)]
pub struct AudioSyncState {
    /// Dernière position média publiée par l'horloge audio maître.
    pub(crate) last_audio_position_us: Option<i64>,
    /// Ancre du repli sans audio : `(position média, instant mural)` au moment de la bascule.
    fallback_since: Option<(i64, u64)>,
    /// Instant mural où la position audio a réellement progressé pour la dernière fois.
    last_progress_wall_us: Option<u64>,
    /// Instant mural de la mise en pause en cours : le repli ne doit pas avancer pendant ce temps.
    paused_at_wall_us: Option<u64>,
    /// Horloge audio silencieusement immobilisée : on utilise le repli tant qu'elle n'avance plus.
    stalled: bool,
    /// Dernière position publiée de l'époque : aucune bascule vers le repli ou retour audio ne la fait reculer.
    /// Le repli repart de ce plancher, ce qui borne à 500 ms un gel pendant le rattrapage après reprise.
    last_published_position_us: Option<i64>,
}

impl AudioSyncState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn observe_paused(&mut self, now_wall_us: u64) {
        if self.paused_at_wall_us.is_none() {
            self.paused_at_wall_us = Some(now_wall_us);
        }
    }

    pub fn observe_unpaused(&mut self, now_wall_us: u64) {
        if let Some(paused_at) = self.paused_at_wall_us.take() {
            let paused_us = now_wall_us.saturating_sub(paused_at);
            if let Some((_, base_wall)) = &mut self.fallback_since {
                *base_wall = base_wall.saturating_add(paused_us);
            }
            if let Some(last_progress) = &mut self.last_progress_wall_us {
                *last_progress = last_progress.saturating_add(paused_us);
            }
        }
    }

    fn publish(&mut self, position: i64) -> i64 {
        let published = self.last_published_position_us.map_or(position, |last| last.max(position));
        self.last_published_position_us = Some(published);
        published
    }

    /// Horloge de référence : l'horloge audio maître à 1x quand elle est disponible, sinon son repli ancré
    /// sur la dernière position audio connue, sinon `None` (le Pacer garde son horloge murale ancrée).
    pub fn master_clock_us(
        &mut self,
        audio: Option<&impl AudioControl>,
        requested_rate: i32,
        now_wall_us: u64,
    ) -> Option<i64> {
        if requested_rate != 100 {
            return None;
        }
        let Some((audio, position)) = audio.and_then(|audio| Some((audio, audio.clock_position_us()?))) else {
            self.stalled = false;
            self.last_progress_wall_us = None;
            return self.fallback_us(now_wall_us);
        };
        if self.last_audio_position_us != Some(position) {
            self.last_audio_position_us = Some(position);
            self.last_progress_wall_us = Some(now_wall_us);
            self.stalled = false;
            self.fallback_since = None;
        } else if self.last_progress_wall_us.is_none() {
            self.last_progress_wall_us = Some(now_wall_us);
        }
        if audio.clock_finished() {
            return self.fallback_us(now_wall_us);
        }
        let stalled = self
            .last_progress_wall_us
            .is_some_and(|last| now_wall_us.saturating_sub(last) >= AUDIO_CLOCK_STALL_TIMEOUT_US);
        if stalled {
            self.stalled = true;
            return self.fallback_us(now_wall_us);
        }
        self.fallback_since = None;
        Some(self.publish(position))
    }

    fn fallback_us(&mut self, now_wall_us: u64) -> Option<i64> {
        let last = self.last_audio_position_us?;
        let floor = self.last_published_position_us.map_or(last, |published| published.max(last));
        let (base_position, base_wall) = *self.fallback_since.get_or_insert((floor, now_wall_us));
        let elapsed = i64::try_from(now_wall_us.saturating_sub(base_wall)).unwrap_or(i64::MAX);
        Some(self.publish(base_position.saturating_add(elapsed)))
    }
}
