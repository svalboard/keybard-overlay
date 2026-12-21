//! Validated layout snapshots and QMK layer resolution; independent of UI/HID.
//! Port of `keybard_host/device/model.py`, plus `serialize_profile` from `state.py`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::geometry::{KEYS, Key};

pub const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

/// One keymap entry: a 16-bit QMK keycode, as boards report, or a name from a layout file.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Keycode {
    Code(u16),
    Name(String),
}

impl Keycode {
    pub fn is_transparent(&self) -> bool {
        match self {
            Keycode::Code(c) => *c == 1,
            Keycode::Name(n) => matches!(n.as_str(), "KC_TRNS" | "KC_TRANSPARENT" | "_______"),
        }
    }

    pub fn is_disabled(&self) -> bool {
        match self {
            Keycode::Code(c) => *c == 0,
            Keycode::Name(n) => matches!(n.as_str(), "KC_NO" | "XXXXXXX"),
        }
    }

    /// As Python's `str(code)`: the number in decimal, or the name.
    pub fn key_string(&self) -> String {
        match self {
            Keycode::Code(c) => c.to_string(),
            Keycode::Name(n) => n.clone(),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Keycode::Code(c) => json!(c),
            Keycode::Name(n) => json!(n),
        }
    }
}

impl From<u16> for Keycode {
    fn from(code: u16) -> Self {
        Keycode::Code(code)
    }
}

impl From<&str> for Keycode {
    fn from(name: &str) -> Self {
        Keycode::Name(name.to_string())
    }
}

/// One layer: 10 matrix rows of 6 columns.
pub type Layer = Vec<Vec<Keycode>>;

/// A validated layout snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub uid: Option<u64>,
    pub layers: Vec<Layer>,
    pub fingerprint: String,
    pub demo: bool,
    pub keys: Vec<Key>,
    pub layer_names: BTreeMap<usize, String>,
    pub code_labels: BTreeMap<u16, String>,
    pub from_board: bool,
    /// Each hand's pointing module, [("left", Some("trackball")), ("right", None)], when
    /// the board reports it.
    pub pointing: Vec<(String, Option<String>)>,
}

/// Python's `str.isprintable()` for one character: false for control and format
/// characters, separators other than the space, surrogates, private use and
/// noncharacters. (Unassigned code points, which Python also rejects, pass here.)
pub fn is_printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_control() || c.is_whitespace() {
        return false; // Cc, Zs, Zl, Zp
    }
    let u = c as u32;
    let format = matches!(u,
        0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x0890..=0x0891 | 0x08E2 | 0x180E
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF
        | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F);
    let private = matches!(u, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD);
    let nonchar = (0xFDD0..=0xFDEF).contains(&u) || (u & 0xFFFE) == 0xFFFE;
    !(format || private || nonchar)
}

/// Python's `str.isprintable()`.
pub fn str_printable(s: &str) -> bool {
    s.chars().all(is_printable)
}

fn value_error(message: &str) -> String {
    message.to_string()
}

/// `json.dumps(value, separators=(",", ":"))` as Python writes it (ASCII only).
pub(crate) fn python_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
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
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                python_json(&Value::String(k.clone()), out);
                out.push(':');
                python_json(v, out);
            }
            out.push('}');
        }
    }
}

fn layers_json(layers: &[Layer]) -> Value {
    Value::Array(
        layers
            .iter()
            .map(|layer| {
                Value::Array(
                    layer
                        .iter()
                        .map(|row| Value::Array(row.iter().map(Keycode::to_json).collect()))
                        .collect(),
                )
            })
            .collect(),
    )
}

