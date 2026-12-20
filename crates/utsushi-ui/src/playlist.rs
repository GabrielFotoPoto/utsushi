//! Liste de lecture d'un dossier (S.7 video, D20) : etat pur, sans chemin ni acces disque.
//!
//! Les chemins complets restent dans `utsushi-app` ; l'interface ne connait que des noms de fichiers assainis
//! (sans caracteres de controle ni d'inversion BiDi, coupes au-dela de `MAX_DISPLAY_NAME_CHARS`), une fenetre
//! bornee autour de l'entree en cours ou focalisee (un dossier de 10 000 entrees ne fige jamais l'interface),
//! et le compteur d'echecs consecutifs (arret de l'avance automatique apres 5 echecs de suite).

/// Nombre maximal d'entrees dans une liste de lecture (borne partagee avec `folder::MAX_ENTRIES`).
pub const MAX_PLAYLIST_ENTRIES: usize = 10_000;

/// Nombre maximal d'echecs de lancement consecutifs avant l'arret de l'avance automatique.
pub const MAX_CONSECUTIVE_FAILURES: usize = 5;

/// Demi-largeur de la fenetre rendue autour de la ligne focalisee (au plus `2 * WINDOW_HALF_SPAN + 1` lignes).
pub const WINDOW_HALF_SPAN: usize = 15;

/// Nombre maximal de caracteres affiches pour un nom de fichier ou de dossier.
pub const MAX_DISPLAY_NAME_CHARS: usize = 120;

/// Assainit un nom de fichier ou de dossier non fiable pour l'affichage :
/// - retire les caracteres de controle (`char::is_control`) ;
/// - retire les caracteres de controle et d'inversion BiDi (LRM, RLM, LRE..RLO, LRI..PDI, ALM, BOM) ;
/// - coupe au-dela de `MAX_DISPLAY_NAME_CHARS` caracteres avec `"..."`.
pub fn sanitize_display_name(raw: &str) -> String {
    let mut cleaned = String::new();
    let mut count = 0usize;
    let mut truncated = false;
    for c in raw.chars() {
        if c.is_control() || is_bidi_control(c) {
            continue;
        }
        if count == MAX_DISPLAY_NAME_CHARS {
            truncated = true;
            break;
        }
        cleaned.push(c);
        count += 1;
    }
    if truncated {
        cleaned.push_str("...");
    }
    cleaned
}

fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Une entree de la liste de lecture (nom assaini seul, jamais de chemin complet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub display_name: String,
    pub unreadable: bool,
}

/// Une ligne affichee dans la fenetre visible du panneau.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistWindowRow {
    /// Indice 0-based dans la liste complete.
    pub index: usize,
    /// Numero 1-based affiche devant le nom.
    pub number: i32,
    pub name: String,
    pub is_current: bool,
    pub is_focused: bool,
    pub unreadable: bool,
}

/// Fenetre bornee des lignes a dessiner dans le panneau.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaylistWindow {
    pub rows: Vec<PlaylistWindowRow>,
    pub hidden_before: usize,
    pub hidden_after: usize,
}

/// Etat de la liste de lecture en memoire (aucune persistance sur disque).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlaylistState {
    folder_name: String,
    entries: Vec<PlaylistEntry>,
    ignored_count: usize,
    truncated: bool,
    current: usize,
    focused: usize,
    open: bool,
    list_focused: bool,
    consecutive_failures: usize,
    stopped_after_failures: bool,
    shuffle: bool,
    shuffle_order: Vec<usize>,
    shuffle_pos: usize,
}

fn xorshift64_star(state: &mut u64) -> u64 {
    let mut x = *state;
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

fn runtime_seed() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    hasher.write_u128(nanos);
    let seed = hasher.finish();
    if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed }
}

fn build_shuffle_order(len: usize, start_index: usize, seed: u64) -> Vec<usize> {
    if len == 0 {
        return Vec::new();
    }
    let start = start_index.min(len - 1);
    let mut rest: Vec<usize> = (0..len).filter(|&i| i != start).collect();
    let mut rng = if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed };
    for i in (1..rest.len()).rev() {
        let j = usize::try_from(xorshift64_star(&mut rng) % u64::try_from(i + 1).unwrap_or(1)).unwrap_or(0);
        rest.swap(i, j);
    }
    let mut order = Vec::with_capacity(len);
    order.push(start);
    order.extend(rest);
    order
}

