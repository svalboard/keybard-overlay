//! Ports of tests/test_host.py, the PreferencesTest of test_hardening.py, PresetTest of
//! test_menu_settings.py, the state parts of test_pointing.py and test_boards.py, plus
//! preferences interchange with the Python app.

#[path = "common_server/mod.rs"]
mod common;

use common::TempDir;
use keybard_overlay_core::state::{
    BALL_NAMES, DEFAULT_BALL, EFFECTS, HostState, PREFERENCES_VERSION, PRESETS, defaults,
    python_float, python_json, validate_config, validate_pointing_look,
};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

const DAILY: &str = "sval:E4000000000000A1";
const TOUCH: &str = "sval:E4000000000000B2";
const SPARE: &str = "sval:E4000000000000C3";

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn with(base: &Value, changes: Value) -> Value {
    let mut out = base.clone();
    for (k, v) in changes.as_object().unwrap() {
        out[k] = v.clone();
    }
    out
}

// --- test_host.py: StateTests ---

#[test]
fn test_atomic_preferences_conflict_and_reopen() {
    let tmp = TempDir::new();
    let path = tmp.path().join("prefs.json");
    let mut state = HostState::new(&path);
    let mut cfg = defaults();
    cfg["appearance"]["fillAlpha"] = json!(0);
    cfg["manualDefault"] = json!(0x80000002u64);
    assert_eq!(state.configure(&cfg, &json!(0)).unwrap(), 1);
    assert!(matches!(
        state.configure(&defaults(), &json!(0)),
        Err(keybard_overlay_core::state::ConfigError::Changed)
    ));
    assert_eq!(HostState::new(&path).config, cfg);
    assert_eq!(state.snapshot(None)["config"], cfg);
    assert!(!path.with_extension("tmp").exists());
}

#[test]
fn test_allowlist_bounds_and_boolean_types() {
    // Python's float('nan') has no JSON form here; null stands in as another non-int.
    for value in [
        json!({"command": "flash"}),
        json!({"manualDefault": -1}),
        json!({"duration": null}),
        json!({"duration": 150.0}),
        json!({"highlightPressed": 1}),
        json!({"capitalAlphas": "yes"}),
        json!({"adaptiveContrast": 1}),
        json!({"appearance": {"fill": "url(http://x)"}}),
        json!({"appearance": {"width": 5}}),
    ] {
        assert!(validate_config(&value).is_err(), "{value}");
    }
}

#[test]
fn test_held_key_highlight_defaults_on_but_keeps_a_saved_choice() {
    let tmp = TempDir::new();
    let path = tmp.path().join("prefs.json");
    assert_eq!(HostState::new(&path).config["highlightPressed"], true);
    std::fs::write(
        &path,
        r#"{"version": 1, "config": {"highlightPressed": false}}"#,
    )
    .unwrap();
    assert_eq!(HostState::new(&path).config["highlightPressed"], false);
    assert_eq!(HostState::new(&path).config["capitalAlphas"], false);
    assert_eq!(HostState::new(&path).config["adaptiveContrast"], false);
    std::fs::write(
        &path,
        r#"{"version": 1, "config": {"capitalAlphas": true, "adaptiveContrast": true}}"#,
    )
    .unwrap();
    assert_eq!(HostState::new(&path).config["capitalAlphas"], true);
    assert_eq!(HostState::new(&path).config["adaptiveContrast"], true);
}

