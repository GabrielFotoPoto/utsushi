//! Menu contextuel (lot M.0) : le contenu et la navigation clavier, sans fenêtre.
//!
//! Les quatre entrées appellent des actions existantes de la table (`Model::perform` reste le seul chemin
//! d'exécution) ; les touches affichées sont lues dans la table, jamais écrites ici.

use crate::actions::{ActionId, ActionTable};
use crate::playlist::PlaylistState;

/// Les entrées du menu, dans l'ordre d'affichage.
const ENTRIES: [ActionId; 5] =
    [ActionId::Open, ActionId::OpenFolder, ActionId::TogglePlaylist, ActionId::Properties, ActionId::Shortcuts];

/// Une ligne du menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuItem {
    pub action: ActionId,
    /// Touche liée dans la table, au format de `Input` (« Ctrl+Maj+P ») ; vide si l'action n'a pas de touche.
    pub shortcut: String,
    /// Case cochée (seule « Afficher la liste de lecture » en a une).
    pub checked: bool,
    /// Ligne barrée : atteignable au clavier, mais Entrée ne fait rien (pas de liste de lecture).
    pub unavailable: bool,
}

/// Une touche du menu, déjà réduite à ce qu'il comprend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuPress {
    Up,
    Down,
    First,
    Last,
    Activate,
    Close,
    Other,
}

/// Ce que le programme doit faire après une touche.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuStep {
    /// Rien ne change.
    Stay,
    /// La ligne sélectionnée change.
    Select(usize),
    /// Fermer le menu et exécuter cette action.
    Perform(ActionId),
    /// Fermer le menu sans rien faire.
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextMenu {
    items: Vec<MenuItem>,
    selected: usize,
}

impl ContextMenu {
    /// Le menu pour l'état actuel de la liste de lecture et la table de touches en cours ; la première entrée est
    /// sélectionnée.
    pub fn open(playlist: &PlaylistState, table: &ActionTable) -> ContextMenu {
        let items = ENTRIES
            .into_iter()
            .map(|action| MenuItem {
                action,
                shortcut: table.inputs_of(action).first().map(ToString::to_string).unwrap_or_default(),
                checked: action == ActionId::TogglePlaylist && playlist.is_open(),
                unavailable: action == ActionId::TogglePlaylist && playlist.is_empty(),
            })
            .collect();
        ContextMenu { items, selected: 0 }
    }

    pub fn items(&self) -> &[MenuItem] {
        &self.items
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    /// Sélectionne une ligne (survol de la souris). Hors bornes : sans effet.
    pub fn select(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected = index;
        }
    }

    /// Une action de la ligne `index` (clic) : comme Entrée sur cette ligne.
    pub fn activate(&mut self, index: usize) -> MenuStep {
        self.select(index);
        self.on_key(MenuPress::Activate)
    }

    pub fn on_key(&mut self, key: MenuPress) -> MenuStep {
        let last = self.items.len() - 1;
        let target = match key {
            MenuPress::Up => {
                if self.selected == 0 {
                    last
                } else {
                    self.selected - 1
                }
            }
            MenuPress::Down => {
                if self.selected == last {
                    0
                } else {
                    self.selected + 1
                }
            }
            MenuPress::First => 0,
            MenuPress::Last => last,
            MenuPress::Activate => {
                let item = &self.items[self.selected];
                return if item.unavailable { MenuStep::Stay } else { MenuStep::Perform(item.action) };
            }
            MenuPress::Close => return MenuStep::Close,
            MenuPress::Other => return MenuStep::Stay,
        };
        self.selected = target;
        MenuStep::Select(target)
    }
}
