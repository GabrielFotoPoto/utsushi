//! Ce que la fenêtre Égaliseur décide, sans fenêtre : réglage suivant, marge affichée et place à l'écran.

use utsushi_audio::equalizer::{EQ_BANDS, EQ_MAX_GAIN_DB};
use utsushi_store::prefs::EqualizerSetting;

use crate::audio::equalizer_db_of;
use crate::factory::Rect;
use crate::menu_window::Work;
use crate::shortcuts_window::centered_rect;

/// Réglage après le changement d'une bande : toujours « Personnalisé », borné ; une bande inconnue ne change rien.
pub(super) fn with_band(current: EqualizerSetting, band: i32, db: i32) -> EqualizerSetting {
    let mut gains = equalizer_db_of(current);
    let Some(gain) = usize::try_from(band).ok().and_then(|band| gains.get_mut(band)) else { return current };
    let max = EQ_MAX_GAIN_DB as i32;
    *gain = db.clamp(-max, max) as i8;
    EqualizerSetting::Custom(gains).normalized()
}

/// Le réglage demandé par un bouton de préréglage ; « custom » rappelle le dernier réglage à la main, s'il y en a un.
pub(super) fn chosen(id: &str, last_custom: Option<[i8; EQ_BANDS]>) -> Option<EqualizerSetting> {
    use EqualizerSetting as Setting;
    if id == "custom" {
        return last_custom.map(Setting::Custom);
    }
    [Setting::Flat, Setting::Voice, Setting::Bass, Setting::SoftTreble, Setting::SmallSpeakers]
        .into_iter()
        .find(|setting| setting.name() == id)
}

/// Marge automatique affichée : le plus fort gain positif.
pub(super) fn margin_db(gains: [i8; EQ_BANDS]) -> i32 {
    gains.into_iter().map(i32::from).max().unwrap_or(0).max(0)
}

/// La fenêtre, centrée sur le lecteur et jamais plus grande que lui.
pub(super) fn window_rect(owner: Rect, work: Work, scale: f32) -> Rect {
    let (_, _, width, height) = centered_rect(owner, work, scale);
    let (width, height) = (width.min(owner.2), height.min(owner.3));
    let x = owner.0.saturating_add(i32::try_from((owner.2 - width) / 2).unwrap_or(0));
    let y = owner.1.saturating_add(i32::try_from((owner.3 - height) / 2).unwrap_or(0));
    (x, y, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;
    use utsushi_store::prefs::EqualizerSetting as Setting;

    #[test]
    fn given_a_preset_when_one_band_moves_then_the_setting_becomes_custom() {
        assert_eq!(with_band(Setting::Voice, 2, 3), Setting::Custom([-3, -2, 3, 3, 0]));
    }

    #[test]
    fn given_an_out_of_range_band_or_gain_when_applied_then_it_is_bounded_or_ignored() {
        assert_eq!(with_band(Setting::Flat, 0, 99), Setting::Custom([12, 0, 0, 0, 0]));
        assert_eq!(with_band(Setting::Bass, 7, 3), Setting::Bass);
        assert_eq!(with_band(Setting::Flat, -1, 3), Setting::Flat);
    }

    #[test]
    fn given_a_preset_id_when_chosen_then_custom_comes_back_only_when_one_was_set() {
        assert_eq!(chosen("bass", None), Some(Setting::Bass));
        assert_eq!(chosen("custom", Some([1, 0, 0, 0, 0])), Some(Setting::Custom([1, 0, 0, 0, 0])));
        assert_eq!(chosen("custom", None), None);
        assert_eq!(chosen("zz-test", None), None);
    }

    #[test]
    fn given_gains_when_summarised_then_the_margin_is_the_largest_boost() {
        assert_eq!(margin_db([-6, 3, 1, 2, 1]), 3);
        assert_eq!(margin_db([-6, -1, 0, 0, 0]), 0);
    }

    #[test]
    fn given_a_640_by_420_player_when_placing_the_window_then_it_fits_inside() {
        let owner = (100, 100, 640, 420);
        let (x, y, w, h) = window_rect(owner, (0, 0, 1920, 1040), 1.0);
        assert!(x >= 100 && y >= 100 && x + w as i32 <= 740 && y + h as i32 <= 520, "{x} {y} {w} {h}");
    }
}
