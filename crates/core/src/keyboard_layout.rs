//! Which keyboard layout the computer is using, for Keybard's Key legends: Automatic. Reads only.
//! Port of the portable parts of `keybard_host/keyboard_layout.py`; the OS calls live in
//! `keybard-overlay-platform` behind `WindowsLayoutApi` and `X11LayoutApi`.
//!
//! Windows: the layout of the window in front (GetKeyboardLayout on its thread), so a switch made in any app
//! counts. Linux on X11: the active xkb group's layout. macOS and Wayland don't tell other apps the layout:
//! those report unavailable, and Keybard keeps the layout chosen in Settings.
//!
//! A reading is a JSON object for the state snapshot's osLayout:
//!   available: bool; layoutId: Keybard's layout id, or null when Keybard has no legends for it;
//!   name: the computer's own name for the layout; id: Windows' keyboard layout ID or the xkb layout.

use std::collections::HashMap;
use std::sync::OnceLock;

use serde_json::{Value, json};

/// Windows keyboard layout IDs (KLID) of layouts whose Keybard legends were checked against the
/// Windows layout tables, base, Shift and AltGr level (src/lib/autoLegends.ts AUTO_LAYOUT_IDS).
pub const WINDOWS_LAYOUTS: &[(&str, &str)] = &[
    ("00000409", "us"),
    ("00020409", "us_intl"),
    ("00000809", "uk"),
    ("00000407", "german"),
    ("0000040C", "french"),
    ("0000040A", "spanish"),
    ("00000410", "italian"),
    ("00000416", "br"),
    ("00010416", "br"),
    ("00000406", "danish"),
    ("00000807", "swiss"),
    ("00000419", "russian"),
    // Swedish and Finnish are the same layout on Windows (KBDSW.DLL, KBDFI.DLL); Keybard has one entry for both.
    ("0000041D", "swedish"),
    ("0000040B", "swedish"),
    ("00000414", "norwegian"),
];

/// xkb layouts with no variant (or nodeadkeys, which types the same characters).
pub const XKB_LAYOUTS: &[(&str, &str)] = &[
    ("us", "us"),
    ("gb", "uk"),
    ("de", "german"),
    ("fr", "french"),
    ("es", "spanish"),
    ("it", "italian"),
    ("br", "br"),
    ("dk", "danish"),
    ("se", "swedish"),
    ("fi", "swedish"),
    ("no", "norwegian"),
    ("ch", "swiss"),
    ("ru", "russian"),
];
pub const XKB_SAME_VARIANTS: &[&str] = &["", "nodeadkeys"];
/// xkb layouts Keybard has no legends for, by the name xkb gives them. us(intl) is not Windows'
/// US-International: its AltGr level differs (AltGr+' types ', AltGr+f types ë), so it isn't mapped.
pub const XKB_NAMES: &[(&str, &str)] = &[
    ("us(intl)", "English (US, intl., with dead keys)"),
    (
        "us(altgr-intl)",
        "English (US, intl., with AltGr dead keys)",
    ),
];

/// setxkbmap -query's text from the root window's _XKB_RULES_NAMES (rules, model, layout,
/// variant, options, each ended by a NUL).
pub fn query_from_rules_names(raw: &[u8]) -> String {
    let mut parts = raw
        .split(|b| *b == 0)
        .map(|p| String::from_utf8_lossy(p).into_owned());
    let mut next = || parts.next().unwrap_or_default();
    let (rules, model, layout, variant, options) = (next(), next(), next(), next(), next());
    format!(
        "rules: {rules}\nmodel: {model}\nlayout: {layout}\nvariant: {variant}\noptions: {options}\n"
    )
}

