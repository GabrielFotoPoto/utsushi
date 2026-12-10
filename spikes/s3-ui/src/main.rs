//! Spike S3 : fenêtre de lecteur factice (Slint + AccessKit), thème TOML, textes Fluent.
//! Options : `--lang fr|en|ar`, `--theme <fichier.toml>`, `--autoplay`, `--exit-after-first-frame`.
mod i18n;
mod theme;

use i18n::{decimal, Lang, Localizer};
use slint::{
    Color, ComponentHandle, ModelRc, RenderingState, SharedString, Timer, TimerMode, VecModel,
};
use std::{cell::RefCell, io::Read, path::PathBuf, rc::Rc, time::Duration, time::Instant};

// Deux interfaces sont compilées par build.rs : on inclut celle du lecteur explicitement.
include!(concat!(env!("OUT_DIR"), "/player.rs"));

const TOTAL_SECS: f32 = 240.0;

struct App {
    ui: slint::Weak<PlayerWindow>,
    lang: Lang,
    themes: Vec<PathBuf>,
    theme_index: usize,
    status: Option<(&'static str, String)>,
}

/// Lit un fichier de thème en bornant la lecture, puis le valide.
fn read_theme(path: &std::path::Path) -> Result<theme::Theme, String> {
    let mut text = String::new();
    let file = std::fs::File::open(path).map_err(|e| format!("lecture impossible : {e}"))?;
    file.take(theme::MAX_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("lecture impossible : {e}"))?;
    theme::load(&text)
}

fn rgb(hex: &str) -> Color {
    let [r, g, b] = theme::parse_color(hex).expect("couleur déjà validée");
    Color::from_rgb_u8(r, g, b)
}

impl App {
    fn apply_theme(&mut self, path: &std::path::Path) {
        match read_theme(path) {
            Ok(t) => {
                let ui = self.ui.unwrap();
                let g = ui.global::<Theme>();
                g.set_background(rgb(&t.colors.background));
                g.set_surface(rgb(&t.colors.surface));
                g.set_text(rgb(&t.colors.text));
                g.set_accent(rgb(&t.colors.accent));
                g.set_focus_ring(rgb(&t.colors.focus_ring));
                g.set_font_size(t.sizes.font_size);
                g.set_radius(t.sizes.radius);
                g.set_spacing(t.sizes.spacing);
                g.set_control_height(t.sizes.control_height);
                g.set_focus_width(t.sizes.focus_width);
                self.status = Some(("status-theme-ok", t.name));
            }
            // Thème refusé : l'apparence précédente reste intacte, l'erreur est annoncée.
            Err(reason) => self.status = Some(("status-theme-refused", reason)),
        }
    }

    fn apply_texts(&self, position: f32, bitrate_tick: u32) {
        let ui = self.ui.unwrap();
        let l = Localizer::new(self.lang);
        let s = ui.global::<Strings>();
        let mmss = |secs: f32| format!("{:02}:{:02}", secs as u32 / 60, secs as u32 % 60);
        let (name, value) = match &self.status {
            Some((id, v)) => (*id, v.as_str()),
            None => ("status-theme-ok", ""),
        };
        let arg = if name == "status-theme-ok" {
            "name"
        } else {
            "reason"
        };
        s.set_app_title(l.t("app-title", &[]).into());
        s.set_play(l.t("play", &[]).into());
        s.set_pause(l.t("pause", &[]).into());
        s.set_seek(l.t("seek", &[]).into());
        s.set_volume(l.t("volume", &[]).into());
        s.set_tracks(
            format!(
                "{} : {}",
                l.t("tracks", &[]),
                l.t("tracks-count", &[("count", 3.into())])
            )
            .into(),
        );
        s.set_language_button(l.t("language-button", &[]).into());
        s.set_theme_button(l.t("theme-button", &[]).into());
        let video = 4.0 + (bitrate_tick % 5) as f64 * 0.25;
        s.set_bitrate(
            l.t(
                "bitrate",
                &[
                    ("video", decimal(self.lang, video).into()),
                    ("audio", 640.into()),
                ],
            )
            .into(),
        );
        s.set_position_text(
            l.t(
                "position-text",
                &[
                    ("current", mmss(position).into()),
                    ("total", mmss(TOTAL_SECS).into()),
                ],
            )
            .into(),
        );
        s.set_volume_text(
            l.t(
                "volume-text",
                &[("percent", (ui.get_volume().round() as i64).into())],
            )
            .into(),
        );
        s.set_status(if value.is_empty() {
            SharedString::new()
        } else {
            l.t(name, &[(arg, value.into())]).into()
        });
        let names: Vec<SharedString> = ["track-main", "track-original", "track-comment"]
            .iter()
            .map(|k| l.t(k, &[]).into())
            .collect();
        s.set_track_names(ModelRc::new(VecModel::from(names)));
        ui.set_rtl(self.lang.is_rtl());
    }
}

fn arg_value(flag: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1).cloned())
}

