//! Interface du lecteur (sous-lot 1.7) : ce qui se décide **sans fenêtre** (table d'actions, ligne de commande,
//! modèle d'état, thèmes, anti-veille, fusion des seeks, masquage après inactivité) et les vues Slint
//! (fenêtre du lecteur, barre du plein écran). Les textes sont traduits par `@tr` (sous-lot 1.8, module `i18n`).
//!
//! Tout le code qui décide est pur et testé sans écran ; le programme principal (`utsushi-app`) relie ce modèle au
//! moteur de lecture, aux fenêtres Win32 et aux processus fils.

#![deny(unsafe_code)]

pub mod about;
pub mod actions;
pub mod cmdline;
pub mod errors;
pub mod i18n;
pub mod idle;
pub mod menu;
pub mod model;
pub mod osd;
pub mod playlist;
pub mod power;
pub mod properties;
pub mod seek;
pub mod shortcuts;
pub mod subtitles;
pub mod temps;
pub mod theme;
pub mod wheel;

pub use actions::{ActionId, ActionTable, Context, ContextState, Gesture, Input, KeyCode, MacShortcut, Modifiers};
pub use cmdline::Command;
pub use errors::{ErrorKind, UserError};
pub use i18n::Language;
pub use model::{
    CHAPTER_PREV_THRESHOLD_US, Chapter, Effect, EndAction, MarkerError, MarkerErrorKind, Model, Screen, Status,
};
pub use playlist::{
    MAX_CONSECUTIVE_FAILURES, MAX_DISPLAY_NAME_CHARS, MAX_PLAYLIST_ENTRIES, PlaylistEntry, PlaylistState,
    PlaylistWindow, PlaylistWindowRow, WINDOW_HALF_SPAN, sanitize_display_name,
};
pub use theme::{Theme, ThemeId};

/// Les vues compilées depuis `ui/*.slint`.
#[allow(clippy::all, clippy::pedantic, clippy::nursery, missing_docs, unused_qualifications)]
pub mod view {
    slint::include_modules!();
}

pub use view::{
    AboutWindow, BarWindow, ChapterRow, EqualizerWindow, MainWindow, MenuRow, MenuWindow, OsdWindow, Platform,
    PlaylistRow, PropertiesWindow, PropertyChapterRow, PropertyTrackRow, RecentRow, ShortcutRow, ShortcutsWindow,
    SubtitleStyleView, Texts,
};

use slint::{Color, ComponentHandle};

fn color(rgb: theme::Rgb) -> Color {
    Color::from_rgb_u8(rgb[0], rgb[1], rgb[2])
}

fn px(value: u32) -> f32 {
    // Les tailles de thème sont bornées (96 au plus) : la conversion est exacte.
    value as f32
}

/// Pose les jetons d'un thème sur une fenêtre (chaque fenêtre Slint a sa propre instance du global `Theme`).
macro_rules! apply_theme_to {
    ($window:expr, $theme:expr) => {{
        let tokens = $window.global::<view::Theme>();
        let (colors, sizes) = (&$theme.colors, &$theme.sizes);
        tokens.set_background(color(colors.background));
        tokens.set_surface(color(colors.surface));
        tokens.set_surface_raised(color(colors.surface_raised));
        tokens.set_text(color(colors.text));
        tokens.set_text_muted(color(colors.text_muted));
        tokens.set_accent(color(colors.accent));
        tokens.set_on_accent(color(colors.on_accent));
        tokens.set_focus(color(colors.focus));
        tokens.set_border(color(colors.border));
        tokens.set_error(color(colors.error));
        tokens.set_font_size(px(sizes.font_size));
        tokens.set_radius(px(sizes.radius));
        tokens.set_spacing(px(sizes.spacing));
        tokens.set_control_height(px(sizes.control_height));
        tokens.set_focus_width(px(sizes.focus_width));
    }};
}

/// Branche les calculs de la barre de position (temps visé, texte de la bulle de survol) à une fenêtre : le survol et
/// le clic passent par les mêmes fonctions de `temps.rs`.
macro_rules! wire_seek_time_to {
    ($window:expr) => {{
        let seek = $window.global::<view::SeekTime>();
        seek.on_target_at(temps::seek_target_seconds);
        seek.on_label(|seconds| temps::seek_time_label(seconds).into());
        seek.on_bubble_label(|seconds| temps::seek_time_label(seconds).into());
    }};
}

/// Branche le temps visé et la bulle de survol de la barre de position du lecteur.
pub fn wire_seek_time_main(window: &MainWindow) {
    wire_seek_time_to!(window);
}

/// Branche le temps visé et la bulle de survol de la barre du plein écran.
pub fn wire_seek_time_bar(window: &BarWindow) {
    wire_seek_time_to!(window);
}

/// Applique `theme` à la fenêtre du lecteur.
pub fn apply_theme_to_main(window: &MainWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Applique `theme` à la barre du plein écran.
pub fn apply_theme_to_bar(window: &BarWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Applique `theme` à la fenêtre de superposition des retours à l'écran (sous-lot 2.8).
pub fn apply_theme_to_osd(window: &OsdWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Applique `theme` à la fenêtre du menu contextuel (lot M.0).
pub fn apply_theme_to_menu(window: &MenuWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Remplace les lignes du menu contextuel ; au retour, `content-height` est celle des nouvelles lignes.
pub fn set_menu_rows(window: &MenuWindow, rows: Vec<MenuRow>) {
    window.set_with_mention(
        rows.iter().any(|row| row.adapted || (row.kind == "audio-clear-voices" && row.detail == "no-effect")),
    );
    window.set_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
    // Slint ne crée les lignes d'une liste qu'au rendu ou à un événement d'entrée, et une fenêtre cachée n'est jamais
    // rendue : la taille lue serait celle des anciennes lignes. « Pointeur sorti » les crée sans rien faire d'autre.
    window.window().dispatch_event(slint::platform::WindowEvent::PointerExited);
}

/// Applique `theme` à la fenêtre flottante des raccourcis clavier.
pub fn apply_theme_to_shortcuts(window: &ShortcutsWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Applique `theme` à la fenêtre Égaliseur (lot E3).
pub fn apply_theme_to_equalizer(window: &EqualizerWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Applique `theme` à la fenêtre Propriétés (lot T2).
pub fn apply_theme_to_properties(window: &PropertiesWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Applique `theme` à la fenêtre « À propos » (lot A1).
pub fn apply_theme_to_about(window: &AboutWindow, theme: &Theme) {
    apply_theme_to!(window, theme);
}

/// Un temps affiché `mm:ss`, ou `h:mm:ss` au-delà d'une heure.
pub fn format_time(us: i64) -> String {
    let total = us.max(0) / 1_000_000;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes:02}:{seconds:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn given_times_when_formatted_then_minutes_seconds_and_hours_are_shown() {
        assert_eq!(format_time(0), "00:00");
        assert_eq!(format_time(-5), "00:00");
        assert_eq!(format_time(59_999_999), "00:59");
        assert_eq!(format_time(61_000_000), "01:01");
        assert_eq!(format_time(3_599_000_000), "59:59");
        assert_eq!(format_time(3_661_000_000), "1:01:01");
    }
}