#[test]
fn test_held_key_highlight_is_turned_on_once_for_older_preferences() {
    let tmp = TempDir::new();
    let path = tmp.path().join("prefs.json");
    // Saved by an Overlay before preferences had a version: it wrote false on every connect.
    std::fs::write(
        &path,
        r#"{"config": {"highlightPressed": false, "scale": 80}, "remembered": {"serial": "S", "uid": "1"}}"#,
    )
    .unwrap();
    let mut state = HostState::new(&path);
    assert_eq!(state.config["highlightPressed"], true);
    assert_eq!(state.config["scale"], 80);
    let saved = read_json(&path);
    assert_eq!(saved["version"], PREFERENCES_VERSION);
    assert_eq!(saved["config"]["highlightPressed"], true);
    assert_eq!(saved["remembered"], json!({"serial": "S", "uid": "1"}));
    // Turned off after the upgrade: that choice is kept from now on.
    let config = with(&state.config, json!({"highlightPressed": false}));
    let revision = json!(state.revision);
    state.configure(&config, &revision).unwrap();
    assert_eq!(HostState::new(&path).config["highlightPressed"], false);
}

#[test]
fn test_no_preferences_file_is_left_alone() {
    let tmp = TempDir::new();
    let path = tmp.path().join("prefs.json");
    HostState::new(&path);
    assert!(!path.exists());
}

#[test]
fn test_snapshot_does_not_alias_mutable_host_data() {
    let mut state = HostState::new("/nonexistent/keybard-test.json");
    let mut s = state.snapshot(None);
    s["config"]["appearance"]["fill"] = json!("bad");
    assert_eq!(
        state.config["appearance"]["fill"],
        defaults()["appearance"]["fill"]
    );
    state.board = json!({"keymap": [[4]]});
    state.layout_revision = 9;
    assert_eq!(state.snapshot(Some(9))["board"], Value::Null);
    assert_eq!(state.snapshot(Some(8))["board"]["keymap"], json!([[4]]));
}

#[test]
fn test_language_defaults_and_validation() {
    assert_eq!(validate_config(&json!({})).unwrap()["layoutId"], "auto");
    assert_eq!(
        validate_config(&json!({"layoutId": "uk"})).unwrap()["layoutId"],
        "uk"
    );
    assert_eq!(
        validate_config(&json!({"layoutId": "auto"})).unwrap()["layoutId"],
        "auto"
    );
}

