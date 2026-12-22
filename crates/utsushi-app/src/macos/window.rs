//! Fenêtres du lecteur sur macOS : la vue AppKit d'une fenêtre Slint, et les fenêtres filles (barre du plein écran, raccourcis,
//! propriétés), qui suivent la fenêtre du lecteur et passent au-dessus de la vidéo, plein écran compris.
#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;
use std::rc::Rc;
use std::time::Duration;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationWillTerminateNotification, NSScreen, NSView, NSWindow, NSWindowCollectionBehavior,
    NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification, NSWindowOrderingMode,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSNotificationName, NSObjectProtocol, NSPoint, NSRect, NSSize,
};
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, PlatformError, Timer};
use utsushi_store::WindowPlacement;

/// Attente de la fenêtre système : elle n'existe qu'après un tour de la boucle d'événements.
const RETRY: Duration = Duration::from_millis(5);
const MAX_TRIES: u32 = 400;

/// La vue AppKit d'une fenêtre Slint, une fois la fenêtre système créée.
pub fn view_of(window: &slint::Window) -> Option<Retained<NSView>> {
    let view = window.with_winit_window(|window| match window.window_handle().ok()?.as_raw() {
        // SAFETY : winit donne la vue vivante de sa fenêtre, sur le fil principal, seul à appeler cette fonction (`Window` de
        // Slint n'est pas `Send`).
        RawWindowHandle::AppKit(handle) => unsafe { Retained::retain(handle.ns_view.as_ptr().cast::<NSView>()) },
        _ => None,
    });
    view.flatten()
}

/// Où est une fenêtre fille, et si elle est montrée.
#[derive(Debug, Clone, Copy)]
struct Wanted {
    frame: NSRect,
    is_visible: bool,
    /// Le clavier demandé avant que la fenêtre système n'existe.
    wants_focus: bool,
}

/// Une fenêtre Slint sans cadre, attachée à la fenêtre du lecteur. Cachée, elle n'est pas détruite.
pub struct ChildWindow<C: ComponentHandle> {
    component: C,
    parent: Retained<NSWindow>,
    wanted: Rc<Cell<Wanted>>,
    /// Elle prend le clavier quand elle apparaît.
    takes_focus: bool,
    /// La fenêtre qui avait le clavier avant sa création.
    had_focus: Rc<RefCell<Option<Retained<NSWindow>>>>,
}

impl<C: ComponentHandle + 'static> ChildWindow<C> {
    /// Crée la fenêtre, montrée sur `frame` (repère de l'écran d'AppKit).
    pub fn create(
        parent: &slint::Window,
        frame: NSRect,
        takes_focus: bool,
        build: impl FnOnce() -> Result<C, PlatformError>,
    ) -> Result<ChildWindow<C>, PlatformError> {
        let missing = || PlatformError::Other("fenêtre du lecteur introuvable".into());
        let view = view_of(parent).ok_or_else(missing)?;
        let window = view.window().ok_or_else(missing)?;
        let had_focus = NSApplication::sharedApplication(window.mtm()).keyWindow().unwrap_or_else(|| window.clone());
        let component = build()?;
        component.window().set_size(LogicalSize::new(frame.size.width as f32, frame.size.height as f32));
        component.window().set_position(from_top_left(frame, MainThreadMarker::from(&*window)));
        component.show()?;
        let wanted = Rc::new(Cell::new(Wanted { frame, is_visible: true, wants_focus: takes_focus }));
        let had_focus = Rc::new(RefCell::new(Some(had_focus)));
        let child = ChildWindow { component, parent: window, wanted, takes_focus, had_focus };
        child.settle();
        Ok(child)
    }

    pub fn component(&self) -> &C {
        &self.component
    }

    pub fn is_visible(&self) -> bool {
        self.wanted.get().is_visible
    }

    pub fn is_key(&self) -> bool {
        view_of(self.component.window()).and_then(|view| view.window()).is_some_and(|window| window.isKeyWindow())
    }

    /// Elle a le clavier, ou aucune fenêtre ne l'a et elle est montrée, donc devant celle du lecteur.
    pub fn is_in_front(&self, has_key_window: bool) -> bool {
        if has_key_window { self.is_key() } else { self.is_visible() }
    }

    pub fn show(&self, frame: NSRect) {
        let was_visible = self.is_visible();
        self.wanted.set(Wanted { frame, is_visible: true, wants_focus: self.takes_focus });
        if was_visible {
            if let Some(window) = view_of(self.component.window()).and_then(|view| view.window()) {
                window.setFrame_display(frame, true);
                if self.takes_focus {
                    window.makeKeyWindow();
                }
            }
        } else {
            self.settle();
        }
    }

    pub fn hide(&self) {
        let wanted = self.wanted.get();
        if wanted.is_visible {
            self.wanted.set(Wanted { is_visible: false, wants_focus: false, ..wanted });
            self.settle();
        }
    }

    /// Donne le clavier à la fenêtre.
    pub fn focus(&self) {
        if let Some(window) = view_of(self.component.window()).and_then(|view| view.window()) {
            window.makeKeyWindow();
        }
        self.wanted.set(Wanted { wants_focus: true, ..self.wanted.get() });
    }

    fn settle(&self) {
        let (component, parent) = (self.component.as_weak(), self.parent.clone());
        settle(component, parent, self.wanted.clone(), self.had_focus.clone(), 0);
    }
}

