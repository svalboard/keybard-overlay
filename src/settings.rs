//! The app's own few settings, in `overlay-app.json` beside the preferences.
//!
//! Not in `preferences.json`: the Python app shares that file and refuses a config with fields
//! it doesn't know, so anything only this app has lives here.

use serde_json::{Map, Value};
use std::path::Path;

pub fn read(path: &Path) -> Map<String, Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

/// Sets one setting, keeping the others.
pub fn set(path: &Path, name: &str, value: Value) {
    let mut all = read(path);
    all.insert(name.to_string(), value);
    let _ = std::fs::write(path, Value::Object(all).to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_are_kept_one_by_one() {
        let path = std::env::temp_dir().join(format!("kbo-settings-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(read(&path).is_empty());
        set(&path, "updateChannel", json!("unstable"));
        set(&path, "someFlag", json!(true));
        assert_eq!(read(&path).get("updateChannel"), Some(&json!("unstable")));
        assert_eq!(read(&path).get("someFlag"), Some(&json!(true)));
        std::fs::write(&path, "not json").unwrap();
        assert!(read(&path).is_empty());
        let _ = std::fs::remove_file(&path);
    }
}
