//! Aimantation aux bords des ecrans et des autres fenetres pendant le deplacement a la souris :
//! calcul pur du rectangle de la fenetre, sans appel systeme ni `unsafe`, donc testable.
//! `snapping` le branche sur `WM_ENTERSIZEMOVE` / `WM_MOVING` / `WM_EXITSIZEMOVE`.
//!
//! Tout est en pixels physiques, en rectangle de bords (gauche, haut, droite, bas).

/// Seuil logique d'aimantation a 96 DPI (100 %), en pixels.
pub const LOGICAL_THRESHOLD_PX: u32 = 12;

/// Bords d'un rectangle en pixels physiques : (gauche, haut, droite, bas).
pub type Edges = (i32, i32, i32, i32);

/// Marges invisibles d'ombre DWM autour du cadre visible de la fenetre (en pixels physiques, >= 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Margins {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Zone de travail (`rcWork`, hors barre des taches) d'un ecran et son DPI effectif.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorArea {
    pub work: Edges,
    pub dpi: u32,
}

/// Proprietes minimales d'une fenetre candidate (sans titre ni texte : privacy by design).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowCandidate {
    pub visible: bool,
    pub iconic: bool,
    pub tool_window: bool,
    pub no_activate: bool,
    pub transparent: bool,
    pub shell_or_desktop: bool,
    pub cloaked: bool,
    pub same_pid: bool,
    pub rect: Edges,
}

/// Contexte d'un deplacement en cours pour calculer l'aimantation.
#[derive(Debug, Clone, Copy)]
pub struct SnapContext<'a> {
    /// Preference utilisateur activee.
    pub enabled: bool,
    /// Fenetre en plein ecran : aucune aimantation.
    pub fullscreen: bool,
    /// Touche Alt maintenue : deplacement libre temporaire.
    pub alt_held: bool,
    /// Marges d'ombre DWM de la fenetre deplacee.
    pub margins: Margins,
    /// DPI de repli si aucun ecran n'est dans l'instantane (0 est traite comme 96).
    pub fallback_dpi: u32,
    /// Zones de travail des ecrans presents.
    pub monitors: &'a [MonitorArea],
    /// Rectangles visibles (DWM ou repli `GetWindowRect`) des fenetres cibles valides.
    pub targets: &'a [Edges],
}

/// Seuil physique d'aimantation mis a l'echelle du DPI : `(12 * dpi + 48) / 96` (DPI 0 -> 96).
pub fn threshold_for_dpi(dpi: u32) -> i32 {
    let effective = u64::from(if dpi == 0 { 96 } else { dpi });
    let scaled = (u64::from(LOGICAL_THRESHOLD_PX) * effective + 48) / 96;
    i32::try_from(scaled).unwrap_or(i32::MAX).max(1)
}

/// Indique si une fenetre candidate peut servir de cible d'aimantation.
/// Ecarte aussi toute cible englobant un `rcMonitor` entier (ex. `WorkerW` en diaporama).
pub fn is_valid_target(candidate: WindowCandidate, monitor_rects: &[Edges]) -> bool {
    if !candidate.visible
        || candidate.iconic
        || candidate.tool_window
        || candidate.no_activate
        || candidate.transparent
        || candidate.shell_or_desktop
        || candidate.cloaked
        || candidate.same_pid
        || candidate.rect.2 <= candidate.rect.0
        || candidate.rect.3 <= candidate.rect.1
    {
        return false;
    }
    !monitor_rects.iter().any(|&m| {
        m.2 > m.0
            && m.3 > m.1
            && candidate.rect.0 <= m.0
            && candidate.rect.1 <= m.1
            && candidate.rect.2 >= m.2
            && candidate.rect.3 >= m.3
    })
}

/// Indique si les marges d'ombre DWM doivent etre relues suite a un changement de DPI de la fenetre.
pub fn should_refresh_margins(snapshot_dpi: u32, current_dpi: u32) -> bool {
    current_dpi != 0 && current_dpi != snapshot_dpi
}