fn lookup(table: &[(&str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// macOS keyboard input sources (their IDs, as Text Input Sources names them) whose characters
/// match a layout Keybard has legends for. Deliberately short: most Mac layouts put symbols
/// in other places than the PC layout of the same language (British is US-like on a Mac),
/// and a wrong legend is worse than Keybard's own setting. Not yet checked on a Mac.
pub const MAC_LAYOUTS: &[(&str, &str)] = &[
    ("com.apple.keylayout.US", "us"),
    ("com.apple.keylayout.ABC", "us"),
    ("com.apple.keylayout.French", "fr_mac"),
    ("com.apple.keylayout.German", "german"),
];

/// The reading for a macOS input source: `id` is its input source ID, `name` its name in the
/// menu bar. An input method (Pinyin and the like) has no layout Keybard knows.
pub fn mac_reading(id: &str, name: Option<&str>) -> Value {
    json!({"available": true, "layoutId": lookup(MAC_LAYOUTS, id), "name": name, "id": id})
}

/// The reading when the layout can't be known.
pub fn unavailable() -> Value {
    json!({"available": false, "layoutId": null, "name": null, "id": null})
}

/// The keyboard layout ID (KLID, 8 hex digits) of an input locale handle.
///
/// The high word is the keyboard: a KLID's low word, or 0xFnnn for a layout variant whose KLID is
/// the one with that "Layout Id" in the registry (layout_ids: {"0001": "00020409", ...}).
/// An IME (0xEnnn) is named by the whole handle, as its registry key is.
pub fn klid_for_hkl(hkl: i64, layout_ids: Option<&HashMap<String, String>>) -> String {
    let hkl = hkl & 0xFFFF_FFFF;
    let device = hkl >> 16;
    if device & 0xF000 == 0xF000 {
        let found = layout_ids.and_then(|ids| ids.get(&format!("{:04x}", device & 0x0FFF)));
        return match found {
            Some(klid) => klid.to_uppercase(),
            None => format!("{hkl:08X}"), // unknown variant: matches no layout
        };
    }
    if device & 0xF000 == 0xE000 {
        return format!("{hkl:08X}");
    }
    format!("0000{device:04X}")
}

pub fn windows_reading(klid: &str, name: Option<&str>) -> Value {
    json!({"available": true, "layoutId": lookup(WINDOWS_LAYOUTS, klid), "name": name, "id": klid})
}

/// From `setxkbmap -query` output and the active group, the reading for that group's layout.
pub fn xkb_reading(query: &str, group: i64) -> Value {
    static FIELD: OnceLock<regex_lite::Regex> = OnceLock::new();
    let field = FIELD.get_or_init(|| regex_lite::Regex::new(r"(?m)^(\w+):[ \t]*(.*)$").unwrap());
    let mut fields: HashMap<&str, &str> = HashMap::new();
    for c in field.captures_iter(query) {
        fields.insert(c.get(1).unwrap().as_str(), c.get(2).unwrap().as_str());
    }
    let split = |name: &str| -> Vec<String> {
        fields
            .get(name)
            .unwrap_or(&"")
            .split(',')
            .map(|x| x.trim().to_string())
            .collect()
    };
    let layouts = split("layout");
    let variants = split("variant");
    if layouts[0].is_empty() || group < 0 || group as usize >= layouts.len() {
        return unavailable();
    }
    let group = group as usize;
    let layout = &layouts[group];
    let variant = variants.get(group).map_or("", String::as_str);
    let known = if XKB_SAME_VARIANTS.contains(&variant) {
        lookup(XKB_LAYOUTS, layout)
    } else {
        None
    };
    let xkb = if variant.is_empty() {
        layout.clone()
    } else {
        format!("{layout}({variant})")
    };
    let name = lookup(XKB_NAMES, &xkb).unwrap_or(&xkb);
    json!({"available": true, "layoutId": known, "name": name, "id": xkb})
}

/// Something that reads the layout. `Ok(None)` means keep the last reading; an error is
/// treated the same by `LayoutReader`.
pub trait LayoutSource: Send {
    fn read(&mut self) -> Result<Option<Value>, String>;
    fn close(&mut self) {}
}

/// The Win32 calls the Windows source needs (implemented in `keybard-overlay-platform`).
pub trait WindowsLayoutApi: Send {
    /// GetForegroundWindow; 0 when nothing is in front.
    fn foreground_window(&mut self) -> isize;
    /// GetWindowThreadProcessId(window, NULL).
    fn window_thread(&mut self, window: isize) -> u32;
    /// GetKeyboardLayout(thread); 0 when none.
    fn keyboard_layout(&mut self, thread: u32) -> isize;
    /// The registry's variant ids ("0001") to KLIDs; read once, when first needed.
    fn layout_ids(&mut self) -> HashMap<String, String>;
    /// The registry's "Layout Text" for a KLID.
    fn layout_name(&mut self, klid: &str) -> Option<String>;
}

/// Windows: the layout of the window in front.
pub struct WindowsSource<A: WindowsLayoutApi> {
    pub api: A,
    names: HashMap<String, Option<String>>,
    read_once: bool,
}

impl<A: WindowsLayoutApi> WindowsSource<A> {
    pub fn new(api: A) -> Self {
        WindowsSource {
            api,
            names: HashMap::new(),
            read_once: false,
        }
    }
}

impl<A: WindowsLayoutApi> LayoutSource for WindowsSource<A> {
    fn read(&mut self) -> Result<Option<Value>, String> {
        // Nothing in front (a desktop switch, the lock screen), this app's own window, or a
        // window whose thread has no layout (a console): nothing to read there.
        let window = self.api.foreground_window();
        let mut hkl = match window {
            0 => 0,
            window => {
                let thread = self.api.window_thread(window);
                self.api.keyboard_layout(thread)
            }
        };
        if hkl == 0 {
            if self.read_once {
                return Ok(None); // keep the last reading
            }
            // No reading yet: the layout programs start with, this thread's, rather than
            // reporting the layout unavailable until another window comes to the front.
            hkl = self.api.keyboard_layout(0);
            if hkl == 0 {
                return Ok(None);
            }
        }
        self.read_once = true;
        let ids = self.api.layout_ids();
        let klid = klid_for_hkl(hkl as i64, Some(&ids));
        if !self.names.contains_key(&klid) {
            let name = self.api.layout_name(&klid);
            self.names.insert(klid.clone(), name);
        }
        Ok(Some(windows_reading(&klid, self.names[&klid].as_deref())))
    }
}

/// The X11 calls the X11 source needs. Linux is not implemented in
/// `keybard-overlay-platform` yet: it would open the display with `XOpenDisplay`, read the
/// group with `XkbGetState(display, XkbUseCoreKbd = 0x100, &state)` and run
/// `setxkbmap -query` (2 s timeout) for the layout list.
pub trait X11LayoutApi: Send {
    /// The active xkb group, or None when XkbGetState fails.
    fn group(&mut self) -> Option<u8>;
    /// `setxkbmap -query`'s output.
    fn query(&mut self) -> Result<String, String>;
    fn close(&mut self) {}
}

/// Linux on X11: the active xkb group's layout.
pub struct X11Source<A: X11LayoutApi> {
    pub api: A,
    group: Option<u8>,
    query: Option<String>,
    reading: Option<Value>,
}

impl<A: X11LayoutApi> X11Source<A> {
    pub fn new(api: A) -> Self {
        X11Source {
            api,
            group: None,
            query: None,
            reading: None,
        }
    }
}

impl<A: X11LayoutApi> LayoutSource for X11Source<A> {
    fn read(&mut self) -> Result<Option<Value>, String> {
        let Some(group) = self.api.group() else {
            return Ok(None);
        };
        // The layout list changes rarely: ask setxkbmap only when the group changes (and once at start).
        if Some(group) != self.group || self.query.is_none() {
            let query = self.api.query().unwrap_or_default();
            self.group = Some(group);
            self.reading = Some(xkb_reading(&query, group as i64));
            self.query = Some(query);
        }
        Ok(self.reading.clone())
    }

    fn close(&mut self) {
        self.api.close();
    }
}

/// Which source a platform reads the layout with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Windows,
    X11,
    /// macOS, Wayland, or no display: the layout can't be read.
    Unavailable,
}

/// The source for a platform (Python's `sys.platform` names: "win32", "darwin", "linux")
/// and environment.
pub fn source_kind(platform: &str, env: &dyn Fn(&str) -> Option<String>) -> SourceKind {
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    if platform == "win32" {
        SourceKind::Windows
    } else if platform == "darwin" || set("WAYLAND_DISPLAY") || !set("DISPLAY") {
        SourceKind::Unavailable
    } else {
        SourceKind::X11
    }
}

/// The running platform's name in Python's `sys.platform` terms.
pub fn current_platform() -> &'static str {
    if cfg!(windows) {
        "win32"
    } else if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    }
}