impl<C: ComponentHandle> Drop for ChildWindow<C> {
    fn drop(&mut self) {
        let _ = self.component.hide();
    }
}

/// Applique la dernière demande, dès que la fenêtre système existe.
fn settle<C: ComponentHandle + 'static>(
    component: slint::Weak<C>,
    parent: Retained<NSWindow>,
    wanted: Rc<Cell<Wanted>>,
    had_focus: Rc<RefCell<Option<Retained<NSWindow>>>>,
    tries: u32,
) {
    let Some(handle) = component.upgrade() else { return };
    let Some(window) = view_of(handle.window()).and_then(|view| view.window()) else {
        if tries < MAX_TRIES {
            Timer::single_shot(RETRY, move || settle(component, parent, wanted, had_focus, tries + 1));
        }
        return;
    };
    let Wanted { frame, is_visible, wants_focus } = wanted.get();
    if is_visible {
        window.setFrame_display(frame, true);
        // Attachée ici et non à sa création : winit la rendrait visible avant que l'accessibilité ne soit prête.
        if window.parentWindow().is_none() {
            window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenAuxiliary);
            // SAFETY : deux fenêtres vivantes, sans autre lien de parenté.
            unsafe { parent.addChildWindow_ordered(&window, NSWindowOrderingMode::Above) };
        }
        if wants_focus {
            window.makeKeyWindow();
        } else if let Some(previous) = had_focus.take()
            && (window.isKeyWindow() || NSApplication::sharedApplication(window.mtm()).keyWindow().is_none())
        {
            // winit donne le clavier à toute fenêtre qu'il crée, même dans une application qui n'est plus devant : il revient
            // à celle qui l'avait, panneau compris.
            previous.makeKeyWindow();
        }
    } else {
        let had_focus = window.isKeyWindow();
        parent.removeChildWindow(&window);
        window.orderOut(None);
        if had_focus {
            parent.makeKeyWindow();
        }
    }
}

/// Ce qu'AppKit annonce et que ni winit ni Slint ne transmettent.
pub struct Watch(Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>);