fn main() -> Result<(), slint::PlatformError> {
    let started = Instant::now();
    let ui = PlayerWindow::new()?;
    let dir = PathBuf::from(arg_value("--themes").unwrap_or_else(|| "themes".into()));
    let mut themes: Vec<PathBuf> = [
        "dark",
        "light",
        "high-contrast",
        "rejected/low-contrast",
        "rejected/unknown-key",
        "rejected/malformed",
    ]
    .iter()
    .map(|n| dir.join(format!("{n}.toml")))
    .collect();
    if let Some(p) = arg_value("--theme") {
        themes.insert(0, p.into());
    }
    let lang = arg_value("--lang")
        .and_then(|t| Lang::from_tag(&t))
        .unwrap_or(Lang::Fr);
    let app = Rc::new(RefCell::new(App {
        ui: ui.as_weak(),
        lang,
        themes,
        theme_index: 0,
        status: None,
    }));
    let first = app.borrow().themes[0].clone();
    app.borrow_mut().apply_theme(&first);
    app.borrow().apply_texts(0.0, 0);
    ui.set_playing(std::env::args().any(|a| a == "--autoplay"));

    let tick = Rc::new(RefCell::new(0u32));
    {
        let ui_w = ui.as_weak();
        ui.on_toggle_play(move || {
            let ui = ui_w.unwrap();
            ui.set_playing(!ui.get_playing());
        });
    }
    {
        let (app, ui_w) = (app.clone(), ui.as_weak());
        ui.on_seek(move |v| {
            let ui = ui_w.unwrap();
            ui.set_position(v);
            app.borrow().apply_texts(v, 0);
        });
    }
    {
        let (app, ui_w) = (app.clone(), ui.as_weak());
        ui.on_set_volume(move |v| {
            let ui = ui_w.unwrap();
            ui.set_volume(v);
            app.borrow().apply_texts(ui.get_position(), 0);
        });
    }
    {
        let ui_w = ui.as_weak();
        ui.on_select_track(move |i| ui_w.unwrap().set_current_track(i));
    }
    {
        let (app, ui_w) = (app.clone(), ui.as_weak());
        ui.on_cycle_language(move || {
            let mut a = app.borrow_mut();
            a.lang = a.lang.next();
            a.apply_texts(ui_w.unwrap().get_position(), 0);
        });
    }
    {
        let (app, ui_w) = (app.clone(), ui.as_weak());
        ui.on_cycle_theme(move || {
            let mut a = app.borrow_mut();
            a.theme_index = (a.theme_index + 1) % a.themes.len();
            let path = a.themes[a.theme_index].clone();
            a.apply_theme(&path);
            a.apply_texts(ui_w.unwrap().get_position(), 0);
        });
    }
    let timer = Timer::default();
    {
        let (app, ui_w) = (app.clone(), ui.as_weak());
        timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
            let ui = ui_w.unwrap();
            *tick.borrow_mut() += 1;
            if ui.get_playing() {
                ui.set_position((ui.get_position() + 1.0).min(TOTAL_SECS));
            }
            app.borrow().apply_texts(ui.get_position(), *tick.borrow());
        });
    }
    let quit = std::env::args().any(|a| a == "--exit-after-first-frame");
    let report = move || {
        println!(
            "premiere_image_ms={:.0}",
            started.elapsed().as_secs_f64() * 1000.0
        );
        if quit {
            let _ = slint::quit_event_loop();
        }
    };
    let done = std::cell::Cell::new(false);
    let notifier = ui.window().set_rendering_notifier(move |state, _| {
        if matches!(state, RenderingState::AfterRendering) && !done.replace(true) {
            report();
        }
    });
    if notifier.is_err() {
        // Moteur logiciel : pas de notification de rendu, on mesure à la première itération de la boucle d'événements.
        Timer::single_shot(Duration::ZERO, move || {
            println!(
                "premiere_image_ms={:.0} (boucle d'evenements)",
                started.elapsed().as_secs_f64() * 1000.0
            );
            if quit {
                let _ = slint::quit_event_loop();
            }
        });
    }
    ui.run()
}
