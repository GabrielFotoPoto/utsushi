//! Le style des sous-titres tel que l'interface le lit (lot ST.12) : la structure Slint remplie d'après les préférences.
//! Les valeurs numériques sont celles décrites dans `ui/subtitle_style.slint` (position dans les choix fermés de
//! `utsushi-store`) ; rien n'est interprété ici, les valeurs viennent déjà validées du fichier de préférences.

use utsushi_store::Preferences;
use utsushi_store::prefs::{
    SubtitleBackColor, SubtitleChoice, SubtitleFill, SubtitleKind, SubtitleLanguage, SubtitlePosition,
    SubtitleTextColor,
};
use utsushi_ui::SubtitleStyleView;

/// La vue du style et de la langue préférée des préférences données.
pub fn view_of(prefs: &Preferences) -> SubtitleStyleView {
    let style = prefs.subtitle;
    let (on_white, on_black) = style.worst_case_contrast();
    SubtitleStyleView {
        size: i32::from(style.size),
        color: index_of(&SubtitleTextColor::ALL, style.color),
        fill: match style.fill {
            SubtitleFill::None => 0,
            SubtitleFill::Translucent => 1,
            SubtitleFill::Opaque => 2,
        },
        back: index_of(&SubtitleBackColor::ALL, style.back),
        position: match style.position {
            SubtitlePosition::Top => 0,
            SubtitlePosition::Bottom => 1,
        },
        margin: i32::from(style.margin),
        respect: style.respect_file_style,
        language: prefs
            .subtitle_language
            .map_or(0, |language| SubtitleLanguage::ALL.iter().position(|l| *l == language).map_or(7, index_rank)),
        remember: prefs.remember_subtitles,
        last_choice: match prefs.subtitle_choice {
            None => 0,
            Some(SubtitleChoice { shown: false, .. }) => 1,
            Some(SubtitleChoice { kind: SubtitleKind::Full, .. }) => 2,
            Some(SubtitleChoice { kind: SubtitleKind::Forced, .. }) => 3,
            Some(SubtitleChoice { kind: SubtitleKind::Sdh, .. }) => 4,
        },
        other_language: prefs
            .subtitle_language
            .as_ref()
            .map_or_else(Default::default, |language| language.code().into()),
        contrast_white: tenths(on_white),
        contrast_black: tenths(on_black),
        readable: style.is_readable(),
    }
}

fn index_rank(index: usize) -> i32 {
    i32::try_from(index + 1).unwrap_or(0)
}

fn index_of<T: PartialEq + Copy>(all: &[T], value: T) -> i32 {
    all.iter().position(|v| *v == value).map_or(0, |index| i32::try_from(index).unwrap_or(0))
}