impl Watch {
    /// macOS termine l'application (extinction, « Quitter » du Dock) : la boucle d'événements ne rendra pas la main.
    pub fn termination(on_end: impl Fn() + 'static) -> Watch {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| on_end());
        // SAFETY : constante d'AppKit, toujours présente ; annonce publiée sur le fil principal, où vit ce que le bloc retient.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSApplicationWillTerminateNotification),
                None,
                None,
                &block,
            )
        };
        Watch(vec![observer])
    }

    /// macOS a fini d'entrer en plein écran (`true`) ou d'en sortir, quelle qu'en soit l'origine.
    pub fn fullscreen(window: &NSWindow, on_settled: impl Fn(bool) + 'static) -> Watch {
        let on_settled = Rc::new(on_settled);
        // SAFETY : constantes d'AppKit, toujours présentes.
        let names =
            unsafe { [(NSWindowDidEnterFullScreenNotification, true), (NSWindowDidExitFullScreenNotification, false)] };
        let observe = |(name, is_full): (&NSNotificationName, bool)| {
            let on_settled = on_settled.clone();
            let block = RcBlock::new(move |_: NonNull<NSNotification>| {
                // winit reçoit la même annonce : il finit d'abord.
                let on_settled = on_settled.clone();
                Timer::single_shot(Duration::ZERO, move || on_settled(is_full));
            });
            // SAFETY : AppKit publie ces annonces sur le fil principal, où vit tout ce que le bloc retient.
            unsafe {
                NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                    Some(name),
                    Some(window),
                    None,
                    &block,
                )
            }
        };
        Watch(names.into_iter().map(observe).collect())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for observer in &self.0 {
            let observer: &AnyObject = observer.as_ref();
            // SAFETY : observateur rendu par `addObserverForName:...`, retiré une seule fois.
            unsafe { NSNotificationCenter::defaultCenter().removeObserver(observer) };
        }
    }
}

/// Plus petite fenêtre rouverte, en points.
const MIN_SIZE: NSSize = NSSize::new(640.0, 420.0);

/// Le cadre de la fenêtre en points d'AppKit (depuis le bas de l'écran principal), cadre du système compris. `None` en plein
/// écran ou dans le Dock : ce n'est pas la place que l'utilisateur lui a donnée.
pub fn placement_of(window: &NSWindow) -> Option<WindowPlacement> {
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) || window.isMiniaturized() {
        return None;
    }
    let NSRect { origin, size } = window.frame();
    let placement = WindowPlacement {
        x: origin.x.round() as i32,
        y: origin.y.round() as i32,
        width: size.width.round() as u32,
        height: size.height.round() as u32,
    };
    placement.in_bounds().then_some(placement)
}

/// Rouvre la fenêtre à sa place, ou au centre de l'écran principal si les écrans ont changé.
pub fn restore(window: &NSWindow, placement: WindowPlacement) {
    let mtm = window.mtm();
    let screens: Vec<NSRect> = NSScreen::screens(mtm).iter().map(|screen| screen.frame()).collect();
    let Some(main) = NSScreen::mainScreen(mtm) else { return };
    window.setFrame_display(restored_frame(placement, &screens, main.visibleFrame()), true);
}

/// Ce qu'il faut voir de la barre de titre pour déplacer la fenêtre.
const GRIP: NSSize = NSSize::new(100.0, 28.0);

/// La place gardée, tant que la barre de titre reste assez visible pour attraper la fenêtre ; sinon, le centre.
fn restored_frame(placement: WindowPlacement, screens: &[NSRect], main: NSRect) -> NSRect {
    let origin = NSPoint::new(placement.x.into(), placement.y.into());
    let width = f64::from(placement.width).max(MIN_SIZE.width);
    let height = f64::from(placement.height).max(MIN_SIZE.height);
    let wanted = NSRect::new(origin, NSSize::new(width, height));
    let title = NSRect::new(NSPoint::new(origin.x, origin.y + height - GRIP.height), NSSize::new(width, GRIP.height));
    let seen: f64 = screens.iter().map(|screen| common_area(title, *screen)).sum();
    let fits = screens.iter().any(|screen| width <= screen.size.width && height <= screen.size.height);
    if fits && seen >= GRIP.width * GRIP.height - 1.0 {
        return wanted;
    }
    centered(main, NSSize::new(width.min(main.size.width), height.min(main.size.height)))
}

