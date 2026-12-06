//! Pure Windows monitor remapping and reachability geometry.
//!
//! Snapshot coordinates are physical pixels. New snapshots also carry the
//! source monitor bounds, which lets a saved rect follow the same named display
//! after the user rearranges monitors. Older snapshots fall back safely.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub(super) fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub(super) fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShowState {
    Normal,
    Minimized,
    Maximized,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PlacementObservation {
    /// `GetWindowRect` in physical screen coordinates.
    pub(super) rect: Rect,
    /// `GetWindowPlacement.rcNormalPosition`, translated to screen coordinates.
    pub(super) normal_rect: Rect,
    pub(super) show_state: ShowState,
}

/// Cross-process positioning is asynchronous. Only claim success after the
/// final rect and requested show state are both observable.
pub(super) fn placement_applied(
    expected: Rect,
    expected_state: ShowState,
    actual: PlacementObservation,
) -> bool {
    const TOLERANCE: i32 = 8;
    let close = |a: i32, b: i32| a.abs_diff(b) <= TOLERANCE as u32;
    let rect = match expected_state {
        ShowState::Normal => actual.rect,
        // A minimized/maximized window's visible rect is not its saved normal
        // geometry, so compare the normal placement returned by Win32 instead.
        ShowState::Minimized | ShowState::Maximized => actual.normal_rect,
    };
    actual.show_state == expected_state
        && close(expected.left, rect.left)
        && close(expected.top, rect.top)
        && close(expected.right, rect.right)
        && close(expected.bottom, rect.bottom)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MonitorGeometry {
    pub name: String,
    pub bounds: Rect,
    pub work: Rect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResolvedRect {
    pub rect: Rect,
    pub monitor_index: usize,
    pub used_fallback: bool,
    pub clamped: bool,
}

const VISIBLE_TITLE_WIDTH: i32 = 64;
const VISIBLE_TITLE_HEIGHT: i32 = 32;

/// Resolve a snapshot rectangle against the current desktop.
///
/// A known monitor name wins over old absolute coordinates. A legacy snapshot
/// without source bounds remains compatible: its old absolute rect is clamped
/// onto the matched display. If the saved display is gone, the closest visible
/// monitor is used and the title bar is kept reachable.
pub(super) fn resolve_rect(
    target: Rect,
    saved_monitor_name: &str,
    saved_monitor_bounds: Option<Rect>,
    monitors: &[MonitorGeometry],
) -> Option<ResolvedRect> {
    let matched = if saved_monitor_name.trim().is_empty() {
        None
    } else {
        monitors
            .iter()
            .position(|monitor| monitor.name.eq_ignore_ascii_case(saved_monitor_name))
    };
    let (monitor_index, used_fallback) = match matched {
        Some(index) => (index, false),
        None => (
            nearest_monitor(saved_monitor_bounds.unwrap_or(target), monitors)?,
            true,
        ),
    };
    let monitor = &monitors[monitor_index];
    let remapped = if let Some(source) = saved_monitor_bounds {
        let dx = monitor.bounds.left.saturating_sub(source.left);
        let dy = monitor.bounds.top.saturating_sub(source.top);
        Rect {
            left: target.left.saturating_add(dx),
            top: target.top.saturating_add(dy),
            right: target.right.saturating_add(dx),
            bottom: target.bottom.saturating_add(dy),
        }
    } else {
        target
    };
    let (rect, clamped) = clamp_title_bar(remapped, monitor.work);
    Some(ResolvedRect {
        rect,
        monitor_index,
        used_fallback,
        clamped,
    })
}

fn nearest_monitor(target: Rect, monitors: &[MonitorGeometry]) -> Option<usize> {
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, monitor)| rect_distance_squared(target, monitor.bounds))
        .map(|(index, _)| index)
}

fn rect_distance_squared(a: Rect, b: Rect) -> i64 {
    let axis_distance = |a_start: i32, a_end: i32, b_start: i32, b_end: i32| -> i64 {
        if a_end <= b_start {
            i64::from(b_start) - i64::from(a_end)
        } else if b_end <= a_start {
            i64::from(a_start) - i64::from(b_end)
        } else {
            0
        }
    };
    let x = axis_distance(a.left, a.right, b.left, b.right);
    let y = axis_distance(a.top, a.bottom, b.top, b.bottom);
    x.saturating_mul(x).saturating_add(y.saturating_mul(y))
}

