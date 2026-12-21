//! App rules on Linux: which app is in front, and the apps with windows. Port of `linux_source`
//! in `keybard_host/foreground.py`, plus KDE Plasma on Wayland through `kdotool`.
//!
//! * X11: the root window's `_NET_ACTIVE_WINDOW` and that window's `WM_CLASS` class, over the
//!   app's own X connection (a few requests, no process).
//! * sway: `swaymsg -t get_tree -r`; Hyprland: `hyprctl activewindow -j` and `clients -j`.
//! * KDE Plasma on Wayland: `kdotool getactivewindow getwindowclassname`, when kdotool is
//!   installed (it asks KWin through a short script).
//! * GNOME on Wayland: Keybard Overlay's own GNOME Shell extension, while it runs (`gnome`).
//! * Other Wayland desktops: no way to ask, so no app is ever in front and no rule applies.
//!
//! Website rules: the window in front and its title come from here (the title changes with the
//! tab, so the address is read again); `atspi` reads the browser's address bar. Where the window
//! in front isn't known (GNOME on Wayland), no rule applies at all.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use keybard_overlay_core::app_rules::{
    AppSource, LinuxDesktop, hyprland_active, hyprland_active_window, hyprland_clients,
    linux_desktop, sway_focused, sway_windows,
};
use serde_json::Value;
use x11rb::connection::Connection;
use x11rb::properties::WmClass;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, Window};
use x11rb::rust_connection::RustConnection;

/// The longest a compositor's tool may take to answer.
const TOOL_TIMEOUT: Duration = Duration::from_millis(800);

/// A program's output, or None when it fails, isn't there, or takes too long.
fn run(program: &str, args: &[&str]) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // Read on this thread while waiting: a large tree must not fill the pipe and stall the tool.
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        let _ = stdout.read_to_string(&mut out);
        out
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if started.elapsed() < TOOL_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(5))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn run_json(program: &str, args: &[&str]) -> Option<Value> {
    serde_json::from_str(&run(program, args)?).ok()
}

fn on_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
}

struct X11 {
    conn: RustConnection,
    root: Window,
    active: u32,
    clients: u32,
    wm_name: u32,
    utf8: u32,
}

impl X11 {
    fn open() -> Option<X11> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let root = conn.setup().roots.get(screen)?.root;
        let atom = |name: &[u8]| {
            conn.intern_atom(true, name)
                .ok()?
                .reply()
                .ok()
                .map(|r| r.atom)
        };
        let active = atom(b"_NET_ACTIVE_WINDOW")?;
        let clients = atom(b"_NET_CLIENT_LIST").unwrap_or(0);
        let wm_name = atom(b"_NET_WM_NAME").unwrap_or(0);
        let utf8 = atom(b"UTF8_STRING").unwrap_or(0);
        Some(X11 {
            conn,
            root,
            active,
            clients,
            wm_name,
            utf8,
        })
    }

    fn windows(&self, atom: u32) -> Option<Vec<Window>> {
        if atom == 0 {
            return Some(Vec::new());
        }
        let reply = self
            .conn
            .get_property(false, self.root, atom, AtomEnum::WINDOW, 0, 4096)
            .ok()?
            .reply()
            .ok()?;
        Some(
            reply
                .value32()
                .map(|v| v.filter(|w| *w != 0).collect())
                .unwrap_or_default(),
        )
    }

    /// The window's title: `_NET_WM_NAME`, else `WM_NAME`. Used only to notice a tab change.
    fn title_of(&self, window: Window) -> String {
        let read = |property: u32, kind: u32| -> Option<String> {
            if property == 0 || kind == 0 {
                return None;
            }
            let reply = self
                .conn
                .get_property(false, window, property, kind, 0, 1024)
                .ok()?
                .reply()
                .ok()?;
            (!reply.value.is_empty()).then(|| String::from_utf8_lossy(&reply.value).into_owned())
        };
        read(self.wm_name, self.utf8)
            .or_else(|| read(AtomEnum::WM_NAME.into(), AtomEnum::STRING.into()))
            .unwrap_or_default()
    }

    /// The window's `WM_CLASS` class, None for a window without one (or one that just closed).
    fn class_of(&self, window: Window) -> Option<String> {
        let class = WmClass::get(&self.conn, window).ok()?.reply().ok()??;
        let key = String::from_utf8_lossy(class.class()).into_owned();
        (!key.is_empty()).then_some(key)
    }
}

