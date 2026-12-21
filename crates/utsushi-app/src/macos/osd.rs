//! Retours à l'écran (« +5 s », vitesse...) : une petite vue AppKit posée sur la vidéo, qui laisse passer les clics. La
//! superposition Slint de Windows n'a pas lieu d'être ici : la vidéo est une vue de la même fenêtre.
#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2::{MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSColor, NSFont, NSFontWeightSemibold, NSLineBreakMode, NSTextField, NSView, NSWindowOrderingMode,
};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize, NSString};
use utsushi_ui::theme::{Rgb, Theme};

/// Mesures de la maquette, en points.
const MARGIN: f64 = 12.0;
const PADDING: NSSize = NSSize::new(16.0, 6.0);
const BORDER: f64 = 2.0;
const MAX_WIDTH_RATIO: f64 = 0.62;
const FONT_RATIO: f64 = 1.625;

define_class!(
    // SAFETY : `NSView` n'impose rien à ses sous-classes, et `Banner` n'a pas de `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    struct Banner;

    // SAFETY : signatures d'`NSView`.
    impl Banner {
        /// Jamais touché : la souris va à l'interface, dessous.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }

    // SAFETY : `NSObjectProtocol` n'impose rien.
    unsafe impl NSObjectProtocol for Banner {}
);

pub struct Overlay {
    banner: Retained<Banner>,
    label: Retained<NSTextField>,
}

impl Overlay {
    /// Pose le bandeau, caché, au-dessus des vues déjà dans `parent`.
    pub fn create(parent: &NSView, theme: &Theme) -> Overlay {
        let mtm = parent.mtm();
        let banner = Banner::alloc(mtm).set_ivars(());
        let empty = NSRect::new(NSPoint::ZERO, NSSize::ZERO);
        // SAFETY : initialisation désignée d'`NSView`.
        let banner: Retained<Banner> = unsafe { msg_send![super(banner), initWithFrame: empty] };
        banner.setWantsLayer(true);
        banner.setHidden(true);
        let label = NSTextField::labelWithString(&NSString::new(), mtm);
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        banner.addSubview(&label);
        parent.addSubview_positioned_relativeTo(&banner, NSWindowOrderingMode::Above, None);
        let overlay = Overlay { banner, label };
        overlay.set_theme(theme);
        overlay
    }

    pub fn set_theme(&self, theme: &Theme) {
        let size = f64::from(theme.sizes.font_size) * FONT_RATIO;
        // SAFETY : constante d'AppKit, toujours présente.
        let weight = unsafe { NSFontWeightSemibold };
        self.label.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
        self.label.setTextColor(Some(&color(theme.colors.text)));
        if let Some(layer) = self.banner.layer() {
            layer.setBackgroundColor(Some(&color(theme.colors.surface_raised).CGColor()));
            layer.setBorderColor(Some(&color(theme.colors.accent).CGColor()));
            layer.setBorderWidth(BORDER);
            layer.setCornerRadius(f64::from(theme.sizes.radius));
        }
    }

    /// Montre `text` en haut à gauche de `video` (points, depuis le coin haut gauche de la fenêtre), ou le cache s'il est vide.
    pub fn show(&self, text: &str, video: NSRect) {
        self.banner.setHidden(text.is_empty());
        if text.is_empty() {
            return;
        }
        self.label.setStringValue(&NSString::from_str(text));
        self.label.sizeToFit();
        let wanted = self.label.frame().size;
        let around = |inset: f64| 2.0 * (inset + BORDER);
        let width = (wanted.width.ceil() + around(PADDING.width)).min(video.size.width * MAX_WIDTH_RATIO);
        let height = wanted.height.ceil() + around(PADDING.height);
        self.label.setFrame(NSRect::new(
            NSPoint::new(PADDING.width + BORDER, PADDING.height + BORDER),
            NSSize::new((width - around(PADDING.width)).max(0.0), wanted.height.ceil()),
        ));
        // SAFETY : la vue parente, si elle existe encore, est vivante pendant l'appel.
        let Some(parent) = (unsafe { self.banner.superview() }) else { return };
        let (x, top) = (video.origin.x + MARGIN, video.origin.y + MARGIN);
        let y = if parent.isFlipped() { top } else { parent.bounds().size.height - top - height };
        self.banner.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)));
    }

    pub fn hide(&self) {
        self.banner.setHidden(true);
    }

    /// Le texte montré, s'il y en a un.
    pub fn text(&self) -> Option<String> {
        (!self.banner.isHidden()).then(|| self.label.stringValue().to_string())
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.banner.removeFromSuperview();
    }
}

fn color(rgb: Rgb) -> Retained<NSColor> {
    let [red, green, blue] = rgb.map(|value| f64::from(value) / 255.0);
    NSColor::colorWithSRGBRed_green_blue_alpha(red, green, blue, 1.0)
}
