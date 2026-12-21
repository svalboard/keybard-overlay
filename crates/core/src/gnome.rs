//! GNOME on Wayland: which window is in front, from Keybard Overlay's own small GNOME Shell
//! extension. Port of `keybard_host/gnome.py` (its portable part; the D-Bus client is in the
//! platform crate, `gnome`).
//!
//! GNOME on Wayland tells other programs nothing about the window in front, so App Layers had no
//! way to follow it there. The extension (assets/gnome-shell/, uuid
//! keybard-overlay-focus@svalboard.com) shares the front window's app ID, title, process ID and a
//! window number on the session bus:
//!
//! ```text
//! name and interface  com.svalboard.KeybardOverlay.Focus
//! path                /com/svalboard/KeybardOverlay/Focus
//! GetFocus() -> a{sv}       wm_class, app_id, app_name, title, pid, window ({} with no window)
//! signal FocusChanged(a{sv}) when another window comes to the front, or its title or app ID changes
//! property InterfaceVersion (u)
//! ```
//!
//! Keybard Overlay installs it for the person ([`install`]: the bundled copy,
//! `gnome-extensions install --force` and `gnome-extensions enable`, nothing else) and updates a
//! copy it finds older than the bundled one ([`update_installed`]). GNOME on Wayland loads a newly
//! installed extension only at the next login. An older copy keeps working until then: the
//! interface only ever gains keys. Titles stay in memory; nothing here logs or keeps them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;

pub const UUID: &str = "keybard-overlay-focus@svalboard.com";
pub const NAME: &str = "com.svalboard.KeybardOverlay.Focus";
pub const PATH: &str = "/com/svalboard/KeybardOverlay/Focus";
pub const INTERFACE: &str = NAME;
/// Seconds between attempts to reach the session bus when it wasn't there.
pub const RETRY: f64 = 5.0;

/// GNOME Shell's extension states (org.gnome.Shell.Extensions GetExtensionInfo 'state').
pub const STATE_ACTIVE: f64 = 1.0;

pub const MENU_ITEM: &str = "Turn on App Layers for GNOME";
const HOW: &str = "choose \"Turn on App Layers for GNOME\" in Keybard Overlay's menu, or run keybard-overlay --install-gnome-extension";

/// One short line each, for the log, --diagnose and the Turn on result.
pub fn line(status: &str) -> String {
    match status {
        "missing" => {
            format!(
                "GNOME on Wayland needs Keybard Overlay's GNOME extension for App Layers: {HOW}"
            )
        }
        "off" => format!("Keybard Overlay's GNOME extension is off: {HOW}"),
        "needs-login" => {
            "Keybard Overlay's GNOME extension is installed: log out and back in once to start it"
                .into()
        }
        _ => "Keybard Overlay's GNOME extension says which window is in front".into(),
    }
}

pub const DONE_ACTIVE: &str = "App Layers works on GNOME now.";
pub const DONE_LOGIN: &str =
    "Installed. Log out and back in once: GNOME on Wayland starts new extensions at login.";

/// The bundled extension: (GNOME variant, file name, contents).
pub const SOURCES: &[(&str, &str, &str)] = &[
    (
        "45",
        "metadata.json",
        include_str!(
            "../../../assets/gnome-shell/45/keybard-overlay-focus@svalboard.com/metadata.json"
        ),
    ),
    (
        "45",
        "extension.js",
        include_str!(
            "../../../assets/gnome-shell/45/keybard-overlay-focus@svalboard.com/extension.js"
        ),
    ),
    (
        "42",
        "metadata.json",
        include_str!(
            "../../../assets/gnome-shell/42/keybard-overlay-focus@svalboard.com/metadata.json"
        ),
    ),
    (
        "42",
        "extension.js",
        include_str!(
            "../../../assets/gnome-shell/42/keybard-overlay-focus@svalboard.com/extension.js"
        ),
    ),
];

fn source(variant: &str, name: &str) -> &'static str {
    SOURCES
        .iter()
        .find(|(v, n, _)| *v == variant && *n == name)
        .map(|(_, _, text)| *text)
        .unwrap_or("")
}

