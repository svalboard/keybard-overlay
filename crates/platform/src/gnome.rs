//! GNOME on Wayland: the D-Bus side of Keybard Overlay's GNOME Shell extension
//! (`keybard_overlay_core::gnome` has the rest). Port of `FocusLink`, `GnomeFocus`, `shell_info`
//! and the install helpers in `keybard_host/gnome.py`.
//!
//! [`GnomeFocus`] follows the extension's FocusChanged signal on the session bus, so a read costs
//! no D-Bus call; with no extension running it answers nothing (as before), and notices when one
//! starts. Titles stay in memory; nothing here logs or keeps them.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dbus::Message;
use dbus::arg::{PropMap, RefArg};
use dbus::blocking::Connection;
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use keybard_overlay_core::gnome::{self, Focus, INTERFACE, NAME, PATH, ShellInfo, System, UUID};
use serde_json::{Value, json};

const CALL_TIMEOUT: Duration = Duration::from_millis(250);

fn plain(arg: &dyn RefArg) -> Value {
    if let Some(s) = arg.as_str() {
        return json!(s);
    }
    if let Some(n) = arg.as_u64() {
        return json!(n);
    }
    if let Some(n) = arg.as_i64() {
        return json!(n);
    }
    if let Some(f) = arg.as_f64() {
        return json!(f);
    }
    // A variant inside a variant: look inside.
    if let Some(mut inner) = arg.as_iter()
        && let Some(first) = inner.next()
    {
        return plain(first);
    }
    Value::Null
}

/// The extension's a{sv}, as plain values.
fn focus_of(map: &PropMap) -> Focus {
    map.iter().map(|(k, v)| (k.clone(), plain(&*v.0))).collect()
}

enum Event {
    Focus(Focus),
    Owner(bool),
}

/// A session bus connection that follows the extension: FocusChanged signals, and its bus name
/// coming and going, land in a queue as `process` receives them.
struct FocusLink {
    conn: Connection,
    events: Arc<Mutex<Vec<Event>>>,
}

impl FocusLink {
    fn open() -> Result<FocusLink, String> {
        let conn = Connection::new_session().map_err(|e| e.to_string())?;
        let events = Arc::new(Mutex::new(Vec::new()));
        let focus_rule = MatchRule::new_signal(INTERFACE, "FocusChanged").with_path(PATH);
        conn.add_match_no_cb(&focus_rule.match_str())
            .map_err(|e| e.to_string())?;
        let owner_rule = MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged")
            .with_sender("org.freedesktop.DBus")
            .with_path("/org/freedesktop/DBus");
        // Only this one name's changes, not every name on the bus.
        conn.add_match_no_cb(&format!("{},arg0='{NAME}'", owner_rule.match_str()))
            .map_err(|e| e.to_string())?;
        let sink = events.clone();
        conn.start_receive(
            focus_rule,
            Box::new(move |msg: Message, _: &Connection| {
                if let Ok(map) = msg.read1::<PropMap>() {
                    sink.lock().unwrap().push(Event::Focus(focus_of(&map)));
                }
                true
            }),
        );
        let sink = events.clone();
        conn.start_receive(
            owner_rule,
            Box::new(move |msg: Message, _: &Connection| {
                if let Ok((name, _old, new)) = msg.read3::<String, String, String>()
                    && name == NAME
                {
                    sink.lock().unwrap().push(Event::Owner(!new.is_empty()));
                }
                true
            }),
        );
        Ok(FocusLink { conn, events })
    }

    fn events(&self) -> Result<Vec<Event>, String> {
        while self
            .conn
            .process(Duration::ZERO)
            .map_err(|e| e.to_string())?
        {}
        Ok(std::mem::take(&mut *self.events.lock().unwrap()))
    }

    fn has_owner(&self) -> Result<bool, String> {
        let (owned,): (bool,) = self
            .conn
            .with_proxy(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                CALL_TIMEOUT,
            )
            .method_call("org.freedesktop.DBus", "NameHasOwner", (NAME,))
            .map_err(|e| e.to_string())?;
        Ok(owned)
    }

    fn get_focus(&self) -> Result<Focus, String> {
        let (map,): (PropMap,) = self
            .conn
            .with_proxy(NAME, PATH, CALL_TIMEOUT)
            .method_call(INTERFACE, "GetFocus", ())
            .map_err(|e| e.to_string())?;
        Ok(focus_of(&map))
    }
}

/// The window in front on GNOME on Wayland, from the extension's last FocusChanged.
pub struct GnomeFocus {
    link: Option<FocusLink>,
    retry_at: Option<Instant>,
    /// Whether the extension runs; None: not known (ask the bus).
    present: Option<bool>,
    current: Option<Focus>,
}

impl Default for GnomeFocus {
    fn default() -> Self {
        Self::new()
    }
}

impl GnomeFocus {
    pub fn new() -> Self {
        GnomeFocus {
            link: None,
            retry_at: None,
            present: None,
            current: None,
        }
    }

    fn drop_link(&mut self) {
        self.link = None;
        self.present = None;
        self.current = None;
        self.retry_at = Some(Instant::now() + Duration::from_secs_f64(gnome::RETRY));
    }