/// Le rapport de contraste en dixièmes, arrondi **vers le bas** : « 4,5 » n'est jamais affiché pour 4,46.
fn tenths(ratio: f64) -> i32 {
    (ratio * 10.0).floor().clamp(0.0, 210.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use utsushi_store::prefs::SubtitleStyle;

    #[test]
    fn given_the_defaults_when_viewed_then_the_values_match_the_slint_defaults() {
        let view = view_of(&Preferences::default());
        assert_eq!((view.size, view.color, view.fill, view.back, view.position, view.margin), (50, 0, 1, 0, 1, 6));
        assert_eq!((view.respect, view.language, view.readable), (false, 0, true));
        // Blanc sur noir à 60 % : plus de 4,5 pour 1 sur fond blanc comme sur fond noir.
        assert!(
            view.contrast_white >= 45 && view.contrast_black >= 45,
            "{} {}",
            view.contrast_white,
            view.contrast_black
        );
    }

    #[test]
    fn given_a_custom_style_when_viewed_then_each_choice_has_its_slint_index() {
        let prefs = Preferences {
            subtitle: SubtitleStyle {
                size: 75,
                color: SubtitleTextColor::Green,
                fill: SubtitleFill::Opaque,
                back: SubtitleBackColor::Maroon,
                position: SubtitlePosition::Top,
                margin: 12,
                respect_file_style: true,
            },
            subtitle_language: Some(SubtitleLanguage::ITALIAN),
            ..Preferences::default()
        };
        let view = view_of(&prefs);
        assert_eq!((view.size, view.color, view.fill, view.back, view.position, view.margin), (75, 3, 2, 2, 0, 12));
        assert_eq!((view.respect, view.language), (true, 6));
    }

    /// Lot S-b : la case, le dernier choix et une langue hors de la liste (affichée telle quelle).
    #[test]
    fn given_a_remembered_choice_when_viewed_then_the_panel_can_say_it() {
        let view = view_of(&Preferences::default());
        assert_eq!((view.remember, view.last_choice, view.other_language.as_str()), (true, 0, ""));
        let prefs = Preferences {
            subtitle_language: SubtitleLanguage::from_code("por"),
            subtitle_choice: Some(SubtitleChoice { kind: SubtitleKind::Sdh, shown: true }),
            ..Preferences::default()
        };
        let view = view_of(&prefs);
        assert_eq!((view.language, view.last_choice, view.other_language.as_str()), (7, 4, "por"));
        let off = Some(SubtitleChoice { kind: SubtitleKind::Sdh, shown: false });
        assert_eq!(view_of(&Preferences { subtitle_choice: off, ..prefs }).last_choice, 1);
    }

    /// Les couleurs du fichier Slint sont celles du schéma de préférences : une pastille ne ment pas sur le fond réel.
    #[test]
    fn given_the_slint_colors_when_compared_then_they_are_the_store_colors() {
        let source = include_str!("../../utsushi-ui/ui/subtitle_style.slint").to_ascii_lowercase();
        let hex = |rgb: [u8; 3]| format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
        for color in SubtitleTextColor::ALL {
            assert!(source.contains(&hex(color.rgb())), "texte {color:?} : {}", hex(color.rgb()));
        }
        for color in SubtitleBackColor::ALL {
            assert!(source.contains(&hex(color.rgb())), "fond {color:?} : {}", hex(color.rgb()));
        }
        for fill in [SubtitleFill::None, SubtitleFill::Translucent, SubtitleFill::Opaque] {
            assert!(source.contains(&format!("{:.1}", fill.alpha())), "opacité {fill:?}");
        }
    }

    /// CT7 : chaque combinaison de couleurs que le panneau propose se juge contre le pire fond possible, et la valeur par
    /// défaut est lisible. Une combinaison illisible est signalée par `readable` (le panneau l'écrit), jamais cachée.
    #[test]
    fn given_every_combination_when_measured_then_the_default_is_readable_and_the_flag_matches_the_ratios() {
        assert!(SubtitleStyle::default().is_readable());
        let mut unreadable = 0;
        for color in SubtitleTextColor::ALL {
            for fill in [SubtitleFill::None, SubtitleFill::Translucent, SubtitleFill::Opaque] {
                for back in SubtitleBackColor::ALL {
                    let style = SubtitleStyle { color, fill, back, ..SubtitleStyle::default() };
                    let (white, black) = style.worst_case_contrast();
                    assert_eq!(style.is_readable(), white >= 4.5 && black >= 4.5);
                    unreadable += i32::from(!style.is_readable());
                }
            }
        }
        // Sans fond, du texte clair est illisible sur une image blanche : le panneau doit pouvoir le dire.
        assert!(unreadable > 0);
        let no_background = SubtitleStyle { fill: SubtitleFill::None, ..SubtitleStyle::default() };
        assert!(!no_background.is_readable());
    }

    #[test]
    fn given_a_ratio_when_cut_in_tenths_then_it_rounds_down() {
        assert_eq!(tenths(4.46), 44);
        assert_eq!(tenths(4.5), 45);
        assert_eq!(tenths(21.0), 210);
        assert_eq!(tenths(f64::NAN), 0);
    }
}
