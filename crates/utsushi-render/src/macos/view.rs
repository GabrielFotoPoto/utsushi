//! `NSView` fille qui porte la vidéo, équivalent de la fenêtre fille de Windows : posée au-dessus de l'interface, elle
//! laisse passer les clics. Elle appartient au fil principal ; le fil de rendu ne reçoit que sa couche Metal.
#![allow(unsafe_code)]

use std::sync::Arc;

use objc2::rc::Retained;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSView, NSViewLayerContentsRedrawPolicy, NSWindowOrderingMode};
use objc2_foundation::{NSObjectProtocol, NSPoint, NSRect, NSSize};
use objc2_quartz_core::{CALayer, CAMetalLayer};

use crate::geometry::PhysicalRect;

define_class!(
    // SAFETY : `NSView` n'impose rien à ses sous-classes, et `MetalView` n'a pas de `Drop`.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Retained<CAMetalLayer>]
    struct MetalView;

    // SAFETY : signatures d'`NSView`.
    impl MetalView {
        #[unsafe(method_id(makeBackingLayer))]
        fn make_backing_layer(&self) -> Retained<CALayer> {
            Retained::into_super(self.ivars().clone())
        }

        /// Jamais touchée : la souris va à l'interface, dessous.
        #[unsafe(method_id(hitTest:))]
        fn hit_test(&self, _point: NSPoint) -> Option<Retained<NSView>> {
            None
        }
    }

    // SAFETY : `NSObjectProtocol` n'impose rien.
    unsafe impl NSObjectProtocol for MetalView {}
);

/// La vue de la vidéo dans la fenêtre du lecteur. Retirée de la fenêtre quand elle est libérée.
pub struct VideoView {
    view: Retained<MetalView>,
    /// Une part pour la vue, et une par [`WindowTarget`].
    users: Arc<()>,
}

impl VideoView {
    /// Pose la vue au-dessus des autres vues de `parent`, vide jusqu'au premier [`VideoView::place`].
    pub fn create(parent: &NSView) -> VideoView {
        let view = MetalView::alloc(parent.mtm()).set_ivars(CAMetalLayer::new());
        let empty = NSRect::new(NSPoint::ZERO, NSSize::ZERO);
        // SAFETY : initialisation désignée d'`NSView`.
        let view: Retained<MetalView> = unsafe { msg_send![super(view), initWithFrame: empty] };
        view.setWantsLayer(true);
        // Le contenu ne vient que du rendu.
        view.setLayerContentsRedrawPolicy(NSViewLayerContentsRedrawPolicy::Never);
        parent.addSubview_positioned_relativeTo(&view, NSWindowOrderingMode::Above, None);
        VideoView { view, users: Arc::default() }
    }

    /// Place la vue sur la zone de la vidéo, en pixels physiques depuis le coin haut gauche de la vue parente.
    pub fn place(&self, rect: PhysicalRect) {
        // SAFETY : la vue parente, si elle existe encore, est vivante pendant l'appel.
        let Some(parent) = (unsafe { self.view.superview() }) else { return };
        let scale = self.view.window().map(|window| window.backingScaleFactor());
        let scale = scale.filter(|scale| scale.is_finite() && *scale > 0.0).unwrap_or(1.0);
        let points = |pixels: f64| pixels / scale;
        let size = NSSize::new(points(rect.width.into()), points(rect.height.into()));
        let (x, top) = (points(rect.x.into()), points(rect.y.into()));
        let y = if parent.isFlipped() { top } else { parent.bounds().size.height - top - size.height };
        self.view.ivars().setContentsScale(scale);
        self.view.setFrame(NSRect::new(NSPoint::new(x, y), size));
    }

    /// Cachée, la vue laisse voir l'interface.
    pub fn set_visible(&self, is_visible: bool) {
        self.view.setHidden(!is_visible);
    }

    /// Cible à confier au rendu, avec la taille donnée à [`VideoView::place`].
    pub fn target(&self, width: u32, height: u32) -> WindowTarget {
        WindowTarget { layer: self.view.ivars().clone(), width, height, _user: self.users.clone() }
    }
}

impl Drop for VideoView {
    fn drop(&mut self) {
        self.view.removeFromSuperview();
        if Arc::strong_count(&self.users) > 1 {
            // wgpu retient la vue pendant qu'il dessine : il pourrait être le dernier à la rendre, hors du fil principal,
            // ce qu'AppKit interdit. Mieux vaut la perdre ; arrêter le rendu d'abord l'évite.
            std::mem::forget(self.view.clone());
        }
    }
}

/// Couche Metal sur laquelle présenter, et sa taille en pixels physiques. Elle garde la couche vivante, même après la
/// fermeture de la fenêtre.
#[derive(Clone)]
pub struct WindowTarget {
    layer: Retained<CAMetalLayer>,
    pub(super) width: u32,
    pub(super) height: u32,
    _user: Arc<()>,
}

// SAFETY : `CAMetalLayer` s'utilise hors du fil principal (documentation d'Apple) et son compte de références est
// atomique ; le fil de rendu ne s'en sert que par wgpu.
unsafe impl Send for WindowTarget {}

impl WindowTarget {
    /// Nouvelle taille de la vue, pour un rendu créé plus tard.
    pub fn set_size(&mut self, width: u32, height: u32) {
        (self.width, self.height) = (width, height);
    }

    pub(super) fn layer_ptr(&self) -> *mut std::ffi::c_void {
        Retained::as_ptr(&self.layer).cast_mut().cast()
    }
}
