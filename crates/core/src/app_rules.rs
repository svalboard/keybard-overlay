//! App rules: the app ID, which app is in front, and when to tell the board.
//! Port of `keybard_host/foreground.py` and `keybard_host/device/app_sender.py`.
//!
//! An app is named by a key: on Windows the program's file name with `.exe` (`notepad.exe`),
//! on macOS the bundle ID (`com.apple.Safari`), on Linux the Wayland app_id or the X11
//! WM_CLASS class (`firefox`). The board stores a 4-byte ID made from the key ([`app_id`]),
//! sent with APP_FOREGROUND (0x40) on every focus change and every [`RESEND`] seconds.

use serde_json::{Value, json};

const FNV_OFFSET: u32 = 0x811C_9DC5;
const FNV_PRIME: u32 = 0x0100_0193;

/// How often the board is told again; it forgets the app 15 s after it last heard.
pub const RESEND: f64 = 5.0;

/// The key as the ID is made from it: spaces and tabs dropped at both ends, ASCII A-Z lowered
/// (nothing else).
pub fn app_key(key: &str) -> String {
    key.trim_matches(|c| c == ' ' || c == '\t')
        .to_ascii_lowercase()
}

/// FNV-1a 32 over the normalized key's UTF-8 bytes. 0 is sent as 1; an empty key is 0 (no app).
pub fn app_id(key: &str) -> u32 {
    let key = app_key(key);
    if key.is_empty() {
        return 0;
    }
    let value = key.bytes().fold(FNV_OFFSET, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(FNV_PRIME)
    });
    if value == 0 { 1 } else { value }
}

/// Pure timing for one connection: whether to send the app in front now.
#[derive(Clone, Debug)]
pub struct AppSender {
    /// The last app ID the board accepted, None before the first.
    pub sent_id: Option<u32>,
    /// The last app ID sent, accepted or not.
    pub tried_id: Option<u32>,
    /// When to say it again.
    pub next_at: f64,
}

impl Default for AppSender {
    fn default() -> Self {
        AppSender {
            sent_id: None,
            tried_id: None,
            next_at: f64::INFINITY,
        }
    }
}

impl AppSender {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether to send `app_id` now. None (the app in front not known yet) sends nothing.
    /// An app the board just refused is tried again only at the next resend.
    pub fn due(&self, app_id: Option<u32>, now: f64) -> bool {
        app_id.is_some() && (app_id != self.tried_id || now >= self.next_at)
    }

    pub fn sent(&mut self, app_id: u32, now: f64, accepted: bool) {
        self.tried_id = Some(app_id);
        self.next_at = now + RESEND;
        if accepted {
            self.sent_id = Some(app_id);
        }
    }
}

/// Which app is in front, and the apps with windows, for one platform.
pub trait AppSource: Send {
    /// (key, display name) of the app in front, or None (a locked screen, no way to ask).
    fn foreground(&mut self) -> Option<(String, String)>;
    /// (key, display name) of the apps with windows, in the order found.
    fn running(&mut self) -> Vec<(String, String)>;
    /// (window, app, title) of the window in front, for site rules: they read a browser's
    /// address bar, and read it again when the title (the tab) changes. The window and title are
    /// None where only the app is known (then site rules use the program).
    fn foreground_window(&mut self) -> (Option<u64>, Option<(String, String)>, Option<String>) {
        (None, self.foreground(), None)
    }
    /// More of the /api/host/apps reply on this platform (Linux: `sites`, and `gnome` on GNOME
    /// on Wayland).
    fn snapshot_extra(&mut self) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
}

/// A platform that can't say: no app in front, no apps.
pub struct NoApps;