/// The layout fingerprint: SHA-256 of the layers as compact Python JSON.
pub fn fingerprint(layers: &[Layer]) -> String {
    let mut text = String::new();
    python_json(&layers_json(layers), &mut text);
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl Profile {
    /// A profile with the defaults for everything but the layout.
    pub fn new(name: impl Into<String>, uid: Option<u64>, layers: Vec<Layer>) -> Profile {
        let fingerprint = fingerprint(&layers);
        Profile {
            name: name.into(),
            uid,
            layers,
            fingerprint,
            demo: false,
            keys: KEYS.clone(),
            layer_names: BTreeMap::new(),
            code_labels: BTreeMap::new(),
            from_board: false,
            pointing: Vec::new(),
        }
    }

    pub fn label(&self, code: &Keycode) -> String {
        if let Keycode::Code(c) = code
            && let Some(label) = self.code_labels.get(c)
        {
            return label.clone();
        }
        legend(code)
    }

    pub fn layer_name(&self, index: usize) -> String {
        self.layer_names
            .get(&index)
            .cloned()
            .unwrap_or_else(|| format!("Layer {index}"))
    }

    /// Validates a Svalboard .svil/.vil JSON object.
    pub fn parse(data: &Value, name: &str) -> Result<Profile, String> {
        let Value::Object(data) = data else {
            return Err(value_error("Expected a Svalboard .svil/.vil JSON object"));
        };
        let layers = match data.get("layout") {
            Some(Value::Array(layers)) if (1..=32).contains(&layers.len()) => layers,
            _ => return Err(value_error("Layout must contain 1–32 layers")),
        };
        let mut parsed: Vec<Layer> = Vec::with_capacity(layers.len());
        for layer in layers {
            let rows = match layer {
                Value::Array(rows) if rows.len() == 10 => rows,
                _ => {
                    return Err(value_error(
                        "Svalboard layouts must have 10 matrix rows per layer",
                    ));
                }
            };
            let mut parsed_layer = Vec::with_capacity(10);
            for row in rows {
                let codes = match row {
                    Value::Array(codes) if codes.len() == 6 => codes,
                    _ => return Err(value_error("Svalboard layouts must have 6 columns per row")),
                };
                let mut parsed_row = Vec::with_capacity(6);
                for code in codes {
                    match code {
                        Value::Number(n) if n.as_u64().is_some_and(|c| c <= 65535) => {
                            parsed_row.push(Keycode::Code(n.as_u64().unwrap() as u16));
                        }
                        Value::String(s)
                            if (1..=96).contains(&s.chars().count()) && str_printable(s) =>
                        {
                            parsed_row.push(Keycode::Name(s.clone()));
                        }
                        _ => {
                            return Err(value_error(
                                "Keycodes must be 16-bit integers or short printable strings",
                            ));
                        }
                    }
                }
                parsed_layer.push(parsed_row);
            }
            parsed.push(parsed_layer);
        }
        let uid = match data.get("uid") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let (digits, radix) = match s.strip_prefix("0x") {
                    Some(hex) if !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit()) => {
                        (hex, 16)
                    }
                    _ if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) => (s.as_str(), 10),
                    _ => {
                        return Err(value_error(
                            "UID must be a decimal integer or a 0x-prefixed hex string",
                        ));
                    }
                };
                let digits = digits.trim_start_matches('0');
                let digits = if digits.is_empty() { "0" } else { digits };
                match u64::from_str_radix(digits, radix) {
                    Ok(uid) => Some(uid),
                    Err(_) => return Err(value_error("UID must be an unsigned 64-bit integer")),
                }
            }
            Some(Value::Number(n)) if n.is_u64() => n.as_u64(),
            Some(_) => return Err(value_error("UID must be an unsigned 64-bit integer")),
        };
        // Hash the layout as given: Python's json.dumps of the original lists.
        let mut text = String::new();
        python_json(&Value::Array(layers.clone()), &mut text);
        let digest = Sha256::digest(text.as_bytes());
        let mut profile = Profile::new(name, uid, parsed);
        profile.fingerprint = digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok(profile)
    }

    /// Reads and validates a layout file.
    pub fn load(path: &std::path::Path) -> Result<Profile, String> {
        use std::io::Read;
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        file.take(MAX_FILE_BYTES as u64 + 1)
            .read_to_end(&mut raw)
            .map_err(|e| e.to_string())?;
        if raw.len() > MAX_FILE_BYTES {
            return Err(value_error("Layout file exceeds 4 MiB"));
        }
        let data: Value =
            serde_json::from_slice(&raw).map_err(|_| value_error("Layout is not valid JSON"))?;
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        Profile::parse(&data, &stem)
    }

    /// Return (binding, source layer). Unknown active layers invalidate the view.
    pub fn resolve(
        &self,
        row: usize,
        col: usize,
        active: u32,
        default: u32,
    ) -> Result<(Keycode, usize), String> {
        let mask = u64::from(active | default);
        if mask >= 1u64 << self.layers.len() {
            return Err(value_error(
                "Device reports a layer missing from this layout snapshot",
            ));
        }
        for layer in (0..self.layers.len()).rev() {
            if mask & (1 << layer) != 0 {
                let code = &self.layers[layer][row][col];
                if !code.is_transparent() {
                    return Ok((code.clone(), layer));
                }
            }
        }
        // QMK falls back to layer zero even with an empty default mask.
        Ok((self.layers[0][row][col].clone(), 0))
    }
}