/// Reads the computer's keyboard layout. read() is cheap; call it as often as the caller likes (the
/// Overlay does, at most 4 times a second while someone is looking). None from read() means keep the last.
pub struct LayoutReader {
    source: Option<Box<dyn LayoutSource>>,
    fixed: Option<Value>,
}

impl LayoutReader {
    /// A reader over a given source.
    pub fn with_source(source: Box<dyn LayoutSource>) -> LayoutReader {
        LayoutReader {
            source: Some(source),
            fixed: None,
        }
    }

    /// A reader that always reports unavailable.
    pub fn unavailable() -> LayoutReader {
        LayoutReader {
            source: None,
            fixed: Some(unavailable()),
        }
    }

    /// The reader for a platform: `make` builds the OS source for `SourceKind::Windows` or
    /// `SourceKind::X11`; an error from it (no display, no library) means unavailable.
    pub fn for_platform(
        platform: &str,
        env: &dyn Fn(&str) -> Option<String>,
        make: impl FnOnce(SourceKind) -> Result<Box<dyn LayoutSource>, String>,
    ) -> LayoutReader {
        match source_kind(platform, env) {
            SourceKind::Unavailable => LayoutReader::unavailable(),
            kind => match make(kind) {
                Ok(source) => LayoutReader::with_source(source),
                Err(_) => LayoutReader::unavailable(),
            },
        }
    }

