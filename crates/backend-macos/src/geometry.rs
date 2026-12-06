//! Platform-neutral display geometry remapping for macOS snapshots.
//!
//! CoreGraphics and Accessibility both use the global display point space. Keep
//! this arithmetic separate from the framework bindings so it can be tested on
//! non-macOS hosts.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Frame {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

impl Frame {
    pub(crate) fn valid(self) -> bool {
        self.width > 0 && self.height > 0
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Display<'a> {
    pub(crate) name: &'a str,
    pub(crate) frame: Frame,
    pub(crate) primary: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RemapReason {
    DisplayChanged,
    DisplayMissing,
    SavedDisplayFrameMissing,
    ClampedIntoView,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct Remapped<'a> {
    pub(crate) at: [i32; 2],
    pub(crate) size: [i32; 2],
    pub(crate) display: &'a str,
    pub(crate) reasons: Vec<RemapReason>,
}

fn scaled_position(
    value: i32,
    from_start: i32,
    from_length: i32,
    to_start: i32,
    to_length: i32,
) -> i32 {
    let scaled = to_start as f64
        + (value.saturating_sub(from_start) as f64 * to_length as f64 / from_length as f64);
    scaled.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

fn scaled_length(value: i32, from_length: i32, to_length: i32) -> i32 {
    let scaled = value as f64 * to_length as f64 / from_length as f64;
    scaled.round().clamp(1.0, i32::MAX as f64) as i32
}

fn clamp_title_bar(at: [i32; 2], size: [i32; 2], frame: Frame) -> [i32; 2] {
    // Keep the top-left of a conventional title bar reachable. The window may
    // remain larger than its target display; shrinking an app is not safe here.
    let visible_width = size[0].clamp(1, 64).min(frame.width);
    let visible_height = size[1].clamp(1, 24).min(frame.height);
    let max_x = frame
        .x
        .saturating_add(frame.width)
        .saturating_sub(visible_width)
        .max(frame.x);
    let max_y = frame
        .y
        .saturating_add(frame.height)
        .saturating_sub(visible_height)
        .max(frame.y);
    [at[0].clamp(frame.x, max_x), at[1].clamp(frame.y, max_y)]
}

/// Map saved geometry into a current visible display.
///
/// New snapshots include `saved_frame`, letting us preserve a window's relative
/// location and size when its display moves or changes logical resolution. Old
/// snapshots lack that metadata, so the safe fallback is a primary-display
/// clamp rather than guessing a scale.
pub(crate) fn remap<'a>(
    saved_monitor: &str,
    saved_frame: Option<Frame>,
    at: [i32; 2],
    size: [i32; 2],
    displays: &[Display<'a>],
) -> Option<Remapped<'a>> {
    if size.into_iter().any(|side| side <= 0) {
        return None;
    }
    let named = displays
        .iter()
        .find(|display| display.name == saved_monitor && display.frame.valid());
    let display = named
        .or_else(|| {
            displays
                .iter()
                .find(|display| display.primary && display.frame.valid())
        })
        .or_else(|| displays.iter().find(|display| display.frame.valid()))?;

    let mut reasons = Vec::new();
    if named.is_none() {
        reasons.push(RemapReason::DisplayMissing);
    }

    let (scaled_at, scaled_size) = if let Some(from) = saved_frame.filter(|frame| frame.valid()) {
        if named.is_some() && from != display.frame {
            reasons.push(RemapReason::DisplayChanged);
        }
        (
            [
                scaled_position(
                    at[0],
                    from.x,
                    from.width,
                    display.frame.x,
                    display.frame.width,
                ),
                scaled_position(
                    at[1],
                    from.y,
                    from.height,
                    display.frame.y,
                    display.frame.height,
                ),
            ],
            [
                scaled_length(size[0], from.width, display.frame.width),
                scaled_length(size[1], from.height, display.frame.height),
            ],
        )
    } else {
        reasons.push(RemapReason::SavedDisplayFrameMissing);
        (at, size)
    };
    let clamped_at = clamp_title_bar(scaled_at, scaled_size, display.frame);
    if clamped_at != scaled_at {
        reasons.push(RemapReason::ClampedIntoView);
    }

    Some(Remapped {
        at: clamped_at,
        size: scaled_size,
        display: display.name,
        reasons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAVED: Frame = Frame {
        x: 0,
        y: 0,
        width: 1000,
        height: 800,
    };

    #[test]
    fn preserves_geometry_when_the_display_is_unchanged() {
        let result = remap(
            "CGDisplay-1",
            Some(SAVED),
            [100, 80],
            [400, 200],
            &[Display {
                name: "CGDisplay-1",
                frame: SAVED,
                primary: true,
            }],
        )
        .unwrap();
        assert_eq!(result.at, [100, 80]);
        assert_eq!(result.size, [400, 200]);
        assert!(result.reasons.is_empty());
    }

    #[test]
    fn proportionally_remaps_a_moved_or_resized_display() {
        let current = Frame {
            x: 200,
            y: 100,
            width: 2000,
            height: 1600,
        };
        let result = remap(
            "CGDisplay-1",
            Some(SAVED),
            [100, 80],
            [400, 200],
            &[Display {
                name: "CGDisplay-1",
                frame: current,
                primary: true,
            }],
        )
        .unwrap();
        assert_eq!(result.at, [400, 260]);
        assert_eq!(result.size, [800, 400]);
        assert_eq!(result.reasons, [RemapReason::DisplayChanged]);
    }

    #[test]
    fn falls_back_to_primary_when_the_saved_display_is_gone() {
        let main = Frame {
            x: 0,
            y: 0,
            width: 1200,
            height: 900,
        };
        let result = remap(
            "CGDisplay-gone",
            Some(Frame {
                x: -1000,
                y: 0,
                width: 1000,
                height: 800,
            }),
            [-500, 80],
            [400, 200],
            &[
                Display {
                    name: "CGDisplay-other",
                    frame: Frame {
                        x: 1200,
                        y: 0,
                        width: 1000,
                        height: 800,
                    },
                    primary: false,
                },
                Display {
                    name: "CGDisplay-main",
                    frame: main,
                    primary: true,
                },
            ],
        )
        .unwrap();
        assert_eq!(result.display, "CGDisplay-main");
        assert_eq!(result.at, [600, 90]);
        assert_eq!(result.size, [480, 225]);
        assert_eq!(result.reasons, [RemapReason::DisplayMissing]);
    }

    #[test]
    fn legacy_snapshots_clamp_a_missing_display_into_view() {
        let result = remap(
            "CGDisplay-gone",
            None,
            [-500, 900],
            [500, 400],
            &[Display {
                name: "CGDisplay-main",
                frame: Frame {
                    x: 0,
                    y: 0,
                    width: 1000,
                    height: 700,
                },
                primary: true,
            }],
        )
        .unwrap();
        assert_eq!(result.at, [0, 676]);
        assert_eq!(
            result.reasons,
            [
                RemapReason::DisplayMissing,
                RemapReason::SavedDisplayFrameMissing,
                RemapReason::ClampedIntoView,
            ]
        );
    }

    #[test]
    fn rejects_invalid_geometry_or_no_visible_display() {
        assert!(remap("", Some(SAVED), [0, 0], [0, 10], &[]).is_none());
        assert!(remap("", Some(SAVED), [0, 0], [10, 10], &[]).is_none());
    }
}