/// QMK keycodes (the Sval v2/v3 numbering numeric_legend reads) for the names demo_profile uses.
pub fn demo_code(name: &str) -> u16 {
    static CODES: LazyLock<BTreeMap<String, u16>> = LazyLock::new(|| {
        let mut codes: BTreeMap<String, u16> = [
            ("KC_NO", 0),
            ("KC_TRNS", 1),
            ("KC_ENTER", 40),
            ("KC_ESC", 41),
            ("KC_BSPC", 42),
            ("KC_TAB", 43),
            ("KC_SPACE", 44),
            ("KC_;", 51),
            ("KC_/", 56),
            ("KC_CAPS", 57),
            ("KC_HOME", 74),
            ("KC_PGUP", 75),
            ("KC_DELETE", 76),
            ("KC_END", 77),
            ("KC_PGDN", 78),
            ("KC_RIGHT", 79),
            ("KC_LEFT", 80),
            ("KC_DOWN", 81),
            ("KC_UP", 82),
            ("KC_LCTRL", 0xE0),
            ("KC_LSHIFT", 0xE1),
            ("KC_LALT", 0xE2),
            ("KC_RGUI", 0xE7),
            ("LT(1,KC_ENTER)", 0x4000 | (1 << 8) | 40),
            ("MO(1)", 0x5221),
            ("MO(2)", 0x5222),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        for (i, c) in "ABCDEFGHIJKLMNOPQRSTUVWXYZ".chars().enumerate() {
            codes.insert(format!("KC_{c}"), 4 + i as u16);
        }
        for (i, c) in "1234567890".chars().enumerate() {
            codes.insert(format!("KC_{c}"), 30 + i as u16);
        }
        codes
    });
    CODES[name]
}

/// Purpose-built illustration; deliberately not a factory Svalboard keymap.
pub fn demo_profile() -> Profile {
    let names = |n: &str| vec![n.to_string(); 6];
    let mut base: Vec<Vec<String>> = (0..10).map(|_| names("KC_NO")).collect();
    let rows = [4, 3, 2, 1, 6, 7, 8, 9];
    let letters = [
        "ZAQX1", "XSWD2", "CDEF3", "VFRG4", "MHUJ5", "KJIK6", "LOOL7", "P;P/8",
    ];
    for (row, letters) in rows.iter().zip(letters) {
        for (col, c) in letters.chars().enumerate() {
            base[*row][col] = format!("KC_{c}");
        }
    }
    base[0] = [
        "KC_LCTRL",
        "KC_TAB",
        "KC_LSHIFT",
        "LT(1,KC_ENTER)",
        "KC_ESC",
        "KC_CAPS",
    ]
    .map(String::from)
    .to_vec();
    base[5] = [
        "KC_LALT", "KC_BSPC", "MO(1)", "KC_SPACE", "MO(2)", "KC_RGUI",
    ]
    .map(String::from)
    .to_vec();
    let mut nav: Vec<Vec<String>> = (0..10).map(|_| names("KC_TRNS")).collect();
    for (col, n) in ["KC_DOWN", "KC_RIGHT", "KC_HOME", "KC_UP", "KC_LEFT"]
        .iter()
        .enumerate()
    {
        nav[6][col] = n.to_string();
    }
    for (col, n) in ["KC_PGDN", "KC_END", "KC_DELETE", "KC_PGUP", "KC_BSPC"]
        .iter()
        .enumerate()
    {
        nav[7][col] = n.to_string();
    }
    let mut numbers: Vec<Vec<String>> = (0..10).map(|_| names("KC_TRNS")).collect();
    for (row, codes) in numbers.iter_mut().enumerate().take(5).skip(1) {
        for (col, code) in codes.iter_mut().take(5).enumerate() {
            *code = format!("KC_{}", (row + col) % 10);
        }
    }
    // Boards report numeric keycodes, and Keybard's renderer names numbers only: a name
    // string here would be drawn raw ("0xKC_D"). Encode the illustration the same way.
    let layers: Vec<Value> = [base, nav, numbers]
        .iter()
        .map(|layer| {
            json!(
                layer
                    .iter()
                    .map(|row| row.iter().map(|c| demo_code(c)).collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            )
        })
        .collect();
    let mut profile = Profile::parse(&json!({"layout": layers}), "Illustration · not your keymap")
        .expect("the illustration is a valid layout");
    profile.demo = true;
    profile
}

fn names(key: &str) -> Option<&'static str> {
    Some(match key {
        "SPACE" => "Space",
        "ENTER" | "ENT" => "Enter",
        "ESCAPE" | "ESC" => "Esc",
        "BSPACE" | "BSPC" => "Bksp",
        "TAB" => "Tab",
        "DELETE" | "DEL" => "Del",
        "LEFT" => "←",
        "RIGHT" => "→",
        "UP" => "↑",
        "DOWN" => "↓",
        "HOME" => "Home",
        "END" => "End",
        "PGDOWN" | "PGDN" => "PgDn",
        "PGUP" => "PgUp",
        "CAPSLOCK" | "CAPS" => "Caps",
        "LCTRL" | "LCTL" | "RCTRL" | "RCTL" => "Ctrl",
        "LSHIFT" | "LSFT" | "RSHIFT" | "RSFT" => "Shift",
        "LALT" | "RALT" => "Alt",
        "LGUI" | "RGUI" => "GUI",
        "MINUS" => "−",
        "EQUAL" => "=",
        "LBRACKET" => "[",
        "RBRACKET" => "]",
        "BSLASH" => "\\",
        "SCOLON" => ";",
        "QUOTE" => "'",
        "GRAVE" => "`",
        "COMMA" => ",",
        "DOT" => ".",
        "SLASH" => "/",
        "DQUO" => "\"",
        "COLN" => ":",
        "EXLM" => "!",
        "AT" => "@",
        "HASH" => "#",
        "DLR" => "$",
        "PERC" => "%",
        "CIRC" => "^",
        "AMPR" => "&",
        "ASTR" => "*",
        "PLUS" => "+",
        _ => return None,
    })
}

static LT_RE: LazyLock<regex_lite::Regex> =
    LazyLock::new(|| regex_lite::Regex::new(r"^(?:LT\((\d+),\s*(.+)\)|LT(\d+)\((.+)\))$").unwrap());
static MOD_TAP_RE: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
    regex_lite::Regex::new(r"^([LR](?:CTL|CTRL|SFT|SHIFT|ALT|GUI))_T\((.+)\)$").unwrap()
});

