//! Validated, local Overlay state (port of `keybard_host/state.py`). Trainer clients cannot emit HID commands.
//!
//! `HostState` is a plain struct: callers hold it in `Arc<Mutex<HostState>>`, which takes the
//! place of the Python class's internal lock. The preferences file stays interchangeable with
//! the Python app's: either app loads what the other wrote, with nothing lost.

use serde_json::{Map, Value, json};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::LazyLock;

fn dark() -> Value {
    json!({"fill": "#14202b", "fillAlpha": 80, "outline": "#51606a", "outlineAlpha": 100,
        "legend": "#f0f5f7", "legendAlpha": 100, "width": 1, "halo": false, "changed": "#8ce4d3", "pressed": "#ffd27a"})
}

/// `dict(base, **changes)`: the base's keys in order, changed in place, new ones appended.
fn with(base: &Value, changes: Value) -> Value {
    let mut out = base.clone();
    if let (Some(out), Value::Object(changes)) = (out.as_object_mut(), changes) {
        for (k, v) in changes {
            out.insert(k, v);
        }
    }
    out
}

/// The overlay's styles, offered in the Overlay's menus (Keybard's src/features/trainer/core.ts has the same).
pub static PRESETS: LazyLock<Value> = LazyLock::new(|| {
    let d = dark();
    let mut m = Map::new();
    m.insert("Dark".into(), d.clone());
    m.insert(
        "Subtle".into(),
        with(
            &d,
            json!({"fillAlpha": 20, "outlineAlpha": 40, "legendAlpha": 80, "halo": true}),
        ),
    );
    m.insert(
        "Outline only".into(),
        with(
            &d,
            json!({"fillAlpha": 0, "outline": "#dce5ec", "outlineAlpha": 90, "halo": true}),
        ),
    );
    m.insert(
        "Light".into(),
        with(
            &d,
            json!({"fill": "#f3f5f7", "fillAlpha": 90, "outline": "#56616b", "legend": "#15202b"}),
        ),
    );
    m.insert(
        "High contrast".into(),
        with(&d, json!({"fill": "#000000", "fillAlpha": 90, "outline": "#ffffff", "width": 2, "halo": true})),
    );
    Value::Object(m)
});

/// Layer-change highlight choices; each sets the effect and its duration together.
pub static EFFECTS: LazyLock<Value> = LazyLock::new(|| {
    json!({"Off": {"effect": "Off"}, "Flash": {"effect": "Quick flash", "duration": 150},
        "Fade": {"effect": "Short fade", "duration": 400}})
});

static DEFAULTS: LazyLock<Value> = LazyLock::new(|| {
    // layoutId 'auto': Key legends follow the computer's layout (osLayout in the snapshot).
    json!({"layoutId": "auto", "appearance": PRESETS["Outline only"].clone(),
        "effect": "Short fade", "duration": 150, "scale": 100, "hands": "Both", "highlightPressed": true, "manualDefault": 1,
        "capitalAlphas": false, "adaptiveContrast": false,
        // Keybard's Shifted Key Symbols and AltGr Symbols settings (same defaults); Keybard sends them with layoutId.
        "shiftedLegends": true, "altgrLegends": false,
        // Pointing devices in the overlay: drawn devices off, the sniper and boost pills on.
        "showPointing": false, "pointingPills": true})
});

/// The default settings (a fresh copy; Python's `DEFAULTS`).
pub fn defaults() -> Value {
    DEFAULTS.clone()
}

/// Settings that earlier test builds saved and this Overlay no longer has; dropped when read.
pub const RETIRED: &[&str] = &["cursorMultiplier"];

