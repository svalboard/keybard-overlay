//! Port of tests/test_keybard_layout.py. The overlay's key layout is Keybard's:
//! tests/fixtures/keybard-layouts.json is written by Keybard
//! (tests/trainer/host-overlay-layout.test.ts) from its composer and editor math, and the
//! Host must lay out every case exactly the same.

use std::collections::BTreeMap;

use keybard_overlay_core::board_layout::geometry_from_definition;
use keybard_overlay_core::geometry::{KEYS, Key, kle_keys};
use keybard_overlay_core::model::{Profile, serialize_profile};
use serde_json::{Value, json};

fn golden() -> Value {
    serde_json::from_str(include_str!("fixtures/keybard-layouts.json")).unwrap()
}

fn rects(keys: &[Key]) -> BTreeMap<String, Vec<f64>> {
    keys.iter()
        .map(|k| {
            (
                (u32::from(k.row) * 6 + u32::from(k.col)).to_string(),
                vec![k.x, k.y, k.w, k.h],
            )
        })
        .collect()
}

fn want(layout: &Value) -> BTreeMap<String, Vec<f64>> {
    layout
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                v.as_array()
                    .unwrap()
                    .iter()
                    .map(|n| n.as_f64().unwrap())
                    .collect(),
            )
        })
        .collect()
}

fn assert_same_layout(got: &BTreeMap<String, Vec<f64>>, want: &BTreeMap<String, Vec<f64>>) {
    assert_eq!(
        got.keys().collect::<Vec<_>>(),
        want.keys().collect::<Vec<_>>()
    );
    for (pos, rect) in want {
        for (a, b) in got[pos].iter().zip(rect) {
            assert!(
                (a - b).abs() < 5e-10,
                "key {pos}: {:?} != {rect:?}",
                got[pos]
            );
        }
    }
}

fn definition(golden: &Value) -> Value {
    let mut definition = golden["definition"].clone();
    definition["matrix"] = json!({"rows": 10, "cols": 6});
    definition["fragment_schema_version"] = json!(1);
    definition
}

fn selections(case: &Value) -> Vec<u8> {
    case["selections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_u64().unwrap() as u8)
        .collect()
}

#[test]
fn test_composed_boards_match_keybard() {
    let golden = golden();
    let definition = definition(&golden);
    let hardware = vec![
        255;
        definition["composition"]["instances"]
            .as_array()
            .unwrap()
            .len()
    ];
    for case in golden["cases"].as_array().unwrap() {
        let keys = geometry_from_definition(&definition, &hardware, &selections(case)).unwrap();
        assert_same_layout(&rects(&keys), &want(&case["layout"]));
    }
}

#[test]
fn test_default_matches_keybards_bundled_layout() {
    assert_same_layout(&rects(&KEYS), &want(&golden()["bundledDefault"]));
}

#[test]
fn test_profile_sends_the_key_sizes() {
    let golden = golden();
    let definition = definition(&golden);
    let case = &golden["cases"][0];
    let selections = selections(case);
    let keys =
        geometry_from_definition(&definition, &vec![255; selections.len()], &selections).unwrap();
    let mut profile = Profile::parse(
        &json!({"uid": 1, "layout": [vec![vec![0; 6]; 10]]}),
        "Board",
    )
    .unwrap();
    profile.keys = keys;
    let sent = serialize_profile(&profile)["keylayout"].clone();
    let got = sent
        .as_object()
        .unwrap()
        .iter()
        .map(|(p, k)| {
            (
                p.clone(),
                ["x", "y", "w", "h"]
                    .iter()
                    .map(|f| k[*f].as_f64().unwrap())
                    .collect(),
            )
        })
        .collect();
    assert_same_layout(&got, &want(&case["layout"]));
}

#[test]
fn test_kle_subset() {
    assert_eq!(
        kle_keys(&json!([[{"x": 1}, "N"], ["W", "C", "E"], [{"x": -0.5, "w": 2}, "T"]])).unwrap(),
        [
            (1.0, 0.0, 1.0, 1.0),
            (0.0, 1.0, 1.0, 1.0),
            (1.0, 1.0, 1.0, 1.0),
            (2.0, 1.0, 1.0, 1.0),
            (-0.5, 2.0, 2.0, 1.0)
        ]
    );
    assert!(kle_keys(&json!([[{"r": 15}, "A"]])).is_err());
}

#[test]
fn test_rotated_kle_falls_back_to_the_schematic() {
    let golden = golden();
    let mut definition = definition(&golden);
    definition["fragments"]["finger_5"]["kle"] = json!([[{"r": 10}, "N"]]);
    let case = &golden["cases"][1];
    let selections = selections(case);
    let keys =
        geometry_from_definition(&definition, &vec![255; selections.len()], &selections).unwrap();
    assert_eq!(keys.len(), case["layout"].as_object().unwrap().len());
}
