//! Adaptive contrast: sample the screen under the overlay. Port of `keybard_host/backdrop.py`
//! on plain RGBA pixel buffers instead of Qt images.
//!
//! A couple of times a second the Host grabs the overlay's rectangle as it appears on
//! screen, overlay included, and sends a coarse brightness grid to the overlay page. The
//! page ignores the cells its keys cover and reads each key's background from the
//! uncovered cells around it, so the overlay never has to hide from capture and stays in
//! screenshots and recordings. Windows only for now (other platforms need a
//! screen-recording permission for the grab).
//!
//! How Qt is approximated (checked against PySide6 6.11's output):
//! * Gray: Qt 6 converts RGB to `Format_Grayscale8` through linear light: sRGB-decode each
//!   channel, take the Rec. 709 luminance (0.2126 R + 0.7152 G + 0.0722 B), sRGB-encode.
//!   This does the same in `f64` and rounds.
//! * `scaled(..., SmoothTransformation)` shrinking is an area average: each output pixel is
//!   the mean of the source pixels it covers, partly covered ones weighted by their
//!   coverage. This computes it in `f64` (Qt uses fixed point), separably, and truncates to
//!   8 bits once, as Qt does; a uniform image gives uniform cells.
//! * Growing (only the detail grid's blur, back to full size) is bilinear interpolation
//!   between pixel centers, clamped at the edges.
//! * `CompositionMode_Difference` on opaque pixels is the per-channel absolute difference.
//!
//! Against Qt 6.11 on eight test images (random noise, blocks, stripes and gradients, 17x9
//! to 400x200): brightness grids identical for whole-cell sizes and within 1 elsewhere;
//! detail grids within 1, most cells identical.

use base64::Engine;
use serde_json::{Value, json};

pub use crate::layout_math::Rect;

/// Grid cell size in window pixels: fine enough to see background in the gaps between keys.
pub const CELL: i32 = 4;

/// Whether adaptive contrast can sample on this platform (Python's `sys.platform` name).
pub fn supported(platform: &str) -> bool {
    platform == "win32"
}

fn srgb_to_linear(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f64) -> f64 {
    if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn linear_table() -> &'static [f64; 256] {
    static TABLE: std::sync::OnceLock<[f64; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|i| srgb_to_linear(i as f64 / 255.0)))
}

/// Perceived brightness (0-255) of each RGBA pixel, as Qt's conversion to Grayscale8.
fn grayscale(rgba: &[u8], width: usize, height: usize) -> Vec<f64> {
    let lin = linear_table();
    rgba.as_chunks::<4>()
        .0
        .iter()
        .take(width * height)
        .map(|p| {
            let y = 0.2126 * lin[p[0] as usize]
                + 0.7152 * lin[p[1] as usize]
                + 0.0722 * lin[p[2] as usize];
            (linear_to_srgb(y.clamp(0.0, 1.0)) * 255.0).round()
        })
        .collect()
}

/// For each output index along one axis, the source indexes and weights that make it.
fn axis_weights(src: usize, dst: usize) -> Vec<Vec<(usize, f64)>> {
    let scale = src as f64 / dst as f64;
    (0..dst)
        .map(|j| {
            if dst <= src {
                // Shrinking: the area average over [j * scale, (j + 1) * scale).
                let start = j as f64 * scale;
                let end = (j + 1) as f64 * scale;
                let mut taps = Vec::new();
                let mut i = start.floor() as usize;
                while (i as f64) < end && i < src {
                    let w = end.min(i as f64 + 1.0) - start.max(i as f64);
                    if w > 0.0 {
                        taps.push((i, w / scale));
                    }
                    i += 1;
                }
                taps
            } else {
                // Growing: bilinear between pixel centers, clamped at the edges.
                let pos = ((j as f64 + 0.5) * scale - 0.5).clamp(0.0, (src - 1) as f64);
                let i = pos.floor() as usize;
                let f = pos - i as f64;
                if f > 0.0 && i + 1 < src {
                    vec![(i, 1.0 - f), (i + 1, f)]
                } else {
                    vec![(i, 1.0)]
                }
            }
        })
        .collect()
}