pub struct LinuxApps {
    desktop: LinuxDesktop,
    /// X11: the connection, opened on first use and again after it fails.
    x11: Option<X11>,
    /// GNOME on Wayland: the extension's front window.
    gnome: Option<crate::gnome::GnomeFocus>,
    /// Whether website rules can work here, checked at most every 30 s (the reply's `sites`).
    sites: Option<(Instant, (&'static str, Option<String>))>,
}

impl LinuxApps {
    pub fn new() -> Self {
        let env = |name: &str| std::env::var(name).ok();
        let desktop = linux_desktop(&env, &on_path);
        let gnome = (desktop == LinuxDesktop::Gnome).then(crate::gnome::GnomeFocus::new);
        LinuxApps {
            desktop,
            x11: None,
            gnome,
            sites: None,
        }
    }

    /// Whether this source can say which window is in front (GNOME: only while its extension runs).
    pub fn knows_windows(&mut self) -> bool {
        match self.desktop {
            LinuxDesktop::Unsupported => false,
            LinuxDesktop::Gnome => self.gnome.as_mut().is_some_and(|g| g.knows_windows()),
            _ => true,
        }
    }

    /// Whether website rules can work here: ("ready" | "off", the reason). On GNOME without its
    /// extension, the line that says how to turn it on. Port of `linux_sites`.
    pub fn sites_status(&mut self) -> (&'static str, Option<String>) {
        if let Some((at, status)) = &self.sites
            && at.elapsed() < Duration::from_secs(30)
        {
            return status.clone();
        }
        let status = if self.desktop == LinuxDesktop::Gnome && !self.knows_windows() {
            let state = crate::gnome::status(self.gnome.as_mut());
            ("off", Some(keybard_overlay_core::gnome::line(state)))
        } else {
            let (state, reason) = crate::atspi::status(self.knows_windows());
            (state, reason.map(str::to_string))
        };
        self.sites = Some((Instant::now(), status.clone()));
        status
    }

    /// GNOME on Wayland: "active", "needs-login", "off" or "missing"; None elsewhere.
    pub fn gnome_status(&mut self) -> Option<&'static str> {
        let gnome = self.gnome.as_mut()?;
        Some(crate::gnome::status(Some(gnome)))
    }

    /// GNOME on Wayland: install and turn on the bundled extension.
    pub fn install_gnome(&mut self) -> (bool, String) {
        crate::gnome::install(self.gnome.as_mut())
    }

    pub fn desktop(&self) -> LinuxDesktop {
        self.desktop
    }

    fn x11(&mut self) -> Option<&X11> {
        if self.x11.is_none() {
            self.x11 = X11::open();
        }
        self.x11.as_ref()
    }

    /// Runs an X11 read, dropping the connection when it fails so the next read reconnects.
    fn with_x11<T>(&mut self, read: impl Fn(&X11) -> Option<T>) -> Option<T> {
        let found = read(self.x11()?);
        if found.is_none() && self.x11.as_ref().is_some_and(|x| x.conn.flush().is_err()) {
            self.x11 = None;
        }
        found
    }
}

impl Default for LinuxApps {
    fn default() -> Self {
        Self::new()
    }
}

/// A window ID for a window known only by its program (KDE): the program stands for its windows.
fn program_window(key: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash | 1
}

type FrontWindow = (Option<u64>, Option<(String, String)>, Option<String>);

impl AppSource for LinuxApps {
    /// The window in front, its app and its title, for site rules.
    fn foreground_window(&mut self) -> FrontWindow {
        match self.desktop {
            LinuxDesktop::X11 => self
                .with_x11(|x| {
                    let window = *x.windows(x.active)?.first()?;
                    let key = x.class_of(window)?;
                    Some((
                        Some(u64::from(window)),
                        Some((key.clone(), key)),
                        Some(x.title_of(window)),
                    ))
                })
                .unwrap_or((None, None, None)),
            LinuxDesktop::Sway => match run_json("swaymsg", &["-t", "get_tree", "-r"])
                .and_then(|t| sway_focused(&t))
            {
                Some((id, key, title)) => (
                    Some(id).filter(|i| *i != 0),
                    Some((key.clone(), key)),
                    Some(title),
                ),
                None => (None, None, None),
            },
            LinuxDesktop::Hyprland => {
                let Some(value) = run_json("hyprctl", &["activewindow", "-j"]) else {
                    return (None, None, None);
                };
                let (window, title) = hyprland_active_window(&value);
                (window, hyprland_active(&value), title)
            }
            LinuxDesktop::Kde => {
                // One kdotool run: the class, then the title, of the active window.
                let Some(out) = run(
                    "kdotool",
                    &["getactivewindow", "getwindowclassname", "getwindowname"],
                ) else {
                    return (None, None, None);
                };
                let mut lines = out.lines();
                let key = lines.next().unwrap_or("").trim().to_string();
                if key.is_empty() {
                    return (None, None, None);
                }
                let title = lines.next().unwrap_or("").to_string();
                (
                    Some(program_window(&key)),
                    Some((key.clone(), key)),
                    Some(title),
                )
            }
            LinuxDesktop::Gnome => match self.gnome.as_mut() {
                Some(gnome) => gnome.foreground_window(program_window),
                None => (None, None, None),
            },
            LinuxDesktop::Unsupported => (None, None, None),
        }
    }

