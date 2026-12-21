//! The tray menu and the overlay's ⋯ menu as plain data (port of `build_settings_menus`,
//! `fill_board_menu`, `sync_menu` and the menu wiring in keybard_host/__main__.py).
//!
//! The app turns [`Entry`] lists into native menus and sends the chosen entry's id back to
//! [`Host::menu_action`]. Keeping the menus as data makes them testable without a window
//! system, and the same on every OS.

use crate::build_info::build_label;
use crate::host::{Host, Ui};
use crate::modifiers::MODIFIER_NOTE;
use crate::state::{BALL_NAMES, EFFECTS, PRESETS};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Item {
        id: String,
        label: String,
        enabled: bool,
    },
    Check {
        id: String,
        label: String,
        checked: bool,
        enabled: bool,
    },
    Separator,
    Submenu {
        id: String,
        label: String,
        items: Vec<Entry>,
    },
}

impl Entry {
    pub fn item(id: &str, label: &str) -> Entry {
        Entry::Item {
            id: id.to_string(),
            label: label.to_string(),
            enabled: true,
        }
    }

    pub fn note(id: &str, label: &str) -> Entry {
        Entry::Item {
            id: id.to_string(),
            label: label.to_string(),
            enabled: false,
        }
    }

    pub fn check(id: &str, label: &str, checked: bool) -> Entry {
        Entry::Check {
            id: id.to_string(),
            label: label.to_string(),
            checked,
            enabled: true,
        }
    }

    pub fn submenu(id: &str, label: &str, items: Vec<Entry>) -> Entry {
        Entry::Submenu {
            id: id.to_string(),
            label: label.to_string(),
            items,
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Entry::Item { id, .. } | Entry::Check { id, .. } | Entry::Submenu { id, .. } => {
                Some(id)
            }
            Entry::Separator => None,
        }
    }

    pub fn label(&self) -> Option<&str> {
        match self {
            Entry::Item { label, .. }
            | Entry::Check { label, .. }
            | Entry::Submenu { label, .. } => Some(label),
            Entry::Separator => None,
        }
    }
}

/// The entry with this id, anywhere in the menu.
pub fn find<'a>(entries: &'a [Entry], id: &str) -> Option<&'a Entry> {
    entries.iter().find_map(|entry| match entry {
        Entry::Submenu { items, .. } if entry.id() != Some(id) => find(items, id),
        _ if entry.id() == Some(id) => Some(entry),
        _ => None,
    })
}

/// Whether two menus differ only in text, check marks and enabled state, so the native menu
/// can be updated in place instead of rebuilt (rebuilding closes a menu that is open).
pub fn same_shape(a: &[Entry], b: &[Entry]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|pair| match pair {
            (Entry::Separator, Entry::Separator) => true,
            (Entry::Item { id: x, .. }, Entry::Item { id: y, .. }) => x == y,
            (Entry::Check { id: x, .. }, Entry::Check { id: y, .. }) => x == y,
            (
                Entry::Submenu {
                    id: x, items: i, ..
                },
                Entry::Submenu {
                    id: y, items: j, ..
                },
            ) => x == y && same_shape(i, j),
            _ => false,
        })
}

