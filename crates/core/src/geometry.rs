//! Svalboard key positions in key units, as Keybard's editor draws them.
//!
//! The overlay must match Keybard's layout, so this follows Keybard exactly:
//! - a board whose definition has fragment KLE is composed like Keybard's
//!   FragmentComposerService (fragment KLE + placement, then the thumb clusters
//!   centered under the index clusters);
//! - anything else (the demo, layout files, older definitions) uses Keybard's
//!   bundled default layout, which is that composition with five-key fingers.
//!
//! tests/keybard_layout.rs checks both against layouts Keybard itself produced
//! (tests/fixtures/keybard-layouts.json, written by Keybard's
//! tests/trainer/host-overlay-layout.test.ts), so the two can't drift apart.
//!
//! Port of `keybard_host/device/geometry.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use serde_json::{Value, json};

/// One key: matrix position, rectangle in key units, cluster and direction names.
#[derive(Clone, Debug, PartialEq)]
pub struct Key {
    pub row: u8,
    pub col: u8,
    pub x: f64,
    pub y: f64,
    pub cluster: &'static str,
    pub direction: String,
    pub w: f64,
    pub h: f64,
}

impl Key {
    pub fn hand(&self) -> &'static str {
        if self.row < 5 { "Left" } else { "Right" }
    }
}

/// The cluster each matrix row belongs to.
pub fn cluster(row: u8) -> &'static str {
    match row {
        0 | 5 => "Thumb",
        1 | 6 => "Index",
        2 | 7 => "Middle",
        3 | 8 => "Ring",
        _ => "Pinky",
    }
}

/// Finger columns: south, east, center, north, west, then the second south.
pub const DIRECTIONS: [&str; 6] = ["south", "east", "center", "north", "west", "second south"];

fn direction(row: u8, col: u8) -> String {
    if row == 0 || row == 5 {
        format!("{}", col + 1)
    } else {
        DIRECTIONS[col as usize].to_string()
    }
}

/// N, W, C, E, S -> matrix columns.
pub const FINGER_ORDER: [u8; 5] = [3, 4, 2, 1, 0];
/// T1..T6 -> matrix columns.
pub const THUMB_LEFT_ORDER: [u8; 6] = [3, 5, 1, 4, 2, 0];
pub const THUMB_RIGHT_ORDER: [u8; 6] = [1, 5, 3, 0, 2, 4];

/// One keyed fragment instance: its KLE, its placement and its matrix map.
pub type Fragment = (Value, Value, Vec<(u8, u8)>);

/// Keybard's bundled default layout (src/default-layouts/sval-default.svil): five-key
/// finger clusters and the two thumb clusters, as the firmware definition places them.
pub fn default_fragments() -> Vec<Fragment> {
    let finger_5 = json!([[{"x": 1}, "N"], ["W", "C", "E"], [{"x": 1}, "S"]]);
    let thumb_left = json!([[{"w": 1.5}, "T1", "T2", {"w": 1.5}, "T3"],
                            [{"x": -0.5, "w": 2}, "T4", "T5", {"w": 1.5}, "T6"]]);
    let thumb_right = json!([[{"w": 1.5}, "T1", "T2", {"w": 1.5}, "T3"],
                             [{"w": 1.5}, "T4", "T5", {"w": 2}, "T6"]]);
    let fingers: [(u8, f64, f64); 8] = [
        (4, 0.0, 1.5),
        (3, 2.5, 0.0),
        (2, 6.0, 0.0),
        (1, 8.5, 1.5),
        (6, 13.5, 1.5),
        (7, 16.0, 0.0),
        (8, 19.5, 0.0),
        (9, 22.0, 1.5),
    ];
    let mut out: Vec<Fragment> = fingers
        .iter()
        .map(|&(row, x, y)| {
            let x = if x.fract() == 0.0 {
                json!(x as i64)
            } else {
                json!(x)
            };
            let y = if y.fract() == 0.0 {
                json!(y as i64)
            } else {
                json!(y)
            };
            (
                finger_5.clone(),
                json!({"x": x, "y": y}),
                FINGER_ORDER.iter().map(|&c| (row, c)).collect(),
            )
        })
        .collect();
    out.push((
        thumb_left,
        json!({"x": 8, "y": 7}),
        THUMB_LEFT_ORDER.iter().map(|&c| (0, c)).collect(),
    ));
    out.push((
        thumb_right,
        json!({"x": 13, "y": 7}),
        THUMB_RIGHT_ORDER.iter().map(|&c| (5, c)).collect(),
    ));
    out
}