#[test]
fn test_saved_us_moves_to_automatic_once_and_other_languages_stay() {
    let tmp = TempDir::new();
    let path = tmp.path().join("prefs.json");
    std::fs::write(&path, r#"{"version": 1, "config": {"layoutId": "us"}}"#).unwrap();
    assert_eq!(HostState::new(&path).config["layoutId"], "auto");
    assert_eq!(read_json(&path)["config"]["layoutId"], "auto");
    std::fs::write(&path, r#"{"version": 1, "config": {"layoutId": "german"}}"#).unwrap();
    assert_eq!(HostState::new(&path).config["layoutId"], "german");
    // US chosen after the update is a choice: kept.
    let mut state = HostState::new(&path);
    let cfg = with(&state.config, json!({"layoutId": "us"}));
    state.configure(&cfg, &json!(0)).unwrap();
    assert_eq!(HostState::new(&path).config["layoutId"], "us");
}

#[test]
fn test_snapshot_carries_the_computers_layout() {
    let tmp = TempDir::new();
    let mut state = HostState::new(tmp.path().join("prefs.json"));
    assert_eq!(
        state.snapshot(None)["osLayout"],
        json!({"available": false, "layoutId": null, "name": null, "id": null})
    );
    state.os_layout =
        json!({"available": true, "layoutId": "german", "name": "German", "id": "00000407"});
    assert_eq!(state.snapshot(None)["osLayout"]["layoutId"], "german");
    for value in [
        json!(null),
        json!(1),
        json!(""),
        json!("x".repeat(33)),
        json!("<script>"),
    ] {
        assert!(
            validate_config(&json!({"layoutId": value})).is_err(),
            "{value}"
        );
    }
}

#[test]
fn test_legend_settings_follow_keybard_defaults_and_validation() {
    // Keybard's Shifted Key Symbols is on and AltGr Symbols off when never set.
    let config = validate_config(&json!({})).unwrap();
    assert_eq!(config["shiftedLegends"], true);
    assert_eq!(config["altgrLegends"], false);
    let config = validate_config(&json!({"shiftedLegends": false, "altgrLegends": true})).unwrap();
    assert_eq!(
        (&config["shiftedLegends"], &config["altgrLegends"]),
        (&json!(false), &json!(true))
    );
    for name in ["shiftedLegends", "altgrLegends"] {
        for value in [json!(null), json!(1), json!("on")] {
            assert!(validate_config(&json!({name: value})).is_err());
        }
    }
}

// --- test_host.py: ModifierReportTest (test_tray_note_names_the_fix is modifiers.py's) ---

#[test]
fn test_snapshot_says_whether_the_board_reports_modifiers() {
    let mut state = HostState::new("/nonexistent/keybard-test.json");
    assert_eq!(state.snapshot(None)["modifiersFromBoard"], Value::Null); // not known before the first layer read
    state.modifiers_reported = Some(false); // firmware before x4.5
    assert_eq!(state.snapshot(None)["modifiersFromBoard"], false);
}

// --- test_hardening.py: PreferencesTest ---

const BOARD: &str = r#"{"serial": "S1", "uid": "42", "name": "Svalboard"}"#;

fn load(text: &str) -> HostState {
    let tmp = TempDir::new();
    let path = tmp.path().join("preferences.json");
    std::fs::write(&path, text).unwrap();
    HostState::new(&path)
}

#[test]
fn test_a_file_that_is_not_an_object_falls_back_to_defaults() {
    for text in ["null", "[]", "\"x\"", "7", "{broken"] {
        let state = load(text);
        assert_eq!(state.config, defaults(), "{text}");
        assert_eq!(state.remembered, None, "{text}");
    }
}

#[test]
fn test_a_bad_remembered_board_is_dropped() {
    for remembered in [
        json!(null),
        json!("S1"),
        json!([]),
        json!({"serial": 1, "uid": "42"}),
        json!({"serial": "S1"}),
    ] {
        assert_eq!(
            load(&json!({"remembered": remembered}).to_string()).remembered,
            None,
            "{remembered}"
        );
    }
    let board: Value = serde_json::from_str(BOARD).unwrap();
    assert_eq!(
        load(&json!({"remembered": board}).to_string()).remembered,
        Some(board)
    );
}

#[test]
fn test_a_bad_setting_keeps_the_remembered_board() {
    let board: Value = serde_json::from_str(BOARD).unwrap();
    let state = load(&json!({"config": {"scale": "huge"}, "remembered": board}).to_string());
    assert_eq!(state.config, defaults());
    assert_eq!(state.remembered, Some(board));
}

// --- test_menu_settings.py: PresetTest ---

#[test]
fn test_every_preset_is_a_valid_appearance() {
    for (name, appearance) in PRESETS.as_object().unwrap() {
        let config = with(&defaults(), json!({"appearance": appearance}));
        assert_eq!(
            &validate_config(&config).unwrap()["appearance"],
            appearance,
            "{name}"
        );
    }
}

#[test]
fn test_defaults_to_outline_only() {
    assert_eq!(defaults()["appearance"], PRESETS["Outline only"]);
}

#[test]
fn test_highlight_choices_set_effect_and_duration() {
    assert_eq!(EFFECTS["Off"], json!({"effect": "Off"}));
    for name in ["Flash", "Fade"] {
        let config = validate_config(&with(&defaults(), EFFECTS[name].clone())).unwrap();
        assert_eq!(
            (&config["effect"], &config["duration"]),
            (&EFFECTS[name]["effect"], &EFFECTS[name]["duration"])
        );
    }
}

#[test]
fn presets_and_defaults_keep_pythons_order() {
    let names: Vec<&String> = PRESETS.as_object().unwrap().keys().collect();
    assert_eq!(
        names,
        ["Dark", "Subtle", "Outline only", "Light", "High contrast"]
    );
    let d = defaults();
    let keys: Vec<&String> = d.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "layoutId",
            "appearance",
            "effect",
            "duration",
            "scale",
            "hands",
            "highlightPressed",
            "manualDefault",
            "capitalAlphas",
            "adaptiveContrast",
            "shiftedLegends",
            "altgrLegends",
            "showPointing",
            "pointingPills"
        ]
    );
    assert_eq!(
        PRESETS["High contrast"],
        json!({"fill": "#000000", "fillAlpha": 90, "outline": "#ffffff", "outlineAlpha": 100, "legend": "#f0f5f7",
            "legendAlpha": 100, "width": 2, "halo": true, "changed": "#8ce4d3", "pressed": "#ffd27a"})
    );
}