/// What the menus show, read from the host in one go.
#[derive(Clone, Debug, PartialEq)]
pub struct MenuView {
    pub config: Value,
    pub devices: Value,
    pub pinned: Option<String>,
    pub selected: Value,
    pub has_boards: bool,
    pub status: String,
    pub modifiers_reported: Option<bool>,
    pub visible: bool,
    /// Each hand of the board on show that has a trackball, with its ball.
    pub balls: Vec<(&'static str, String)>,
    pub adaptive_supported: bool,
    /// GNOME on Wayland: offer "Turn on App Layers for GNOME" (its extension; gnome.rs).
    pub gnome: bool,
}

/// The app's own lines in the tray menu: which build this is, starting at login and updates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extras {
    pub build: Value,
    /// None where starting at login can't be offered.
    pub autostart: Option<bool>,
    /// None where there is no updater (paranoid mode, development builds).
    pub updates: Option<Updates>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Updates {
    /// A line about the last check ("Up to date", "Checking…", "Update failed"), or empty.
    pub note: String,
    /// The release that can be installed now, as its tag (`v4.7`).
    pub available: Option<String>,
    /// "stable" or "unstable".
    pub channel: String,
}

fn radio(
    prefix: &str,
    names: impl IntoIterator<Item = String>,
    checked: impl Fn(&str) -> bool,
) -> Vec<Entry> {
    names
        .into_iter()
        .map(|name| Entry::check(&format!("{prefix}:{name}"), &name, checked(&name)))
        .collect()
}

fn keys(value: &Value) -> Vec<String> {
    value
        .as_object()
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default()
}

fn without_halo(appearance: &Value) -> Map<String, Value> {
    let mut colors = appearance.as_object().cloned().unwrap_or_default();
    colors.shift_remove("halo");
    colors
}

/// Automatic (follow the board in use), or one board only.
pub fn board_menu(view: &MenuView) -> Vec<Entry> {
    let mut items = vec![
        Entry::check(
            "board:auto",
            "Follow the board in use",
            view.pinned.is_none(),
        ),
        Entry::Separator,
    ];
    let devices = view.devices.as_array().cloned().unwrap_or_default();
    let name = |d: &Value| d["name"].as_str().unwrap_or("Svalboard").to_string();
    for d in &devices {
        let (id, serial) = (
            d["id"].as_str().unwrap_or(""),
            d["serial"].as_str().unwrap_or(""),
        );
        let mut label = name(d);
        // Two boards with one name are told apart by the end of their serial numbers.
        if devices.iter().filter(|other| name(other) == label).count() > 1 {
            let tail: String = serial
                .chars()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            label = format!("{label} · {tail}");
        }
        if view.pinned.is_none() && view.selected.as_str() == Some(id) {
            label += " · showing";
        }
        let pinned = view
            .pinned
            .as_deref()
            .is_some_and(|p| p == serial || p == id);
        items.push(Entry::check(&format!("board:{id}"), &label, pinned));
    }
    if devices.is_empty() {
        items.push(Entry::note("board:none", "No Svalboard found"));
    }
    items.push(Entry::Separator);
    items.push(Entry::Item {
        id: "disconnect".to_string(),
        label: "Disconnect".to_string(),
        enabled: view.has_boards,
    });
    items
}

/// The overlay's settings, shared by its ⋯ menu and the tray menu.
pub fn settings(view: &MenuView) -> Vec<Entry> {
    let config = &view.config;
    let flag = |name: &str| config[name] == json!(true);
    let colors = without_halo(&config["appearance"]);
    let mut pointing = vec![
        Entry::check(
            "pointing:show",
            "Show pointing devices",
            flag("showPointing"),
        ),
        Entry::check(
            "pointing:pills",
            "Show sniper and boost",
            flag("pointingPills"),
        ),
    ];
    // Which ball each trackball of the board on show has: Keybard's balls, kept per board.
    if !view.balls.is_empty() {
        pointing.push(Entry::Separator);
    }
    for (side, chosen) in &view.balls {
        let title = if *side == "left" {
            "Left trackball"
        } else {
            "Right trackball"
        };
        let balls = BALL_NAMES
            .iter()
            .map(|(id, name)| Entry::check(&format!("ball:{side}:{id}"), name, id == chosen))
            .collect();
        pointing.push(Entry::submenu(&format!("balls:{side}"), title, balls));
    }
    vec![
        Entry::submenu("board", "Board", board_menu(view)),
        Entry::Separator,
        Entry::submenu(
            "style",
            "Style",
            radio("style", keys(&PRESETS), |name| {
                colors == without_halo(&PRESETS[name])
            }),
        ),
        Entry::check(
            "halo",
            "Outline shadow",
            config["appearance"]["halo"] == json!(true),
        ),
        Entry::item("colors", "Colors…"),
        Entry::submenu(
            "highlight",
            "Layer highlight",
            radio("highlight", keys(&EFFECTS), |name| {
                config["effect"] == EFFECTS[name]["effect"]
            }),
        ),
        Entry::check("held", "Highlight held keys", flag("highlightPressed")),
        Entry::submenu(
            "hands",
            "Hands",
            radio(
                "hands",
                ["Both", "Left", "Right"].map(String::from),
                |name| config["hands"] == json!(name),
            ),
        ),
        Entry::submenu("pointing", "Pointing devices", pointing),
    ]
}

fn toggles(view: &MenuView) -> Vec<Entry> {
    let mut items = vec![Entry::check(
        "capitals",
        "Capital letters",
        view.config["capitalAlphas"] == json!(true),
    )];
    if view.adaptive_supported {
        items.push(Entry::check(
            "adaptive",
            "Adaptive contrast",
            view.config["adaptiveContrast"] == json!(true),
        ));
    }
    items
}

/// The overlay's ⋯ menu.
pub fn controls_menu(view: &MenuView) -> Vec<Entry> {
    let mut items = vec![Entry::item("open", "Open Keybard"), Entry::Separator];
    items.extend(settings(view));
    items.extend(toggles(view));
    items.push(Entry::Separator);
    // Also in the tray menu; here too for desktops without a tray.
    items.push(Entry::item("place", "Place at bottom"));
    items.push(Entry::item("reload", "Reload board layout"));
    if view.gnome {
        // GNOME on Wayland says which window is in front only through Keybard Overlay's own extension.
        items.push(Entry::Separator);
        items.push(Entry::item("gnome", crate::gnome::MENU_ITEM));
    }
    // Quitting from the overlay itself, without a trip to the tray icon.
    items.push(Entry::Separator);
    items.push(Entry::item("quit", "Quit Keybard Overlay"));
    items
}

fn updates_menu(updates: &Updates) -> Vec<Entry> {
    let mut items = Vec::new();
    match &updates.available {
        Some(tag) => items.push(Entry::item(
            "update:install",
            &format!("Install {tag} and restart"),
        )),
        None => items.push(Entry::item("update:check", "Check for updates")),
    }
    if !updates.note.is_empty() {
        items.push(Entry::note("update:note", &updates.note));
    }
    items.push(Entry::Separator);
    items.push(Entry::check(
        "channel:stable",
        "Stable",
        updates.channel == "stable",
    ));
    items.push(Entry::check(
        "channel:unstable",
        "Unstable",
        updates.channel == "unstable",
    ));
    items
}

/// The tray icon's menu.
pub fn tray_menu(view: &MenuView, extras: &Extras) -> Vec<Entry> {
    let status: String = view.status.chars().take(65).collect();
    let mut items = vec![
        Entry::note("build", &build_label(Some(&extras.build))),
        Entry::note("status", &status),
    ];
    // Firmware that doesn't report Shift and AltGr: say where they come from instead.
    if view.modifiers_reported == Some(false) {
        items.push(Entry::note("firmware", MODIFIER_NOTE));
    }
    items.push(Entry::Separator);
    items.push(Entry::item("open", "Open Keybard"));
    items.push(Entry::check("show", "Show overlay", view.visible));
    items.push(Entry::Separator);
    items.extend(settings(view));
    items.extend(toggles(view));
    items.push(Entry::Separator);
    items.push(Entry::item("place", "Place at bottom"));
    items.push(Entry::Separator);
    items.push(Entry::item("reload", "Reload board layout"));
    if view.gnome {
        items.push(Entry::item("gnome", crate::gnome::MENU_ITEM));
    }
    if extras.autostart.is_some() || extras.updates.is_some() {
        items.push(Entry::Separator);
    }
    if let Some(on) = extras.autostart {
        items.push(Entry::check("autostart", "Start at login", on));
    }
    if let Some(updates) = &extras.updates {
        let label = match &updates.available {
            Some(tag) => format!("Updates · {tag} is ready"),
            None => "Updates".to_string(),
        };
        items.push(Entry::submenu("updates", &label, updates_menu(updates)));
    }
    items.push(Entry::Separator);
    items.push(Entry::item("quit", "Quit Keybard Overlay"));
    items
}

/// What a chosen menu entry does. `App` entries belong to the app shell, not the host.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Done,
    App(String),
    Unknown,
}