/// The balls Keybard can draw, in its order and with its names (Keybard's
/// src/components/pointing-viz/webgl/materials.ts: BALLS, MAT_ORDER, DEFAULT_BALL).
pub const BALL_NAMES: &[(&str, &str)] = &[
    ("silver", "Silver sparkle"),
    ("red", "Glossy red"),
    ("black", "Black sparkle"),
    ("pearl_blue", "Pearl blue"),
    ("pearl_purple", "Pearl purple"),
    ("pearl_white", "Pearl white"),
    ("pearl_black", "Pearl black"),
];
pub const DEFAULT_BALL: &str = "silver";
/// Keybard draws every ball at these (BALL_GLOSS, BALL_SPARKLE); looks saved by older Keybards
/// with other values would draw the overlay's balls differently, so these are always sent.
pub const BALL_GLOSS: f64 = 1.0;
pub const BALL_SPARKLE: f64 = 0.75;
/// Boards whose pointing look is kept; the oldest is dropped beyond this.
pub const REMEMBERED_POINTING_BOARDS: usize = 16;

/// True for a ball id Keybard draws.
pub fn is_ball(id: &str) -> bool {
    BALL_NAMES.iter().any(|(b, _)| *b == id)
}

fn is_ball_value(value: Option<&Value>) -> bool {
    value.and_then(Value::as_str).is_some_and(is_ball)
}

/// Python's `type(v) is int` for a JSON value (booleans and floats are not).
pub(crate) fn is_int(v: &Value) -> bool {
    matches!(v, Value::Number(n) if n.is_i64() || n.is_u64())
}

/// Python's `type(v) in (int, float)` for a JSON value (booleans are not).
pub(crate) fn is_number(v: &Value) -> bool {
    v.is_number()
}

fn int_value(v: &Value) -> Option<i128> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from)),
        _ => None,
    }
}

/// Python's name of a JSON value's type, for "unhashable type" messages.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
        Value::String(_) => "str",
        Value::Bool(_) => "bool",
        Value::Null => "NoneType",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
    }
}

/// A board's pointing look from Keybard: uid plus optional left/right ball, gloss, sparkle.
///
/// Only how the overlay draws the devices; nothing here reaches the board.
pub fn validate_pointing_look(value: &Value) -> Result<(String, Map<String, Value>), String> {
    const FIELDS: &[&str] = &["op", "uid", "left", "right", "gloss", "sparkle"];
    let Some(value) = value
        .as_object()
        .filter(|v| v.keys().all(|k| FIELDS.contains(&k.as_str())))
    else {
        return Err("Unknown pointing look fields".into());
    };
    let uid = match value.get("uid").and_then(Value::as_str) {
        Some(uid) if (1..=20).contains(&uid.len()) && uid.bytes().all(|b| b.is_ascii_digit()) => {
            uid
        }
        _ => return Err("Invalid board uid".into()),
    };
    let mut look = Map::new();
    for side in ["left", "right"] {
        if let Some(ball) = value.get(side) {
            if let Value::Array(_) | Value::Object(_) = ball {
                // Python's `in` on a set raises TypeError for these (still a 400).
                return Err(format!("unhashable type: '{}'", type_name(ball)));
            }
            if !is_ball_value(Some(ball)) {
                return Err("Unknown ball".into());
            }
            look.insert(side.into(), ball.clone());
        }
    }
    for key in ["gloss", "sparkle"] {
        if let Some(v) = value.get(key) {
            match v.as_f64() {
                Some(f) if is_number(v) && (0.0..=1.0).contains(&f) => {
                    look.insert(key.into(), json!(f));
                }
                _ => return Err("Invalid pointing look value".into()),
            }
        }
    }
    Ok((uid.to_string(), look))
}

fn highlight_held_keys(config: &mut Value) {
    // Overlays before version 1 saved highlightPressed: false on every connect, so a saved false
    // isn't a choice the user made: start everyone on the new default once.
    config["highlightPressed"] = Value::Bool(true);
}

fn automatic_legends(config: &mut Value) {
    // Automatic became the default keyboard language; anyone still on the old default, US, moves to it.
    if config.get("layoutId").and_then(Value::as_str) == Some("us") {
        config["layoutId"] = json!("auto");
    }
}

/// `PREFERENCES_MIGRATIONS[n]` upgrades a preferences config saved at version n to n + 1.
pub const PREFERENCES_MIGRATIONS: &[fn(&mut Value)] = &[highlight_held_keys, automatic_legends];
pub const PREFERENCES_VERSION: i64 = PREFERENCES_MIGRATIONS.len() as i64;