fn common_area(a: NSRect, b: NSRect) -> f64 {
    let along = |start: f64, length: f64, other: f64, other_length: f64| {
        ((start + length).min(other + other_length) - start.max(other)).max(0.0)
    };
    along(a.origin.x, a.size.width, b.origin.x, b.size.width)
        * along(a.origin.y, a.size.height, b.origin.y, b.size.height)
}

/// `size` au centre de `around`.
pub fn centered(around: NSRect, size: NSSize) -> NSRect {
    let x = around.origin.x + (around.size.width - size.width) / 2.0;
    let y = around.origin.y + (around.size.height - size.height) / 2.0;
    NSRect::new(NSPoint::new(x.round(), y.round()), size)
}

/// Bande de `height` au bas de `screen`, à `margin` de ses bords.
pub fn bottom_strip(screen: NSRect, height: f64, margin: f64) -> NSRect {
    let origin = NSPoint::new(screen.origin.x + margin, screen.origin.y + margin);
    NSRect::new(origin, NSSize::new((screen.size.width - 2.0 * margin).max(1.0), height))
}

/// AppKit compte depuis le bas de l'écran principal, winit et Slint depuis le haut.
fn from_top_left(frame: NSRect, mtm: MainThreadMarker) -> LogicalPosition {
    let height = NSScreen::screens(mtm).firstObject().map_or(0.0, |screen| screen.frame().size.height);
    LogicalPosition::new(frame.origin.x as f32, (height - frame.origin.y - frame.size.height) as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
    }

    #[test]
    fn la_fenetre_revient_a_sa_place_ou_au_centre_si_l_ecran_a_disparu() {
        let main = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1512.0, 982.0));
        let left = NSRect::new(NSPoint::new(-1920.0, 0.0), NSSize::new(1920.0, 1080.0));
        let placed = WindowPlacement { x: -1000, y: 100, width: 900, height: 600 };
        let wanted = NSRect::new(NSPoint::new(-1000.0, 100.0), NSSize::new(900.0, 600.0));
        assert_eq!(restored_frame(placed, &[main, left], main), wanted);
        assert_eq!(restored_frame(placed, &[main], main), centered(main, wanted.size));
        // À cheval sur deux écrans : elle y reste.
        let across = WindowPlacement { x: -400, ..placed };
        assert_eq!(restored_frame(across, &[main, left], main).origin.x, -400.0);
        // En partie hors de l'écran, là où l'utilisateur l'a laissée.
        let aside = WindowPlacement { x: 700, y: -200, ..placed };
        assert_eq!(restored_frame(aside, &[main], main).origin, NSPoint::new(700.0, -200.0));
        // Barre de titre hors d'atteinte, au-dessus ou sur le côté.
        for (x, y) in [(100, 500), (1_450, 100)] {
            let lost = WindowPlacement { x, y, ..placed };
            assert_eq!(restored_frame(lost, &[main], main), centered(main, wanted.size), "{x} {y}");
        }
        // Plus grande que l'écran qui reste.
        let huge = WindowPlacement { x: 0, y: 0, width: 5000, height: 3000 };
        assert_eq!(restored_frame(huge, &[main], main), main);
        let tiny = WindowPlacement { x: 0, y: 0, width: 10, height: 10 };
        assert_eq!(restored_frame(tiny, &[main], main).size, MIN_SIZE);
    }

    #[test]
    fn un_panneau_se_centre_et_la_barre_tient_au_bas_de_l_ecran() {
        assert_eq!(
            centered(rect(100.0, 50.0, 1000.0, 600.0), NSSize::new(600.0, 520.0)),
            rect(300.0, 90.0, 600.0, 520.0)
        );
        assert_eq!(bottom_strip(rect(-1440.0, 0.0, 1440.0, 900.0), 72.0, 24.0), rect(-1416.0, 24.0, 1392.0, 72.0));
    }
}
