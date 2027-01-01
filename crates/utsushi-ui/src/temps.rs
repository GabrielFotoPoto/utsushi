//! Navigation dans le temps (sous-lot 2.3, C77 à C80) : lecture d'un temps saisi (`mm:ss` ou `h:mm:ss`) et
//! affichage du temps restant. Logique pure, sans fenêtre : la saisie vient d'un champ de texte, donc d'un
//! utilisateur ; elle est bornée avant tout calcul.

use crate::format_time;
use crate::model::END_GUARD_US;

/// Longueur maximale (en caractères) d'une saisie lue : au-delà, ce n'est pas un temps (et le texte ne sera jamais
/// recopié tel quel dans un message).
pub const MAX_INPUT_CHARS: usize = 32;
/// Bornes du début des vidéos d'un dossier, en secondes (mêmes valeurs que `utsushi-store`).
pub const INTRO_MIN_SECS: u32 = 1;
pub const INTRO_MAX_SECS: u32 = 300;

/// Pourquoi une saisie n'est pas acceptée (C79). Le genre seul est gardé ici : le message est traduit par l'interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeError {
    /// Ce n'est pas un temps : forme inconnue, chiffres seuls refusés, minutes ou secondes de 60 et plus.
    NotATime,
    /// Un temps, mais après la fin du fichier.
    OutOfRange,
}

impl TimeError {
    /// Le numéro du genre dans `Texts.goto-error` : 1 pas un temps, 2 hors bornes.
    pub fn code(self) -> i32 {
        match self {
            TimeError::NotATime => 1,
            TimeError::OutOfRange => 2,
        }
    }
}

/// Lit `text` comme un temps `mm:ss` ou `h:mm:ss` (chiffres ASCII seulement, espaces de bord ignorés). Avec
/// `allow_bare`, des chiffres seuls sont aussi lus comme des secondes (« 2 » vaut 2 s pour le début du dossier).
fn parse_clock_seconds(text: &str, allow_bare: bool) -> Result<u64, TimeError> {
    let text = text.trim();
    if text.chars().count() > MAX_INPUT_CHARS {
        return Err(TimeError::NotATime);
    }
    if allow_bare && !text.contains(':') {
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(TimeError::NotATime);
        }
        return Ok(text.parse::<u64>().unwrap_or(u64::MAX));
    }
    let parts: Vec<&str> = text.split(':').collect();
    let well_formed =
        (2..=3).contains(&parts.len()) && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if !well_formed {
        return Err(TimeError::NotATime);
    }
    // Plus de 20 chiffres ne tiennent pas dans un `u64` : valeur énorme, donc hors bornes (ou, pour les secondes
    // et les minutes d'une heure, de 60 et plus).
    let numbers: Vec<u64> = parts.iter().map(|p| p.parse().unwrap_or(u64::MAX)).collect();
    let (hours, minutes, seconds) = match numbers[..] {
        [minutes, seconds] => (0, minutes, seconds),
        [hours, minutes, seconds] => (hours, minutes, seconds),
        _ => return Err(TimeError::NotATime),
    };
    if seconds >= 60 || (parts.len() == 3 && minutes >= 60) {
        return Err(TimeError::NotATime);
    }
    let total_seconds = u128::from(hours) * 3600 + u128::from(minutes) * 60 + u128::from(seconds);
    Ok(u64::try_from(total_seconds).unwrap_or(u64::MAX))
}

/// Lit `text` comme un temps `mm:ss` ou `h:mm:ss` (chiffres ASCII seulement, espaces de bord ignorés) et rend la
/// cible en microsecondes. Les minutes d'une saisie `mm:ss` ne sont pas bornées à 59 (« 99:00 » est un temps, hors
/// bornes si le fichier est plus court) ; les secondes le sont toujours, les minutes d'une saisie `h:mm:ss` aussi.
/// Un temps égal à la durée est accepté (le seek le ramène à la dernière image).
pub fn parse_time(text: &str, duration_us: i64) -> Result<i64, TimeError> {
    let total_seconds = parse_clock_seconds(text, false)?;
    let target_us = u128::from(total_seconds) * 1_000_000;
    match i64::try_from(target_us) {
        Ok(target) if target <= duration_us => Ok(target),
        _ => Err(TimeError::OutOfRange),
    }
}