impl AppSource for NoApps {
    fn foreground(&mut self) -> Option<(String, String)> {
        None
    }
    fn running(&mut self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// "windows", "macos" or "linux".
pub fn platform_name() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

/// The apps with windows, one per key (as the ID is made), blank keys left out.
pub fn running_apps(source: &mut dyn AppSource) -> Vec<(String, String)> {
    let mut seen = std::collections::HashSet::new();
    source
        .running()
        .into_iter()
        .filter(|(key, _)| {
            let normalized = app_key(key);
            !normalized.is_empty() && seen.insert(normalized)
        })
        .collect()
}

/// The `/api/host/apps` reply.
pub fn apps_snapshot(source: &mut dyn AppSource, platform: &str) -> Value {
    let front = source.foreground();
    let apps: Vec<Value> = running_apps(source)
        .into_iter()
        .map(|(key, name)| json!({"key": key, "name": name}))
        .collect();
    let mut out = json!({
        "platform": platform,
        "foreground": front.map(|(key, name)| json!({"key": key, "name": name})),
        "apps": apps,
    });
    for (key, value) in source.snapshot_extra() {
        out[key] = value;
    }
    out
}

// ---------------------------------------------------------------- Linux

/// How the app in front is found on this Linux desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinuxDesktop {
    /// sway (and i3-compatible compositors with `swaymsg`): the tree's focused window.
    Sway,
    /// Hyprland: `hyprctl activewindow`.
    Hyprland,
    /// KDE Plasma on Wayland, through the `kdotool` program (it asks KWin).
    Kde,
    /// An X11 session: the root window's `_NET_ACTIVE_WINDOW` and the window's `WM_CLASS`.
    X11,
    /// GNOME on Wayland, through Keybard Overlay's own GNOME Shell extension (gnome.rs), while it
    /// runs; no app is in front without it.
    Gnome,
    /// Any other Wayland desktop: it tells no other app which window is in front, so no app is
    /// ever in front.
    Unsupported,
}

/// Which way to ask, from the session's environment and the programs on the PATH. XWayland's
/// `_NET_ACTIVE_WINDOW` goes stale while a Wayland window is in front, so a Wayland session
/// never uses X11.
pub fn linux_desktop(
    env: &dyn Fn(&str) -> Option<String>,
    has: &dyn Fn(&str) -> bool,
) -> LinuxDesktop {
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    if set("SWAYSOCK") && has("swaymsg") {
        return LinuxDesktop::Sway;
    }
    if set("HYPRLAND_INSTANCE_SIGNATURE") && has("hyprctl") {
        return LinuxDesktop::Hyprland;
    }
    let wayland = set("WAYLAND_DISPLAY") || env("XDG_SESSION_TYPE").as_deref() == Some("wayland");
    if wayland {
        let kde = env("XDG_CURRENT_DESKTOP")
            .is_some_and(|d| d.split(':').any(|p| p.eq_ignore_ascii_case("KDE")));
        if kde && has("kdotool") {
            return LinuxDesktop::Kde;
        }
        if crate::gnome::is_gnome_wayland(env) {
            return LinuxDesktop::Gnome;
        }
        return LinuxDesktop::Unsupported;
    }
    if set("DISPLAY") {
        LinuxDesktop::X11
    } else {
        LinuxDesktop::Unsupported
    }
}

/// A sway window's key: its Wayland `app_id`, or the X11 class of an XWayland window.
fn sway_key(node: &Value) -> Option<String> {
    node.get("app_id")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .or_else(|| {
            node.pointer("/window_properties/class")
                .and_then(Value::as_str)
                .filter(|k| !k.is_empty())
        })
        .map(str::to_string)
}

/// The windows in a `swaymsg -t get_tree -r` reply, as (key, focused).
pub fn sway_windows(tree: &Value) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut stack = vec![tree];
    while let Some(node) = stack.pop() {
        if node.get("pid").is_some_and(|p| !p.is_null())
            && let Some(key) = sway_key(node)
        {
            out.push((
                key,
                node.get("focused")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ));
        }
        for list in ["floating_nodes", "nodes"] {
            if let Some(children) = node.get(list).and_then(Value::as_array) {
                stack.extend(children.iter().rev());
            }
        }
    }
    out
}

/// The focused window in a `swaymsg -t get_tree -r` reply, for site rules: (window ID, key,
/// title).
pub fn sway_focused(tree: &Value) -> Option<(u64, String, String)> {
    let mut stack = vec![tree];
    while let Some(node) = stack.pop() {
        if node.get("focused").and_then(Value::as_bool) == Some(true)
            && node.get("pid").is_some_and(|p| !p.is_null())
            && let Some(key) = sway_key(node)
        {
            let id = node.get("id").and_then(Value::as_u64).unwrap_or(0);
            let title = node
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return Some((id, key, title));
        }
        for list in ["floating_nodes", "nodes"] {
            if let Some(children) = node.get(list).and_then(Value::as_array) {
                stack.extend(children.iter());
            }
        }
    }
    None
}