/// Rectangle visible d'une fenetre : `dwm_rect` s'il est disponible et non vide, sinon repli sur `window_rect`.
pub fn visible_rect_or_fallback(window_rect: Edges, dwm_rect: Option<Edges>) -> Edges {
    match dwm_rect {
        Some(rect) if rect.2 > rect.0 && rect.3 > rect.1 => rect,
        _ => window_rect,
    }
}

/// Marges invisibles d'ombre DWM entre `window_rect` (exterieur) et `dwm_rect` (visible).
pub fn shadow_margins(window_rect: Edges, dwm_rect: Option<Edges>) -> Margins {
    let visible = visible_rect_or_fallback(window_rect, dwm_rect);
    Margins {
        left: visible.0.saturating_sub(window_rect.0).max(0),
        top: visible.1.saturating_sub(window_rect.1).max(0),
        right: window_rect.2.saturating_sub(visible.2).max(0),
        bottom: window_rect.3.saturating_sub(visible.3).max(0),
    }
}

/// Calcule le rectangle aimante pour `proposed` (rectangle exterieur `WM_MOVING`).
/// Conserve strictement la largeur et la hauteur de `proposed`.
pub fn snap_rect(proposed: Edges, ctx: &SnapContext<'_>) -> Edges {
    if !ctx.enabled || ctx.fullscreen || ctx.alt_held {
        return proposed;
    }
    let vis = (
        proposed.0.saturating_add(ctx.margins.left),
        proposed.1.saturating_add(ctx.margins.top),
        proposed.2.saturating_sub(ctx.margins.right),
        proposed.3.saturating_sub(ctx.margins.bottom),
    );
    if vis.2 <= vis.0 || vis.3 <= vis.1 {
        return proposed;
    }

    let mut best_dx: Option<i32> = None;
    let mut best_dy: Option<i32> = None;

    for monitor in ctx.monitors {
        let w = monitor.work;
        if w.2 <= w.0 || w.3 <= w.1 {
            continue;
        }
        let threshold = threshold_for_dpi(monitor.dpi);
        if overlaps_with_margin(vis.1, vis.3, w.1, w.3, threshold) {
            consider(&mut best_dx, i64::from(w.0) - i64::from(vis.0), threshold);
            consider(&mut best_dx, i64::from(w.2) - i64::from(vis.2), threshold);
        }
        if overlaps_with_margin(vis.0, vis.2, w.0, w.2, threshold) {
            consider(&mut best_dy, i64::from(w.1) - i64::from(vis.1), threshold);
            consider(&mut best_dy, i64::from(w.3) - i64::from(vis.3), threshold);
        }
    }

    let window_threshold = threshold_for_dpi(active_dpi(vis, ctx.monitors, ctx.fallback_dpi));
    for &target in ctx.targets {
        if target.2 <= target.0 || target.3 <= target.1 {
            continue;
        }
        if overlaps_with_margin(vis.1, vis.3, target.1, target.3, window_threshold) {
            // Bords adjacents puis bords alignes.
            consider(&mut best_dx, i64::from(target.2) - i64::from(vis.0), window_threshold);
            consider(&mut best_dx, i64::from(target.0) - i64::from(vis.2), window_threshold);
            consider(&mut best_dx, i64::from(target.0) - i64::from(vis.0), window_threshold);
            consider(&mut best_dx, i64::from(target.2) - i64::from(vis.2), window_threshold);
        }
        if overlaps_with_margin(vis.0, vis.2, target.0, target.2, window_threshold) {
            consider(&mut best_dy, i64::from(target.3) - i64::from(vis.1), window_threshold);
            consider(&mut best_dy, i64::from(target.1) - i64::from(vis.3), window_threshold);
            consider(&mut best_dy, i64::from(target.1) - i64::from(vis.1), window_threshold);
            consider(&mut best_dy, i64::from(target.3) - i64::from(vis.3), window_threshold);
        }
    }

    let dx = best_dx.unwrap_or(0);
    let dy = best_dy.unwrap_or(0);
    (
        proposed.0.saturating_add(dx),
        proposed.1.saturating_add(dy),
        proposed.2.saturating_add(dx),
        proposed.3.saturating_add(dy),
    )
}