// --- test_pointing.py: SettingsTests (demo motion and the 0x2D parse are other modules') ---

#[test]
fn test_defaults() {
    assert_eq!(
        (&defaults()["showPointing"], &defaults()["pointingPills"]),
        (&json!(false), &json!(true))
    );
    assert!(defaults().get("cursorMultiplier").is_none());
}

#[test]
fn test_validation() {
    assert_eq!(
        validate_config(&json!({"showPointing": true})).unwrap()["showPointing"],
        true
    );
    for bad in [json!({"showPointing": 1}), json!({"pointingPills": "yes"})] {
        assert!(validate_config(&bad).is_err());
    }
    // A test build's saved cursorMultiplier is dropped, keeping the rest of the settings.
    assert_eq!(
        validate_config(&json!({"cursorMultiplier": true, "showPointing": true})).unwrap(),
        with(&defaults(), json!({"showPointing": true}))
    );
}

#[test]
fn test_look() {
    let (uid, look) = validate_pointing_look(
        &json!({"op": "pointingLook", "uid": "123", "left": "pearl_blue", "gloss": 0.25, "sparkle": 1}),
    )
    .unwrap();
    assert_eq!(uid, "123");
    assert_eq!(
        Value::Object(look.clone()),
        json!({"left": "pearl_blue", "gloss": 0.25, "sparkle": 1.0})
    );
    assert!(look["sparkle"].is_f64());
    for bad in [
        json!({"uid": "x"}),
        json!({"uid": "1", "left": "gold"}),
        json!({"uid": "1", "gloss": 2}),
        json!({"uid": "1", "gloss": true}),
        json!({"uid": "1", "other": 1}),
    ] {
        assert!(validate_pointing_look(&bad).is_err(), "{bad}");
    }
}

#[test]
fn test_look_kept_per_board_and_saved() {
    let tmp = TempDir::new();
    let path = tmp.path().join("prefs.json");
    let mut state = HostState::new(&path);
    state
        .set_pointing_look(&json!({"uid": "42", "right": "red", "gloss": 0.5}))
        .unwrap();
    state.board = json!({"uid": "42"});
    // Keybard's fixed gloss and sparkle, whatever an older Keybard saved.
    let fixed = json!({"gloss": 1.0, "sparkle": 0.75});
    assert_eq!(
        state.snapshot(None)["pointingLook"],
        with(&fixed, json!({"right": "red"}))
    );
    let mut again = HostState::new(&path);
    again.board = json!({"uid": "42"});
    assert_eq!(
        again.snapshot(None)["pointingLook"],
        with(&fixed, json!({"right": "red"}))
    );
    again.board = json!({"uid": "7"});
    assert_eq!(again.snapshot(None)["pointingLook"], fixed);
}

// --- test_boards.py: PreferencesTests ---

#[test]
fn test_a_remembered_board_becomes_automatic_and_is_kept() {
    let tmp = TempDir::new();
    let path = tmp.path().join("preferences.json");
    std::fs::write(
        &path,
        json!({"version": 1, "config": {"scale": 90}, "remembered": {"serial": DAILY, "uid": "7"}})
            .to_string(),
    )
    .unwrap();
    let state = HostState::new(&path);
    assert_eq!(state.pinned, None);
    assert_eq!(state.snapshot(None)["follow"], "auto");
    assert_eq!(state.remembered, Some(json!({"serial": DAILY, "uid": "7"}))); // now the board shown first
    assert_eq!(state.config["scale"], 90);
    // Follower((state.remembered or {}).get('serial')).preferred is boards.rs's; not checked here.
}