fn is_color(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        let b = s.as_bytes();
        b.len() == 7 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_hexdigit)
    })
}

/// The settings Keybard or the preferences file sent, checked field by field against the
/// defaults; unknown fields, wrong types and out-of-range values are refused.
pub fn validate_config(value: &Value) -> Result<Value, String> {
    let defaults = &*DEFAULTS;
    let Some(value) = value.as_object() else {
        return Err("Unknown host configuration fields".into());
    };
    let value: Vec<(&String, &Value)> = value
        .iter()
        .filter(|(k, _)| !RETIRED.contains(&k.as_str()))
        .collect();
    if value
        .iter()
        .any(|(k, _)| defaults.get(k.as_str()).is_none())
    {
        return Err("Unknown host configuration fields".into());
    }
    let mut result = defaults.clone();
    for (key, val) in value {
        match key.as_str() {
            "appearance" => {
                let Some(val) = val
                    .as_object()
                    .filter(|v| v.keys().all(|k| defaults["appearance"].get(k).is_some()))
                else {
                    return Err("Invalid appearance".into());
                };
                for (name, color) in val {
                    match name.as_str() {
                        "fill" | "outline" | "legend" | "changed" | "pressed" => {
                            if !is_color(color) {
                                return Err("Invalid color".into());
                            }
                        }
                        "halo" => {
                            if !color.is_boolean() {
                                return Err("Invalid halo".into());
                            }
                        }
                        _ => {
                            let hi = if name == "width" { 4.0 } else { 100.0 };
                            if !is_number(color)
                                || !color.as_f64().is_some_and(|f| (0.0..=hi).contains(&f))
                            {
                                return Err("Invalid opacity/width".into());
                            }
                        }
                    }
                    result["appearance"][name] = color.clone();
                }
            }
            "duration" | "scale" | "manualDefault" => {
                let (lo, hi): (i128, i128) = match key.as_str() {
                    "duration" => (50, 750),
                    "scale" => (50, 150),
                    _ => (0, 0xffff_ffff),
                };
                if !is_int(val) || !int_value(val).is_some_and(|n| lo <= n && n <= hi) {
                    return Err("Invalid numeric preference".into());
                }
                result[key.as_str()] = val.clone();
            }
            "layoutId" => {
                let ok = val.as_str().is_some_and(|s| {
                    (1..=32).contains(&s.len())
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                });
                if !ok {
                    return Err("Invalid keyboard language".into());
                }
                result[key.as_str()] = val.clone();
            }
            "highlightPressed" | "capitalAlphas" | "adaptiveContrast" | "showPointing"
            | "pointingPills" | "shiftedLegends" | "altgrLegends" => {
                if !val.is_boolean() {
                    return Err("Invalid on/off preference".into());
                }
                result[key.as_str()] = val.clone();
            }
            other => {
                let options: &[&str] = if other == "effect" {
                    &["Off", "Quick flash", "Short fade"]
                } else {
                    &["Both", "Left", "Right"]
                };
                if !val.as_str().is_some_and(|s| options.contains(&s)) {
                    return Err("Invalid option".into());
                }
                result[key.as_str()] = val.clone();
            }
        }
    }
    Ok(result)
}

/// The remembered board from preferences, or None unless it has a string serial and uid.
///
/// Earlier versions followed only this board. Now every board is followed, and this is
/// just the one shown last: shown first at start, until a board is used.
pub fn remembered_board(value: Option<&Value>) -> Option<Value> {
    let v = value?;
    (v.get("serial").is_some_and(Value::is_string) && v.get("uid").is_some_and(Value::is_string))
        .then(|| v.clone())
}

/// Python's `str.isprintable()`, near enough: no control, separator (other than the plain
/// space) or format characters.
fn is_printable(s: &str) -> bool {
    s.chars().all(|c| {
        c == ' '
            || !(c.is_control()
                || c.is_whitespace()
                || matches!(c as u32, 0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x180E
                    | 0x200B..=0x200F | 0x2028..=0x202E | 0x2060..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB
                    | 0xE0001 | 0xE0020..=0xE007F | 0xD800..=0xDFFF | 0xE000..=0xF8FF
                    | 0xF0000..=0x10FFFF))
    })
}