fn consider(best: &mut Option<i32>, delta: i64, threshold: i32) {
    let dist = delta.abs();
    if dist > i64::from(threshold) {
        return;
    }
    if best.is_none_or(|current| dist < i64::from(current).abs())
        && let Ok(delta_i32) = i32::try_from(delta)
    {
        *best = Some(delta_i32);
    }
}

fn overlaps_with_margin(a_start: i32, a_end: i32, b_start: i32, b_end: i32, margin: i32) -> bool {
    let m = i64::from(margin);
    i64::from(a_end) >= i64::from(b_start) - m && i64::from(a_start) <= i64::from(b_end) + m
}

/// DPI de l'ecran qui recouvre le plus la fenetre (ou du plus proche si hors ecran).
fn active_dpi(vis: Edges, monitors: &[MonitorArea], fallback_dpi: u32) -> u32 {
    let mut best_area = 0_i128;
    let mut best_dpi: Option<u32> = None;
    for monitor in monitors {
        let w = monitor.work;
        let overlap_w = (i128::from(vis.2).min(i128::from(w.2)) - i128::from(vis.0).max(i128::from(w.0))).max(0);
        let overlap_h = (i128::from(vis.3).min(i128::from(w.3)) - i128::from(vis.1).max(i128::from(w.1))).max(0);
        let area = overlap_w * overlap_h;
        if area > best_area {
            best_area = area;
            best_dpi = Some(monitor.dpi);
        }
    }
    best_dpi.unwrap_or(fallback_dpi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(work: Edges, dpi: u32) -> MonitorArea {
        MonitorArea { work, dpi }
    }

    fn base_ctx<'a>(monitors: &'a [MonitorArea], targets: &'a [Edges]) -> SnapContext<'a> {
        SnapContext {
            enabled: true,
            fullscreen: false,
            alt_held: false,
            margins: Margins::default(),
            fallback_dpi: 96,
            monitors,
            targets,
        }
    }

    #[test]
    fn given_dpi_values_when_threshold_is_computed_then_it_scales_around_12px_at_96_dpi() {
        assert_eq!(threshold_for_dpi(96), 12);
        assert_eq!(threshold_for_dpi(120), 15);
        assert_eq!(threshold_for_dpi(144), 18);
        assert_eq!(threshold_for_dpi(192), 24);
        assert_eq!(threshold_for_dpi(0), 12, "DPI 0 traite comme 96");
    }

    #[test]
    fn given_window_near_screen_edge_with_dwm_shadow_when_snapped_then_visible_edge_touches_work_area() {
        let monitors = [monitor((0, 0, 1920, 1040), 96)];
        let margins = shadow_margins((100, 100, 914, 607), Some((107, 100, 907, 600)));
        assert_eq!(margins, Margins { left: 7, top: 0, right: 7, bottom: 7 });

        let ctx = SnapContext { margins, ..base_ctx(&monitors, &[]) };
        // Bord visible gauche a x = 10 (<= 12 px du bord gauche 0), bord visible haut a y = 11 (<= 12 px de 0).
        // Rectangle exterieur propose : (3, 11, 817, 518) -> visible (10, 11, 810, 511).
        let proposed = (3, 11, 817, 518);
        let snapped = snap_rect(proposed, &ctx);
        // Visible attendu : (0, 0, 800, 500) -> exterieur (-7, 0, 807, 507).
        assert_eq!(snapped, (-7, 0, 807, 507));
        assert_eq!(snapped.2 - snapped.0, proposed.2 - proposed.0, "largeur conservee");
        assert_eq!(snapped.3 - snapped.1, proposed.3 - proposed.1, "hauteur conservee");

        // Au-dela du seuil (visible gauche a 13 > 12, visible haut a 20 > 12) : aucune aimantation.
        let far = (6, 20, 820, 527);
        assert_eq!(snap_rect(far, &ctx), far);
    }

    #[test]
    fn given_third_party_window_when_dragged_near_it_then_snaps_edge_to_edge_without_shadow_gap() {
        let monitors = [monitor((0, 0, 1920, 1040), 96)];
        // Fenetre tierce visible de x = 100 a x = 600, y = 100 a y = 500.
        let targets = [(100, 100, 600, 500)];
        let margins = Margins { left: 7, top: 0, right: 7, bottom: 7 };
        let ctx = SnapContext { margins, ..base_ctx(&monitors, &targets) };

        // Bord visible gauche de notre fenetre a 608 (8 px a droite de target.right = 600),
        // bord visible haut a 105 (5 px sous target.top = 100 : alignement haut).
        let proposed = (601, 105, 1115, 512);
        let snapped = snap_rect(proposed, &ctx);
        // Visible attendu : left = 600, top = 100 -> exterieur : (593, 100, 1107, 507).
        assert_eq!(snapped, (593, 100, 1107, 507));
    }

    #[test]
    fn given_two_monitors_with_different_dpi_when_dragged_then_each_uses_its_own_scaled_threshold() {
        // Ecran 1 (96 DPI, seuil 12 px) a gauche, ecran 2 (144 DPI, seuil 18 px) a droite.
        let monitors = [monitor((0, 0, 1920, 1040), 96), monitor((1920, 0, 3840, 1040), 144)];
        let ctx = base_ctx(&monitors, &[]);

        // Sur l'ecran 1 (96 DPI), a 15 px du bord gauche : hors seuil (15 > 12) -> inchange.
        let on_m1 = (15, 100, 615, 500);
        assert_eq!(snap_rect(on_m1, &ctx), on_m1);

        // Sur l'ecran 2 (144 DPI), a 15 px du bord droit (3840) : dans le seuil (15 <= 18) -> aimante.
        let on_m2 = (3225, 100, 3825, 500);
        assert_eq!(snap_rect(on_m2, &ctx), (3240, 100, 3840, 500));
    }

    #[test]
    fn given_left_taskbar_when_dragged_near_left_then_snaps_to_rc_work_left_not_monitor_left() {
        // Barre des taches de 64 px a gauche -> rcWork.left = 64 (rcMonitor.left serait 0).
        let monitors = [monitor((64, 0, 1920, 1080), 96)];
        let ctx = base_ctx(&monitors, &[]);

        // Fenetre a x = 72 (8 px a droite de rcWork.left = 64) -> aimantee sur 64.
        let proposed = (72, 200, 672, 600);
        assert_eq!(snap_rect(proposed, &ctx), (64, 200, 664, 600));

        // Fenetre a x = 5 (pres de 0 mais a 59 px de rcWork.left = 64) -> pas d'aimantation sur 0.
        let near_zero = (5, 200, 605, 600);
        assert_eq!(snap_rect(near_zero, &ctx), near_zero);
    }

    #[test]
    fn given_fullscreen_disabled_or_alt_held_when_moved_then_rectangle_is_unchanged() {
        let monitors = [monitor((0, 0, 1920, 1040), 96)];
        let proposed = (5, 5, 805, 605);

        let fullscreen_ctx = SnapContext { fullscreen: true, ..base_ctx(&monitors, &[]) };
        assert_eq!(snap_rect(proposed, &fullscreen_ctx), proposed, "plein ecran : inchange");

        let disabled_ctx = SnapContext { enabled: false, ..base_ctx(&monitors, &[]) };
        assert_eq!(snap_rect(proposed, &disabled_ctx), proposed, "case decochee : inchange");

        let alt_ctx = SnapContext { alt_held: true, ..base_ctx(&monitors, &[]) };
        assert_eq!(snap_rect(proposed, &alt_ctx), proposed, "Alt maintenu : deplacement libre");
    }

    #[test]
    fn given_invalid_target_windows_when_filtered_then_only_visible_non_cloaked_other_pid_windows_pass() {
        let valid = WindowCandidate {
            visible: true,
            iconic: false,
            tool_window: false,
            no_activate: false,
            transparent: false,
            shell_or_desktop: false,
            cloaked: false,
            same_pid: false,
            rect: (100, 100, 600, 500),
        };
        assert!(is_valid_target(valid, &[]));
        assert!(!is_valid_target(WindowCandidate { visible: false, ..valid }, &[]), "invisible");
        assert!(!is_valid_target(WindowCandidate { iconic: true, ..valid }, &[]), "reduite");
        assert!(!is_valid_target(WindowCandidate { tool_window: true, ..valid }, &[]), "WS_EX_TOOLWINDOW");
        assert!(!is_valid_target(WindowCandidate { no_activate: true, ..valid }, &[]), "WS_EX_NOACTIVATE");
        assert!(!is_valid_target(WindowCandidate { transparent: true, ..valid }, &[]), "WS_EX_TRANSPARENT");
        assert!(!is_valid_target(WindowCandidate { shell_or_desktop: true, ..valid }, &[]), "bureau / shell");
        assert!(!is_valid_target(WindowCandidate { cloaked: true, ..valid }, &[]), "cloaked");
        assert!(!is_valid_target(WindowCandidate { same_pid: true, ..valid }, &[]), "meme PID");
        assert!(!is_valid_target(WindowCandidate { rect: (100, 100, 100, 500), ..valid }, &[]), "largeur nulle");
        assert!(!is_valid_target(WindowCandidate { rect: (100, 500, 600, 500), ..valid }, &[]), "hauteur nulle");
    }

    #[test]
    fn given_dwm_failure_when_resolving_visible_rect_then_falls_back_cleanly_to_window_rect() {
        let win = (100, 200, 700, 600);
        assert_eq!(visible_rect_or_fallback(win, None), win);
        assert_eq!(visible_rect_or_fallback(win, Some((100, 200, 100, 200))), win, "DWM vide -> repli");
        assert_eq!(shadow_margins(win, None), Margins::default(), "echec DWM -> marges nulles");
    }

    #[test]
    fn given_distant_target_without_orthogonal_overlap_when_moved_then_no_phantom_snap() {
        let monitors = [monitor((0, 0, 1920, 1040), 96)];
        // Cible en haut a gauche (y: 50..200), fenetre deplacee tout en bas (y: 600..900).
        let targets = [(100, 50, 500, 200)];
        let ctx = base_ctx(&monitors, &targets);
        let proposed = (505, 600, 905, 900);
        assert_eq!(snap_rect(proposed, &ctx), proposed);
    }

    #[test]
    fn given_dpi_change_during_drag_when_checked_then_margins_refresh_and_snap_without_gap() {
        assert!(!should_refresh_margins(96, 96), "meme DPI : pas de rafraichissement");
        assert!(!should_refresh_margins(96, 0), "DPI inconnu (0) : pas de rafraichissement");
        assert!(should_refresh_margins(96, 144), "passage 96 -> 144 DPI : rafraichir les marges DWM");

        // Ecran 2 a 144 DPI (marges d'ombre passees de 7 px a 11 px).
        let monitors = [monitor((1920, 0, 3840, 1040), 144)];
        let refreshed_margins = shadow_margins((1909, 0, 2731, 611), Some((1920, 0, 2720, 600)));
        assert_eq!(refreshed_margins, Margins { left: 11, top: 0, right: 11, bottom: 11 });

        // Bord visible gauche a 1930 (10 px a droite de 1920, <= seuil 18 px) -> exterieur propose 1919.
        let ctx = SnapContext { margins: refreshed_margins, fallback_dpi: 144, ..base_ctx(&monitors, &[]) };
        let snapped = snap_rect((1919, 100, 2741, 711), &ctx);
        assert_eq!(snapped, (1909, 100, 2731, 711), "visible gauche aligne exactement sur 1920");
    }

    #[test]
    fn given_target_covering_full_rc_monitor_when_filtered_then_rejected_while_rc_work_window_is_kept() {
        let monitor_rects = [(0, 0, 1920, 1080)];
        let base = WindowCandidate {
            visible: true,
            iconic: false,
            tool_window: false,
            no_activate: false,
            transparent: false,
            shell_or_desktop: false,
            cloaked: false,
            same_pid: false,
            rect: (0, 0, 1920, 1040),
        };
        assert!(is_valid_target(base, &monitor_rects), "fenetre sur rcWork conservee");
        assert!(
            !is_valid_target(WindowCandidate { rect: (0, 0, 1920, 1080), ..base }, &monitor_rects),
            "cible couvrant tout rcMonitor (ex. WorkerW diaporama) rejetee"
        );
        assert!(
            !is_valid_target(WindowCandidate { rect: (-10, 0, 1930, 1080), ..base }, &monitor_rects),
            "cible englobant tout rcMonitor rejetee"
        );
    }
}
