//! Fenêtres du lecteur sur macOS : la vue AppKit d'une fenêtre Slint, et les fenêtres filles (barre du plein écran, raccourcis,
//! propriétés), qui suivent la fenêtre du lecteur et passent au-dessus de la vidéo, plein écran compris.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSScreen, NSView, NSWindow, NSWindowCollectionBehavior, NSWindowOrderingMode};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, PlatformError, Timer};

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
        let component = build()?;
        component.window().set_size(LogicalSize::new(frame.size.width as f32, frame.size.height as f32));
        component.window().set_position(from_top_left(frame, MainThreadMarker::from(&*window)));
        component.show()?;
        let wanted = Rc::new(Cell::new(Wanted { frame, is_visible: true, wants_focus: takes_focus }));
        let child = ChildWindow { component, parent: window, wanted, takes_focus };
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
        settle(component, parent, self.wanted.clone(), 0);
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
    tries: u32,
) {
    let Some(handle) = component.upgrade() else { return };
    let Some(window) = view_of(handle.window()).and_then(|view| view.window()) else {
        if tries < MAX_TRIES {
            Timer::single_shot(RETRY, move || settle(component, parent, wanted, tries + 1));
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
        // winit donne le clavier à toute fenêtre qu'il montre.
        if wants_focus { window.makeKeyWindow() } else { parent.makeKeyWindow() }
    } else {
        let had_focus = window.isKeyWindow();
        parent.removeChildWindow(&window);
        window.orderOut(None);
        if had_focus {
            parent.makeKeyWindow();
        }
    }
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
    fn un_panneau_se_centre_et_la_barre_tient_au_bas_de_l_ecran() {
        assert_eq!(
            centered(rect(100.0, 50.0, 1000.0, 600.0), NSSize::new(600.0, 520.0)),
            rect(300.0, 90.0, 600.0, 520.0)
        );
        assert_eq!(bottom_strip(rect(-1440.0, 0.0, 1440.0, 900.0), 72.0, 24.0), rect(-1416.0, 24.0, 1392.0, 72.0));
    }
}