/// Keybard's bundled default layout.
pub fn keys() -> Vec<Key> {
    compose(&default_fragments()).expect("the bundled default layout composes")
}

/// The default layout, computed once.
pub static KEYS: LazyLock<Vec<Key>> = LazyLock::new(keys);

/// The default layout, for fragment definitions without KLE: second souths below
/// the souths and, when there are any, the thumbs one row lower (as composing does).
pub fn keys_for_positions(positions: &BTreeSet<(u8, u8)>) -> Result<Vec<Key>, String> {
    let extra_fingers = positions
        .iter()
        .any(|&(row, col)| row != 0 && row != 5 && col == 5);
    let mut available: BTreeMap<(u8, u8), Key> =
        KEYS.iter().map(|k| ((k.row, k.col), k.clone())).collect();
    for row in 0..10u8 {
        if row != 0 && row != 5 {
            let south = available[&(row, 0)].clone();
            available.insert(
                (row, 5),
                Key {
                    col: 5,
                    y: south.y + 1.0,
                    direction: "second south".to_string(),
                    ..south
                },
            );
        }
    }
    let mut selected = Vec::new();
    for position in positions {
        let Some(key) = available.get(position) else {
            // Python raises KeyError here; positions are validated to 10 x 6 before this.
            return Err("Invalid fragment matrix position".to_string());
        };
        let mut key = key.clone();
        if extra_fingers && (key.row == 0 || key.row == 5) {
            key.y += 1.0;
        }
        selected.push(key);
    }
    if selected.is_empty() {
        return Err("Board definition has no populated key positions".to_string());
    }
    Ok(selected)
}

/// Python truthiness of a JSON value.
pub(crate) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python's `value == n` for a JSON value and an integer (`True == 1`, `40.0 == 40`).
pub(crate) fn json_eq_int(value: Option<&Value>, n: i64) -> bool {
    match value {
        Some(Value::Number(num)) => {
            if let Some(i) = num.as_i64() {
                i == n
            } else if num.as_u64().is_some() {
                false // beyond i64, never equal to a small integer
            } else {
                num.as_f64() == Some(n as f64)
            }
        }
        Some(Value::Bool(b)) => i64::from(*b) == n,
        _ => false,
    }
}

/// A JSON number that is an integer in Python (`type(v) is int`).
pub(crate) fn json_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) if n.is_i64() || n.is_u64() => n.as_i64().or(Some(i64::MAX)),
        _ => None,
    }
}

fn number(value: &Value) -> Result<f64, String> {
    match value {
        Value::Number(n) => n
            .as_f64()
            .ok_or_else(|| "Unsupported fragment KLE value".to_string()),
        _ => Err("Unsupported fragment KLE value".to_string()),
    }
}

/// Key rectangles (x, y, w, h) of a KLE layout, in order, as Keybard's KleService
/// deserializes them. Only position and size are read; rotation is not supported.
pub fn kle_keys(kle: &Value) -> Result<Vec<(f64, f64, f64, f64)>, String> {
    let Value::Array(rows) = kle else {
        return Err("Fragment KLE must be a list".to_string());
    };
    let mut out = Vec::new();
    let mut y = 0.0;
    for row in rows {
        let Value::Array(items) = row else {
            continue; // metadata
        };
        let (mut x, mut w, mut h) = (0.0, 1.0, 1.0);
        for item in items {
            match item {
                Value::String(_) => {
                    out.push((x, y, w, h));
                    x += w;
                    w = 1.0;
                    h = 1.0;
                }
                Value::Object(map) => {
                    if ["r", "rx", "ry"]
                        .iter()
                        .any(|k| map.get(*k).is_some_and(truthy))
                    {
                        return Err("Rotated fragment KLE is not supported".to_string());
                    }
                    let set = |k: &str| map.get(k).filter(|v| truthy(v));
                    if let Some(v) = set("x") {
                        x += number(v)?;
                    }
                    if let Some(v) = set("y") {
                        y += number(v)?;
                    }
                    if let Some(v) = set("w") {
                        w = number(v)?;
                    }
                    if let Some(v) = set("h") {
                        h = number(v)?;
                    }
                }
                _ => return Err("Invalid fragment KLE item".to_string()),
            }
        }
        y += 1.0;
    }
    Ok(out)
}