/// Lit la saisie du début des vidéos d'un dossier : mêmes formes que [`parse_time`], plus des chiffres seuls lus
/// comme des secondes (« 2 » vaut 2 s), dans les bornes de [`INTRO_MIN_SECS`] à [`INTRO_MAX_SECS`].
pub fn parse_intro_seconds(text: &str) -> Result<u32, TimeError> {
    let total_seconds = parse_clock_seconds(text, true)?;
    match u32::try_from(total_seconds) {
        Ok(secs) if (INTRO_MIN_SECS..=INTRO_MAX_SECS).contains(&secs) => Ok(secs),
        _ => Err(TimeError::OutOfRange),
    }
}

/// Le temps de droite de la barre : la durée, ou le temps restant « -mm:ss » (C80) quand la bascule est active.
pub fn right_time_text(position_us: i64, duration_us: i64, remaining: bool) -> String {
    if remaining {
        format!("-{}", format_time(duration_us.saturating_sub(position_us)))
    } else {
        format_time(duration_us)
    }
}

/// Le temps visé par un point de la barre de position (`ratio` de 0 à 1 de sa largeur), en secondes entières : la
/// bulle de survol l'affiche et le clic y saute, donc ce qui est lu est ce qui est atteint. Il ne passe jamais la
/// dernière position atteignable (la garde de fin du modèle). Sans durée, ou pour un ratio inconnu, 0.
pub fn seek_target_seconds(ratio: f32, duration_seconds: f32) -> f32 {
    if duration_seconds.is_nan() || duration_seconds <= 0.0 || !ratio.is_finite() {
        return 0.0;
    }
    let last = (f64::from(duration_seconds) - END_GUARD_US as f64 / 1_000_000.0).max(0.0);
    let target = (f64::from(ratio.clamp(0.0, 1.0)) * f64::from(duration_seconds)).floor();
    target.min(last).floor() as f32
}

/// Le texte de la bulle de survol : le temps `seconds`, comme les temps de la barre.
pub fn seek_time_label(seconds: f32) -> String {
    format_time((f64::from(seconds.max(0.0)) * 1_000_000.0) as i64)
}

/// Longueur maximale d'un titre de chapitre dans la bulle de survol (caractères Unicode).
pub const MAX_CHAPTER_BUBBLE_CHARS: usize = 48;

/// Positions relatives (0 à 1) des repères de chapitres sur la barre : triées, dédupliquées, rien au-delà de la
/// durée, vide si la durée est inconnue. Borné à `MAX_CHAPTERS` (128).
pub fn chapter_marker_ratios(chapters: &[crate::model::Chapter], duration_us: i64) -> Vec<f32> {
    if duration_us <= 0 || chapters.is_empty() {
        return Vec::new();
    }
    let dur = duration_us as f64;
    let mut ratios: Vec<f32> = chapters
        .iter()
        .filter(|c| c.start_us >= 0 && c.start_us < duration_us)
        .take(128)
        .map(|c| (c.start_us as f64 / dur).clamp(0.0, 1.0) as f32)
        .collect();
    ratios.sort_by(|a, b| a.total_cmp(b));
    ratios.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    ratios
}

