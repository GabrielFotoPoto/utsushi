//! Barre des menus et menu contextuel de macOS (maquette M.7). Les entrées sont des actions de la table, exécutées par le
//! même chemin que les touches ; leurs touches et leurs noms viennent de la table et de `Texts`.
#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionVersion, NSApplication,
    NSControlStateValueOff, NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSMenuItem,
    NSMenuItemValidation,
};
use objc2_foundation::{NSDictionary, NSObject, NSObjectNSDelayedPerforming, NSObjectProtocol, NSString};
use utsushi_ui::{ActionId, ActionTable, MacShortcut};

/// Ce qu'une ligne montre au moment où le menu s'ouvre.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ItemState {
    pub is_enabled: bool,
    pub is_checked: bool,
}

/// Ce que les menus demandent à l'application.
pub trait Commands {
    fn perform(&self, action: ActionId);
    fn state(&self, action: ActionId) -> ItemState;
    /// Un champ de saisie est ouvert : les flèches avec ⌘ y déplacent le curseur.
    fn is_typing(&self) -> bool;
    fn quit(&self);
}

#[derive(Debug, Clone, Copy)]
enum Item {
    Action(ActionId),
    About,
    Hide,
    HideOthers,
    ShowAll,
    Quit,
    Minimize,
    Separator,
}

use Item::{Action, Separator};

const APPLICATION: &[Item] = &[
    Item::About,
    Separator,
    Action(ActionId::Preferences),
    Separator,
    Item::Hide,
    Item::HideOthers,
    Item::ShowAll,
    Separator,
    Item::Quit,
];
const FILE: &[Item] = &[
    Action(ActionId::Open),
    Action(ActionId::OpenFolder),
    Separator,
    Action(ActionId::NextFile),
    Action(ActionId::PreviousFile),
    Separator,
    Action(ActionId::Properties),
    Action(ActionId::CaptureImage),
    Action(ActionId::CopyImage),
    Action(ActionId::OpenLocation),
    Action(ActionId::CloseFile),
];
const PLAYBACK: &[Item] = &[
    Action(ActionId::PlayPause),
    Action(ActionId::Back),
    Action(ActionId::Forward),
    Action(ActionId::BackMedium),
    Action(ActionId::ForwardMedium),
    Action(ActionId::BackLong),
    Action(ActionId::ForwardLong),
    Action(ActionId::StepFrame),
    Action(ActionId::Start),
    Action(ActionId::End),
    Action(ActionId::NextChapter),
    Action(ActionId::PreviousChapter),
    Action(ActionId::GotoTime),
    Separator,
    Action(ActionId::Faster),
    Action(ActionId::Slower),
    Action(ActionId::NormalRate),
    Separator,
    Action(ActionId::SetMarkerA),
    Action(ActionId::SetMarkerB),
    Action(ActionId::ClearMarkers),
    Action(ActionId::ToggleFileLoop),
    Action(ActionId::CycleEndAction),
    Action(ActionId::OpenEndChoice),
];
const SOUND: &[Item] = &[
    Action(ActionId::VolumeUp),
    Action(ActionId::VolumeDown),
    Action(ActionId::ToggleMute),
    Separator,
    Action(ActionId::NextAudioTrack),
];
const VIEW: &[Item] = &[
    Action(ActionId::ToggleFullscreen),
    Action(ActionId::ToggleMinimal),
    Separator,
    Action(ActionId::TogglePlaylist),
    Action(ActionId::TogglePlaylistShuffle),
    Action(ActionId::ToggleChapters),
    Separator,
    Action(ActionId::ToggleRemaining),
    Action(ActionId::ToggleBitrate),
];
const WINDOW: &[Item] = &[Item::Minimize, Action(ActionId::ToggleAlwaysOnTop)];
const HELP: &[Item] = &[Action(ActionId::Shortcuts)];

/// Les menus de la barre : le nom de chacun dans `Texts.mac-menu` et ses lignes.
const BAR: [(&str, &[Item]); 7] = [
    ("app", APPLICATION),
    ("file", FILE),
    ("playback", PLAYBACK),
    ("sound", SOUND),
    ("view", VIEW),
    ("window", WINDOW),
    ("help", HELP),
];

