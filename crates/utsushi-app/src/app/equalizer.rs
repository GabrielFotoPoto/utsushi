//! La fenêtre « Égaliseur » du lecteur (lot E3) : ouverture, commandes et recopie du réglage.

use std::rc::Weak;
use std::time::Duration;

use slint::{ComponentHandle, Model as _, ModelRc, Timer, TimerMode, VecModel};
use utsushi_ui::actions::{ActionId, ContextState, Modifiers, equalizer_step, input_from_slint};

use super::equalizer_state::{chosen, margin_db, window_rect, with_band};
use super::{APP, App, VOLUME_SAVE_DELAY, rect_of, work_area_near};
use crate::app::EngineCommand;
use crate::audio::{AudioProcessing, equalizer_db_of};
use crate::data::{ExclusionNote, PanelNote};
use crate::shortcuts_window::EqualizerPopup;

/// Actions de la table que la fenêtre laisse au lecteur : le saut dans la vidéo, et ce qui la ferme.
const KEPT: [ActionId; 8] = [
    ActionId::Back,
    ActionId::Forward,
    ActionId::BackMedium,
    ActionId::ForwardMedium,
    ActionId::BackLong,
    ActionId::ForwardLong,
    ActionId::Equalizer,
    ActionId::CloseEqualizer,
];

impl App {
    pub(super) fn set_equalizer_open(&self, open: bool) {
        if !open {
            if let Some(popup) = self.equalizer.borrow().as_ref() {
                popup.hide();
            }
            // SAFETY : fenêtre du lecteur, vivante ; l'utilisateur vient d'agir dans ce processus.
            #[allow(unsafe_code)]
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(self.main_hwnd) };
            self.main.invoke_focus_window();
            return;
        }
        if self.equalizer_unavailable.get() || (self.equalizer.borrow().is_none() && !self.create_equalizer()) {
            self.model.borrow_mut().close_equalizer();
            return;
        }
        self.sync_equalizer();
        self.settle_equalizer(0);
    }

    fn create_equalizer(&self) -> bool {
        let weak = APP.with(|slot| slot.borrow().as_ref().map(std::rc::Rc::downgrade));
        match EqualizerPopup::create_equalizer(self.main_hwnd, &self.theme.borrow()) {
            Ok(popup) => {
                wire(&popup, weak);
                *self.equalizer.borrow_mut() = Some(popup);
                true
            }
            Err(_) => {
                self.equalizer_unavailable.set(true);
                false
            }
        }
    }

    /// Pose la fenêtre et lui donne le clavier ; recommence tant que Windows ne l'a pas créée.
    fn settle_equalizer(&self, tries: u32) {
        if !self.model.borrow().equalizer_open() {
            return;
        }
        let owner = rect_of(self.main_hwnd);
        let work = work_area_near(owner).unwrap_or((
            owner.0,
            owner.1,
            owner.0.saturating_add(i32::try_from(owner.2).unwrap_or(800)),
            owner.1.saturating_add(i32::try_from(owner.3).unwrap_or(600)),
        ));
        let rect = window_rect(owner, work, self.main.window().scale_factor());
        if let Some(popup) = self.equalizer.borrow().as_ref()
            && popup.hwnd().is_some()
            && popup.place(rect, true)
        {
            popup.take_foreground();
            return;
        }
        if tries < 200 {
            let weak = APP.with(|slot| slot.borrow().as_ref().map(std::rc::Rc::downgrade));
            Timer::single_shot(Duration::from_millis(u64::from(tries.clamp(1, 10))), move || {
                if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                    app.settle_equalizer(tries + 1);
                }
            });
        }
    }

    /// Recopie le réglage et l'état du fichier dans la fenêtre, si elle existe.
    pub(super) fn sync_equalizer(&self) {
        let popup = self.equalizer.borrow();
        let Some(popup) = popup.as_ref() else { return };
        let setting = self.data.borrow().preferences().audio_equalizer;
        let gains = equalizer_db_of(setting);
        if let utsushi_store::prefs::EqualizerSetting::Custom(custom) = setting {
            self.equalizer_custom.set(Some(custom));
        }
        let no_audio = self.model.borrow().has_video()
            && self.audio_entries.borrow().is_empty()
            && self.external_audio_entry.borrow().is_none();
        let window = popup.window();
        window.set_gains(ModelRc::new(VecModel::from(gains.map(i32::from).to_vec())));
        window.set_preset(setting.name().into());
        window.set_has_custom(self.equalizer_custom.get().is_some());
        window.set_margin_db(margin_db(gains));
        window.set_neutral(gains == [0; 5]);
        window.set_no_audio(no_audio);
    }

    /// Un réglage choisi dans la fenêtre : entendu tout de suite, écrit après le même délai de calme que le volume.
    fn set_equalizer(&self, setting: utsushi_store::prefs::EqualizerSetting) {
        self.data.borrow_mut().preview_equalizer(setting);
        let weak = APP.with(|slot| slot.borrow().as_ref().map(std::rc::Rc::downgrade));
        self.equalizer_timer.start(TimerMode::SingleShot, VOLUME_SAVE_DELAY, move || {
            if let Some(app) = weak.as_ref().and_then(Weak::upgrade) {
                app.flush_equalizer();
            }
        });
        self.note.set(PanelNote::None);
        self.excluded_note.set(ExclusionNote::None);
        let prefs = self.data.borrow().preferences();
        self.send(EngineCommand::SetAudioProcessing(AudioProcessing::from_prefs(&prefs)));
        self.sync_data();
        self.sync_equalizer();
    }

    /// Écrit le réglage en attente, si les règles le permettent ; sans attente, ne fait rien.
    pub(super) fn flush_equalizer(&self) {
        self.equalizer_timer.stop();
        let saved = self.data.borrow_mut().save_equalizer();
        if let Some(saved) = saved {
            self.note.set(saved.into());
            self.sync_data();
        }
    }

    fn equalizer_action(&self, action: ActionId) {
        let effects = self.model.borrow_mut().perform(action);
        self.apply(effects);
    }
}