/// Keybard's composed layout for the chosen fragments.
///
/// `selected`: (kle, placement, matrix_map) per keyed instance. Returns Keys; the
/// thumb clusters (rows 0 and 5) get Keybard's placement corrections.
pub fn compose(selected: &[Fragment]) -> Result<Vec<Key>, String> {
    let mut raw: BTreeMap<(u8, u8), [f64; 4]> = BTreeMap::new();
    for (kle, placement, matrix_map) in selected {
        let Value::Object(placement) = placement else {
            return Err("Missing fragment placement".to_string());
        };
        let px = placement.get("x").map_or(Ok(0.0), number)?;
        let py = placement.get("y").map_or(Ok(0.0), number)?;
        for ((x, y, w, h), &(row, col)) in kle_keys(kle)?.into_iter().zip(matrix_map.iter()) {
            raw.insert((row, col), [x + px, y + py, w, h]);
        }
    }
    let mut by_row: BTreeMap<u8, Vec<[f64; 4]>> = BTreeMap::new();
    for (&(row, _), k) in &raw {
        by_row.entry(row).or_default().push(*k);
    }
    let edge = |row: u8, f: &dyn Fn(&[f64; 4]) -> f64, max: bool, empty: f64| -> f64 {
        let values: Vec<f64> = by_row
            .get(&row)
            .map(|ks| ks.iter().map(f).collect())
            .unwrap_or_default();
        if values.is_empty() {
            empty
        } else if max {
            values.into_iter().fold(f64::NEG_INFINITY, py_max)
        } else {
            values.into_iter().fold(f64::INFINITY, py_min)
        }
    };
    let right = |k: &[f64; 4]| k[0] + k[2];
    let left = |k: &[f64; 4]| k[0];
    let bottom = |k: &[f64; 4]| k[1] + k[3];
    let top = |k: &[f64; 4]| k[1];

    // FragmentComposerService.computeThumbCorrections, step for step.
    let left_index_right = py_max(0.0, edge(1, &right, true, 0.0));
    let right_index_left = edge(6, &left, false, f64::INFINITY);
    let midline = (left_index_right + right_index_left) / 2.0;
    let left_thumb_right = py_max(0.0, edge(0, &right, true, 0.0));
    let right_thumb_left = edge(5, &left, false, f64::INFINITY);
    let gap_x = 0.4;
    let shift_0 = midline - gap_x / 2.0 - left_thumb_right;
    let shift_5 = midline + gap_x / 2.0 - right_thumb_left;
    let index_bottom = py_max(
        py_max(0.0, edge(1, &bottom, true, 0.0)),
        py_max(0.0, edge(6, &bottom, true, 0.0)),
    );
    let thumb_top = py_min(
        edge(0, &top, false, f64::INFINITY),
        edge(5, &top, false, f64::INFINITY),
    );
    let gap_y = 1.0; // 1.0 + FRAGMENT_THUMB_GAP_REDUCTION_U (0)
    let shift_y = index_bottom + gap_y - thumb_top;
    let finite = |n: f64| if n.is_finite() { n } else { 0.0 };
    let mut result = Vec::new();
    for (&(row, col), &[x, y, w, h]) in &raw {
        let (mut x, mut y) = (x, y);
        if row == 0 || row == 5 {
            x += finite(if row == 0 { shift_0 } else { shift_5 });
            y += finite(shift_y);
        }
        result.push(Key {
            row,
            col,
            x,
            y,
            cluster: cluster(row),
            direction: direction(row, col),
            w,
            h,
        });
    }
    if result.is_empty() {
        return Err("Board definition has no populated key positions".to_string());
    }
    Ok(result)
}

// Python's max/min keep the first argument unless the second compares greater/less,
// so NaN behaves as it does there.
fn py_max(a: f64, b: f64) -> f64 {
    if b > a { b } else { a }
}

fn py_min(a: f64, b: f64) -> f64 {
    if b < a { b } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_has_fifty_two_keys() {
        assert_eq!(KEYS.len(), 52);
        assert!(KEYS.iter().all(|k| k.direction != "second south"));
        assert_eq!(KEYS[0].hand(), "Left");
    }
}