/// Menu contextuel : les mêmes lignes que sous Windows, sauf les sous-titres, absents de cette version, et les pistes
/// audio, qui sont dans le menu « Son ».
const CONTEXT: &[Item] = &[
    Action(ActionId::Open),
    Action(ActionId::OpenFolder),
    Action(ActionId::TogglePlaylist),
    Action(ActionId::ToggleChapters),
    Action(ActionId::Properties),
    Action(ActionId::CaptureImage),
    Action(ActionId::CopyImage),
    Action(ActionId::Shortcuts),
];

impl Item {
    /// Identifiant du nom dans `Texts.mac-menu`.
    fn name(self) -> &'static str {
        match self {
            Action(action) => action.name(),
            Item::About => "about",
            Item::Hide => "hide",
            Item::HideOthers => "hide-others",
            Item::ShowAll => "show-all",
            Item::Quit => "app-quit",
            Item::Minimize => "minimize",
            Separator => "",
        }
    }

    fn shortcut(self, table: &ActionTable) -> Option<MacShortcut> {
        match self {
            Action(action) => MacShortcut::of(table, action),
            Item::Hide => Some(MacShortcut::HIDE),
            Item::HideOthers => Some(MacShortcut::HIDE_OTHERS),
            Item::Quit => Some(MacShortcut::QUIT),
            Item::Minimize => Some(MacShortcut::MINIMIZE),
            Item::About | Item::ShowAll | Separator => None,
        }
    }

    /// Le message envoyé, et s'il va à notre cible plutôt qu'à celle que le système choisit.
    fn selector(self) -> (Sel, bool) {
        match self {
            Action(_) | Separator => (sel!(performAction:), true),
            Item::About => (sel!(showAbout:), true),
            Item::Quit => (sel!(quit:), true),
            Item::Hide => (sel!(hide:), false),
            Item::HideOthers => (sel!(hideOtherApplications:), false),
            Item::ShowAll => (sel!(unhideAllApplications:), false),
            Item::Minimize => (sel!(performMiniaturize:), false),
        }
    }
}

define_class!(
    // SAFETY : `NSMenu` n'impose rien à ses sous-classes, et `Bar` n'a pas de `Drop`.
    #[unsafe(super(NSMenu))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Retained<Target>]
    struct Bar;

    // SAFETY : signature d'`NSMenu`.
    impl Bar {
        /// Une touche sans ⌘ n'est qu'affichée ici : sa fenêtre la reçoit et décide, car elle peut servir à un champ, à la
        /// liste ou à un choix ouvert. AppKit donnerait sinon les flèches au menu d'abord.
        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let is_for_field = is_cursor_move(event) && self.ivars().ivars().commands.is_typing();
            event.modifierFlags().contains(NSEventModifierFlags::Command)
                && !is_for_field
                // SAFETY : même message, à la classe mère.
                && unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }
    }
);

struct Ivars {
    commands: Box<dyn Commands>,
}

define_class!(
    // SAFETY : `NSObject` n'impose rien à ses sous-classes, et `Target` n'a pas de `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Target;

    // SAFETY : signatures des messages qu'AppKit envoie à la cible d'une ligne de menu.
    impl Target {
        #[unsafe(method(performAction:))]
        fn perform_action(&self, sender: &NSMenuItem) {
            // Une touche tenue ne rouvre pas un dialogue et n'alterne pas un réglage.
            if let Some(action) = action_of(sender)
                && (may_repeat(action) || !is_key_repeat(self.mtm()))
            {
                self.ivars().commands.perform(action);
            }
        }

        #[unsafe(method(showAbout:))]
        fn show_about(&self, _sender: Option<&AnyObject>) {
            show_about_panel(self.mtm());
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.ivars().commands.quit();
        }

        #[unsafe(method(popUpContextMenu:))]
        fn pop_up_context_menu(&self, menu: &NSMenu) {
            let pointer = NSEvent::mouseLocation();
            menu.popUpMenuPositioningItem_atLocation_inView(None, pointer, None);
        }
    }

    // SAFETY : `NSObjectProtocol` n'impose rien.
    unsafe impl NSObjectProtocol for Target {}

    // SAFETY : signature de `NSMenuItemValidation`.
    unsafe impl NSMenuItemValidation for Target {
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            let state = action_of(item).map(|action| self.ivars().commands.state(action));
            let is_checked = state.is_some_and(|state| state.is_checked);
            item.setState(if is_checked { NSControlStateValueOn } else { NSControlStateValueOff });
            state.is_none_or(|state| state.is_enabled)
        }
    }
);