    /// The focus the extension last gave (empty when no window is in front), or None without it.
    pub fn update(&mut self) -> Option<Focus> {
        if self.link.is_none() {
            if self.retry_at.is_some_and(|at| Instant::now() < at) {
                return None;
            }
            match FocusLink::open() {
                Ok(link) => {
                    self.link = Some(link);
                    self.present = None;
                }
                Err(_) => {
                    self.drop_link();
                    return None;
                }
            }
        }
        match self.refresh() {
            Ok(()) => {}
            Err(_) if self.present.is_some() => {
                // A failed call (the extension turning off, a slow moment): ask the bus again next time.
                self.present = None;
                self.current = None;
                return None;
            }
            Err(_) => {
                self.drop_link();
                return None;
            }
        }
        if self.present == Some(true) {
            self.current.clone()
        } else {
            None
        }
    }

    fn refresh(&mut self) -> Result<(), String> {
        let link = self.link.as_ref().ok_or("no link")?;
        for event in link.events()? {
            match event {
                Event::Owner(on) => {
                    self.present = Some(on);
                    self.current = None;
                }
                Event::Focus(focus) => {
                    self.present = Some(true);
                    self.current = Some(focus);
                }
            }
        }
        if self.present.is_none() {
            self.current = None;
            self.present = Some(link.has_owner()?);
        }
        if self.present == Some(true) && self.current.is_none() {
            self.current = Some(link.get_focus()?);
        }
        Ok(())
    }

    pub fn knows_windows(&mut self) -> bool {
        self.update().is_some()
    }

    pub fn foreground(&mut self) -> Option<(String, String)> {
        gnome::key_of(&self.update()?)
    }

    /// (window number, app, title): the number is GNOME's own for the window, stable while it's open.
    pub fn foreground_window(
        &mut self,
        program_window: impl Fn(&str) -> u64,
    ) -> (Option<u64>, Option<(String, String)>, Option<String>) {
        let Some(focus) = self.update() else {
            return (None, None, None);
        };
        let Some(app) = gnome::key_of(&focus) else {
            return (None, None, None);
        };
        let window = gnome::window_of(&focus).unwrap_or_else(|| program_window(&app.0));
        (Some(window), Some(app), Some(gnome::title_of(&focus)))
    }
}

/// GNOME Shell's version and what it says of the extension (org.gnome.Shell.Extensions).
pub fn shell_info() -> ShellInfo {
    let Ok(conn) = Connection::new_session() else {
        return ShellInfo::default();
    };
    let proxy = conn.with_proxy("org.gnome.Shell", "/org/gnome/Shell", CALL_TIMEOUT);
    let Ok(version) = proxy.get::<String>("org.gnome.Shell.Extensions", "ShellVersion") else {
        return ShellInfo::default();
    };
    let state = proxy
        .method_call::<(PropMap,), _, _, _>(
            "org.gnome.Shell.Extensions",
            "GetExtensionInfo",
            (UUID,),
        )
        .ok()
        .and_then(|(info,)| {
            if info.is_empty() {
                return None;
            }
            Some(info.get("state").and_then(|v| v.0.as_f64()).unwrap_or(0.0))
        });
    ShellInfo {
        version: Some(version),
        state,
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

pub fn is_gnome_wayland() -> bool {
    gnome::is_gnome_wayland(&env)
}

/// "active", "needs-login", "off" or "missing" (gnome::status).
pub fn status(focus: Option<&mut GnomeFocus>) -> &'static str {
    let knows = focus.is_some_and(|f| f.knows_windows());
    let info = if knows {
        ShellInfo::default()
    } else {
        shell_info()
    };
    gnome::status(knows, &info, gnome::installed_version(&env).is_some())
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
}

fn run(command: &[String]) -> Result<(i32, String), String> {
    let out = std::process::Command::new(&command[0])
        .args(&command[1..])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    Ok((out.status.code().unwrap_or(-1), said))
}

fn write_zip(bytes: &[u8]) -> Result<std::path::PathBuf, String> {
    let path = std::env::temp_dir().join(format!(
        "keybard-overlay-{}-{UUID}.shell-extension.zip",
        std::process::id()
    ));
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Turn on App Layers for GNOME (gnome::install), as the person: (ok, one line).
pub fn install(mut focus: Option<&mut GnomeFocus>) -> (bool, String) {
    let mut run = run;
    let mut info = shell_info;
    let mut write = write_zip;
    let mut sleep = |s: f64| std::thread::sleep(Duration::from_secs_f64(s));
    let mut knows = || focus.as_mut().is_some_and(|f| f.knows_windows());
    let mut system = System {
        run: &mut run,
        has_tool: on_path("gnome-extensions"),
        shell_info: &mut info,
        write_zip: &mut write,
        knows_windows: Some(&mut knows),
        sleep: &mut sleep,
    };
    gnome::install(&mut system)
}

/// At start: bring an older copy of the extension up to the bundled one (gnome::update_installed).
pub fn update_installed() -> Option<String> {
    let mut run = run;
    let mut info = shell_info;
    let mut write = write_zip;
    let mut sleep = |s: f64| std::thread::sleep(Duration::from_secs_f64(s));
    let mut system = System {
        run: &mut run,
        has_tool: on_path("gnome-extensions"),
        shell_info: &mut info,
        write_zip: &mut write,
        knows_windows: None,
        sleep: &mut sleep,
    };
    gnome::update_installed(
        &mut system,
        is_gnome_wayland(),
        gnome::installed_version(&env),
    )
}