pub fn is_gnome_wayland(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let desktops = env("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let wayland = env("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || env("XDG_SESSION_TYPE").as_deref() == Some("wayland");
    wayland
        && desktops
            .split(':')
            .any(|d| d.trim().eq_ignore_ascii_case("GNOME"))
}

/// The extension's a{sv}, as plain values.
pub type Focus = BTreeMap<String, Value>;

fn text(focus: &Focus, key: &str) -> String {
    match focus.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

/// (key, display name) for app rules: the Wayland app_id or XWayland WM_CLASS class, as the
/// other Linux sources give it (so a rule made on sway or X11 matches here too), else the
/// .desktop ID.
pub fn key_of(focus: &Focus) -> Option<(String, String)> {
    let mut key = text(focus, "wm_class");
    if key.is_empty() {
        let desktop = text(focus, "app_id");
        // GNOME's stand-in for an app it doesn't know.
        if !desktop.is_empty() && !desktop.starts_with("window:") {
            key = desktop
                .strip_suffix(".desktop")
                .unwrap_or(&desktop)
                .to_string();
        }
    }
    if key.is_empty() {
        return None;
    }
    let name = text(focus, "app_name");
    Some((key.clone(), if name.is_empty() { key } else { name }))
}

/// GNOME's number for the window, stable while it's open; None without one.
pub fn window_of(focus: &Focus) -> Option<u64> {
    match focus.get("window") {
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_f64().map(|f| f as u64))
            .filter(|w| *w != 0),
        _ => None,
    }
}

pub fn title_of(focus: &Focus) -> String {
    match focus.get("title") {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// The person's copy of the extension.
pub fn user_dir(env: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let data = env("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| PathBuf::from(home).join(".local").join("share"))
        })?;
    Some(data.join("gnome-shell").join("extensions").join(UUID))
}

/// The integer `version` in a metadata.json, None for anything else.
pub fn metadata_version(metadata: &str) -> Option<i64> {
    let value: Value = serde_json::from_str(metadata).ok()?;
    match value.get("version")? {
        Value::Number(n) if n.is_i64() => n.as_i64(),
        _ => None,
    }
}

pub fn bundled_version() -> Option<i64> {
    metadata_version(source("45", "metadata.json"))
}

pub fn installed_version(env: &dyn Fn(&str) -> Option<String>) -> Option<i64> {
    let text = std::fs::read_to_string(user_dir(env)?.join("metadata.json")).ok()?;
    metadata_version(&text)
}

/// "45" (the GNOME 45+ module format) or "42" (42 to 44); None for GNOME older than 42.
pub fn variant_for(shell_version: Option<&str>) -> Option<&'static str> {
    let major = shell_version
        .and_then(|v| v.split('.').next())
        .and_then(|m| m.trim().parse::<i64>().ok());
    match major {
        None => Some("45"), // unknown: today's GNOME
        Some(m) if m >= 45 => Some("45"),
        Some(m) if m >= 42 => Some("42"),
        Some(_) => None,
    }
}

/// What GNOME Shell says: its version (None when it doesn't answer) and the extension's state
/// (None when it doesn't know the extension).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellInfo {
    pub version: Option<String>,
    pub state: Option<f64>,
}

/// "active", "needs-login" (installed after this login), "off" (GNOME knows it, it isn't
/// running) or "missing".
pub fn status(knows_windows: bool, info: &ShellInfo, installed: bool) -> &'static str {
    if knows_windows {
        return "active";
    }
    match info.state {
        Some(state) if state == STATE_ACTIVE => "active",
        Some(_) => "off",
        None if installed => "needs-login",
        None => "missing",
    }
}

/// The bundled extension for GNOME `variant` as a zip, as `gnome-extensions pack` makes it.
pub fn pack(variant: &str) -> Vec<u8> {
    crate::zip::store(&[
        ("metadata.json", source(variant, "metadata.json").as_bytes()),
        ("extension.js", source(variant, "extension.js").as_bytes()),
    ])
}

/// Runs a command: Ok((exit code, what it printed: stderr then stdout)), Err when it couldn't run.
pub type Run<'a> = &'a mut dyn FnMut(&[String]) -> Result<(i32, String), String>;

/// What installing needs from the computer (the platform crate supplies the real ones).
pub struct System<'a> {
    pub run: Run<'a>,
    /// Whether `gnome-extensions` is on the PATH.
    pub has_tool: bool,
    pub shell_info: &'a mut dyn FnMut() -> ShellInfo,
    /// Writes the zip somewhere `gnome-extensions` can read it; its path. Removed after.
    pub write_zip: &'a mut dyn FnMut(&[u8]) -> Result<PathBuf, String>,
    /// Whether the extension already says which window is in front (it started at once).
    pub knows_windows: Option<&'a mut dyn FnMut() -> bool>,
    pub sleep: &'a mut dyn FnMut(f64),
}