/// The board chosen with "Show this board only" (its serial, or its id when it has none), or None.
pub fn pinned_board(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    ((1..=128).contains(&s.chars().count()) && is_printable(s)).then(|| s.to_string())
}

/// Why `configure` refused.
#[derive(Debug)]
pub enum ConfigError {
    /// 400: the settings failed validation (the message says which check).
    Invalid(String),
    /// 409: the revision was not the current one.
    Changed,
    /// 500: the preferences could not be saved; the old settings are kept.
    Save(io::Error),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigError::Invalid(e) => f.write_str(e),
            ConfigError::Changed => f.write_str("Configuration changed; refresh and try again"),
            ConfigError::Save(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// Wall-clock time in epoch seconds (Python's `time.time()`).
pub fn wall_clock() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::fill(&mut buf).expect("the system random source failed");
    buf
}

/// Python's `secrets.token_urlsafe(32)`.
fn token_urlsafe() -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_bytes::<32>())
}

/// Python's `secrets.token_hex(12)`.
pub fn token_hex() -> String {
    random_bytes::<12>()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct HostState {
    pub path: PathBuf,
    pub token: String,
    pub config: Value,
    pub remembered: Option<Value>,
    /// Automatic (None): the overlay follows the board in use. Else the one board to show.
    pub pinned: Option<String>,
    pub revision: i64,
    pub layout_revision: i64,
    pub board: Value,
    pub status: String,
    pub devices: Value,
    /// The board on show.
    pub selected_device: Value,
    /// Every connected board: id, name, serial, status, ready, keys, pointing.
    pub boards: Value,
    /// A keyless board whose devices are drawn in the shown layout.
    pub pointing_device: Value,
    /// 'auto', or the id of the pinned board.
    pub follow: String,
    pub paused: bool,
    pub modifiers: Value,
    /// The shown board's firmware reports Shift, Caps Lock and AltGr (None: not known yet).
    pub modifiers_reported: Option<bool>,
    pub active: i64,
    pub default: Value,
    pub valid: bool,
    pub pressed: Value,
    pub matrix_available: Option<bool>,
    pub practice_hidden: Value,
    pub practice_target: Value,
    /// Monotonic seconds.
    pub practice_at: f64,
    pub visible: bool,
    /// When a page drawing the overlay (Keybard's ?hostOverlay page, e.g. a stream capture) last
    /// polled /api/host/state with overlay=1, in monotonic seconds. Keybard's Overlay dialog
    /// shows neither and doesn't send it.
    pub polled_at: f64,
    /// When any Keybard page last read the state (monotonic seconds); the computer's layout is
    /// read only while someone looks.
    pub read_at: f64,
    /// When the app's own overlay page last said it is alive (`alive=1` on a state read). The
    /// web views of macOS and Linux can lose their page; one that has gone quiet is loaded again.
    pub alive_at: f64,
    /// The computer's keyboard layout, for Key legends: Automatic (keyboard_layout.LayoutReader).
    pub os_layout: Value,
    /// Keybard pages waiting on /api/host/layout now: while there are any, the layout is read.
    pub layout_waiters: i64,
    pub session: String,
    /// Keybard's look per board uid: `{uid: {left?, right?, gloss?, sparkle?}}`, oldest first.
    pub pointing_looks: Map<String, Value>,
    /// When Keybard last sent each uid's look (epoch seconds).
    pub look_times: Map<String, Value>,
    /// The balls chosen in the Overlay per board (serial):
    /// `{serial: {left?, right?, leftAt?, rightAt?, at}}`.
    /// Per hand, the most recent choice wins.
    pub board_balls: Map<String, Value>,
    /// The board on show, set by the Overlay.
    pub shown_serial: Option<String>,
}

impl HostState {
    pub fn new(path: impl Into<PathBuf>) -> HostState {
        let mut state = HostState {
            path: path.into(),
            token: token_urlsafe(),
            config: defaults(),
            remembered: None,
            pinned: None,
            revision: 0,
            layout_revision: 0,
            board: Value::Null,
            status: "Waiting for a Svalboard".into(),
            devices: json!([]),
            selected_device: Value::Null,
            boards: json!([]),
            pointing_device: Value::Null,
            follow: "auto".into(),
            paused: false,
            modifiers: Value::Null,
            modifiers_reported: None,
            active: 0,
            default: Value::Null,
            valid: false,
            pressed: json!([]),
            matrix_available: None,
            practice_hidden: json!([]),
            practice_target: Value::Null,
            practice_at: 0.0,
            visible: true,
            polled_at: 0.0,
            read_at: 0.0,
            os_layout: json!({"available": false, "layoutId": null, "name": null, "id": null}),
            layout_waiters: 0,
            alive_at: 0.0,
            session: token_hex(),
            pointing_looks: Map::new(),
            look_times: Map::new(),
            board_balls: Map::new(),
            shown_serial: None,
        };
        state.load();
        state
    }

    fn load(&mut self) {
        let saved = std::fs::read(&self.path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        let saved = match saved {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        if let Ok(config) = validate_config(saved.get("config").unwrap_or(&json!({}))) {
            self.config = config;
        }
        self.remembered = remembered_board(saved.get("remembered"));
        self.pinned = pinned_board(saved.get("pinned"));
        if let Some(Value::Object(looks)) = saved.get("pointingLooks") {
            let skip = looks.len().saturating_sub(REMEMBERED_POINTING_BOARDS);
            for (uid, look) in looks.iter().skip(skip) {
                let Value::Object(look) = look else { continue };
                let mut look = look.clone();
                look.insert("uid".into(), Value::String(uid.clone()));
                if let Ok((key, checked)) = validate_pointing_look(&Value::Object(look)) {
                    self.pointing_looks.shift_remove(&key);
                    self.pointing_looks.insert(key, Value::Object(checked));
                }
            }
        }
        if let Some(Value::Object(times)) = saved.get("pointingLookTimes") {
            for (k, v) in times {
                if self.pointing_looks.contains_key(k)
                    && is_number(v)
                    && let Some(f) = v.as_f64()
                {
                    self.look_times.insert(k.clone(), json!(f));
                }
            }
        }
        if let Some(Value::Object(balls)) = saved.get("boardBalls") {
            let skip = balls.len().saturating_sub(REMEMBERED_POINTING_BOARDS);
            for (serial, choice) in balls.iter().skip(skip) {
                let Value::Object(choice) = choice else {
                    continue;
                };
                if !(1..=128).contains(&serial.chars().count()) {
                    continue;
                }
                let mut kept = Map::new();
                for side in ["left", "right"] {
                    if is_ball_value(choice.get(side)) {
                        kept.insert(side.into(), choice[side].clone());
                    }
                }
                if let Some(at) = choice
                    .get("at")
                    .filter(|v| is_number(v))
                    .and_then(Value::as_f64)
                    && !kept.is_empty()
                {
                    // Each hand's own time (leftAt, rightAt); a Host before those kept one
                    // time for both.
                    let sides: Vec<String> = kept.keys().cloned().collect();
                    kept.insert("at".into(), json!(at));
                    for side in sides {
                        let key = format!("{side}At");
                        let hand_at = choice
                            .get(&key)
                            .filter(|v| is_number(v))
                            .and_then(Value::as_f64)
                            .unwrap_or(at);
                        kept.insert(key, json!(hand_at));
                    }
                    self.board_balls.insert(serial.clone(), Value::Object(kept));
                }
            }
        }
        let version = saved.get("version").cloned().unwrap_or(json!(0));
        if saved.contains_key("config")
            && is_int(&version)
            && let Some(version) = int_value(&version)
            && (0..i128::from(PREFERENCES_VERSION)).contains(&version)
        {
            for migrate in &PREFERENCES_MIGRATIONS[version as usize..] {
                migrate(&mut self.config);
            }
            // Migrated in memory; saved with the next change if this fails.
            let _ = self.save();
        }
    }

    /// The preferences file's contents, exactly as the Python app writes them.
    pub fn preferences(&self) -> Value {
        json!({
            "version": PREFERENCES_VERSION,
            "config": self.config,
            "remembered": self.remembered,
            "pinned": self.pinned,
            "pointingLooks": self.pointing_looks,
            "pointingLookTimes": self.look_times,
            "boardBalls": self.board_balls,
        })
    }

    /// Writes the preferences atomically: a temporary file next to them, then a rename.
    pub fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = self.path.with_extension("tmp");
        std::fs::write(&temporary, python_json(&self.preferences()))?;
        std::fs::rename(&temporary, &self.path)
    }

    /// New settings from Keybard, made against `revision`; returns the new revision.
    pub fn configure(&mut self, config: &Value, revision: &Value) -> Result<i64, ConfigError> {
        let checked = validate_config(config).map_err(ConfigError::Invalid)?;
        if !is_int(revision) || revision.as_i64() != Some(self.revision) {
            return Err(ConfigError::Changed);
        }
        let old = std::mem::replace(&mut self.config, checked);
        if let Err(e) = self.save() {
            self.config = old;
            return Err(ConfigError::Save(e));
        }
        self.revision += 1;
        Ok(self.revision)
    }

    /// Keep a board's pointing look (validated); saved with the preferences.
    pub fn set_pointing_look(&mut self, value: &Value) -> Result<(), String> {
        self.set_pointing_look_at(value, wall_clock())
    }

    /// `set_pointing_look` at a given wall-clock time (epoch seconds).
    pub fn set_pointing_look_at(&mut self, value: &Value, now: f64) -> Result<(), String> {
        let (uid, look) = validate_pointing_look(value)?;
        self.pointing_looks.shift_remove(&uid);
        self.pointing_looks.insert(uid.clone(), Value::Object(look));
        self.look_times.insert(uid, json!(now));
        while self.pointing_looks.len() > REMEMBERED_POINTING_BOARDS {
            let first = self.pointing_looks.keys().next().cloned().unwrap();
            self.pointing_looks.shift_remove(&first);
        }
        let looks = &self.pointing_looks;
        self.look_times.retain(|k, _| looks.contains_key(k));
        let _ = self.save(); // still used this session
        Ok(())
    }

    /// The ball chosen in the Overlay for one hand of one board (by serial); saved.
    pub fn set_board_ball(&mut self, serial: &str, side: &str, ball: &str) -> Result<(), String> {
        self.set_board_ball_at(serial, side, ball, wall_clock())
    }

    /// `set_board_ball` at a given wall-clock time (epoch seconds).
    pub fn set_board_ball_at(
        &mut self,
        serial: &str,
        side: &str,
        ball: &str,
        now: f64,
    ) -> Result<(), String> {
        if !matches!(side, "left" | "right") || !is_ball(ball) || serial.is_empty() {
            return Err("Unknown ball or hand".into());
        }
        let mut choice = match self.board_balls.shift_remove(serial) {
            Some(Value::Object(m)) => m,
            _ => Map::new(),
        };
        // Each hand keeps its own time, so choosing one hand's ball never makes the other
        // hand's older Overlay choice win over a later one from Keybard.
        choice.insert(side.into(), json!(ball));
        choice.insert(format!("{side}At"), json!(now));
        choice.insert("at".into(), json!(now));
        self.board_balls
            .insert(serial.into(), Value::Object(choice));
        while self.board_balls.len() > REMEMBERED_POINTING_BOARDS {
            let first = self.board_balls.keys().next().cloned().unwrap();
            self.board_balls.shift_remove(&first);
        }
        let _ = self.save(); // still used this session
        Ok(())
    }

    /// The balls the overlay draws for a board: per hand, the Overlay's choice for this board
    /// or Keybard's look for its uid, whichever was made last; always Keybard's gloss and sparkle.
    /// `board` and `serial` default to the shown board and its serial.
    pub fn pointing_look(&self, board: Option<&Value>, serial: Option<&str>) -> Value {
        let board = board.unwrap_or(&self.board);
        if !crate::build_info::truthy(Some(board)) {
            return json!({});
        }
        let serial = serial.or(self.shown_serial.as_deref());
        let uid = board.get("uid").and_then(Value::as_str);
        let empty = json!({});
        let keybard = uid
            .and_then(|u| self.pointing_looks.get(u))
            .unwrap_or(&empty);
        let sent = uid
            .and_then(|u| self.look_times.get(u))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let mine = serial
            .filter(|s| !s.is_empty())
            .and_then(|s| self.board_balls.get(s))
            .unwrap_or(&empty);
        let mut look = Map::new();
        for side in ["left", "right"] {
            let at = mine
                .get(format!("{side}At"))
                .or(mine.get("at"))
                .and_then(Value::as_f64);
            let ball = if mine.get(side).is_some() && at.is_some_and(|at| at >= sent) {
                mine.get(side)
            } else {
                keybard.get(side).or(mine.get(side))
            };
            if crate::build_info::truthy(ball) {
                look.insert(side.into(), ball.unwrap().clone());
            }
        }
        look.insert("gloss".into(), json!(BALL_GLOSS));
        look.insert("sparkle".into(), json!(BALL_SPARKLE));
        Value::Object(look)
    }

    /// What Keybard reads from /api/host/state. The board is left out when the page already
    /// has this layout revision.
    pub fn snapshot(&self, known_layout: Option<i64>) -> Value {
        let board = if known_layout != Some(self.layout_revision) {
            self.board.clone()
        } else {
            Value::Null
        };
        json!({
            "apiVersion": 1, "config": self.config, "revision": self.revision,
            "layoutRevision": self.layout_revision, "board": board,
            "status": self.status, "devices": self.devices, "selectedDevice": self.selected_device,
            "boards": self.boards, "follow": self.follow, "pointingDevice": self.pointing_device,
            "paused": self.paused, "active": self.active, "default": self.default, "valid": self.valid,
            "modifiers": self.modifiers, "modifiersFromBoard": self.modifiers_reported,
            "pointingLook": self.pointing_look(None, None), "practiceHidden": self.practice_hidden,
            "practiceTarget": self.practice_target, "pressed": self.pressed,
            "matrixAvailable": self.matrix_available, "visible": self.visible, "session": self.session,
            "osLayout": self.os_layout,
        })
    }
}

/// JSON exactly as Python's `json.dumps` writes it: `", "` and `": "` separators, every
/// character outside printable ASCII escaped (so the file is ASCII whatever the reader's
/// locale), and floats in Python's `repr` form.
pub fn python_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(value, &mut out);
    out
}

fn write_python_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => out.push_str(&python_float(f)),
            _ => out.push_str(&n.to_string()),
        },
        Value::String(s) => write_python_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_python_string(k, out);
                out.push_str(": ");
                write_python_json(v, out);
            }
            out.push('}');
        }
    }
}

fn write_python_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            ' '..='~' => out.push(c),
            _ => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
        }
    }
    out.push('"');
}

/// Python's `repr(float)`: the shortest round-trip digits, positional for exponents -4..16,
/// otherwise `d.ddde+XX`.
pub fn python_float(f: f64) -> String {
    if f.is_nan() {
        return "NaN".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let sci = format!("{f:e}");
    let (mantissa, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(m) => ("-", m),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if (-4..16).contains(&exp) {
        if exp >= 0 {
            let int_len = exp as usize + 1;
            let mut d = digits.clone();
            while d.len() < int_len {
                d.push('0');
            }
            let (int, frac) = d.split_at(int_len);
            format!("{sign}{int}.{}", if frac.is_empty() { "0" } else { frac })
        } else {
            format!("{sign}0.{}{digits}", "0".repeat((-exp - 1) as usize))
        }
    } else {
        let (first, rest) = digits.split_at(1);
        let mantissa = if rest.is_empty() {
            first.to_string()
        } else {
            format!("{first}.{rest}")
        };
        format!(
            "{sign}{mantissa}e{}{:02}",
            if exp < 0 { '-' } else { '+' },
            exp.abs()
        )
    }
}