/// Smooth-scales one channel of `width` x `height` values to `cols` x `rows`.
fn scale_channel(
    values: &[f64],
    width: usize,
    height: usize,
    cols: usize,
    rows: usize,
) -> Vec<f64> {
    let xs = axis_weights(width, cols);
    let ys = axis_weights(height, rows);
    let mut across = vec![0.0; cols * height];
    for y in 0..height {
        let row = &values[y * width..(y + 1) * width];
        for (c, taps) in xs.iter().enumerate() {
            across[y * cols + c] = taps.iter().map(|&(i, w)| row[i] * w).sum();
        }
    }
    let mut out = vec![0.0; cols * rows];
    for (r, taps) in ys.iter().enumerate() {
        for c in 0..cols {
            out[r * cols + c] = taps.iter().map(|&(i, w)| across[i * cols + c] * w).sum();
        }
    }
    out
}

/// To 8 bits, truncating as Qt's fixed-point scaler does (the epsilon absorbs float error).
fn to_bytes(values: &[f64]) -> Vec<u8> {
    values
        .iter()
        .map(|v| (v + 1e-9).floor().clamp(0.0, 255.0) as u8)
        .collect()
}

/// A cols x rows grid of perceived brightness (0-255) averaged over the image, row by row.
/// `rgba` holds `width * height` RGBA pixels (alpha ignored: the grab is opaque).
pub fn brightness_grid(rgba: &[u8], width: u32, height: u32, cols: u32, rows: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || cols == 0 || rows == 0 || rgba.len() < w * h * 4 {
        return vec![0; cols as usize * rows as usize];
    }
    to_bytes(&scale_channel(
        &grayscale(rgba, w, h),
        w,
        h,
        cols as usize,
        rows as usize,
    ))
}

/// Fine detail per cell: the mean difference of its pixels from the image blurred to the grid.
/// Text and icons score high even where a cell's average brightness matches its neighbors'.
pub fn detail_grid(rgba: &[u8], width: u32, height: u32, cols: u32, rows: u32) -> Vec<u8> {
    let (w, h) = (width as usize, height as usize);
    let (c, r) = (cols as usize, rows as usize);
    if w == 0 || h == 0 || c == 0 || r == 0 || rgba.len() < w * h * 4 {
        return vec![0; c * r];
    }
    let mut diff = vec![255u8; w * h * 4];
    for channel in 0..3 {
        let values: Vec<f64> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .take(w * h)
            .map(|p| p[channel] as f64)
            .collect();
        // Qt keeps 8-bit images between the two scalings.
        let small = to_bytes(&scale_channel(&values, w, h, c, r));
        let small: Vec<f64> = small.into_iter().map(f64::from).collect();
        let blurred = to_bytes(&scale_channel(&small, c, r, w, h));
        for (i, (&v, &b)) in values.iter().zip(&blurred).enumerate() {
            diff[i * 4 + channel] = (v as i32 - b as i32).unsigned_abs() as u8;
        }
    }
    brightness_grid(&diff, width, height, cols, rows)
}

/// Parts of the surface (window coordinates [x, y, w, h]) whose grabbed pixels aren't background:
/// off its screen (the grab is blank there) or under other Host windows such as the controls.
/// `surface`, `screen` and `exclude` are in the same (virtual desktop) coordinates.
pub fn unusable(surface: Rect, screen: Rect, exclude: &[Rect]) -> Vec<[i32; 4]> {
    let s = surface;
    let visible = s.intersected(&screen);
    if visible.is_empty() {
        return vec![[0, 0, s.width, s.height]];
    }
    let mut rects = Vec::new();
    let (left, top) = (visible.x - s.x, visible.y - s.y);
    let (right, bottom) = (left + visible.width, top + visible.height);
    if left > 0 {
        rects.push([0, 0, left, s.height]);
    }
    if right < s.width {
        rects.push([right, 0, s.width - right, s.height]);
    }
    if top > 0 {
        rects.push([left, 0, visible.width, top]);
    }
    if bottom < s.height {
        rects.push([left, bottom, visible.width, s.height - bottom]);
    }
    for other in exclude {
        let overlap = other.intersected(&s);
        if !overlap.is_empty() {
            rects.push([
                overlap.x - s.x,
                overlap.y - s.y,
                overlap.width,
                overlap.height,
            ]);
        }
    }
    rects
}