fn wire(popup: &EqualizerPopup, weak: Option<Weak<App>>) {
    let window = popup.window();
    let app = move || weak.as_ref().and_then(Weak::upgrade);
    window.on_close_requested({
        let app = app.clone();
        move || {
            if let Some(app) = app() {
                app.equalizer_action(ActionId::CloseEqualizer);
            }
        }
    });
    window.on_preset_chosen({
        let app = app.clone();
        move |id| {
            if let Some(app) = app()
                && let Some(setting) = chosen(&id, app.equalizer_custom.get())
            {
                app.set_equalizer(setting);
            }
        }
    });
    window.on_band_changed({
        let app = app.clone();
        move |band, db| {
            if let Some(app) = app() {
                let current = app.data.borrow().preferences().audio_equalizer;
                app.set_equalizer(with_band(current, band, db));
            }
        }
    });
    window.on_reset_requested({
        let app = app.clone();
        move || {
            if let Some(app) = app() {
                app.set_equalizer(utsushi_store::prefs::EqualizerSetting::Flat);
            }
        }
    });
    let weak_window = window.as_weak();
    window.on_key_event(move |text, ctrl, alt, shift| {
        let (Some(app), Some(window)) = (app(), weak_window.upgrade()) else { return false };
        let band = window.get_focused_band();
        let Some(input) = input_from_slint(text.as_str(), Modifiers { ctrl, alt, shift }) else { return false };
        let context = ContextState {
            equalizer_shown: true,
            equalizer_band_focused: band >= 0,
            control_focused: true,
            ..ContextState::default()
        };
        let action = app.model.borrow().table().resolve(input, context);
        let gain = usize::try_from(band).ok().and_then(|band| window.get_gains().row_data(band));
        if let Some(db) = action.zip(gain).and_then(|(action, gain)| equalizer_step(action, gain)) {
            let current = app.data.borrow().preferences().audio_equalizer;
            app.set_equalizer(with_band(current, band, db));
            return true;
        }
        match action.filter(|action| KEPT.contains(action)) {
            Some(action) => {
                app.equalizer_action(action);
                true
            }
            None => false,
        }
    });
}