    pub fn read(&mut self) -> Option<Value> {
        if let Some(fixed) = &self.fixed {
            return Some(fixed.clone());
        }
        self.source.as_mut()?.read().unwrap_or(None)
    }

    pub fn close(&mut self) {
        if let Some(source) = self.source.as_mut() {
            source.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// GetForegroundWindow / GetWindowThreadProcessId / GetKeyboardLayout for one window and its
    /// thread, and the registry as on Windows: layout variants by "Layout Id", and names.
    struct FakeUser32 {
        hkl: i64,
        window: isize,
        thread: u32,
        asked: Arc<Mutex<Vec<isize>>>,
        ids: HashMap<String, String>,
        names: Option<Arc<Mutex<Vec<String>>>>,
    }

    fn names(klid: &str) -> Option<&'static str> {
        lookup(
            &[
                ("00000409", "US"),
                ("00020409", "United States-International"),
                ("00010409", "United States-Dvorak"),
                ("00000407", "German"),
                ("0000040C", "French"),
                ("00000809", "United Kingdom"),
                ("00000411", "Japanese"),
                ("00000807", "Swiss German"),
            ],
            klid,
        )
    }

    impl WindowsLayoutApi for FakeUser32 {
        fn foreground_window(&mut self) -> isize {
            self.window
        }
        fn window_thread(&mut self, window: isize) -> u32 {
            self.asked.lock().unwrap().push(window);
            self.thread
        }
        fn keyboard_layout(&mut self, thread: u32) -> isize {
            (if thread == self.thread {
                self.hkl
            } else {
                0x04090409
            }) as isize
        }
        fn layout_ids(&mut self) -> HashMap<String, String> {
            self.ids.clone()
        }
        fn layout_name(&mut self, klid: &str) -> Option<String> {
            match &self.names {
                Some(calls) => {
                    calls.lock().unwrap().push(klid.to_string());
                    Some("German".into())
                }
                None => names(klid).map(str::to_string),
            }
        }
    }

    fn fake(hkl: i64) -> FakeUser32 {
        FakeUser32 {
            hkl,
            window: 0x1234,
            thread: 77,
            asked: Arc::default(),
            ids: HashMap::from([
                ("0001".to_string(), "00020409".to_string()),
                ("0002".to_string(), "00010409".to_string()),
            ]),
            names: None,
        }
    }

    fn windows(hkl: i64) -> LayoutReader {
        LayoutReader::with_source(Box::new(WindowsSource::new(fake(hkl))))
    }

    #[test]
    fn test_language_and_keyboard_ids() {
        let cases: &[(i64, &str, &str)] = &[
            (0x04070407, "german", "00000407"),
            (0x04090409, "us", "00000409"),
            (0xF0010409, "us_intl", "00020409"), // US-International: a layout variant, found by its Layout Id
            (0x040C040C, "french", "0000040C"),
            (0x08090809, "uk", "00000809"),
            (0x08070807, "swiss", "00000807"),
            (0x04070409, "german", "00000407"), // English (US) language with the German keyboard
            (0x04090407, "us", "00000409"),     // German language with the US keyboard
            (0x041D041D, "swedish", "0000041D"),
            (0x040B040B, "swedish", "0000040B"), // Finnish: the same layout as Swedish
            (0x04140414, "norwegian", "00000414"),
            (0x04060406, "danish", "00000406"),
        ];
        for &(hkl, layout, klid) in cases {
            let reading = windows(hkl).read().unwrap();
            assert_eq!(
                (reading["layoutId"].as_str(), reading["id"].as_str()),
                (Some(layout), Some(klid)),
                "{hkl:x}"
            );
            assert_eq!(reading["available"], json!(true));
        }
    }

    #[test]
    fn test_unknown_layouts_name_themselves_and_have_no_legends() {
        let japanese = windows(0x04110411).read().unwrap();
        assert_eq!(
            japanese,
            json!({"available": true, "layoutId": null, "name": "Japanese", "id": "00000411"})
        );
        let dvorak = windows(0xF0020409).read().unwrap();
        assert_eq!(
            (&dvorak["layoutId"], &dvorak["id"], &dvorak["name"]),
            (
                &json!(null),
                &json!("00010409"),
                &json!("United States-Dvorak")
            )
        );
        // An IME, and a variant missing from the registry, match no layout (never a guess at US).
        assert!(windows(0xE0010411).read().unwrap()["layoutId"].is_null());
        assert!(windows(0xF0090409).read().unwrap()["layoutId"].is_null());
    }

    #[test]
    fn test_reads_the_window_in_front() {
        let api = fake(0x04070407);
        let asked = api.asked.clone();
        let mut reader = LayoutReader::with_source(Box::new(WindowsSource::new(api)));
        reader.read();
        assert_eq!(*asked.lock().unwrap(), vec![0x1234]);
    }

    #[test]
    fn test_nothing_in_front_keeps_the_last_reading() {
        let mut source = WindowsSource::new(fake(0x04070407));
        assert_eq!(source.read().unwrap().unwrap()["layoutId"], "german");
        source.api.window = 0;
        assert_eq!(source.read().unwrap(), None);
        // A window whose thread has no layout (a console) says nothing either.
        source.api.window = 0x1234;
        source.api.hkl = 0;
        assert_eq!(source.read().unwrap(), None);
    }

    #[test]
    fn test_nothing_to_read_at_start_reads_the_layout_programs_start_with() {
        // Nothing in front, or a console in front, before any reading: this thread's layout
        // (thread 0; the fake answers US), never "unavailable" until a window switch.
        for (window, hkl) in [(0, 0x04070407), (0x1234, 0)] {
            let mut api = fake(hkl);
            api.window = window;
            let mut source = WindowsSource::new(api);
            let reading = source.read().unwrap().unwrap();
            assert_eq!(
                (&reading["available"], &reading["layoutId"]),
                (&json!(true), &json!("us"))
            );
            // The window in front, once it has a layout, wins.
            source.api.window = 0x1234;
            source.api.hkl = 0x04070407;
            assert_eq!(source.read().unwrap().unwrap()["layoutId"], "german");
        }
    }

    #[test]
    fn test_names_are_looked_up_once_per_layout() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mut api = fake(0x04070407);
        api.ids = HashMap::new();
        api.names = Some(calls.clone());
        let mut reader = LayoutReader::with_source(Box::new(WindowsSource::new(api)));
        for _ in 0..5 {
            reader.read();
        }
        assert_eq!(*calls.lock().unwrap(), vec!["00000407".to_string()]);
    }

