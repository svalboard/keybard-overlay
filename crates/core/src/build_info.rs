//! Which release this Overlay is, and which Keybard build it serves (port of `keybard_host/build.py`).
//!
//! Release packaging writes build.json next to the program. An Overlay run from a source
//! checkout has none and reports itself as a development build.

use serde_json::{Map, Value, json};
use std::path::Path;

/// `{"version": release tag or "dev", "keybardCommit": short commit of the bundled Keybard or null, "testBuild": bool}`.
pub fn build_info(path: &Path) -> Value {
    let data = std::fs::read(path)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let empty = Map::new();
    let data = data.as_ref().and_then(Value::as_object).unwrap_or(&empty);
    let version = data
        .get("version")
        .and_then(Value::as_str)
        .filter(|v| (1..=64).contains(&v.chars().count()));
    let commit = data
        .get("keybardCommit")
        .and_then(Value::as_str)
        .filter(|v| (1..=40).contains(&v.chars().count()));
    json!({
        "version": version.unwrap_or("dev"),
        "keybardCommit": commit,
        "testBuild": data.get("testBuild") == Some(&Value::Bool(true)),
    })
}

/// Python's truthiness of a JSON value.
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python's `str()` of a JSON value, for messages (strings bare, the rest as JSON).
pub(crate) fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string(),
    }
}

/// One line that names a build, for the tray menu and messages.
pub fn build_label(info: Option<&Value>) -> String {
    let Some(info) = info.filter(|i| truthy(Some(i))) else {
        return "an older Keybard Overlay".into();
    };
    match info.get("version") {
        None | Some(Value::Null) => return "an older Keybard Overlay".into(),
        Some(Value::String(v)) if v == "unknown" => return "an older Keybard Overlay".into(),
        _ => {}
    }
    let mut label = format!("Keybard Overlay {}", py_str(&info["version"]));
    if truthy(info.get("keybardCommit")) {
        label += &format!(" · Keybard {}", py_str(&info["keybardCommit"]));
    }
    if truthy(info.get("testBuild")) {
        label += " · test build";
    }
    label
}
