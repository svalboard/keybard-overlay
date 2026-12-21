//! The window geometry in `keybard_host/__main__.py`'s Qt classes, as functions on plain
//! rectangles: the resize handle's scale, where the overlay controls go, where the hidden
//! overlay follows collapsed controls, the overlay's size and its "Place at bottom" spot, and
//! where the colors panel opens.
//!
//! `Rect` follows `QRect`: `x`, `y`, `width`, `height`, with Qt's inclusive edges
//! `right() == x + width - 1` and `bottom() == y + height - 1` (the last pixel inside, not
//! one past it). The Python mixes both forms (`x + width` for the outer edge, `right()` for
//! the last pixel), so each function below says which it uses, exactly as the Python does.
//! All coordinates are logical (device-independent) pixels on the virtual desktop.

use serde_json::Value;

/// A rectangle with Qt's conventions (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// A point or a position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// A size.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }
    pub fn left(&self) -> i32 {
        self.x
    }
    pub fn top(&self) -> i32 {
        self.y
    }
    /// QRect::right(): the last column inside, `x + width - 1`.
    pub fn right(&self) -> i32 {
        self.x + self.width - 1
    }
    /// QRect::bottom(): the last row inside, `y + height - 1`.
    pub fn bottom(&self) -> i32 {
        self.y + self.height - 1
    }
    pub fn pos(&self) -> Point {
        Point {
            x: self.x,
            y: self.y,
        }
    }
    pub fn size(&self) -> Size {
        Size {
            width: self.width,
            height: self.height,
        }
    }
    /// QRect::isEmpty(): no pixels inside.
    pub fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }
    /// QRect::intersected(): the overlap, or an empty rectangle.
    pub fn intersected(&self, other: &Rect) -> Rect {
        if self.is_empty() || other.is_empty() {
            return Rect::default();
        }
        let left = self.x.max(other.x);
        let top = self.y.max(other.y);
        let right = (self.x + self.width).min(other.x + other.width); // exclusive
        let bottom = (self.y + self.height).min(other.y + other.height);
        if right <= left || bottom <= top {
            return Rect::default();
        }
        Rect::new(left, top, right - left, bottom - top)
    }
}

// --- ResizeHandle.scale_at ---

pub const SCALE_MIN: i32 = 50;
pub const SCALE_MAX: i32 = 150;

/// What the resize handle notes when a drag starts: the pointer, the scale and the overlay's size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResizeStart {
    pub origin: Point,
    pub scale: i32,
    pub width: i32,
    pub height: i32,
}

/// Drag up and right to grow the overlay, down and left to shrink it; the bottom-left corner stays put.
/// The scale for the pointer at `point` during a drag that began at `start`.
pub fn scale_at(start: ResizeStart, point: Point) -> i32 {
    let dx = (point.x - start.origin.x) as f64;
    let dy = (point.y - start.origin.y) as f64;
    // Follow whichever direction the pointer moved further, relative to the overlay's size.
    let across = (start.width as f64 + dx) / start.width as f64;
    let up = (start.height as f64 - dy) / start.height as f64;
    // Python's max(..., key=abs(f - 1)) keeps the first on a tie.
    let grow = if (up - 1.0).abs() > (across - 1.0).abs() {
        up
    } else {
        across
    };
    let scale = (start.scale as f64 * grow).round_ties_even();
    scale.clamp(SCALE_MIN as f64, SCALE_MAX as f64) as i32
}

// --- OverlayControls ---

/// The controls window: six 24 px buttons, 4 px apart (move, resize, reload, collapse, menu,
/// close). The Python app has five; closing the overlay from the overlay itself is new here.
pub const CONTROLS_SIZE: Size = Size {
    width: 164,
    height: 24,
};
/// The gap between the controls and the overlay's top edge.
pub const CONTROLS_GAP: i32 = 4;