impl PlaylistState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Charge une nouvelle liste issue d'un dossier, ouvre le panneau et pointe sur la premiere entree.
    pub fn load(&mut self, folder_name: &str, names: Vec<String>, ignored_count: usize, truncated: bool) {
        self.folder_name = sanitize_display_name(folder_name);
        self.entries = names
            .into_iter()
            .take(MAX_PLAYLIST_ENTRIES)
            .map(|name| PlaylistEntry { display_name: sanitize_display_name(&name), unreadable: false })
            .collect();
        self.ignored_count = ignored_count;
        self.truncated = truncated;
        self.current = 0;
        self.focused = 0;
        self.open = !self.entries.is_empty();
        self.list_focused = false;
        self.consecutive_failures = 0;
        self.stopped_after_failures = false;
        self.shuffle = false;
        self.shuffle_order.clear();
        self.shuffle_pos = 0;
    }

    /// Efface la liste (ouverture d'un fichier seul ou fermeture).
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn folder_name(&self) -> &str {
        &self.folder_name
    }

    pub fn ignored_count(&self) -> usize {
        self.ignored_count
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    pub fn current_index(&self) -> usize {
        self.current
    }

    pub fn focused_index(&self) -> usize {
        self.focused
    }

    pub fn is_open(&self) -> bool {
        self.open && !self.entries.is_empty()
    }

    pub fn is_list_focused(&self) -> bool {
        self.list_focused && self.is_open()
    }

    pub fn set_list_focused(&mut self, focused: bool) {
        self.list_focused = focused && self.is_open();
    }

    pub fn stopped_after_failures(&self) -> bool {
        self.stopped_after_failures
    }

    pub fn consecutive_failures(&self) -> usize {
        self.consecutive_failures
    }

    pub fn entry(&self, index: usize) -> Option<&PlaylistEntry> {
        self.entries.get(index)
    }

    pub fn is_shuffled(&self) -> bool {
        self.shuffle
    }

    /// Permutation courante (indices 0-based dans `entries`), vide hors mode aleatoire.
    pub fn shuffle_order(&self) -> &[usize] {
        &self.shuffle_order
    }

    /// Position 0-based dans la permutation courante, ou `None` hors mode aleatoire ou liste vide.
    pub fn shuffle_position(&self) -> Option<usize> {
        (self.shuffle && !self.shuffle_order.is_empty()).then_some(self.shuffle_pos)
    }

    /// Active ou desactive le mode aleatoire avec une graine d'execution (`RandomState` + `SystemTime`).
    pub fn set_shuffle(&mut self, enabled: bool) -> bool {
        self.set_shuffle_with_seed(enabled, runtime_seed())
    }

    /// Active ou desactive le mode aleatoire avec une graine fixe (tests deterministes).
    /// Place l'entree en cours en position 0 de la permutation pour continuer sans coupure.
    pub fn set_shuffle_with_seed(&mut self, enabled: bool, seed: u64) -> bool {
        if self.entries.is_empty() || !enabled {
            self.shuffle = false;
            self.shuffle_order.clear();
            self.shuffle_pos = 0;
            return false;
        }
        self.shuffle = true;
        self.shuffle_order = build_shuffle_order(self.entries.len(), self.current, seed);
        self.shuffle_pos = 0;
        true
    }

    /// Bascule le mode aleatoire. Renvoie `None` si la liste est vide, sinon le nouvel etat.
    pub fn toggle_shuffle(&mut self) -> Option<bool> {
        if self.entries.is_empty() {
            return None;
        }
        Some(self.set_shuffle(!self.shuffle))
    }

    /// Bascule le mode aleatoire avec une graine fixe (tests deterministes).
    pub fn toggle_shuffle_with_seed(&mut self, seed: u64) -> Option<bool> {
        if self.entries.is_empty() {
            return None;
        }
        Some(self.set_shuffle_with_seed(!self.shuffle, seed))
    }

    /// Ouvre le panneau (focus sur l'episode en cours) ou le replie. Rend `true` s'il vient de s'ouvrir.
    pub fn toggle_open(&mut self) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        if self.open {
            self.open = false;
            self.list_focused = false;
            false
        } else {
            self.open = true;
            self.focused = self.current;
            self.list_focused = true;
            true
        }
    }

    /// Ferme le panneau sans changer le fichier ni la position.
    pub fn close_panel(&mut self) -> bool {
        if !self.open {
            return false;
        }
        self.open = false;
        self.list_focused = false;
        true
    }

    /// Deplace le focus clavier sans changer la lecture.
    pub fn focus_up(&mut self) {
        if self.focused > 0 {
            self.focused -= 1;
        }
    }

    pub fn focus_down(&mut self) {
        if self.focused + 1 < self.entries.len() {
            self.focused += 1;
        }
    }

    pub fn focus_first(&mut self) {
        self.focused = 0;
    }

    pub fn focus_last(&mut self) {
        if !self.entries.is_empty() {
            self.focused = self.entries.len() - 1;
        }
    }

    /// Selectionne l'entree `index` comme entree en cours (clic, Entree ou suivant/precedent).
    pub fn set_current(&mut self, index: usize) -> bool {
        if index >= self.entries.len() {
            return false;
        }
        self.current = index;
        self.focused = index;
        self.stopped_after_failures = false;
        self.sync_shuffle_pos();
        true
    }

    /// L'entree en cours a demarre avec succes : reinitialise le compteur d'echecs consecutifs.
    pub fn mark_started(&mut self, index: usize) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.unreadable = false;
        }
        self.current = index.min(self.entries.len().saturating_sub(1));
        self.consecutive_failures = 0;
        self.stopped_after_failures = false;
        self.sync_shuffle_pos();
    }

    fn sync_shuffle_pos(&mut self) {
        if self.shuffle
            && let Some(pos) = self.shuffle_order.iter().position(|&idx| idx == self.current)
        {
            self.shuffle_pos = pos;
        }
    }

    /// Indice suivant dans la liste (ordre naturel ou permutation aleatoire, en sautant les illisibles), ou `None` au bout.
    pub fn next_index(&self) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        if self.shuffle {
            return self.next_shuffle_index_from_pos(self.shuffle_pos).map(|(_, idx)| idx);
        }
        self.next_index_from(self.current)
    }

    /// Indice precedent dans la liste (ordre naturel ou permutation aleatoire, en sautant les illisibles), ou `None` au debut.
    pub fn previous_index(&self) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        if self.shuffle {
            let mut pos = self.shuffle_pos;
            while pos > 0 {
                pos -= 1;
                let idx = self.shuffle_order[pos];
                if !self.entries[idx].unreadable {
                    return Some(idx);
                }
            }
            return None;
        }
        let mut idx = self.current;
        while idx > 0 {
            idx -= 1;
            if !self.entries[idx].unreadable {
                return Some(idx);
            }
        }
        None
    }

    /// Marque l'entree `index` comme illisible.
    /// Si `auto_advance` est vrai, incremente le compteur d'echecs consecutifs et renvoie :
    /// - `Some(next_idx)` s'il faut tenter automatiquement l'entree suivante (< 5 echecs consecutifs) ;
    /// - `None` si le plafond de 5 echecs consecutifs est atteint (avec `stopped_after_failures = true`)
    ///   ou s'il n'y a plus d'entree suivante.
    pub fn mark_unreadable(&mut self, index: usize, auto_advance: bool) -> Option<usize> {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.unreadable = true;
        }
        if !auto_advance {
            return None;
        }
        self.consecutive_failures += 1;
        if self.consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
            self.stopped_after_failures = true;
            return None;
        }
        if self.shuffle {
            let from_pos = self.shuffle_order.iter().position(|&idx| idx == index).unwrap_or(self.shuffle_pos);
            let next = self.next_shuffle_index_from_pos(from_pos);
            if let Some((next_pos, next_idx)) = next {
                self.current = next_idx;
                self.focused = next_idx;
                self.shuffle_pos = next_pos;
                return Some(next_idx);
            }
            return None;
        }
        let next = self.next_index_from(index);
        if let Some(next_idx) = next {
            self.current = next_idx;
            self.focused = next_idx;
        }
        next
    }

    fn next_shuffle_index_from_pos(&self, from_pos: usize) -> Option<(usize, usize)> {
        let mut pos = from_pos.checked_add(1)?;
        while pos < self.shuffle_order.len() {
            let idx = self.shuffle_order[pos];
            if !self.entries[idx].unreadable {
                return Some((pos, idx));
            }
            pos += 1;
        }
        None
    }

    fn next_index_from(&self, from: usize) -> Option<usize> {
        let mut idx = from.checked_add(1)?;
        while idx < self.entries.len() {
            if !self.entries[idx].unreadable {
                return Some(idx);
            }
            idx += 1;
        }
        None
    }

    /// Calcule la fenetre bornee de lignes a dessiner autour de l'ancre (ligne focalisee si la liste a le focus,
    /// sinon ligne en cours).
    pub fn window(&self) -> PlaylistWindow {
        self.window_with_half_span(WINDOW_HALF_SPAN)
    }

    pub fn window_with_half_span(&self, half_span: usize) -> PlaylistWindow {
        let total = self.entries.len();
        if total == 0 {
            return PlaylistWindow::default();
        }
        let anchor = if self.list_focused { self.focused } else { self.current }.min(total - 1);
        let max_rows = half_span.saturating_mul(2).saturating_add(1);
        let (start, end) = if total <= max_rows {
            (0, total)
        } else {
            let start = anchor.saturating_sub(half_span).min(total - max_rows);
            (start, start + max_rows)
        };
        let rows = (start..end)
            .map(|index| {
                let entry = &self.entries[index];
                PlaylistWindowRow {
                    index,
                    number: i32::try_from(index + 1).unwrap_or(i32::MAX),
                    name: entry.display_name.clone(),
                    is_current: index == self.current,
                    is_focused: self.list_focused && index == self.focused,
                    unreadable: entry.unreadable,
                }
            })
            .collect();
        PlaylistWindow { rows, hidden_before: start, hidden_after: total - end }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo_names(count: usize) -> Vec<String> {
        (1..=count).map(|i| format!("DEMO-Serie.S01E{i:03}.Titre.mkv")).collect()
    }

    #[test]
    fn given_untrusted_name_with_control_and_bidi_chars_when_sanitized_then_they_are_stripped() {
        let hostile = "DEMO-\u{202E}vkm.eriT\u{202C}\u{200F}\u{061C}\u{2066}\u{2069}\u{0007}\n\r\t.mkv";
        assert_eq!(sanitize_display_name(hostile), "DEMO-vkm.eriT.mkv");
    }

    #[test]
    fn given_a_very_long_name_when_sanitized_then_it_is_truncated_with_ellipsis() {
        let long = format!("DEMO-{}.mkv", "a".repeat(200));
        let clean = sanitize_display_name(&long);
        assert_eq!(clean.chars().count(), MAX_DISPLAY_NAME_CHARS + 3);
        assert!(clean.ends_with("..."));
    }

    #[test]
    fn given_24_episodes_when_loaded_then_panel_opens_on_first_episode() {
        let mut pl = PlaylistState::new();
        pl.load("DEMO-Serie", demo_names(24), 2, false);
        assert!(pl.is_open());
        assert_eq!(pl.len(), 24);
        assert_eq!(pl.current_index(), 0);
        assert_eq!(pl.focused_index(), 0);
        assert_eq!(pl.ignored_count(), 2);
        assert_eq!(pl.folder_name(), "DEMO-Serie");
    }

    #[test]
    fn given_keyboard_navigation_when_moving_focus_then_current_playback_does_not_change() {
        let mut pl = PlaylistState::new();
        pl.load("DEMO-Serie", demo_names(24), 0, false);
        pl.set_list_focused(true);
        pl.focus_down();
        pl.focus_down();
        assert_eq!(pl.focused_index(), 2);
        assert_eq!(pl.current_index(), 0, "parcourir la liste ne change pas la lecture");
        pl.focus_last();
        assert_eq!(pl.focused_index(), 23);
        assert_eq!(pl.current_index(), 0);
        pl.focus_first();
        assert_eq!(pl.focused_index(), 0);
        pl.focus_up();
        assert_eq!(pl.focused_index(), 0, "ne passe pas sous 0");
    }

    #[test]
    fn given_ten_thousand_entries_when_window_computed_then_only_nearby_rows_are_rendered() {
        let mut pl = PlaylistState::new();
        pl.load("DEMO-Geant", demo_names(MAX_PLAYLIST_ENTRIES), 0, false);
        pl.set_current(500);
        let win = pl.window_with_half_span(5);
        assert_eq!(win.rows.len(), 11);
        assert_eq!(win.hidden_before, 495);
        assert_eq!(win.hidden_after, MAX_PLAYLIST_ENTRIES - 506);
        assert!(win.rows.iter().any(|r| r.index == 500 && r.is_current && r.number == 501));
    }

    #[test]
    fn given_consecutive_unreadable_files_when_auto_advancing_then_stops_after_five_failures() {
        let mut pl = PlaylistState::new();
        pl.load("DEMO-Serie", demo_names(10), 0, false);
        for expected_next in [1, 2, 3, 4] {
            let cur = pl.current_index();
            let next = pl.mark_unreadable(cur, true);
            assert_eq!(next, Some(expected_next));
            assert!(pl.entry(cur).unwrap().unreadable);
            assert!(!pl.stopped_after_failures());
        }
        // 5e echec consecutif : arret avec indicateur.
        assert_eq!(pl.mark_unreadable(4, true), None);
        assert!(pl.entry(4).unwrap().unreadable);
        assert!(pl.stopped_after_failures());
        assert_eq!(pl.consecutive_failures(), MAX_CONSECUTIVE_FAILURES);
        // Un demarrage reussi reinitialise le compteur.
        pl.mark_started(5);
        assert_eq!(pl.consecutive_failures(), 0);
        assert!(!pl.stopped_after_failures());
    }

    #[test]
    fn given_unreadable_entry_in_middle_when_next_or_previous_then_it_is_skipped() {
        let mut pl = PlaylistState::new();
        pl.load("DEMO-Serie", demo_names(5), 0, false);
        pl.mark_unreadable(1, false);
        assert_eq!(pl.next_index(), Some(2));
        pl.set_current(2);
        assert_eq!(pl.previous_index(), Some(0));
    }
}