#[test]
fn test_a_pin_is_saved_and_a_bad_one_dropped() {
    let tmp = TempDir::new();
    let path = tmp.path().join("settings.json"); // any --settings file works the same
    let mut state = HostState::new(&path);
    state.pinned = Some(TOUCH.into());
    state.save().unwrap();
    assert_eq!(HostState::new(&path).pinned.as_deref(), Some(TOUCH));
    let saved = read_json(&path);
    for bad in [
        json!(7),
        json!(""),
        json!("x".repeat(129)),
        json!(["a"]),
        json!("a\nb"),
    ] {
        std::fs::write(&path, with(&saved, json!({"pinned": bad})).to_string()).unwrap();
        assert_eq!(HostState::new(&path).pinned, None, "{bad}");
    }
}

// --- test_boards.py: BallLookTests ---

fn ball_state() -> (TempDir, PathBuf, HostState) {
    let tmp = TempDir::new();
    let path = tmp.path().join("preferences.json");
    let mut state = HostState::new(&path);
    state.board = json!({"uid": "42", "pointing": {"left": "trackball", "right": "trackball"}});
    (tmp, path, state)
}

#[test]
fn test_an_overlay_choice_is_per_board_even_with_the_same_firmware() {
    let (_tmp, path, mut state) = ball_state();
    state.set_board_ball(DAILY, "right", "pearl_blue").unwrap();
    state.set_board_ball(SPARE, "right", "red").unwrap();
    assert_eq!(
        state.pointing_look(None, Some(DAILY)),
        json!({"right": "pearl_blue", "gloss": 1.0, "sparkle": 0.75})
    );
    assert_eq!(state.pointing_look(None, Some(SPARE))["right"], "red");
    state.shown_serial = Some(SPARE.into());
    assert_eq!(state.snapshot(None)["pointingLook"]["right"], "red");
    let mut again = HostState::new(&path);
    again.board = state.board.clone();
    assert_eq!(
        again.pointing_look(None, Some(DAILY))["right"],
        "pearl_blue"
    ); // it sticks
}

#[test]
fn test_the_most_recent_choice_wins() {
    let (_tmp, path, mut state) = ball_state();
    state
        .set_board_ball_at(DAILY, "right", "pearl_blue", 100.0)
        .unwrap();
    state
        .set_pointing_look_at(
            &json!({"uid": "42", "left": "black", "right": "red", "gloss": 0.2}),
            200.0,
        )
        .unwrap();
    let look = state.pointing_look(None, Some(DAILY));
    assert_eq!(
        (&look["left"], &look["right"], &look["gloss"]),
        (&json!("black"), &json!("red"), &json!(1.0))
    ); // Keybard, later
    state
        .set_board_ball_at(DAILY, "right", "pearl_white", 300.0)
        .unwrap();
    let look = state.pointing_look(None, Some(DAILY));
    assert_eq!(
        (&look["left"], &look["right"]),
        (&json!("black"), &json!("pearl_white"))
    ); // the Overlay, later
    let mut again = HostState::new(&path);
    again.board = state.board.clone();
    assert_eq!(again.pointing_look(None, Some(DAILY)), look); // times are kept too
}

#[test]
fn test_choosing_one_hands_ball_leaves_the_other_hand_alone() {
    let (_tmp, path, mut state) = ball_state();
    state
        .set_board_ball_at(DAILY, "right", "pearl_blue", 100.0)
        .unwrap();
    state
        .set_pointing_look_at(
            &json!({"uid": "42", "left": "black", "right": "red"}),
            200.0,
        )
        .unwrap();
    let before = state.pointing_look(None, Some(DAILY));
    assert_eq!(
        (&before["left"], &before["right"]),
        (&json!("black"), &json!("red"))
    );
    state
        .set_board_ball_at(DAILY, "left", "pearl_white", 300.0)
        .unwrap();
    let look = state.pointing_look(None, Some(DAILY));
    assert_eq!(
        (&look["left"], &look["right"]),
        (&json!("pearl_white"), &json!("red"))
    ); // the right ball is untouched
    let mut again = HostState::new(&path);
    again.board = state.board.clone();
    assert_eq!(again.pointing_look(None, Some(DAILY)), look); // and stays so after a restart
}