/// A captured RGBA image: pixels, width, height.
pub type Capture = (Vec<u8>, u32, u32);

/// The surface's rectangle as it appears on screen, as {cols, rows, lum, detail, mask} for the
/// overlay page, or None.
///
/// `screen` is the geometry of the surface's screen (None while displays change). `capture`
/// grabs a rectangle given in virtual desktop coordinates (x, y, w, h); Qt's `grabWindow(0, ...)`
/// takes coordinates relative to the screen, which is why the Python subtracts the screen's
/// origin and this does not.
pub fn sample(
    surface: Rect,
    screen: Option<Rect>,
    exclude: &[Rect],
    capture: impl FnOnce(i32, i32, i32, i32) -> Option<Capture>,
) -> Option<Value> {
    let screen = screen?;
    if surface.width < CELL || surface.height < CELL {
        return None;
    }
    let (rgba, width, height) = capture(surface.x, surface.y, surface.width, surface.height)?;
    if width == 0 || height == 0 {
        return None;
    }
    let cols = (surface.width / CELL).max(1) as u32;
    let rows = (surface.height / CELL).max(1) as u32;
    let encode = |grid: Vec<u8>| base64::engine::general_purpose::STANDARD.encode(grid);
    Some(json!({
        "cols": cols,
        "rows": rows,
        "lum": encode(brightness_grid(&rgba, width, height, cols, rows)),
        "detail": encode(detail_grid(&rgba, width, height, cols, rows)),
        "mask": unusable(surface, screen, exclude),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32, color: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut out = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = color(x, y);
                out.extend_from_slice(&[r, g, b, 255]);
            }
        }
        out
    }

    #[test]
    fn test_grid_separates_a_dark_and_a_light_window() {
        // The overlay draped across two windows: dark on the left, light on the right.
        let img = image(120, 36, |x, _| if x < 60 { [0x10; 3] } else { [0xf0; 3] });
        let grid = brightness_grid(&img, 120, 36, 20, 6);
        assert_eq!(grid.len(), 120);
        for row in 0..6 {
            let cells = &grid[row * 20..(row + 1) * 20];
            assert!(cells[..9].iter().all(|&v| v < 40));
            assert!(cells[11..].iter().all(|&v| v > 215));
        }
    }

    #[test]
    fn test_sample_encodes_the_grid_for_the_page() {
        let surface = Rect::new(10, 20, 60, 30);
        let mut asked = None;
        let grid = sample(
            surface,
            Some(Rect::new(0, 0, 1920, 1080)),
            &[],
            |x, y, w, h| {
                asked = Some((x, y, w, h));
                Some((image(60, 30, |_, _| [0x80; 3]), 60, 30))
            },
        )
        .unwrap();
        assert_eq!(asked, Some((10, 20, 60, 30)));
        assert_eq!(
            (grid["cols"].as_i64(), grid["rows"].as_i64()),
            (Some(60 / 4), Some(30 / 4))
        );
        let lum = base64::engine::general_purpose::STANDARD
            .decode(grid["lum"].as_str().unwrap())
            .unwrap();
        assert!(lum.iter().all(|&v| (v as i32 - 128).abs() < 3));
        assert_eq!(grid["mask"], json!([]));
    }

    #[test]
    fn test_exclusion_is_windows_only() {
        assert!(!supported("darwin"));
        assert!(supported("win32"));
    }

    // test_hardening.py

    #[test]
    fn test_detail_is_zero_on_a_flat_image_and_high_on_text_like_stripes() {
        let img = image(80, 40, |x, _| {
            if x >= 40 && x % 2 == 0 {
                [0xf0; 3]
            } else {
                [0x20; 3]
            }
        });
        let detail = detail_grid(&img, 80, 40, 20, 10);
        for r in 0..10 {
            assert!(
                detail[r * 20..r * 20 + 9].iter().all(|&v| v <= 2),
                "{:?}",
                &detail[r * 20..r * 20 + 20]
            );
            assert!(
                detail[r * 20 + 11..r * 20 + 20].iter().all(|&v| v >= 40),
                "{:?}",
                &detail[r * 20..r * 20 + 20]
            );
        }
    }

    #[test]
    fn test_parts_off_screen_or_under_the_controls_are_masked() {
        let surface = Rect::new(700, 500, 200, 100);
        let rects = unusable(
            surface,
            Rect::new(0, 0, 800, 560),
            &[Rect::new(820, 480, 80, 30)],
        );
        assert!(rects.contains(&[100, 0, 100, 100])); // right of the screen edge
        assert!(rects.contains(&[0, 60, 100, 40])); // below the screen bottom
        assert!(rects.contains(&[120, 0, 80, 10])); // under the controls
        assert_eq!(
            unusable(surface, Rect::new(0, 0, 400, 300), &[]),
            vec![[0, 0, 200, 100]]
        );
    }

    #[test]
    fn uniform_images_give_uniform_cells() {
        for &(w, h, c, r) in &[
            (60, 30, 15, 7),
            (61, 33, 15, 8),
            (7, 5, 1, 1),
            (100, 4, 25, 1),
        ] {
            let img = image(w, h, |_, _| [200, 100, 50]);
            let grid = brightness_grid(&img, w, h, c, r);
            assert!(grid.iter().all(|&v| v == grid[0]), "{w}x{h}: {grid:?}");
            assert_eq!(grid[0], 128); // Qt 6 gives 128 for this color
            assert!(detail_grid(&img, w, h, c, r).iter().all(|&v| v == 0));
        }
    }

    #[test]
    fn gray_matches_qt() {
        // Qt 6.11: QImage(Format_RGB32).convertToFormat(Format_Grayscale8) of these colors.
        let colors: [[u8; 3]; 10] = [
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [128, 128, 128],
            [200, 100, 50],
            [10, 200, 90],
            [255, 255, 0],
            [64, 0, 0],
            [0, 64, 0],
            [30, 30, 200],
        ];
        let qt = [127, 220, 76, 128, 128, 174, 247, 27, 54, 66];
        let img: Vec<u8> = colors
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect();
        let gray: Vec<u8> = grayscale(&img, 10, 1)
            .into_iter()
            .map(|v| v as u8)
            .collect();
        assert_eq!(gray, qt);
    }

    #[test]
    fn sample_needs_a_screen_and_a_cell() {
        let grab = |_, _, _, _| Some((vec![0; 64], 4, 4));
        assert!(sample(Rect::new(0, 0, 4, 4), None, &[], grab).is_none());
        assert!(
            sample(
                Rect::new(0, 0, 3, 40),
                Some(Rect::new(0, 0, 10, 10)),
                &[],
                grab
            )
            .is_none()
        );
        assert!(
            sample(
                Rect::new(0, 0, 4, 4),
                Some(Rect::new(0, 0, 10, 10)),
                &[],
                |_, _, _, _| None
            )
            .is_none()
        );
        let one = sample(
            Rect::new(0, 0, 4, 4),
            Some(Rect::new(0, 0, 10, 10)),
            &[],
            grab,
        )
        .unwrap();
        assert_eq!(
            (one["cols"].as_i64(), one["rows"].as_i64()),
            (Some(1), Some(1))
        );
    }
}