/// OverlayControls.anchor: where the controls belong, above the overlay's top-right corner
/// (their right edge on the overlay's, `CONTROLS_GAP` px above its top), kept on the
/// available area of the overlay's screen. With no screen (displays mid-change) they stay
/// put at `current` until one is back.
pub fn controls_anchor(surface: Rect, controls: Size, area: Option<Rect>, current: Point) -> Point {
    let Some(area) = area else { return current };
    Point {
        x: area.left().max(
            (surface.x + surface.width - controls.width).min(area.right() - controls.width + 1),
        ),
        y: area.top().max(
            (surface.y - controls.height - CONTROLS_GAP).min(area.bottom() - controls.height + 1),
        ),
    }
}

/// OverlayControls.moveEvent while collapsed: the controls are what moves, and the hidden
/// overlay is kept under them where `controls_anchor` would put the controls for it, so
/// expanding shows it right there.
pub fn collapsed_surface_pos(controls: Rect, surface: Size) -> Point {
    Point {
        x: controls.x + controls.width - surface.width,
        y: controls.y + controls.height + CONTROLS_GAP,
    }
}

/// OverlayControls.keep_anchored: whether the controls must be put back over the overlay.
/// Windows moves each window on its own when displays change (a monitor waking or
/// reconnecting), so the small controls window could land elsewhere while the overlay stayed
/// put. Collapsed, the controls lead instead and are never pulled back.
pub fn needs_reanchor(collapsed: bool, current: Point, anchor: Point) -> bool {
    !collapsed && current != anchor
}

// --- Host.size_surface and Host.place ---

/// Host.size_surface: the overlay's geometry for the scale (percent), hands ("Both", "Left"
/// or "Right"), the shown board's key layout (`board["keylayout"]`, or None) and the screen's
/// available area, keeping its bottom edge (`current.bottom()`) put and on screen. The x
/// position is unchanged.
pub fn size_surface(
    scale: f64,
    hands: &str,
    keylayout: Option<&Value>,
    area: Rect,
    current: Rect,
) -> Rect {
    let bottom = current.bottom();
    let mut width = ((1050.0 * scale / 100.0) as i64).min(area.width as i64 - 32);
    let num = |k: &Value, name: &str| k.get(name).and_then(Value::as_f64).unwrap_or(0.0);
    let mut keys: Vec<&Value> = match keylayout {
        Some(Value::Object(map)) => map.values().collect(),
        _ => Vec::new(),
    };
    if hands != "Both" {
        keys.retain(|k| (num(k, "row") < 5.0) == (hands == "Left"));
    }
    let ratio = if keys.is_empty() {
        0.3
    } else {
        let fold = |f: &dyn Fn(&Value) -> f64, max: bool| {
            keys.iter()
                .map(|k| f(k))
                .fold(if max { f64::MIN } else { f64::MAX }, |a, b| {
                    if max { a.max(b) } else { a.min(b) }
                })
        };
        let tall = fold(&|k| num(k, "y") + num(k, "h"), true) - fold(&|k| num(k, "y"), false) + 0.2;
        let wide = fold(&|k| num(k, "x") + num(k, "w"), true) - fold(&|k| num(k, "x"), false) + 0.2;
        tall / wide
    };
    let mut height = (width as f64 * ratio) as i64;
    if height > area.height as i64 - 40 {
        height = area.height as i64 - 40;
        width = (height as f64 / ratio) as i64;
    }
    let width = width.max(100) as i32;
    let height = height.max(80) as i32;
    let y = area.top().max(bottom.min(area.bottom()) - height + 1);
    Rect::new(current.x, y, width, height)
}

/// Host.place: centered on the available area, its bottom row 25 px above the area's bottom
/// row (`area.bottom() - height - 25` as the top). Call with the size from `size_surface`.
pub fn place(area: Rect, surface: Size) -> Point {
    Point {
        x: area.x + (area.width - surface.width).div_euclid(2),
        y: area.bottom() - surface.height - 25,
    }
}

// --- Host.open_colors ---