#[test]
fn test_a_choice_saved_with_one_time_for_both_hands_still_loads() {
    let (_tmp, path, state) = ball_state();
    std::fs::write(
        &path,
        json!({
            "boardBalls": {DAILY: {"right": "pearl_blue", "at": 100.0}},
            "pointingLooks": {"42": {"left": "black", "right": "red"}},
            "pointingLookTimes": {"42": 50.0},
        })
        .to_string(),
    )
    .unwrap();
    let mut loaded = HostState::new(&path);
    loaded.board = state.board.clone();
    assert_eq!(
        loaded.board_balls[DAILY],
        json!({"right": "pearl_blue", "at": 100.0, "rightAt": 100.0})
    );
    let look = loaded.pointing_look(None, Some(DAILY));
    assert_eq!(
        (&look["left"], &look["right"]),
        (&json!("black"), &json!("pearl_blue"))
    );
}

#[test]
fn test_bad_choices_are_refused_or_dropped() {
    let (_tmp, path, mut state) = ball_state();
    for (side, ball) in [("middle", "red"), ("left", "gold")] {
        assert!(state.set_board_ball(DAILY, side, ball).is_err());
    }
    std::fs::write(
        &path,
        json!({"boardBalls": {DAILY: {"left": "gold", "at": 1}, SPARE: {"left": "red"}, "x": "y"}})
            .to_string(),
    )
    .unwrap();
    assert!(HostState::new(&path).board_balls.is_empty());
}

/// The reference Python Overlay (companion/overlay-host): `KEYBARD_HOST_PY` if set, else the
/// Keybard fork's checkout beside this repo (`../keybard-fork`). None, and the caller skips,
/// when neither is there or the fork's copy predates the preferences format checked here
/// (each hand's own ball time). A copy named in `KEYBARD_HOST_PY` that is missing or too old
/// fails instead: never a pass against an old copy.
fn python_reference() -> Option<PathBuf> {
    const CURRENT: &str = "{side}At"; // each hand's own ball time, in state.py
    let chosen = std::env::var_os("KEYBARD_HOST_PY").map(PathBuf::from);
    let path = chosen.clone().unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../keybard-fork/companion/overlay-host")
    });
    let problem = match std::fs::read_to_string(path.join("keybard_host/state.py")) {
        Ok(state) if state.contains(CURRENT) => return Some(path),
        Ok(_) => "is older than each hand's own ball time",
        Err(_) => "is not there",
    };
    let message = format!(
        "the Python Overlay at {} {problem}; set KEYBARD_HOST_PY to a current companion/overlay-host",
        path.display()
    );
    assert!(chosen.is_none(), "KEYBARD_HOST_PY: {message}");
    eprintln!("skipped: {message}");
    None
}

