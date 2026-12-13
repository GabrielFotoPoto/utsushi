//! Fabrique de fenêtres (sous-lot 2.0, critère C103) : l'unique crochet des attributs winit de Slint, et la reprise de
//! la boucle d'événements quand une fenêtre possédée ne peut pas être créée.
//!
//! Slint crée la fenêtre système au `show()`, puis winit lit nos attributs par le crochet [`window_attributes`]. Le
//! crochet ne reçoit rien en argument : l'appelant passe par [`create`], qui pose la [`WindowSpec`] voulue pendant la
//! construction de la fenêtre Slint et l'efface ensuite (même en cas de panique). Chaque sous-lot qui crée une fenêtre
//! (barre du plein écran, superposition de texte, position mémorisée) décrit la sienne ici, sans nouveau crochet.
//!
//! Une fenêtre possédée peut échouer à deux moments : `new()` rend une erreur ([`WindowError`]), ou `show()` rend `Ok`
//! et l'erreur n'arrive que dans la boucle d'événements, qui s'arrête alors avec `Err` (spike S73,
//! `spikes/s73-superposition-transparente/RAPPORT.md`, section 6). [`run_resilient`] traite le second cas : la
//! fenêtre en échec est jetée et la boucle relancée, le lecteur continue sans elle.

use std::cell::Cell;
use std::fmt;

use slint::PlatformError;
use slint::winit_030::winit::dpi::{PhysicalPosition, PhysicalSize};
use slint::winit_030::winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
use slint::winit_030::winit::window::{Icon, WindowAttributes};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXICON, SM_CXSMICON};

/// Position et taille en pixels physiques : gauche, haut, largeur, hauteur.
pub type Rect = (i32, i32, u32, u32);

/// Combien de fois la boucle d'événements est relancée au plus après des échecs de création de fenêtre : la barre du
/// plein écran et la superposition de texte, avec une marge.
pub const MAX_RESTARTS: u32 = 3;

/// Ce que le crochet applique à la prochaine fenêtre créée.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowSpec {
    /// Fenêtre propriétaire (`HWND`). Une fenêtre possédée n'a ni bordure, ni entrée dans la barre des tâches, ni
    /// activation (elle ne vole pas le focus clavier, essai C37) et ne se redimensionne pas.
    pub owner: Option<isize>,
    /// Emplacement : celui d'une fenêtre possédée, ou la position mémorisée d'une fenêtre ordinaire.
    pub rect: Option<Rect>,
    /// Fond transparent (superposition de texte : sans cela, `show()` donne un fond noir opaque, spike S73).
    pub transparent: bool,
}

impl WindowSpec {
    fn apply(self, mut attributes: WindowAttributes) -> WindowAttributes {
        if let Some((x, y, width, height)) = self.rect {
            attributes =
                attributes.with_position(PhysicalPosition::new(x, y)).with_inner_size(PhysicalSize::new(width, height));
        }
        if self.transparent {
            attributes = attributes.with_transparent(true);
        }
        if let Some(owner) = self.owner {
            attributes = attributes
                .with_owner_window(owner)
                .with_active(false)
                .with_skip_taskbar(true)
                .with_decorations(false)
                .with_resizable(false);
        } else {
            let (small, large) = executable_icons();
            attributes = attributes.with_window_icon(small).with_taskbar_icon(large);
        }
        attributes
    }
}

/// Numéro de la ressource d'icône que `build.rs` met dans `utsushi.exe`.
const ICON_RESOURCE: u16 = 1;

/// L'icône de l'exécutable aux deux tailles que Windows réclame : petite (barre de titre) et grande (barre des tâches,
/// Alt+Tab). Sans ressource (un exécutable de test), `None` : Windows garde son icône par défaut.
#[allow(unsafe_code)]
fn executable_icons() -> (Option<Icon>, Option<Icon>) {
    let load = |metric| {
        // SAFETY : `GetSystemMetrics` ne prend qu'un indice et ne touche aucune mémoire de l'appelant.
        let side = u32::try_from(unsafe { GetSystemMetrics(metric) }).ok().filter(|side| *side > 0)?;
        Icon::from_resource(ICON_RESOURCE, Some(PhysicalSize::new(side, side))).ok()
    };
    (load(SM_CXSMICON), load(SM_CXICON))
}

/// Pourquoi une fenêtre n'a pas pu être créée (jamais d'un chemin de fichier).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowError {
    Create(String),
}

impl fmt::Display for WindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WindowError::Create(why) => write!(f, "fenêtre impossible à créer : {why}"),
        }
    }
}

impl std::error::Error for WindowError {}

thread_local! {
    /// La fenêtre en cours de création sur ce fil (`None` : fenêtre ordinaire, attributs inchangés).
    static NEXT: Cell<Option<WindowSpec>> = const { Cell::new(None) };
}

/// Efface la description à la sortie de [`create`], même si la construction panique.
struct Clear;

impl Drop for Clear {
    fn drop(&mut self) {
        NEXT.set(None);
    }
}

/// Le crochet de `BackendSelector::with_winit_window_attributes_hook`.
pub fn window_attributes(attributes: WindowAttributes) -> WindowAttributes {
    match NEXT.get() {
        Some(spec) => spec.apply(attributes),
        None => attributes,
    }
}

