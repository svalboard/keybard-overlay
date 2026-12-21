//! A plain-text report for testers: the system and the boards it can see (`--diagnose`).
//!
//! It only enumerates HID devices and opens each Svalboard's Sval collection to check that
//! it can, then closes it again: it never sends anything to a board.

use keybard_overlay_core::hid::HidBackend;
use keybard_overlay_core::protocol::{USAGE, USAGE_PAGE, candidates};
use keybard_overlay_platform::hid_backend::HidapiBackend;
use serde_json::Value;

const SVALBOARD_VID: u16 = 0x303A;

fn system_lines(build: &Value, out: &mut Vec<String>) {
    out.push(format!(
        "Keybard Overlay {} (Keybard {})",
        build["version"].as_str().unwrap_or("dev"),
        build["keybardCommit"].as_str().unwrap_or("unknown")
    ));
    out.push(format!(
        "OS: {} {}",
        std::env::consts::OS,
        std::env::consts::ARCH
    ));
    out.push(format!(
        "Web view: {}",
        tauri::webview_version().unwrap_or_else(|e| format!("not found ({e})"))
    ));
    for name in [
        "XDG_SESSION_TYPE",
        "XDG_CURRENT_DESKTOP",
        "WAYLAND_DISPLAY",
        "DISPLAY",
        "GDK_BACKEND",
    ] {
        if let Ok(value) = std::env::var(name) {
            out.push(format!("{name}={value}"));
        }
    }
}

fn hid_lines(only: Option<&[String]>, out: &mut Vec<String>) {
    let backend = HidapiBackend::new();
    out.push(format!("HID backend: {}", backend.name()));
    let mut devices = match backend.enumerate() {
        Ok(devices) => devices,
        Err(e) => return out.push(format!("HID enumerate failed: {e}")),
    };
    if let Some(only) = only {
        devices.retain(|d| d.serial_number.as_ref().is_some_and(|s| only.contains(s)));
        out.push(format!("Limited to serials: {}", only.join(", ")));
    }
    let ours: Vec<_> = devices
        .iter()
        .filter(|d| d.vendor_id == SVALBOARD_VID)
        .collect();
    out.push(format!(
        "HID interfaces: {}, {} with Svalboard vendor ID 0x{SVALBOARD_VID:04x}",
        devices.len(),
        ours.len()
    ));
    for d in &ours {
        out.push(format!(
            "  {} pid=0x{:04x} usage_page=0x{:04x} usage=0x{:02x} interface={} path={}",
            d.product_string.as_deref().unwrap_or("?"),
            d.product_id,
            d.usage_page,
            d.usage,
            d.interface_number,
            String::from_utf8_lossy(&d.path)
        ));
    }
    let found = candidates(&devices);
    out.push(format!(
        "Sval collections (usage page 0x{USAGE_PAGE:04x}, usage 0x{USAGE:02x}): {}",
        found.len()
    ));
    for d in &found {
        let result = match backend.open(&d.path) {
            Ok(_) => "opens OK".to_string(),
            Err(e) => format!("CANNOT OPEN ({e})"),
        };
        out.push(format!("  {}: {result}", String::from_utf8_lossy(&d.path)));
    }
}

/// Linux: whether App Layers can see the window in front, and website rules the address.
#[cfg(target_os = "linux")]
fn sites_lines(out: &mut Vec<String>) {
    use keybard_overlay_core::gnome;
    use keybard_overlay_platform::linux_apps::LinuxApps;
    let mut apps = LinuxApps::new();
    out.push(format!("window source: {:?}", apps.desktop()));
    if let Some(state) = apps.gnome_status() {
        let env = |name: &str| std::env::var(name).ok();
        let version = |v: Option<i64>| v.map_or("none".to_string(), |v| v.to_string());
        out.push(format!(
            "GNOME extension: {state} (installed version {}, bundled {})",
            version(gnome::installed_version(&env)),
            version(gnome::bundled_version())
        ));
        if state != "active" {
            out.push(format!("  {}", gnome::line(state)));
        }
    }
    let (state, reason) = apps.sites_status();
    out.push(match reason {
        Some(reason) => format!("AT-SPI: {state} ({reason})"),
        None => format!("AT-SPI: {state}"),
    });
}

pub fn report(build: &Value, only: Option<&[String]>) -> String {
    let mut lines = vec!["== System".to_string()];
    system_lines(build, &mut lines);
    #[cfg(target_os = "linux")]
    {
        lines.push("== App Layers".to_string());
        sites_lines(&mut lines);
    }
    lines.push("== Boards".to_string());
    hid_lines(only, &mut lines);
    lines.join("\n") + "\n"
}