    #[test]
    fn test_klid_for_hkl() {
        assert_eq!(klid_for_hkl(0x04070407, None), "00000407");
        assert_eq!(klid_for_hkl(-0x0FFEFBF7, None), "F0010409"); // a signed handle; the variant isn't in the registry
        let ids = HashMap::from([("0001".to_string(), "00020409".to_string())]);
        assert_eq!(klid_for_hkl(0xF0010409, Some(&ids)), "00020409");
    }

    // OtherSystemsTests

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn test_macos_and_wayland_are_unavailable() {
        let cases: [(&str, &'static [(&'static str, &'static str)]); 3] = [
            ("darwin", &[]),
            (
                "linux",
                &[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")],
            ),
            ("linux", &[]),
        ];
        for (platform, vars) in cases {
            let made = std::cell::Cell::new(false);
            let mut reader = LayoutReader::for_platform(platform, &env(vars), |_| {
                made.set(true);
                Err("unused".into())
            });
            assert_eq!(reader.read(), Some(unavailable()), "{platform} {vars:?}");
            assert!(!made.get());
        }
    }

    #[test]
    fn layout_reader_platform_choice() {
        assert_eq!(source_kind("win32", &env(&[])), SourceKind::Windows);
        assert_eq!(
            source_kind("linux", &env(&[("DISPLAY", ":0")])),
            SourceKind::X11
        );
        assert_eq!(
            source_kind("linux", &env(&[("DISPLAY", "")])),
            SourceKind::Unavailable
        );
        assert_eq!(
            source_kind("linux", &env(&[("DISPLAY", ":0"), ("WAYLAND_DISPLAY", "")])),
            SourceKind::X11
        );
        assert_eq!(
            source_kind("darwin", &env(&[("DISPLAY", ":0")])),
            SourceKind::Unavailable
        );
        // A source that can't start (no X display) is unavailable.
        let mut reader = LayoutReader::for_platform("linux", &env(&[("DISPLAY", ":0")]), |_| {
            Err("No X display".into())
        });
        assert_eq!(reader.read(), Some(unavailable()));
    }

    #[test]
    fn test_x11_reads_the_active_group() {
        let query = "rules:      evdev\nmodel:      pc105\nlayout:     us,de,jp\nvariant:    ,nodeadkeys,\n";
        assert_eq!(xkb_reading(query, 0)["layoutId"], json!("us"));
        assert_eq!(
            xkb_reading(query, 1),
            json!({"available": true, "layoutId": "german", "name": "de(nodeadkeys)", "id": "de(nodeadkeys)"})
        );
        assert!(xkb_reading(query, 2)["layoutId"].is_null());
        assert!(xkb_reading("layout: us\nvariant: dvorak\n", 0)["layoutId"].is_null());
        assert_eq!(xkb_reading("layout: gb\n", 0)["layoutId"], json!("uk"));
        for (xkb, layout) in [
            ("se", "swedish"),
            ("fi", "swedish"),
            ("no", "norwegian"),
            ("dk", "danish"),
        ] {
            let reading = xkb_reading(&format!("layout: {xkb}\n"), 0);
            assert_eq!(reading["layoutId"], json!(layout), "{xkb}");
        }
        assert_eq!(xkb_reading("", 0)["available"], json!(false));
        assert_eq!(xkb_reading("layout: us\n", 3)["available"], json!(false));
    }

    struct FakeX11 {
        groups: std::vec::IntoIter<u8>,
        runs: Arc<Mutex<usize>>,
    }

    impl X11LayoutApi for FakeX11 {
        fn group(&mut self) -> Option<u8> {
            self.groups.next()
        }
        fn query(&mut self) -> Result<String, String> {
            *self.runs.lock().unwrap() += 1;
            Ok("layout: us,de\nvariant: ,\n".into())
        }
    }

    #[test]
    fn test_x11_asks_setxkbmap_only_when_the_group_changes() {
        let runs = Arc::new(Mutex::new(0));
        let api = FakeX11 {
            groups: vec![0, 0, 0, 1].into_iter(),
            runs: runs.clone(),
        };
        let mut reader = LayoutReader::with_source(Box::new(X11Source::new(api)));
        let ids: Vec<Value> = (0..4)
            .map(|_| reader.read().unwrap()["layoutId"].clone())
            .collect();
        assert_eq!(
            ids,
            vec![json!("us"), json!("us"), json!("us"), json!("german")]
        );
        assert_eq!(*runs.lock().unwrap(), 2);
    }

    struct Failing;
    impl LayoutSource for Failing {
        fn read(&mut self) -> Result<Option<Value>, String> {
            Err("OSError".into())
        }
    }

    #[test]
    fn test_a_failing_read_keeps_the_last() {
        assert_eq!(LayoutReader::with_source(Box::new(Failing)).read(), None);
    }

    #[test]
    fn test_x11_us_intl_is_named_but_not_mapped() {
        // xkb's us(intl) differs from Windows' US-International at AltGr, so Keybard has no legends for it.
        let reading = xkb_reading(&query_from_rules_names(b"evdev pc105 us intl "), 0);
        assert_eq!(
            reading,
            json!({"available": true, "layoutId": null, "name": "English (US, intl., with dead keys)", "id": "us(intl)"})
        );
        // An empty variant (as an X server writes it) is no variant.
        assert_eq!(
            xkb_reading(&query_from_rules_names(b"evdev pc105 us   "), 0)["layoutId"],
            json!("us")
        );
    }

    #[test]
    fn windows_us_international_has_its_own_legends() {
        assert_eq!(
            windows_reading("00020409", Some("United States-International"))["layoutId"],
            json!("us_intl")
        );
        assert_eq!(
            windows_reading("00000409", Some("US"))["layoutId"],
            json!("us")
        );
    }

    #[test]
    fn mac_input_sources_map_only_where_the_characters_match() {
        assert_eq!(
            mac_reading("com.apple.keylayout.US", Some("U.S.")),
            json!({"available": true, "layoutId": "us", "name": "U.S.", "id": "com.apple.keylayout.US"})
        );
        assert_eq!(
            mac_reading("com.apple.keylayout.French", Some("French"))["layoutId"],
            json!("fr_mac")
        );
        // British on a Mac is not the PC's UK layout, and an input method is no layout at all.
        assert!(mac_reading("com.apple.keylayout.British", Some("British"))["layoutId"].is_null());
        assert!(mac_reading("com.apple.inputmethod.SCIM.ITABC", None)["layoutId"].is_null());
    }
}