impl<U: Ui> Host<U> {
    pub fn menu_view(&self) -> MenuView {
        let balls = self.ball_choices();
        let state = self.state.lock().unwrap();
        MenuView {
            config: state.config.clone(),
            devices: state.devices.clone(),
            pinned: state.pinned.clone(),
            selected: state.selected_device.clone(),
            has_boards: !self.boards.is_empty(),
            status: state.status.clone(),
            modifiers_reported: state.modifiers_reported,
            visible: state.visible,
            balls,
            adaptive_supported: self.backdrop_supported,
            gnome: self.gnome_session,
        }
    }

    /// Does what the menu entry `id` says. A check entry toggles from the current setting, so
    /// the same id works from either menu.
    pub fn menu_action(&mut self, id: &str) -> Outcome {
        let flag = |host: &Self, name: &str| host.state.lock().unwrap().config[name] == json!(true);
        let (head, rest) = id.split_once(':').unwrap_or((id, ""));
        match (head, rest) {
            ("open", "") => self.open_controls(),
            ("show", "") => {
                let visible = self.state.lock().unwrap().visible;
                self.command(&json!({"op": "show", "value": !visible}));
            }
            ("board", "none") => {}
            ("board", key) if !key.is_empty() => self.command(&json!({"op": "connect", "id": key})),
            ("disconnect", "") => self.command(&json!({"op": "disconnect"})),
            ("style", name) => self.set_style(name),
            ("halo", "") => {
                let halo = self.state.lock().unwrap().config["appearance"]["halo"] == json!(true);
                self.set_halo(!halo);
            }
            ("colors", "") => self.open_colors(),
            ("highlight", name) => self.set_highlight(name),
            ("held", "") => self.set_flag("highlightPressed", !flag(self, "highlightPressed")),
            ("hands", name) if ["Both", "Left", "Right"].contains(&name) => {
                self.set_config(Map::from_iter([("hands".to_string(), json!(name))]));
            }
            ("pointing", "show") => self.set_flag("showPointing", !flag(self, "showPointing")),
            ("pointing", "pills") => self.set_flag("pointingPills", !flag(self, "pointingPills")),
            ("ball", choice) => match choice.split_once(':') {
                Some((side, ball)) => self.set_ball(side, ball),
                None => return Outcome::Unknown,
            },
            ("capitals", "") => self.set_flag("capitalAlphas", !flag(self, "capitalAlphas")),
            ("adaptive", "") => self.set_adaptive(!flag(self, "adaptiveContrast")),
            ("place", "") => self.place(),
            ("reload", "") => self.command(&json!({"op": "reload"})),
            ("quit" | "autostart" | "update" | "channel" | "gnome", _) => {
                return Outcome::App(id.to_string());
            }
            _ => return Outcome::Unknown,
        }
        // A native check entry flips itself when clicked: put every mark where the settings say.
        self.sync_menu();
        Outcome::Done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::defaults;

    fn view() -> MenuView {
        MenuView {
            config: defaults(),
            devices: json!([]),
            pinned: None,
            selected: Value::Null,
            has_boards: false,
            status: "Waiting for a Svalboard".to_string(),
            modifiers_reported: None,
            visible: true,
            balls: vec![],
            adaptive_supported: true,
            gnome: false,
        }
    }

    #[test]
    fn gnome_item_only_on_gnome_wayland() {
        let plain = view();
        let extras = Extras::default();
        assert!(find(&tray_menu(&plain, &extras), "gnome").is_none());
        assert!(find(&controls_menu(&plain), "gnome").is_none());
        let gnome = MenuView {
            gnome: true,
            ..view()
        };
        let tray = labels(&tray_menu(&gnome, &extras));
        let at = tray
            .iter()
            .position(|l| l == "Reload board layout")
            .unwrap();
        assert_eq!(tray[at + 1], "Turn on App Layers for GNOME");
        let controls = labels(&controls_menu(&gnome));
        let at = controls
            .iter()
            .position(|l| l == "Reload board layout")
            .unwrap();
        assert_eq!(
            controls[at + 1..at + 3],
            ["-", "Turn on App Layers for GNOME"]
        );
    }

    fn labels(entries: &[Entry]) -> Vec<String> {
        entries
            .iter()
            .map(|e| e.label().unwrap_or("-").to_string())
            .collect()
    }

    fn checked(entries: &[Entry], id: &str) -> bool {
        matches!(find(entries, id), Some(Entry::Check { checked: true, .. }))
    }

    #[test]
    fn test_settings_go_between_open_keybard_and_the_toggles() {
        let menu = controls_menu(&view());
        assert_eq!(
            labels(&menu),
            [
                "Open Keybard",
                "-",
                "Board",
                "-",
                "Style",
                "Outline shadow",
                "Colors…",
                "Layer highlight",
                "Highlight held keys",
                "Hands",
                "Pointing devices",
                "Capital letters",
                "Adaptive contrast",
                "-",
                "Place at bottom",
                "Reload board layout",
                "-",
                "Quit Keybard Overlay"
            ]
        );
    }

    #[test]
    fn the_tray_menu_names_the_build_and_ends_with_quit() {
        let extras = Extras {
            build: json!({"version": "v4.7", "keybardCommit": "abc1234", "testBuild": false}),
            autostart: Some(false),
            updates: Some(Updates {
                note: String::new(),
                available: None,
                channel: "stable".into(),
            }),
        };
        let menu = tray_menu(&view(), &extras);
        let names = labels(&menu);
        assert_eq!(names[0], "Keybard Overlay v4.7 · Keybard abc1234");
        assert_eq!(names[1], "Waiting for a Svalboard");
        assert_eq!(names.last().unwrap(), "Quit Keybard Overlay");
        assert!(names.contains(&"Start at login".to_string()));
        assert!(!checked(&menu, "autostart"));
        assert!(checked(&menu, "channel:stable") && !checked(&menu, "channel:unstable"));
        assert!(checked(&menu, "show"));
        // Nothing user-facing calls the app "Host".
        fn all(entries: &[Entry], out: &mut Vec<String>) {
            for e in entries {
                if let Some(l) = e.label() {
                    out.push(l.to_string());
                }
                if let Entry::Submenu { items, .. } = e {
                    all(items, out);
                }
            }
        }
        let mut every = Vec::new();
        all(&menu, &mut every);
        assert!(
            every
                .iter()
                .all(|l| !l.contains("Host") && !l.contains('(')),
            "{every:?}"
        );
    }

    #[test]
    fn a_paranoid_or_development_build_offers_no_updates() {
        let menu = tray_menu(&view(), &Extras::default());
        assert!(find(&menu, "updates").is_none());
        assert!(find(&menu, "autostart").is_none());
    }

    #[test]
    fn an_available_update_is_named_by_its_tag() {
        let updates = Updates {
            note: String::new(),
            available: Some("v4.7".into()),
            channel: "stable".into(),
        };
        let menu = tray_menu(
            &view(),
            &Extras {
                updates: Some(updates),
                ..Extras::default()
            },
        );
        assert_eq!(
            find(&menu, "updates").unwrap().label(),
            Some("Updates · v4.7 is ready")
        );
        assert_eq!(
            find(&menu, "update:install").unwrap().label(),
            Some("Install v4.7 and restart")
        );
        assert!(find(&menu, "update:check").is_none());
    }

    #[test]
    fn the_firmware_note_shows_only_for_boards_that_report_no_modifiers() {
        let mut v = view();
        assert!(find(&tray_menu(&v, &Extras::default()), "firmware").is_none());
        v.modifiers_reported = Some(true);
        assert!(find(&tray_menu(&v, &Extras::default()), "firmware").is_none());
        v.modifiers_reported = Some(false);
        assert_eq!(
            find(&tray_menu(&v, &Extras::default()), "firmware")
                .unwrap()
                .label(),
            Some(MODIFIER_NOTE)
        );
    }

    #[test]
    fn the_default_look_checks_outline_only_and_its_shadow() {
        let menu = settings(&view());
        assert!(checked(&menu, "style:Outline only"));
        assert!(!checked(&menu, "style:Dark"));
        assert!(checked(&menu, "halo"));
        assert!(checked(&menu, "highlight:Fade"));
        assert!(checked(&menu, "hands:Both"));
        assert!(checked(&menu, "held"));
        assert!(checked(&menu, "pointing:pills") && !checked(&menu, "pointing:show"));
    }

    #[test]
    fn a_style_stays_checked_whatever_the_shadow() {
        let mut v = view();
        v.config["appearance"] = PRESETS["Dark"].clone();
        v.config["appearance"]["halo"] = json!(true);
        assert!(checked(&settings(&v), "style:Dark"));
        v.config["appearance"]["fill"] = json!("#123456");
        let menu = settings(&v);
        assert!(
            keys(&PRESETS)
                .iter()
                .all(|name| !checked(&menu, &format!("style:{name}")))
        );
    }

    #[test]
    fn the_board_menu_lists_boards_and_marks_the_pinned_one() {
        let mut v = view();
        assert_eq!(
            labels(&board_menu(&v)),
            [
                "Follow the board in use",
                "-",
                "No Svalboard found",
                "-",
                "Disconnect"
            ]
        );
        assert!(matches!(
            find(&board_menu(&v), "disconnect"),
            Some(Entry::Item { enabled: false, .. })
        ));
        v.devices = json!([
            {"id": "a", "name": "Svalboard", "serial": "sval:AAAA1111"},
            {"id": "b", "name": "Svalboard", "serial": "sval:BBBB2222"},
            {"id": "c", "name": "Pad tester", "serial": ""},
        ]);
        v.selected = json!("b");
        v.has_boards = true;
        let menu = board_menu(&v);
        assert_eq!(
            labels(&menu),
            [
                "Follow the board in use",
                "-",
                "Svalboard · 1111",
                "Svalboard · 2222 · showing",
                "Pad tester",
                "-",
                "Disconnect"
            ]
        );
        assert!(checked(&menu, "board:auto"));
        v.pinned = Some("sval:AAAA1111".to_string());
        let menu = board_menu(&v);
        assert!(
            !checked(&menu, "board:auto")
                && checked(&menu, "board:a")
                && !checked(&menu, "board:b")
        );
        assert_eq!(
            find(&menu, "board:b").unwrap().label(),
            Some("Svalboard · 2222")
        );
        // A board without a serial is pinned by its id.
        v.pinned = Some("c".to_string());
        assert!(checked(&board_menu(&v), "board:c"));
    }

    #[test]
    fn the_ball_picker_shows_each_trackball_hand() {
        let mut v = view();
        assert!(find(&settings(&v), "balls:left").is_none());
        v.balls = vec![("right", "pearl_blue".to_string())];
        let menu = settings(&v);
        assert!(find(&menu, "balls:left").is_none());
        assert_eq!(
            find(&menu, "balls:right").unwrap().label(),
            Some("Right trackball")
        );
        assert!(checked(&menu, "ball:right:pearl_blue") && !checked(&menu, "ball:right:silver"));
        let Some(Entry::Submenu { items, .. }) = find(&menu, "balls:right") else {
            panic!()
        };
        assert_eq!(items.len(), BALL_NAMES.len());
    }

    #[test]
    fn adaptive_contrast_is_offered_only_where_it_works() {
        let mut v = view();
        v.adaptive_supported = false;
        assert!(find(&controls_menu(&v), "adaptive").is_none());
        assert!(find(&controls_menu(&v), "capitals").is_some());
    }

    #[test]
    fn menus_with_the_same_entries_update_in_place() {
        let v = view();
        let mut w = view();
        w.status = "Connected".to_string();
        w.config["capitalAlphas"] = json!(true);
        assert!(same_shape(
            &tray_menu(&v, &Extras::default()),
            &tray_menu(&w, &Extras::default())
        ));
        w.devices = json!([{"id": "a", "name": "Svalboard", "serial": "s"}]);
        assert!(!same_shape(
            &tray_menu(&v, &Extras::default()),
            &tray_menu(&w, &Extras::default())
        ));
    }
}