    fn foreground(&mut self) -> Option<(String, String)> {
        match self.desktop {
            LinuxDesktop::X11 => self.with_x11(|x| {
                let window = *x.windows(x.active)?.first()?;
                x.class_of(window).map(|key| (key.clone(), key))
            }),
            LinuxDesktop::Sway => {
                let tree = run_json("swaymsg", &["-t", "get_tree", "-r"])?;
                sway_windows(&tree)
                    .into_iter()
                    .find(|(_, focused)| *focused)
                    .map(|(key, _)| (key.clone(), key))
            }
            LinuxDesktop::Hyprland => {
                hyprland_active(&run_json("hyprctl", &["activewindow", "-j"])?)
            }
            LinuxDesktop::Kde => {
                let out = run("kdotool", &["getactivewindow", "getwindowclassname"])?;
                let key = out.lines().next()?.trim().to_string();
                (!key.is_empty()).then(|| (key.clone(), key))
            }
            LinuxDesktop::Gnome => self.gnome.as_mut()?.foreground(),
            LinuxDesktop::Unsupported => None,
        }
    }

    fn running(&mut self) -> Vec<(String, String)> {
        match self.desktop {
            LinuxDesktop::X11 => self
                .with_x11(|x| {
                    Some(
                        x.windows(x.clients)?
                            .into_iter()
                            .filter_map(|w| x.class_of(w))
                            .map(|k| (k.clone(), k))
                            .collect(),
                    )
                })
                .unwrap_or_default(),
            LinuxDesktop::Sway => run_json("swaymsg", &["-t", "get_tree", "-r"])
                .map(|tree| {
                    sway_windows(&tree)
                        .into_iter()
                        .map(|(k, _)| (k.clone(), k))
                        .collect()
                })
                .unwrap_or_default(),
            LinuxDesktop::Hyprland => run_json("hyprctl", &["clients", "-j"])
                .map(|v| hyprland_clients(&v))
                .unwrap_or_default(),
            // kdotool lists windows by search only; the app in front is offered alone.
            LinuxDesktop::Kde => self.foreground().into_iter().collect(),
            // The extension names the window in front only: it is offered alone, as on KDE.
            LinuxDesktop::Gnome => self.foreground().into_iter().collect(),
            LinuxDesktop::Unsupported => Vec::new(),
        }
    }

    fn snapshot_extra(&mut self) -> Vec<(&'static str, Value)> {
        let mut out = vec![("sites", Value::from(self.sites_status().0))];
        if let Some(state) = self.gnome_status() {
            out.push(("gnome", Value::from(state)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_this_desktop_without_failing() {
        let mut apps = LinuxApps::new();
        if let Some((key, _)) = apps.foreground() {
            assert!(!key.is_empty());
        }
        for (key, _) in apps.running() {
            assert!(!key.is_empty());
        }
    }

    #[test]
    fn a_missing_tool_is_none() {
        assert_eq!(run("keybard-overlay-no-such-tool", &[]), None);
    }
}