#[test]
fn test_the_balls_are_keybards() {
    let Some(reference) = python_reference() else {
        return;
    };
    let source = reference.join("../../src/components/pointing-viz/webgl/materials.ts");
    let Ok(materials) = std::fs::read_to_string(&source) else {
        eprintln!("skipped: Keybard source not here");
        return;
    };
    let order = regex_lite::Regex::new(r"MAT_ORDER: BallId\[\] = \[([^\]]+)\]")
        .unwrap()
        .captures(&materials)
        .unwrap()[1]
        .to_string();
    let ids: Vec<String> = regex_lite::Regex::new(r#""(\w+)""#)
        .unwrap()
        .captures_iter(&order)
        .map(|c| c[1].to_string())
        .collect();
    assert_eq!(
        ids,
        BALL_NAMES
            .iter()
            .map(|(b, _)| b.to_string())
            .collect::<Vec<_>>()
    );
    for (ball, name) in BALL_NAMES {
        let pattern = format!(r#"{ball}:\s+\{{ name: "{name}""#);
        assert!(
            regex_lite::Regex::new(&pattern)
                .unwrap()
                .is_match(&materials),
            "{ball}"
        );
    }
    assert!(materials.contains(&format!("DEFAULT_BALL: BallId = \"{DEFAULT_BALL}\"")));
    assert!(materials.contains("BALL_GLOSS = 1;"));
    assert!(materials.contains("SPARKLE_DEFAULT = 0.75;"));
}

// --- Added: the preferences file is interchangeable with the Python app's ---

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python-preferences.json")
}

#[test]
fn a_file_the_python_app_wrote_loads_whole_and_saves_byte_for_byte() {
    let original = std::fs::read(fixture()).unwrap();
    let tmp = TempDir::new();
    let path = tmp.path().join("preferences.json");
    std::fs::write(&path, &original).unwrap();
    let state = HostState::new(&path);
    assert_eq!(state.config["manualDefault"], json!(0x80000002u64));
    assert_eq!(state.config["appearance"]["fillAlpha"], json!(12.5));
    assert_eq!(state.config["layoutId"], "german");
    assert_eq!(
        state.remembered.as_ref().unwrap()["name"],
        "Svalboard → é \"q\" \\ 😀\u{7f}"
    );
    assert_eq!(state.pinned.as_deref(), Some("sval:E465é"));
    assert_eq!(state.pointing_looks.len(), 16);
    assert_eq!(state.pointing_looks.keys().next_back().unwrap(), "105");
    assert_eq!(state.look_times["105"], json!(1762700002.25));
    assert_eq!(
        state.board_balls["sval:B"],
        json!({"right": "black", "at": 1762700002.625, "left": "silver",
               "leftAt": 1762700002.625, "rightAt": 1762700002.625})
    );
    // Loading wrote nothing (the version is current); saving writes exactly what the Python
    // app writes after loading the same file (it puts each board's balls in left, right, at,
    // leftAt, rightAt order, each hand's time taken from the one shared time).
    assert_eq!(std::fs::read(&path).unwrap(), original);
    state.save().unwrap();
    let resaved =
        std::fs::read(fixture().with_file_name("python-preferences-resaved.json")).unwrap();
    assert_eq!(
        String::from_utf8(std::fs::read(&path).unwrap()).unwrap(),
        String::from_utf8(resaved).unwrap()
    );
}

fn rust_written(path: &Path) -> HostState {
    let mut state = HostState::new(path);
    let mut cfg = defaults();
    cfg["appearance"]["outlineAlpha"] = json!(33.75);
    cfg["appearance"]["width"] = json!(0.0001);
    cfg["manualDefault"] = json!(4294967295u64);
    cfg["effect"] = json!("Quick flash");
    cfg["showPointing"] = json!(true);
    state.configure(&cfg, &json!(0)).unwrap();
    state.remembered = Some(
        json!({"serial": "s\u{e9}r\u{0}ial", "uid": "99", "extra": [1, 2.5, null, {"k": "\u{2028}"}]}),
    );
    state.pinned = Some("Pin 😀".into());
    for i in 0..20 {
        state
            .set_pointing_look_at(
                &json!({"uid": format!("{}", 500 + i), "left": "pearl_black", "sparkle": 0.1}),
                1e9 + i as f64,
            )
            .unwrap();
    }
    for i in 0..18 {
        state
            .set_board_ball_at(
                &format!("serial-{i}"),
                if i % 2 == 0 { "left" } else { "right" },
                "red",
                1.5e9 + i as f64 / 3.0,
            )
            .unwrap();
    }
    state
        .set_board_ball_at("serial-5", "left", "pearl_purple", 1e16)
        .unwrap();
    state.save().unwrap();
    state
}

#[test]
fn a_file_rust_wrote_reloads_whole() {
    let tmp = TempDir::new();
    let path = tmp.path().join("preferences.json");
    let state = rust_written(&path);
    let again = HostState::new(&path);
    assert_eq!(again.preferences(), state.preferences());
    assert_eq!(again.board_balls.len(), 16);
    assert!(std::fs::read(&path).unwrap().is_ascii());
}

#[test]
fn a_file_rust_wrote_loads_in_the_python_app_and_saves_byte_for_byte() {
    let Some(reference) = python_reference() else {
        return;
    };
    let tmp = TempDir::new();
    let path = tmp.path().join("preferences.json");
    rust_written(&path);
    let copy = tmp.path().join("python.json");
    let script = "import sys; sys.path.insert(0, sys.argv[1]); from keybard_host.state import HostState; \
        s = HostState(sys.argv[2]); s.path = __import__('pathlib').Path(sys.argv[3]); s.save()";
    let run = std::process::Command::new("python")
        .args(["-I", "-c", script])
        .arg(&reference)
        .arg(&path)
        .arg(&copy)
        .output();
    let Ok(run) = run else {
        eprintln!("skipped: no python");
        return;
    };
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    // Both apps load the file whole and write the same bytes back.
    let mine = tmp.path().join("rust.json");
    let mut again = HostState::new(&path);
    again.path = mine.clone();
    again.save().unwrap();
    assert_eq!(
        String::from_utf8(std::fs::read(&copy).unwrap()).unwrap(),
        String::from_utf8(std::fs::read(&mine).unwrap()).unwrap()
    );
}

#[test]
fn floats_are_written_as_python_writes_them() {
    for (f, text) in [
        (0.0, "0.0"),
        (-0.0, "-0.0"),
        (1.0, "1.0"),
        (0.1, "0.1"),
        (1e-5, "1e-05"),
        (0.0001, "0.0001"),
        (12.5, "12.5"),
        (1e16, "1e+16"),
        (1234567890123456.0, "1234567890123456.0"),
        (1762700002.625, "1762700002.625"),
        (1e22, "1e+22"),
        (1.5e-7, "1.5e-07"),
        (5e-324, "5e-324"),
        (f64::MAX, "1.7976931348623157e+308"),
        (0.1 + 0.2, "0.30000000000000004"),
        (-123.456, "-123.456"),
    ] {
        assert_eq!(python_float(f), text);
    }
    assert_eq!(
        python_json(
            &json!({"a": [1, 2.0, "é\u{1}\u{7f}"], "b": {}, "c": [], "d": null, "e": true})
        ),
        r#"{"a": [1, 2.0, "\u00e9\u0001\u007f"], "b": {}, "c": [], "d": null, "e": true}"#
    );
}

#[test]
fn tokens_are_fresh_and_shaped_like_pythons() {
    let a = HostState::new("/nonexistent/a.json");
    let b = HostState::new("/nonexistent/a.json");
    assert_ne!(a.token, b.token);
    assert_ne!(a.session, b.session);
    assert_eq!(a.token.len(), 43);
    assert!(
        a.token
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    );
    assert_eq!(a.session.len(), 24);
    assert!(a.session.bytes().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn looks_and_balls_keep_the_newest_sixteen_in_order() {
    let tmp = TempDir::new();
    let mut state = HostState::new(tmp.path().join("p.json"));
    for i in 0..17 {
        state
            .set_pointing_look_at(&json!({"uid": format!("{i}"), "left": "red"}), i as f64)
            .unwrap();
    }
    state
        .set_pointing_look_at(&json!({"uid": "3", "right": "red"}), 99.0)
        .unwrap();
    let keys: Vec<&String> = state.pointing_looks.keys().collect();
    assert_eq!(keys.len(), 16);
    assert_eq!((keys[0].as_str(), keys[15].as_str()), ("1", "3"));
    assert!(!state.look_times.contains_key("0"));
    let empty: Map<String, Value> = Map::new();
    assert_ne!(state.look_times, empty);
}