/// Nettoie un titre de chapitre (donnée non fiable) pour la bulle de survol : retire les caractères de contrôle et
/// de direction Unicode, réduit les espaces, remplace un titre vide par « `<prefix>` `<N>` », et tronque proprement.
pub fn sanitize_chapter_title(raw: &str, number_1based: usize, fallback_prefix: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len().min(MAX_CHAPTER_BUBBLE_CHARS * 4));
    let mut last_space = false;
    for ch in raw.chars() {
        let is_bidi =
            matches!(ch, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}');
        if ch.is_control() || is_bidi {
            continue;
        }
        if ch.is_whitespace() {
            if !last_space && !cleaned.is_empty() {
                cleaned.push(' ');
                last_space = true;
            }
        } else {
            cleaned.push(ch);
            last_space = false;
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return format!("{fallback_prefix} {number_1based}");
    }
    let count = trimmed.chars().count();
    if count <= MAX_CHAPTER_BUBBLE_CHARS {
        trimmed.to_owned()
    } else {
        let keep = MAX_CHAPTER_BUBBLE_CHARS.saturating_sub(3);
        let mut out: String = trimmed.chars().take(keep).collect();
        out.push_str("...");
        out
    }
}

/// Texte complet de la bulle de survol : heure seule (même arrondi à la seconde) si désactivé, durée inconnue ou
/// aucun chapitre visé ; sinon « `mm:ss - <titre>` ».
pub fn seek_hover_label(
    seconds: f32,
    chapters: &[crate::model::Chapter],
    duration_us: i64,
    enabled: bool,
    fallback_prefix: &str,
) -> String {
    let time = seek_time_label(seconds);
    if !enabled || duration_us <= 0 || chapters.is_empty() {
        return time;
    }
    let target_us = (f64::from(seconds.max(0.0)) * 1_000_000.0) as i64;
    let idx = chapters.partition_point(|c| c.start_us <= target_us);
    if idx == 0 {
        return time;
    }
    let chapter = &chapters[idx - 1];
    format!("{time} - {}", sanitize_chapter_title(&chapter.title, idx, fallback_prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DURATION: i64 = 150_000_000;

    #[test]
    fn given_a_duration_of_150_seconds_when_01_30_is_read_then_the_target_is_90_seconds() {
        assert_eq!(parse_time("01:30", DURATION), Ok(90_000_000));
        assert_eq!(parse_time("1:30", DURATION), Ok(90_000_000));
        assert_eq!(parse_time("  01:30 ", DURATION), Ok(90_000_000), "espaces de bord ignorés");
        assert_eq!(parse_time("00:00", DURATION), Ok(0));
    }

    #[test]
    fn given_an_hour_form_when_read_then_hours_minutes_and_seconds_add_up() {
        let long = 10_000_000_000;
        assert_eq!(parse_time("1:02:03", long), Ok(3_723_000_000));
        assert_eq!(parse_time("0:00:05", long), Ok(5_000_000));
    }

    #[test]
    fn given_the_exact_duration_when_read_then_it_is_accepted_and_one_second_more_is_out_of_range() {
        assert_eq!(parse_time("02:30", DURATION), Ok(150_000_000));
        assert_eq!(parse_time("02:31", DURATION), Err(TimeError::OutOfRange));
        // Durée non entière : 150,5 s accepte « 02:30 » mais pas « 02:31 ».
        assert_eq!(parse_time("02:30", 150_500_000), Ok(150_000_000));
        assert_eq!(parse_time("02:31", 150_500_000), Err(TimeError::OutOfRange));
    }

    #[test]
    fn given_a_time_after_the_end_when_read_then_it_is_out_of_range_not_unreadable() {
        assert_eq!(parse_time("99:00", DURATION), Err(TimeError::OutOfRange));
        assert_eq!(parse_time("1:00:00", DURATION), Err(TimeError::OutOfRange));
        assert_eq!(parse_time("99999999999999999999999999:00", DURATION), Err(TimeError::OutOfRange), "énorme");
        assert_eq!(
            parse_time("99999999999999999999999999:00", i64::MAX),
            Err(TimeError::OutOfRange),
            "même au maximum"
        );
    }

    #[test]
    fn given_something_that_is_not_a_time_when_read_then_it_is_refused_whatever_the_duration() {
        for text in [
            "abc",
            "",
            "   ",
            "1:2:3:4",
            "90",
            "-1:00",
            "+1:00",
            "1:60",
            "1:75:00",
            "1:00:60",
            ":30",
            "1:",
            "1::30",
            "1.5:00",
            "1:30s",
            "١:٣٠",
            "１:３０",
            "1 : 30",
            "0x1:00",
            "1e1:00",
        ] {
            assert_eq!(parse_time(text, i64::MAX), Err(TimeError::NotATime), "{text:?}");
        }
        let long = format!("{}:00", "9".repeat(MAX_INPUT_CHARS));
        assert_eq!(parse_time(&long, i64::MAX), Err(TimeError::NotATime), "plus de {MAX_INPUT_CHARS} caractères");
    }

    #[test]
    fn given_an_error_when_coded_then_the_codes_are_the_ones_of_the_interface() {
        assert_eq!(TimeError::NotATime.code(), 1);
        assert_eq!(TimeError::OutOfRange.code(), 2);
    }

    #[test]
    fn given_the_remaining_mode_when_playback_advances_then_the_right_time_decreases_down_to_zero() {
        assert_eq!(right_time_text(42_000_000, DURATION, false), "02:30");
        assert_eq!(right_time_text(42_000_000, DURATION, true), "-01:48");
        assert_eq!(right_time_text(100_000_000, DURATION, true), "-00:50");
        assert_eq!(right_time_text(DURATION, DURATION, true), "-00:00");
        assert_eq!(right_time_text(DURATION + 5, DURATION, true), "-00:00", "jamais négatif");
        assert_eq!(right_time_text(0, 3_661_000_000, true), "-1:01:01");
    }

    // --- Bulle de survol (lot T.1) ---

    #[test]
    fn given_a_3600_second_bar_when_the_middle_is_pointed_then_the_target_is_1800_seconds_read_30_00() {
        assert_eq!(seek_target_seconds(0.5, 3600.0), 1800.0);
        assert_eq!(seek_time_label(seek_target_seconds(0.5, 3600.0)), "30:00");
    }

    #[test]
    fn given_a_target_with_a_fraction_when_pointed_then_it_is_rounded_down_to_the_displayed_second() {
        // 0,3467 de 3 600 s = 1 248,12 s : lu « 20:48 », atteint à 1 248 s pile.
        assert_eq!(seek_target_seconds(0.3467, 3600.0), 1248.0);
        assert_eq!(seek_time_label(1248.0), "20:48");
    }

    #[test]
    fn given_the_right_edge_when_pointed_then_the_target_stays_before_the_end_guard() {
        // Le modèle ne dépasse jamais « durée - 0,1 s » : la bulle dit « 59:59 », jamais « 1:00:00 ».
        let target = seek_target_seconds(1.0, 3600.0);
        assert_eq!(target, 3599.0);
        assert_eq!(seek_time_label(target), "59:59");
        assert_eq!(seek_time_label(seek_target_seconds(1.0, 3661.0)), "1:01:00");
    }

    #[test]
    fn given_a_point_outside_the_bar_when_pointed_then_it_is_held_between_start_and_end() {
        assert_eq!(seek_target_seconds(-0.4, 3600.0), 0.0);
        assert_eq!(seek_target_seconds(7.0, 3600.0), 3599.0);
        assert_eq!(seek_target_seconds(f32::NAN, 3600.0), 0.0);
    }

    #[test]
    fn given_no_known_duration_when_pointed_then_the_target_is_zero_and_never_negative() {
        for duration in [0.0, -5.0, f32::NAN] {
            assert_eq!(seek_target_seconds(0.5, duration), 0.0);
        }
        // Une durée plus courte que la garde de fin : rien d'atteignable après 0.
        assert_eq!(seek_target_seconds(1.0, 0.05), 0.0);
        assert_eq!(seek_time_label(-3.0), "00:00");
    }

    #[test]
    fn given_the_label_when_the_target_passes_an_hour_then_it_reads_h_mm_ss_like_the_bars() {
        assert_eq!(seek_time_label(5025.0), "1:23:45");
        assert_eq!(seek_time_label(307.0), "05:07");
    }
}