/// L'action d'une ligne : son rang dans `ActionId::ALL`, plus un (0 : aucune).
fn action_of(item: &NSMenuItem) -> Option<ActionId> {
    let index = usize::try_from(item.tag()).ok()?.checked_sub(1)?;
    ActionId::ALL.get(index).copied()
}

fn tag_of(action: ActionId) -> isize {
    ActionId::ALL.iter().position(|other| *other == action).map_or(0, |index| index as isize + 1)
}

/// Ce qu'on fait défiler en gardant la touche enfoncée.
fn may_repeat(action: ActionId) -> bool {
    use ActionId::{
        Back, BackLong, BackMedium, Faster, Forward, ForwardLong, ForwardMedium, NextChapter, PreviousChapter, Slower,
        StepFrame, VolumeDown, VolumeUp,
    };
    matches!(
        action,
        StepFrame
            | Back
            | Forward
            | BackMedium
            | ForwardMedium
            | BackLong
            | ForwardLong
            | Faster
            | Slower
            | NextChapter
            | PreviousChapter
            | VolumeUp
            | VolumeDown
    )
}

/// Une flèche, avec ou sans Maj : ⌥⌘→ reste au menu.
fn is_cursor_move(event: &NSEvent) -> bool {
    let is_arrow = |text: Retained<NSString>| text.to_string().starts_with(|c| ('\u{f700}'..='\u{f703}').contains(&c));
    !event.modifierFlags().contains(NSEventModifierFlags::Option)
        && event.charactersIgnoringModifiers().is_some_and(is_arrow)
}

fn is_key_repeat(mtm: MainThreadMarker) -> bool {
    let event = NSApplication::sharedApplication(mtm).currentEvent();
    event.is_some_and(|event| event.r#type() == NSEventType::KeyDown && event.isARepeat())
}

fn show_about_panel(mtm: MainThreadMarker) {
    // SAFETY : constantes d'AppKit, toujours présentes.
    let keys =
        unsafe { [NSAboutPanelOptionApplicationName, NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionVersion] };
    let values = ["Utsushi", env!("CARGO_PKG_VERSION"), ""].map(NSString::from_str);
    let objects: Vec<&AnyObject> = values.iter().map(|value| -> &AnyObject { value }).collect();
    let options = NSDictionary::from_slices(&keys, &objects);
    // SAFETY : chaque option est une chaîne, comme AppKit l'attend.
    unsafe { NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanelWithOptions(&options) };
}

/// Les menus de l'application.
pub struct Menus {
    target: Retained<Target>,
    bar: Retained<Bar>,
    context: Retained<NSMenu>,
}

impl Menus {
    /// `label` rend le nom d'une ligne dans la langue courante (`Texts.mac-menu`).
    pub fn install(
        mtm: MainThreadMarker,
        table: &ActionTable,
        label: &dyn Fn(&str) -> String,
        commands: impl Commands + 'static,
    ) -> Menus {
        let target = Target::alloc(mtm).set_ivars(Ivars { commands: Box::new(commands) });
        // SAFETY : initialisation de `NSObject`.
        let target: Retained<Target> = unsafe { msg_send![super(target), init] };
        let menus = Menus {
            bar: build_bar(mtm, table, label, &target),
            context: build(mtm, "", CONTEXT, table, label, &target),
            target,
        };
        menus.show();
        menus
    }

    /// Reprend les noms après un changement de langue.
    pub fn set_language(&mut self, mtm: MainThreadMarker, table: &ActionTable, label: &dyn Fn(&str) -> String) {
        self.bar = build_bar(mtm, table, label, &self.target);
        self.context = build(mtm, "", CONTEXT, table, label, &self.target);
        self.show();
    }

    /// Remet notre barre : Slint pose la sienne chaque fois qu'une de ses fenêtres prend le clavier.
    pub fn show(&self) {
        NSApplication::sharedApplication(self.bar.mtm()).setMainMenu(Some(&self.bar));
    }

    /// Ouvre le menu contextuel sous le pointeur, au tour suivant de la boucle : AppKit y garde la main tant qu'il est
    /// ouvert, ce que winit ne permet pas depuis un de ses rappels.
    pub fn pop_up_context(&self) {
        // SAFETY : `popUpContextMenu:` prend un `NSMenu`.
        unsafe { self.target.performSelector_withObject_afterDelay(sel!(popUpContextMenu:), Some(&self.context), 0.0) };
    }
}

fn build_bar(
    mtm: MainThreadMarker,
    table: &ActionTable,
    label: &dyn Fn(&str) -> String,
    target: &Retained<Target>,
) -> Retained<Bar> {
    let bar = Bar::alloc(mtm).set_ivars(target.clone());
    // SAFETY : initialisation de `NSMenu`.
    let bar: Retained<Bar> = unsafe { msg_send![super(bar), init] };
    for (name, items) in BAR {
        // AppKit remplace le nom du premier menu par celui de l'application.
        let title = if name == "app" { "Utsushi".to_owned() } else { label(name) };
        let entry = NSMenuItem::new(mtm);
        entry.setSubmenu(Some(&build(mtm, &title, items, table, label, target)));
        bar.addItem(&entry);
    }
    bar
}

fn build(
    mtm: MainThreadMarker,
    title: &str,
    items: &[Item],
    table: &ActionTable,
    label: &dyn Fn(&str) -> String,
    target: &Target,
) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    for item in items {
        if matches!(item, Separator) {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
            continue;
        }
        let (selector, is_ours) = item.selector();
        let shortcut = item.shortcut(table);
        let equivalent = shortcut.map_or(String::new(), |shortcut| shortcut.equivalent().to_string());
        // SAFETY : les sélecteurs sont ceux de `Target` ou d'AppKit, et prennent l'expéditeur.
        let line = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(&label(item.name())),
                Some(selector),
                &NSString::from_str(&equivalent),
            )
        };
        if let Some(shortcut) = shortcut {
            line.setKeyEquivalentModifierMask(modifiers_of(shortcut));
        }
        if let Action(action) = item {
            line.setTag(tag_of(*action));
        }
        if is_ours {
            // SAFETY : la cible vit aussi longtemps que les menus.
            unsafe { line.setTarget(Some(target)) };
        }
        menu.addItem(&line);
    }
    menu
}