/// A key's legend: numbers as the Sval firmware encodes them, names as QMK writes them.
pub fn legend(code: &Keycode) -> String {
    if code.is_transparent() {
        return "▽".to_string();
    }
    if code.is_disabled() {
        return "—".to_string();
    }
    let name = match code {
        Keycode::Code(c) => return numeric_legend(*c),
        Keycode::Name(n) => n.as_str(),
    };
    if let Some(rest) = name.strip_prefix("KC_") {
        return names(rest).unwrap_or(rest).to_string();
    }
    if let Some(m) = LT_RE.captures(name) {
        let (layer, tap) = match (m.get(1), m.get(2)) {
            (Some(l), Some(t)) => (l.as_str(), t.as_str()),
            _ => (m.get(3).unwrap().as_str(), m.get(4).unwrap().as_str()),
        };
        return format!("{}\nL{layer} hold", legend(&Keycode::from(tap)));
    }
    if let Some(m) = MOD_TAP_RE.captures(name) {
        let modifier = &m[1];
        return format!(
            "{}\n{} hold",
            legend(&Keycode::from(&m[2])),
            names(modifier).unwrap_or(modifier)
        );
    }
    name.to_string() // Unknown behavior stays explicit; never guess its output.
}

fn legend_num(code: u16) -> String {
    legend(&Keycode::Code(code))
}