fn install_zip(
    variant: &str,
    system: &mut System<'_>,
    commands: &dyn Fn(&str) -> Vec<Vec<String>>,
) -> Option<String> {
    let zipped = match (system.write_zip)(&pack(variant)) {
        Ok(path) => path,
        Err(e) => return Some(format!("could not write the extension: {e}")),
    };
    let mut problem = None;
    for command in commands(&zipped.to_string_lossy()) {
        let first_two = command[..2.min(command.len())].join(" ");
        match (system.run)(&command) {
            Err(e) => {
                problem = Some(format!("{first_two} failed: {e}"));
                break;
            }
            Ok((0, _)) => {}
            Ok((_, said)) => {
                let last = said.trim().lines().last().map(str::to_string);
                problem = Some(match last {
                    Some(last) => {
                        format!(
                            "{first_two} failed: {}",
                            last.chars().take(200).collect::<String>()
                        )
                    }
                    None => format!("{first_two} failed"),
                });
                break;
            }
        }
    }
    let _ = std::fs::remove_file(&zipped);
    problem
}

static INSTALLING: AtomicBool = AtomicBool::new(false);

/// Turn on App Layers for GNOME: the bundled extension through `gnome-extensions install --force`
/// and `gnome-extensions enable`, as the person (no root). Nothing else is run or changed.
/// Returns (ok, one line for the person).
pub fn install(system: &mut System<'_>) -> (bool, String) {
    if !system.has_tool {
        return (
            false,
            "gnome-extensions was not found; it comes with GNOME Shell.".into(),
        );
    }
    if INSTALLING.swap(true, Ordering::SeqCst) {
        return (false, "Already turning it on.".into());
    }
    let result = install_now(system);
    INSTALLING.store(false, Ordering::SeqCst);
    result
}

fn install_now(system: &mut System<'_>) -> (bool, String) {
    let info = (system.shell_info)();
    let Some(variant) = variant_for(info.version.as_deref()) else {
        return (
            false,
            format!(
                "GNOME {} is too old for App Layers; it needs GNOME 42 or later.",
                info.version.unwrap_or_default()
            ),
        );
    };
    let commands = |zip: &str| {
        vec![
            vec![
                "gnome-extensions".to_string(),
                "install".into(),
                "--force".into(),
                zip.to_string(),
            ],
            vec!["gnome-extensions".into(), "enable".into(), UUID.into()],
        ]
    };
    if let Some(problem) = install_zip(variant, system, &commands) {
        return (false, problem);
    }
    if let Some(knows) = system.knows_windows.as_mut() {
        // An extension GNOME already loaded starts at once.
        for _ in 0..10 {
            if knows() {
                return (true, DONE_ACTIVE.into());
            }
            (system.sleep)(0.1);
        }
    }
    let after = (system.shell_info)();
    let active = after.state == Some(STATE_ACTIVE);
    (true, if active { DONE_ACTIVE } else { DONE_LOGIN }.into())
}