fn modifiers_of(shortcut: MacShortcut) -> NSEventModifierFlags {
    let flags = [
        (shortcut.control, NSEventModifierFlags::Control),
        (shortcut.option, NSEventModifierFlags::Option),
        (shortcut.shift && !shortcut.is_shift_implied(), NSEventModifierFlags::Shift),
        (shortcut.command, NSEventModifierFlags::Command),
    ];
    flags.into_iter().filter(|(on, _)| *on).fold(NSEventModifierFlags::empty(), |all, (_, flag)| all | flag)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Des sous-titres dans un menu seraient des commandes sans effet avant leur sous-lot.
    #[test]
    fn chaque_action_des_menus_existe_une_fois_et_a_une_touche() {
        let table = ActionTable::macos().unwrap();
        let mut seen = Vec::new();
        for item in BAR.iter().flat_map(|(_, items)| items.iter()) {
            let Action(action) = item else { continue };
            assert!(!seen.contains(action), "{action:?} en double");
            assert!(item.shortcut(&table).is_some(), "{action:?} sans touche");
            seen.push(*action);
        }
        assert!(CONTEXT.iter().all(|item| matches!(item, Action(action) if seen.contains(action))));
        assert!(!seen.contains(&ActionId::OpenSubtitles));
    }

    #[test]
    fn deux_lignes_n_ont_jamais_la_meme_touche() {
        let table = ActionTable::macos().unwrap();
        let mut shortcuts: Vec<String> = BAR
            .iter()
            .flat_map(|(_, items)| items.iter())
            .filter_map(|item| item.shortcut(&table))
            .map(|shortcut| shortcut.to_string())
            .collect();
        shortcuts.sort();
        let count = shortcuts.len();
        shortcuts.dedup();
        assert_eq!(shortcuts.len(), count);
    }

    #[test]
    fn une_touche_tenue_fait_defiler_mais_ne_bascule_rien() {
        assert!(
            [ActionId::StepFrame, ActionId::BackLong, ActionId::Faster, ActionId::VolumeUp].into_iter().all(may_repeat)
        );
        let once = [
            ActionId::ToggleMute,
            ActionId::Open,
            ActionId::ToggleFileLoop,
            ActionId::ToggleFullscreen,
            ActionId::CloseFile,
        ];
        assert!(!once.into_iter().any(may_repeat));
    }

    #[test]
    fn un_rang_retrouve_son_action() {
        for action in ActionId::ALL {
            let index = usize::try_from(tag_of(action)).unwrap() - 1;
            assert_eq!(ActionId::ALL[index], action);
        }
    }
}