/// QMK keycode encoding used by the supported Sval v2/v3 firmware family.
/// Preserve unknown values as hex instead of guessing custom behaviors.
pub fn numeric_legend(code: u16) -> String {
    let fixed = match code {
        4..=29 => return ((b'A' + (code - 4) as u8) as char).to_string(),
        30..=38 => return ((b'1' + (code - 30) as u8) as char).to_string(),
        39 => "0",
        40 => "Enter",
        41 => "Esc",
        42 => "Bksp",
        43 => "Tab",
        44 => "Space",
        79 => "→",
        80 => "←",
        81 => "↓",
        82 => "↑",
        45 => "−",
        46 => "=",
        47 => "[",
        48 => "]",
        49 => "\\",
        50 => "#",
        51 => ";",
        52 => "'",
        53 => "`",
        54 => ",",
        55 => ".",
        56 => "/",
        57 => "Caps",
        70 => "PrtSc",
        71 => "Scroll",
        72 => "Pause",
        73 => "Ins",
        74 => "Home",
        75 => "PgUp",
        76 => "Del",
        77 => "End",
        78 => "PgDn",
        83 => "NumLk",
        84 => "KP /",
        85 => "KP *",
        86 => "KP −",
        87 => "KP +",
        88 => "KP Enter",
        98 => "KP 0",
        99 => "KP .",
        101 => "Menu",
        103 => "KP =",
        0xE0 => "Ctrl",
        0xE1 => "Shift",
        0xE2 => "Alt",
        0xE3 => "GUI",
        0xE4 => "R Ctrl",
        0xE5 => "R Shift",
        0xE6 => "R Alt",
        0xE7 => "R GUI",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.to_string();
    }
    if (58..=69).contains(&code) {
        return format!("F{}", code - 57);
    }
    if (104..=115).contains(&code) {
        return format!("F{}", code - 91);
    }
    if (89..=97).contains(&code) {
        return format!("KP {}", code - 88);
    }
    if (0x0100..=0x1FFF).contains(&code) {
        return format!("{}+{}", modifiers(code >> 8), legend_num(code & 255));
    }
    if (0x2000..=0x3FFF).contains(&code) {
        return format!(
            "{}\n{} hold",
            legend_num(code & 255),
            modifiers((code >> 8) & 31)
        );
    }
    if (0x4000..=0x4FFF).contains(&code) {
        return format!("{}\nL{} hold", legend_num(code & 255), (code >> 8) & 15);
    }
    for (start, name) in [
        (0x5200, "TO"),
        (0x5220, "MO"),
        (0x5240, "DF"),
        (0x5260, "TG"),
        (0x5280, "OSL"),
        (0x52C0, "TT"),
    ] {
        if (start..=start + 31).contains(&code) {
            return format!("{name}({})", code - start);
        }
    }
    if (0x52A0..=0x52BF).contains(&code) {
        return format!("OSM {}", modifiers(code & 31));
    }
    if (0x5700..=0x57FF).contains(&code) {
        return format!("TD({})", code - 0x5700);
    }
    if (0x7700..=0x777F).contains(&code) {
        return format!("Macro {}", code - 0x7700);
    }
    if (0x7680..=0x76FF).contains(&code) {
        return format!("Macro {}", code - 0x7680 + 128);
    }
    format!("0x{code:04X}")
}

/// Modifier bits as names: 1 Ctrl, 2 Shift, 4 Alt, 8 GUI, 16 the right-hand ones.
pub fn modifiers(bits: u16) -> String {
    let side = if bits & 16 != 0 { "R " } else { "" };
    let names: Vec<String> = [(1, "Ctrl"), (2, "Shift"), (4, "Alt"), (8, "GUI")]
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, name)| format!("{side}{name}"))
        .collect();
    if names.is_empty() {
        "None".to_string()
    } else {
        names.join("+")
    }
}