/// Host.open_colors: the colors panel beside the overlay's controls: right-aligned with the
/// controls' last column, kept within the available area horizontally, 8 px above the
/// controls, or 8 px below them when that would leave the area's top.
pub fn colors_panel_pos(controls: Rect, panel: Size, area: Rect) -> Point {
    let x = area
        .left()
        .max(controls.right() - panel.width)
        .min(area.right() - panel.width);
    let mut y = controls.top() - panel.height - 8;
    if y < area.top() {
        y = controls.bottom() + 8;
    }
    Point { x, y }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const AREA: Rect = Rect::new(0, 0, 1920, 1040);

    #[test]
    fn qt_edges_are_inclusive() {
        let r = Rect::new(10, 20, 100, 50);
        assert_eq!((r.right(), r.bottom()), (109, 69));
        assert_eq!(
            Rect::new(0, 0, 10, 10).intersected(&Rect::new(10, 0, 5, 5)),
            Rect::default()
        );
        assert_eq!(
            Rect::new(0, 0, 10, 10).intersected(&Rect::new(5, 5, 10, 10)),
            Rect::new(5, 5, 5, 5)
        );
        assert!(Rect::new(0, 0, 0, 10).is_empty());
    }

    // test_overlay_controls.py

    #[test]
    fn test_resize_handle_scales_from_the_drag_and_saves_on_release() {
        let start = ResizeStart {
            origin: Point { x: 500, y: 500 },
            scale: 100,
            width: 1000,
            height: 300,
        };
        // 200 px right on a 1000 px overlay: 20% bigger.
        assert_eq!(scale_at(start, Point { x: 700, y: 500 }), 120);
        // Up grows it too: 150 px on a 300 px overlay, capped at the largest size.
        assert_eq!(scale_at(start, Point { x: 500, y: 350 }), 150);
        // Down and left shrinks it, no smaller than the smallest size.
        assert_eq!(scale_at(start, Point { x: 0, y: 500 }), 50);
    }

    #[test]
    fn scale_follows_the_larger_move_and_rounds_like_python() {
        let start = ResizeStart {
            origin: Point { x: 0, y: 0 },
            scale: 100,
            width: 1000,
            height: 300,
        };
        assert_eq!(scale_at(start, Point { x: 100, y: 60 }), 80); // 60 down on 300 beats 100 right on 1000
        let even = ResizeStart {
            origin: Point { x: 0, y: 0 },
            scale: 80,
            width: 64,
            height: 64,
        };
        assert_eq!(scale_at(even, Point { x: 2, y: 0 }), 82); // 82.5 rounds to even, as Python's round
        assert_eq!(scale_at(even, Point { x: 6, y: 0 }), 88); // 87.5 rounds to even
        assert_eq!(scale_at(even, Point { x: 2, y: 2 }), 82); // a tie between the two: across wins
        assert_eq!(scale_at(start, Point { x: 0, y: 0 }), 100);
    }

    #[test]
    fn test_controls_moved_away_by_the_system_return_over_the_overlay() {
        let surface = Rect::new(200, 300, 400, 200);
        let home = controls_anchor(surface, CONTROLS_SIZE, Some(AREA), Point { x: 20, y: 20 });
        assert_eq!(
            home,
            Point {
                x: 200 + 400 - CONTROLS_SIZE.width,
                y: 300 - 24 - 4
            }
        );
        assert!(needs_reanchor(false, Point { x: 20, y: 20 }, home));
        assert!(!needs_reanchor(false, home, home)); // in place: nothing to do
    }

    #[test]
    fn test_collapsed_controls_are_not_pulled_back() {
        let surface = Rect::new(200, 300, 400, 200);
        let home = controls_anchor(surface, CONTROLS_SIZE, Some(AREA), Point::default());
        assert!(!needs_reanchor(true, Point { x: 50, y: 60 }, home));
    }

    #[test]
    fn test_collapsed_overlay_still_moves_with_its_handle() {
        // Collapsed, the grip drags the visible controls; the hidden overlay follows them, and
        // expanding shows it under the controls where they were dropped, with no jump.
        let surface = Size {
            width: 400,
            height: 200,
        };
        let before = controls_anchor(
            Rect::new(200, 300, 400, 200),
            CONTROLS_SIZE,
            Some(AREA),
            Point::default(),
        );
        let dropped = Rect::new(
            before.x + 20,
            before.y + 10,
            CONTROLS_SIZE.width,
            CONTROLS_SIZE.height,
        );
        let hidden = collapsed_surface_pos(dropped, surface);
        let surface_rect = Rect::new(hidden.x, hidden.y, surface.width, surface.height);
        // Expanded again: the controls' anchor is where they were dropped.
        assert_eq!(
            controls_anchor(surface_rect, CONTROLS_SIZE, Some(AREA), dropped.pos()),
            dropped.pos()
        );
        assert_eq!(
            surface_rect.x + surface_rect.width,
            dropped.x + dropped.width
        );
        assert_eq!(surface_rect.y, dropped.y + dropped.height + 4);
    }

    #[test]
    fn test_controls_stay_on_screen_when_the_overlay_is_stranded_below_it() {
        // A display change can leave the overlay below every screen: its controls stay reachable.
        let surface = Rect::new(200, AREA.bottom() + 500, 400, 200);
        let at = controls_anchor(surface, CONTROLS_SIZE, Some(AREA), Point::default());
        let controls = Rect::new(at.x, at.y, CONTROLS_SIZE.width, CONTROLS_SIZE.height);
        assert!(controls.bottom() <= AREA.bottom());
        assert_eq!(controls.bottom(), AREA.bottom());
    }

    #[test]
    fn anchor_keeps_the_controls_on_the_area_and_waits_without_a_screen() {
        let area = Rect::new(100, 50, 800, 600);
        // Off the left and top: pinned to the area's left and top.
        assert_eq!(
            controls_anchor(
                Rect::new(-500, -300, 400, 200),
                CONTROLS_SIZE,
                Some(area),
                Point::default()
            ),
            Point { x: 100, y: 50 }
        );
        // Off the right: the controls' last column on the area's last column.
        let at = controls_anchor(
            Rect::new(800, 300, 400, 200),
            CONTROLS_SIZE,
            Some(area),
            Point::default(),
        );
        assert_eq!(at.x + CONTROLS_SIZE.width - 1, area.right());
        let current = Point { x: 7, y: 9 };
        assert_eq!(
            controls_anchor(Rect::new(0, 0, 10, 10), CONTROLS_SIZE, None, current),
            current
        );
    }

    fn keylayout() -> Value {
        // Two hands of 5 rows x 6 columns: rows 0-4 left, 5-9 right, side by side.
        let mut map = serde_json::Map::new();
        for i in 0..60 {
            let row = i / 6;
            let x = (i % 6) as f64 + if row >= 5 { 8.0 } else { 0.0 };
            map.insert(
                i.to_string(),
                json!({"row": row, "col": i % 6, "x": x, "y": (row % 5) as f64, "w": 1, "h": 1}),
            );
        }
        Value::Object(map)
    }

    // test_hardening.py: test_size_changes_keep_the_bottom_edge_on_screen

    #[test]
    fn test_size_changes_keep_the_bottom_edge_on_screen() {
        let area = Rect::new(0, 0, 1920, 1040);
        let first = size_surface(60.0, "Both", None, area, Rect::new(0, 0, 640, 480));
        let moved = Rect::new(
            area.x + 10,
            area.bottom() - first.height - 30,
            first.width,
            first.height,
        );
        let bottom = moved.bottom();
        let bigger = size_surface(100.0, "Both", None, area, moved);
        assert_eq!(bigger.bottom(), bottom);
        let below = Rect::new(
            bigger.x,
            area.bottom() - bigger.height + 50,
            bigger.width,
            bigger.height,
        ); // partly below the screen
        let again = size_surface(100.0, "Both", None, area, below);
        assert!(again.bottom() <= area.bottom());
        assert_eq!(again.x, below.x);
    }

    #[test]
    fn size_follows_scale_hands_and_layout() {
        let area = Rect::new(0, 0, 1920, 1040);
        let current = Rect::new(50, 500, 300, 100);
        // No layout: 1050 px at 100%, ratio .3.
        assert_eq!(
            size_surface(100.0, "Both", None, area, current).size(),
            Size {
                width: 1050,
                height: 315
            }
        );
        // Both hands: 14.2 wide, 5.2 tall.
        let layout = keylayout();
        let both = size_surface(100.0, "Both", Some(&layout), area, current);
        assert_eq!(
            both.size(),
            Size {
                width: 1050,
                height: (1050.0 * ((5.0 + 0.2) / (14.0 + 0.2))) as i32
            }
        );
        // One hand: 6.2 wide.
        let left = size_surface(100.0, "Left", Some(&layout), area, current);
        assert_eq!(
            left.size(),
            Size {
                width: 1050,
                height: (1050.0 * ((5.0 + 0.2) / (6.0 + 0.2))) as i32
            }
        );
        let right = size_surface(100.0, "Right", Some(&layout), area, current);
        assert_eq!(right.size(), left.size());
        // The bottom row stays at 599 while it fits.
        assert_eq!(both.bottom(), 599);
        // Too tall for the area: height capped at area height - 40, width from the ratio.
        let small = Rect::new(0, 0, 1280, 600);
        let capped = size_surface(150.0, "Left", Some(&layout), small, current);
        assert_eq!(capped.height, 560);
        assert_eq!(capped.width, (560.0 / ((5.0 + 0.2) / (6.0 + 0.2))) as i32);
        assert_eq!(capped.bottom(), 599); // the bottom row kept
        let low = Rect::new(0, 0, 300, 100);
        assert_eq!(
            size_surface(150.0, "Left", Some(&layout), small, low).top(),
            0
        ); // kept on the area
        // Never smaller than 100 x 80; width capped at area width - 32.
        assert_eq!(
            size_surface(1.0, "Both", None, area, current).size(),
            Size {
                width: 100,
                height: 80
            }
        );
        assert_eq!(
            size_surface(150.0, "Both", None, Rect::new(0, 0, 800, 600), current).width,
            768
        );
    }

    #[test]
    fn place_centers_25_px_above_the_bottom() {
        let area = Rect::new(-1920, 0, 1920, 1040);
        let at = place(
            area,
            Size {
                width: 1051,
                height: 300,
            },
        );
        assert_eq!(
            at,
            Point {
                x: -1920 + 434,
                y: 1039 - 300 - 25
            }
        );
        // Wider than the area: Python's floor division.
        assert_eq!(
            place(
                Rect::new(0, 0, 100, 100),
                Size {
                    width: 103,
                    height: 10
                }
            )
            .x,
            -2
        );
    }

    #[test]
    fn colors_panel_opens_above_the_controls_or_below_near_the_top() {
        let area = Rect::new(0, 0, 1920, 1040);
        let panel = Size {
            width: 300,
            height: 400,
        };
        let controls = Rect::new(1000, 600, 108, 24);
        assert_eq!(
            colors_panel_pos(controls, panel, area),
            Point {
                x: 1107 - 300,
                y: 600 - 400 - 8
            }
        );
        let near_top = Rect::new(1000, 100, 108, 24);
        assert_eq!(colors_panel_pos(near_top, panel, area).y, 123 + 8);
        let near_left = Rect::new(0, 600, 108, 24);
        assert_eq!(colors_panel_pos(near_left, panel, area).x, 0);
        let near_right = Rect::new(1900, 600, 108, 24);
        assert_eq!(colors_panel_pos(near_right, panel, area).x, 1919 - 300);
    }
}