/// Construit une fenêtre Slint avec la description `spec`. `build` est le constructeur de la fenêtre (`BarWindow::new`).
/// Une erreur de construction devient une [`WindowError`] : l'appelant continue sans la fenêtre.
pub fn create<C>(spec: WindowSpec, build: impl FnOnce() -> Result<C, PlatformError>) -> Result<C, WindowError> {
    NEXT.set(Some(spec));
    let _clear = Clear;
    build().map_err(|error| WindowError::Create(error.to_string()))
}

/// Lance la boucle d'événements et la relance tant qu'une fenêtre possédée a échoué à se créer. `run` est la boucle
/// (`slint::run_event_loop`) ; `drop_failed_window` jette la fenêtre dont la création a échoué et rend vrai s'il y en
/// avait une : sans elle, l'erreur est autre et reste fatale, comme au-delà de [`MAX_RESTARTS`] relances.
pub fn run_resilient(
    mut run: impl FnMut() -> Result<(), PlatformError>,
    mut drop_failed_window: impl FnMut() -> bool,
) -> Result<(), PlatformError> {
    let mut restarts = 0;
    loop {
        match run() {
            Err(_) if restarts < MAX_RESTARTS && drop_failed_window() => restarts += 1,
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    fn owned() -> WindowSpec {
        WindowSpec { owner: Some(0x1234), rect: Some((10, -20, 640, 72)), transparent: true }
    }

    fn boom() -> PlatformError {
        PlatformError::Other("création refusée".into())
    }

    #[test]
    fn given_no_description_when_the_hook_runs_then_the_attributes_are_untouched() {
        let attributes = window_attributes(WindowAttributes::default());
        assert!(attributes.decorations && attributes.resizable && !attributes.transparent);
        assert!(attributes.position.is_none() && attributes.inner_size.is_none());
    }

    #[test]
    fn given_an_owned_transparent_window_when_created_then_the_hook_applies_the_whole_description() {
        let attributes = create(owned(), || Ok(window_attributes(WindowAttributes::default()))).expect("créée");
        assert!(attributes.transparent, "fond transparent demandé");
        assert!(!attributes.decorations && !attributes.resizable && !attributes.active, "fenêtre possédée");
        assert_eq!(attributes.position, Some(PhysicalPosition::new(10, -20).into()));
        assert_eq!(attributes.inner_size, Some(PhysicalSize::new(640, 72).into()));
    }

    #[test]
    fn given_only_a_remembered_position_when_created_then_the_window_stays_an_ordinary_one() {
        let spec = WindowSpec { rect: Some((-1920, 40, 800, 450)), ..WindowSpec::default() };
        let attributes = create(spec, || Ok(window_attributes(WindowAttributes::default()))).expect("créée");
        assert_eq!(attributes.position, Some(PhysicalPosition::new(-1920, 40).into()));
        assert!(attributes.decorations && attributes.resizable && !attributes.transparent);
    }

    #[test]
    fn given_a_creation_that_fails_when_created_then_a_typed_error_comes_back_and_nothing_stays_set() {
        let result = create(owned(), || Err::<(), _>(boom()));
        let error = result.unwrap_err();
        assert_eq!(error, WindowError::Create("création refusée".into()));
        assert!(error.to_string().starts_with("fenêtre impossible à créer"), "{error}");
        // La fenêtre suivante n'hérite de rien.
        let attributes = window_attributes(WindowAttributes::default());
        assert!(attributes.decorations && !attributes.transparent && attributes.position.is_none());
    }

    #[test]
    fn given_a_creation_that_panics_when_created_then_the_description_is_still_cleared() {
        let outcome =
            catch_unwind(AssertUnwindSafe(|| create(owned(), || -> Result<(), PlatformError> { panic!("x") })));
        assert!(outcome.is_err());
        assert!(!window_attributes(WindowAttributes::default()).transparent);
    }

    #[test]
    fn given_a_window_that_fails_inside_the_event_loop_when_run_then_it_is_dropped_and_the_loop_restarts() {
        let mut runs = 0;
        let mut dropped = 0;
        let result = run_resilient(
            || {
                runs += 1;
                if runs == 1 { Err(boom()) } else { Ok(()) }
            },
            || {
                dropped += 1;
                true
            },
        );
        assert!(result.is_ok());
        assert_eq!((runs, dropped), (2, 1));
    }

    #[test]
    fn given_an_error_that_is_not_a_window_creation_when_run_then_it_stays_fatal_and_the_loop_is_not_restarted() {
        let mut runs = 0;
        let result = run_resilient(
            || {
                runs += 1;
                Err(boom())
            },
            || false,
        );
        assert!(result.is_err());
        assert_eq!(runs, 1);
    }

    #[test]
    fn given_a_window_that_always_fails_when_run_then_the_restarts_are_capped() {
        let mut runs = 0;
        let result = run_resilient(
            || {
                runs += 1;
                Err(boom())
            },
            || true,
        );
        assert!(result.is_err());
        assert_eq!(runs, MAX_RESTARTS + 1);
    }

    #[test]
    fn given_a_loop_that_ends_normally_when_run_then_nothing_is_dropped() {
        let result = run_resilient(|| Ok(()), || panic!("rien à jeter"));
        assert!(result.is_ok());
    }
}