/// The profile as the web page receives it (state.py's `serialize_profile`).
pub fn serialize_profile(profile: &Profile) -> Value {
    let mut out = Map::new();
    out.insert("name".into(), json!(profile.name));
    // String UIDs retain all 64 bits across JSON/JavaScript.
    out.insert(
        "uid".into(),
        json!(
            profile
                .uid
                .map_or_else(|| "None".to_string(), |u| u.to_string())
        ),
    );
    out.insert("fingerprint".into(), json!(profile.fingerprint));
    out.insert("rows".into(), json!(10));
    out.insert("cols".into(), json!(6));
    out.insert(
        "keymap".into(),
        Value::Array(
            profile
                .layers
                .iter()
                .map(|layer| Value::Array(layer.iter().flatten().map(Keycode::to_json).collect()))
                .collect(),
        ),
    );
    let mut keylayout = Map::new();
    for k in &profile.keys {
        keylayout.insert(
            (u32::from(k.row) * 6 + u32::from(k.col)).to_string(),
            json!({"row": k.row, "col": k.col, "x": k.x, "y": k.y, "w": k.w, "h": k.h}),
        );
    }
    out.insert("keylayout".into(), Value::Object(keylayout));
    let mut layer = Map::new();
    for i in 0..profile.layers.len() {
        layer.insert(i.to_string(), json!(profile.layer_name(i)));
    }
    out.insert("cosmetic".into(), json!({"layer": Value::Object(layer)}));
    let mut labels = Map::new();
    for code in profile.layers.iter().flatten().flatten() {
        // As a dict comprehension: first position, last value.
        labels.insert(code.key_string(), json!(profile.label(code)));
    }
    out.insert("trainerLabels".into(), Value::Object(labels));
    let mut pointing = Map::new();
    for (side, kind) in &profile.pointing {
        pointing.insert(
            side.clone(),
            kind.as_ref().map_or(Value::Null, |k| json!(k)),
        );
    }
    out.insert("pointing".into(), Value::Object(pointing));
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_encoded_behaviors_and_unknown_values() {
        let expected: [(u16, &str); 15] = [
            (0x2104, "A\nCtrl hold"),
            (0x3104, "A\nR Ctrl hold"),
            (0x0104, "Ctrl+A"),
            (0x5223, "MO(3)"),
            (0x5242, "DF(2)"),
            (0x52A2, "OSM Shift"),
            (0x7680, "Macro 128"),
            (0xFFFF, "0xFFFF"),
            (0x002D, "−"),
            (0x003A, "F1"),
            (0x0073, "F24"),
            (0, "—"),
            (1, "▽"),
            (0x4128, "Enter\nL1 hold"),
            (39, "0"),
        ];
        for (code, label) in expected {
            assert_eq!(legend(&Keycode::Code(code)), label, "{code:#x}");
        }
    }

    #[test]
    fn named_legends() {
        for (name, label) in [
            ("KC_TRNS", "▽"),
            ("_______", "▽"),
            ("XXXXXXX", "—"),
            ("KC_ENTER", "Enter"),
            ("KC_Q", "Q"),
            ("LT(1,KC_ENTER)", "Enter\nL1 hold"),
            ("LT2(KC_SPACE)", "Space\nL2 hold"),
            ("LCTL_T(KC_A)", "A\nCtrl hold"),
            ("RSFT_T(KC_ESC)", "Esc\nShift hold"),
            ("QK_BOOT", "QK_BOOT"),
        ] {
            assert_eq!(legend(&Keycode::from(name)), label, "{name}");
        }
    }

    fn grid(code: Value, rows: usize, cols: usize) -> Value {
        json!(vec![vec![code; cols]; rows])
    }

    #[test]
    fn parse_validates_and_fingerprints_like_python() {
        let layer = json!(vec![vec![4, 5, 6, 7, 8, 9]; 10]);
        let p = Profile::parse(&json!({"uid": "0x10", "layout": [layer]}), "x").unwrap();
        assert_eq!(p.uid, Some(16));
        // hashlib.sha256(json.dumps([[[4,5,6,7,8,9]]*10], separators=(",", ":")).encode())
        let mut text = String::from("[[");
        text.push_str(&["[4,5,6,7,8,9]"; 10].join(","));
        text.push_str("]]");
        let want: String = Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(p.fingerprint, want);
        let mut s = String::new();
        python_json(&json!(["é\u{1F600}\"\n"]), &mut s);
        assert_eq!(s, r#"["\u00e9\ud83d\ude00\"\n"]"#);
        for (bad, message) in [
            (json!([]), "Expected a Svalboard .svil/.vil JSON object"),
            (json!({"layout": []}), "Layout must contain 1–32 layers"),
            (
                json!({"layout": [grid(json!(0), 9, 6)]}),
                "Svalboard layouts must have 10 matrix rows per layer",
            ),
            (
                json!({"layout": [grid(json!(0), 10, 5)]}),
                "Svalboard layouts must have 6 columns per row",
            ),
            (
                json!({"layout": [grid(json!(65536), 10, 6)]}),
                "Keycodes must be 16-bit integers or short printable strings",
            ),
            (
                json!({"layout": [grid(json!(true), 10, 6)]}),
                "Keycodes must be 16-bit integers or short printable strings",
            ),
            (
                json!({"layout": [grid(json!("a\u{7}"), 10, 6)]}),
                "Keycodes must be 16-bit integers or short printable strings",
            ),
            (
                json!({"uid": "x1", "layout": [grid(json!(0), 10, 6)]}),
                "UID must be a decimal integer or a 0x-prefixed hex string",
            ),
            (
                json!({"uid": "0x10000000000000000", "layout": [grid(json!(0), 10, 6)]}),
                "UID must be an unsigned 64-bit integer",
            ),
            (
                json!({"uid": -1, "layout": [grid(json!(0), 10, 6)]}),
                "UID must be an unsigned 64-bit integer",
            ),
            (
                json!({"uid": 1.5, "layout": [grid(json!(0), 10, 6)]}),
                "UID must be an unsigned 64-bit integer",
            ),
        ] {
            assert_eq!(Profile::parse(&bad, "x").unwrap_err(), message);
        }
    }

    #[test]
    fn resolve_follows_qmk_layers() {
        let p = demo_profile();
        assert!(p.demo);
        assert_eq!(p.uid, None);
        // Layer 1 (nav) row 6 col 0 is KC_DOWN; transparent elsewhere falls through to base.
        assert_eq!(p.resolve(6, 0, 0b10, 1).unwrap(), (Keycode::Code(81), 1));
        assert_eq!(
            p.resolve(4, 0, 0b10, 1).unwrap(),
            (Keycode::Code(demo_code("KC_Z")), 0)
        );
        assert_eq!(
            p.resolve(4, 0, 0, 0).unwrap(),
            (Keycode::Code(demo_code("KC_Z")), 0)
        );
        assert_eq!(
            p.resolve(0, 0, 0b1000, 1).unwrap_err(),
            "Device reports a layer missing from this layout snapshot"
        );
    }

    #[test]
    fn serialize_profile_matches_state_py() {
        let p = demo_profile();
        let s = serialize_profile(&p);
        let keys: Vec<&str> = s.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "name",
                "uid",
                "fingerprint",
                "rows",
                "cols",
                "keymap",
                "keylayout",
                "cosmetic",
                "trainerLabels",
                "pointing"
            ]
        );
        assert_eq!(s["uid"], "None");
        assert_eq!(s["keymap"][0].as_array().unwrap().len(), 60);
        assert_eq!(s["cosmetic"]["layer"]["2"], "Layer 2");
        assert_eq!(s["trainerLabels"]["16680"], "Enter\nL1 hold");
        assert_eq!(s["keylayout"]["24"]["x"], json!(1.0));
        assert!(
            serde_json::to_string(&s["keylayout"]["24"])
                .unwrap()
                .contains("\"x\":1.0")
        );
    }
}