/// `hyprctl activewindow -j`, for site rules: (window address, title).
pub fn hyprland_active_window(value: &Value) -> (Option<u64>, Option<String>) {
    let address = value
        .get("address")
        .and_then(Value::as_str)
        .and_then(|a| u64::from_str_radix(a.trim_start_matches("0x"), 16).ok())
        .filter(|a| *a != 0);
    (
        address,
        value
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_string),
    )
}

/// `hyprctl activewindow -j`: (class, initial title or class). `class` is the Wayland app_id
/// (or the X11 class under XWayland).
pub fn hyprland_active(value: &Value) -> Option<(String, String)> {
    let key = value
        .get("class")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())?;
    let name = value
        .get("initialTitle")
        .and_then(Value::as_str)
        .filter(|n| !n.is_empty())
        .unwrap_or(key);
    Some((key.to_string(), name.to_string()))
}

/// `hyprctl clients -j`: the classes.
pub fn hyprland_clients(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|c| {
                    c.get("class")
                        .and_then(Value::as_str)
                        .filter(|k| !k.is_empty())
                })
                .map(|k| (k.to_string(), k.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_vectors() {
        assert_eq!(app_id("notepad.exe"), 0xB884_A32C);
        assert_eq!(app_id("Notepad.EXE"), 0xB884_A32C);
        assert_eq!(app_id("chrome.exe"), 0xFC0C_788D);
        assert_eq!(app_id("com.apple.Safari"), 0xECE5_37F6);
        assert_eq!(app_id("firefox"), 0xF4D4_D03A);
    }

    #[test]
    fn empty_is_no_app_and_only_ascii_is_lowered() {
        assert_eq!(app_id(""), 0);
        assert_eq!(app_id(" \t "), 0);
        assert_eq!(app_id(" \tNotepad.exe\t "), app_id("notepad.exe"));
        assert_eq!(app_key("ÉDITEUR.exe"), "Éditeur.exe");
        assert_eq!(app_key("a\nb"), "a\nb");
    }

    #[test]
    fn sender_timing() {
        let mut s = AppSender::new();
        assert!(!s.due(None, 0.0));
        assert!(s.due(Some(5), 0.0));
        s.sent(5, 0.0, true);
        assert!(!s.due(Some(5), RESEND - 0.01));
        assert!(s.due(Some(5), RESEND));
        assert!(s.due(Some(6), 1.0));
        let mut refused = AppSender::new();
        refused.sent(5, 0.0, false);
        assert_eq!(refused.sent_id, None);
        assert!(!refused.due(Some(5), 1.0));
    }

    struct Fake;
    impl AppSource for Fake {
        fn foreground(&mut self) -> Option<(String, String)> {
            Some(("notepad.exe".into(), "Notepad".into()))
        }
        fn running(&mut self) -> Vec<(String, String)> {
            vec![
                ("Code.exe".into(), "Visual Studio Code".into()),
                ("code.exe".into(), "again".into()),
                ("".into(), "blank".into()),
            ]
        }
    }

    #[test]
    fn snapshot_shape() {
        assert_eq!(
            apps_snapshot(&mut Fake, "windows"),
            json!({"platform": "windows", "foreground": {"key": "notepad.exe", "name": "Notepad"},
                   "apps": [{"key": "Code.exe", "name": "Visual Studio Code"}]})
        );
        assert_eq!(
            apps_snapshot(&mut NoApps, "linux"),
            json!({"platform": "linux", "foreground": null, "apps": []})
        );
    }

    #[test]
    fn front_window_details_on_sway_and_hyprland() {
        let tree = serde_json::json!({"id": 1, "nodes": [
            {"id": 4, "pid": 10, "app_id": "foot", "name": "term", "focused": false},
            {"id": 7, "pid": 11, "app_id": null, "window_properties": {"class": "Google-chrome"}, "name": "Page - Google Chrome", "focused": true},
        ]});
        assert_eq!(
            sway_focused(&tree),
            Some((
                7,
                "Google-chrome".to_string(),
                "Page - Google Chrome".to_string()
            ))
        );
        assert_eq!(
            sway_focused(&serde_json::json!({"id": 1, "nodes": []})),
            None
        );
        let active = serde_json::json!({"address": "0x55d0a1b2c3d0", "class": "firefox", "title": "Page \u{2014} Mozilla Firefox"});
        assert_eq!(
            hyprland_active_window(&active),
            (
                Some(0x55d0_a1b2_c3d0),
                Some("Page \u{2014} Mozilla Firefox".to_string())
            )
        );
        assert_eq!(hyprland_active_window(&serde_json::json!({})), (None, None));
    }

    #[test]
    fn linux_desktops_from_the_session() {
        let pick = |vars: &[(&str, &str)], tools: &[&str]| {
            let vars: Vec<(String, String)> = vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let tools: Vec<String> = tools.iter().map(|t| t.to_string()).collect();
            linux_desktop(
                &|name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()),
                &|tool| tools.iter().any(|t| t == tool),
            )
        };
        assert_eq!(pick(&[("DISPLAY", ":0")], &[]), LinuxDesktop::X11);
        assert_eq!(
            pick(&[("DISPLAY", ":0"), ("XDG_SESSION_TYPE", "x11")], &[]),
            LinuxDesktop::X11
        );
        assert_eq!(
            pick(
                &[("SWAYSOCK", "/run/s"), ("WAYLAND_DISPLAY", "wayland-1")],
                &["swaymsg"]
            ),
            LinuxDesktop::Sway
        );
        assert_eq!(
            pick(
                &[("SWAYSOCK", "/run/s"), ("WAYLAND_DISPLAY", "wayland-1")],
                &[]
            ),
            LinuxDesktop::Unsupported
        );
        assert_eq!(
            pick(
                &[
                    ("HYPRLAND_INSTANCE_SIGNATURE", "x"),
                    ("WAYLAND_DISPLAY", "w")
                ],
                &["hyprctl"]
            ),
            LinuxDesktop::Hyprland
        );
        let kde = [
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("DISPLAY", ":0"),
            ("XDG_CURRENT_DESKTOP", "KDE"),
        ];
        assert_eq!(pick(&kde, &["kdotool"]), LinuxDesktop::Kde);
        assert_eq!(pick(&kde, &[]), LinuxDesktop::Unsupported);
        let gnome = [
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("DISPLAY", ":0"),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
        ];
        assert_eq!(
            pick(&gnome, &["kdotool"]),
            LinuxDesktop::Gnome,
            "XWayland is never asked"
        );
        let other = [
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("DISPLAY", ":0"),
            ("XDG_CURRENT_DESKTOP", "Weston"),
        ];
        assert_eq!(pick(&other, &[]), LinuxDesktop::Unsupported);
        assert_eq!(
            pick(&[("XDG_SESSION_TYPE", "wayland")], &[]),
            LinuxDesktop::Unsupported
        );
        assert_eq!(pick(&[], &[]), LinuxDesktop::Unsupported);
    }

    #[test]
    fn sway_tree_and_hyprland_replies() {
        let tree = json!({"nodes": [
            {"nodes": [
                {"pid": 10, "app_id": "foot", "focused": false},
                {"pid": 11, "app_id": null, "window_properties": {"class": "Gimp"}, "focused": true},
            ], "floating_nodes": [{"pid": 12, "app_id": "pavucontrol"}]},
            {"pid": null, "app_id": "not-a-window"},
        ]});
        assert_eq!(
            sway_windows(&tree),
            vec![
                ("foot".into(), false),
                ("Gimp".into(), true),
                ("pavucontrol".into(), false)
            ]
        );
        assert_eq!(
            hyprland_active(&json!({"class": "firefox", "initialTitle": "Mozilla Firefox"})),
            Some(("firefox".into(), "Mozilla Firefox".into()))
        );
        assert_eq!(hyprland_active(&json!({})), None);
        assert_eq!(
            hyprland_clients(&json!([{"class": "kitty"}, {"class": ""}, {"title": "x"}])),
            vec![("kitty".into(), "kitty".into())]
        );
    }
}