/// At start: when the person's copy of the extension is older than the bundled one, install the
/// bundled one over it (`gnome-extensions install --force` only; whether it is on stays as the
/// person left it). GNOME runs the new copy from the next login. Returns a line for the log.
pub fn update_installed(
    system: &mut System<'_>,
    gnome_wayland: bool,
    installed: Option<i64>,
) -> Option<String> {
    if !gnome_wayland || !system.has_tool {
        return None;
    }
    let (have, bundled) = (installed?, bundled_version()?);
    if have >= bundled {
        return None;
    }
    let info = (system.shell_info)();
    let variant = variant_for(info.version.as_deref())?;
    let commands = |zip: &str| {
        vec![vec![
            "gnome-extensions".to_string(),
            "install".into(),
            "--force".into(),
            zip.to_string(),
        ]]
    };
    if let Some(problem) = install_zip(variant, system, &commands) {
        return Some(format!("could not update the GNOME extension: {problem}"));
    }
    Some(format!(
        "updated the GNOME extension from version {have} to {bundled}; GNOME starts it at the next login"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    }

    fn focus(value: Value) -> Focus {
        value
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    #[test]
    fn gnome_on_wayland_only() {
        assert!(is_gnome_wayland(&env(&[
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")
        ])));
        assert!(is_gnome_wayland(&env(&[
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_CURRENT_DESKTOP", "GNOME")
        ])));
        assert!(!is_gnome_wayland(&env(&[
            ("DISPLAY", ":0"),
            ("XDG_CURRENT_DESKTOP", "GNOME")
        ])));
        assert!(!is_gnome_wayland(&env(&[
            ("WAYLAND_DISPLAY", "w"),
            ("XDG_CURRENT_DESKTOP", "KDE")
        ])));
    }

    #[test]
    fn keys_as_the_other_linux_sources_give_them() {
        let f = focus(
            json!({"wm_class": "firefox", "app_id": "firefox.desktop", "app_name": "Firefox"}),
        );
        assert_eq!(key_of(&f), Some(("firefox".into(), "Firefox".into())));
        let f =
            focus(json!({"wm_class": "", "app_id": "org.gnome.Nautilus.desktop", "app_name": ""}));
        assert_eq!(
            key_of(&f),
            Some(("org.gnome.Nautilus".into(), "org.gnome.Nautilus".into()))
        );
        assert_eq!(key_of(&focus(json!({"app_id": "window:12"}))), None);
        assert_eq!(key_of(&Focus::new()), None);
        assert_eq!(window_of(&focus(json!({"window": 7}))), Some(7));
        assert_eq!(window_of(&focus(json!({"window": 0}))), None);
    }

    #[test]
    fn variants_by_gnome_version() {
        assert_eq!(variant_for(Some("46.0")), Some("45"));
        assert_eq!(variant_for(Some("45")), Some("45"));
        assert_eq!(variant_for(Some("44.3")), Some("42"));
        assert_eq!(variant_for(Some("42.9")), Some("42"));
        assert_eq!(variant_for(Some("41.1")), None);
        assert_eq!(variant_for(None), Some("45"));
        assert_eq!(variant_for(Some("nonsense")), Some("45"));
    }

    #[test]
    fn statuses() {
        let none = ShellInfo::default();
        assert_eq!(status(true, &none, false), "active");
        let on = ShellInfo {
            version: Some("46.0".into()),
            state: Some(1.0),
        };
        assert_eq!(status(false, &on, true), "active");
        let off = ShellInfo {
            version: Some("46.0".into()),
            state: Some(2.0),
        };
        assert_eq!(status(false, &off, true), "off");
        assert_eq!(status(false, &none, true), "needs-login");
        assert_eq!(status(false, &none, false), "missing");
        assert!(line("missing").contains("Turn on App Layers for GNOME"));
    }

    #[test]
    fn bundled_copies_and_versions() {
        assert_eq!(bundled_version(), Some(1));
        assert_eq!(
            metadata_version(source("42", "metadata.json")),
            bundled_version()
        );
        assert!(source("45", "extension.js").contains("FocusChanged"));
        assert!(!source("45", "extension.js").contains('\r'), "LF only");
        let files = crate::zip::read_stored(&pack("42")).unwrap();
        assert_eq!(files[0].0, "metadata.json");
        assert_eq!(files[1].1, source("42", "extension.js").as_bytes());
        assert_eq!(metadata_version("{\"version\": \"2\"}"), None);
        let home = env(&[("HOME", "/home/a")]);
        assert_eq!(
            user_dir(&home).unwrap(),
            PathBuf::from("/home/a/.local/share/gnome-shell/extensions").join(UUID)
        );
        let data = env(&[("HOME", "/home/a"), ("XDG_DATA_HOME", "/d")]);
        assert_eq!(
            user_dir(&data).unwrap(),
            PathBuf::from("/d/gnome-shell/extensions").join(UUID)
        );
    }

    /// A fake computer: the commands run, what GNOME Shell says, and whether the extension runs.
    struct Fake {
        ran: Vec<Vec<String>>,
        fail: Option<(usize, i32, String)>,
        infos: Vec<ShellInfo>,
        knows: bool,
        zip: Option<Vec<u8>>,
    }

    /// One install at a time across the tests: `install` refuses a second at once.
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_fake<T>(fake: &mut Fake, f: impl FnOnce(&mut System<'_>) -> T) -> T {
        let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir();
        let Fake {
            ran,
            fail,
            infos,
            knows,
            zip,
        } = fake;
        let mut run = |command: &[String]| {
            ran.push(command.to_vec());
            match fail {
                Some((at, code, said)) if ran.len() - 1 == *at => Ok((*code, said.clone())),
                _ => Ok((0, String::new())),
            }
        };
        let mut info = || {
            if infos.len() > 1 {
                infos.remove(0)
            } else {
                infos[0].clone()
            }
        };
        let mut write = |bytes: &[u8]| {
            *zip = Some(bytes.to_vec());
            let path = dir.join(format!("kbo-gnome-{}.zip", std::process::id()));
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
            Ok(path)
        };
        let mut known = || *knows;
        let mut sleep = |_s: f64| {};
        let mut system = System {
            run: &mut run,
            has_tool: true,
            shell_info: &mut info,
            write_zip: &mut write,
            knows_windows: Some(&mut known),
            sleep: &mut sleep,
        };
        f(&mut system)
    }

    fn fake(infos: Vec<ShellInfo>) -> Fake {
        Fake {
            ran: Vec::new(),
            fail: None,
            infos,
            knows: false,
            zip: None,
        }
    }

    fn gnome(version: &str, state: Option<f64>) -> ShellInfo {
        ShellInfo {
            version: Some(version.into()),
            state,
        }
    }

    #[test]
    fn install_runs_install_and_enable_only() {
        let mut f = fake(vec![gnome("46.0", None), gnome("46.0", Some(6.0))]);
        let (ok, message) = with_fake(&mut f, install);
        assert!(ok);
        assert_eq!(message, DONE_LOGIN);
        assert_eq!(f.ran.len(), 2);
        assert_eq!(f.ran[0][..3], ["gnome-extensions", "install", "--force"]);
        assert!(f.ran[0][3].ends_with(".zip"));
        assert!(
            !std::path::Path::new(&f.ran[0][3]).exists(),
            "the zip was a temporary copy"
        );
        assert_eq!(f.ran[1], ["gnome-extensions", "enable", UUID]);
        let files = crate::zip::read_stored(f.zip.as_ref().unwrap()).unwrap();
        assert_eq!(files[1].1, source("45", "extension.js").as_bytes());
    }

    #[test]
    fn install_says_when_it_runs_at_once() {
        let mut f = fake(vec![gnome("46.0", None)]);
        f.knows = true;
        assert_eq!(with_fake(&mut f, install), (true, DONE_ACTIVE.into()));
        let mut f = fake(vec![gnome("43.1", None), gnome("43.1", Some(1.0))]);
        assert_eq!(with_fake(&mut f, install), (true, DONE_ACTIVE.into()));
        let files = crate::zip::read_stored(f.zip.as_ref().unwrap()).unwrap();
        assert_eq!(files[1].1, source("42", "extension.js").as_bytes());
    }

    #[test]
    fn install_failures_say_why() {
        let mut f = fake(vec![gnome("46.0", None)]);
        f.fail = Some((1, 2, "first\nExtension “x” does not exist\n".into()));
        let (ok, message) = with_fake(&mut f, install);
        assert!(!ok);
        assert_eq!(
            message,
            "gnome-extensions enable failed: Extension “x” does not exist"
        );
        let mut f = fake(vec![gnome("40.0", None)]);
        let (ok, message) = with_fake(&mut f, install);
        assert!(!ok);
        assert_eq!(
            message,
            "GNOME 40.0 is too old for App Layers; it needs GNOME 42 or later."
        );
        assert!(f.ran.is_empty());
        let mut f = fake(vec![gnome("46.0", None)]);
        let (ok, message) = with_fake(&mut f, |s| {
            s.has_tool = false;
            install(s)
        });
        assert!(!ok && message.starts_with("gnome-extensions was not found"));
    }

    #[test]
    fn update_only_an_older_copy_and_never_enable() {
        let mut f = fake(vec![gnome("46.0", Some(1.0))]);
        assert_eq!(
            with_fake(&mut f, |s| update_installed(s, true, Some(1))),
            None
        );
        assert_eq!(with_fake(&mut f, |s| update_installed(s, true, None)), None);
        assert_eq!(
            with_fake(&mut f, |s| update_installed(s, false, Some(0))),
            None
        );
        assert!(f.ran.is_empty());
        let line = with_fake(&mut f, |s| update_installed(s, true, Some(0))).unwrap();
        assert_eq!(
            line,
            "updated the GNOME extension from version 0 to 1; GNOME starts it at the next login"
        );
        assert_eq!(f.ran.len(), 1);
        assert_eq!(f.ran[0][1], "install");
    }
}