fn clamp_title_bar(rect: Rect, work: Rect) -> (Rect, bool) {
    let width = rect.width().max(1);
    let height = rect.height().max(1);
    let work_width = work.width().max(1);
    let work_height = work.height().max(1);
    let visible_width = width.min(work_width).clamp(1, VISIBLE_TITLE_WIDTH);
    let visible_height = height.min(work_height).clamp(1, VISIBLE_TITLE_HEIGHT);

    // Keep at least a small horizontal strip and the top caption strip within
    // the usable work area, including for windows bigger than the monitor.
    let min_left = if width <= work_width {
        work.left
    } else {
        work.left
            .saturating_sub(width.saturating_sub(visible_width))
    };
    let max_left = if width <= work_width {
        work.right.saturating_sub(width)
    } else {
        work.right.saturating_sub(visible_width)
    };
    let min_top = work.top;
    let max_top = if height <= work_height {
        work.bottom.saturating_sub(height)
    } else {
        work.bottom.saturating_sub(visible_height)
    };
    let left = rect.left.clamp(min_left, max_left);
    let top = rect.top.clamp(min_top, max_top);
    let resolved = Rect {
        left,
        top,
        right: left.saturating_add(width),
        bottom: top.saturating_add(height),
    };
    (resolved, resolved != rect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect {
            left,
            top,
            right,
            bottom,
        }
    }

    fn monitor(name: &str, bounds: Rect, work: Rect) -> MonitorGeometry {
        MonitorGeometry {
            name: name.into(),
            bounds,
            work,
        }
    }

    #[test]
    fn known_monitor_follows_rearrangement_with_relative_geometry() {
        let source = rect(1920, 0, 3200, 1080);
        let target = rect(2100, 120, 2500, 620);
        let monitors = [
            monitor(
                "\\\\.\\DISPLAY1",
                rect(0, 0, 1920, 1080),
                rect(0, 0, 1920, 1040),
            ),
            monitor(
                "\\\\.\\DISPLAY2",
                rect(-1280, 0, 0, 1024),
                rect(-1280, 0, 0, 984),
            ),
        ];

        let resolved = resolve_rect(target, "\\\\.\\DISPLAY2", Some(source), &monitors).unwrap();

        assert_eq!(resolved.monitor_index, 1);
        assert!(!resolved.used_fallback);
        assert!(!resolved.clamped);
        assert_eq!(resolved.rect, rect(-1100, 120, -700, 620));
    }

    #[test]
    fn missing_monitor_uses_nearest_visible_monitor_and_clamps() {
        let monitors = [monitor(
            "\\\\.\\DISPLAY1",
            rect(0, 0, 1920, 1080),
            rect(0, 0, 1920, 1040),
        )];
        let resolved = resolve_rect(
            rect(4000, 3000, 4800, 3600),
            "\\\\.\\GONE",
            Some(rect(1920, 0, 3200, 1080)),
            &monitors,
        )
        .unwrap();

        assert_eq!(resolved.monitor_index, 0);
        assert!(resolved.used_fallback);
        assert!(resolved.clamped);
        assert_eq!(resolved.rect.left, 1120);
        assert_eq!(resolved.rect.top, 440);
        assert_eq!(resolved.rect.right, 1920);
        assert_eq!(resolved.rect.bottom, 1040);
    }

    #[test]
    fn oversized_window_keeps_a_title_strip_reachable() {
        let monitors = [monitor(
            "\\\\.\\DISPLAY1",
            rect(0, 0, 1920, 1080),
            rect(0, 0, 1920, 1040),
        )];
        let resolved = resolve_rect(
            rect(-5000, -5000, -2000, -3000),
            "\\\\.\\DISPLAY1",
            None,
            &monitors,
        )
        .unwrap();

        assert!(resolved.clamped);
        assert_eq!(resolved.rect.left, -2936);
        assert_eq!(resolved.rect.top, 0);
        assert_eq!(resolved.rect.right, 64);
        assert_eq!(resolved.rect.bottom, 2000);
    }

    #[test]
    fn queued_placement_requires_final_geometry_and_show_state() {
        let expected = rect(100, 200, 500, 600);
        let normal = PlacementObservation {
            rect: expected,
            normal_rect: expected,
            show_state: ShowState::Normal,
        };
        assert!(placement_applied(expected, ShowState::Normal, normal));
        assert!(!placement_applied(
            expected,
            ShowState::Normal,
            PlacementObservation {
                rect: rect(109, 200, 509, 600),
                ..normal
            }
        ));
        assert!(!placement_applied(
            expected,
            ShowState::Normal,
            PlacementObservation {
                show_state: ShowState::Minimized,
                ..normal
            }
        ));
        let minimized = PlacementObservation {
            rect: rect(-32_000, -32_000, -31_900, -31_900),
            normal_rect: expected,
            show_state: ShowState::Minimized,
        };
        assert!(placement_applied(expected, ShowState::Minimized, minimized));
        let maximized = PlacementObservation {
            rect: rect(0, 0, 1_920, 1_080),
            normal_rect: expected,
            show_state: ShowState::Maximized,
        };
        assert!(placement_applied(expected, ShowState::Maximized, maximized));
        assert!(!placement_applied(
            expected,
            ShowState::Minimized,
            PlacementObservation {
                normal_rect: rect(100, 200, 509, 600),
                ..minimized
            }
        ));
    }
}
