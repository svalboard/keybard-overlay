//! Site rules on Linux: the host name in the browser's address bar, through AT-SPI (the Linux
//! accessibility bus that screen readers use), as Windows reads it through UI Automation. No
//! browser extension is involved.
//!
//! * The browser window in front is the AT-SPI frame named as that window is titled, else the
//!   frame with the ACTIVE state (the compositor paths in `linux_apps` say which window is in
//!   front and its title; only the title's hash reaches this module).
//! * Its address bar: Firefox's has the ID `urlbar-input`; Chromium-based browsers' (Chrome,
//!   Chromium, Brave, Edge) is the entry of class `OmniboxViewViews`, else the first entry
//!   outside the page. The search walks the window's own controls only, never the web page.
//! * The found node is kept per window and found again when it fails.
//!
//! Browsers only build their accessibility tree while accessibility is on. [`Accessibility`]
//! turns it on (`org.a11y.Status.IsEnabled`) only while a board has a website rule, and back off
//! when none has one or the Overlay quits. Firefox notices at once; Chromium-based browsers only
//! when they start.
//!
//! Only the host name ("cad.onshape.com") leaves this module, never the address or a title,
//! and nothing here logs or keeps them.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::Duration;

use dbus::blocking::Connection;
use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
use dbus::channel::Channel;
use keybard_overlay_core::site_rules::{Address, AddressReader, host_of_address, title_hash};

/// The longest one call to a browser may take: a hung browser can't hold the reader long.
const CALL_TIMEOUT: Duration = Duration::from_millis(250);
/// Windows whose address bar node is kept.
const KEPT: usize = 32;
/// The most nodes looked at to find an address bar (Chromium's controls are about 270).
const SEARCH_NODES: usize = 1200;
const SEARCH_DEPTH: usize = 20;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const TEXT: &str = "org.a11y.atspi.Text";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const NULL: &str = "/org/a11y/atspi/null";

// AT-SPI roles (AtspiRole) and states (AtspiStateType).
const ROLE_COMBO_BOX: u32 = 11;
const ROLE_MENU: u32 = 33;
const ROLE_MENU_BAR: u32 = 34;
const ROLE_POPUP_MENU: u32 = 41;
const ROLE_ENTRY: u32 = 79;
const ROLE_DOCUMENT_FRAME: u32 = 82;
const ROLE_DOCUMENT_WEB: u32 = 95;
const STATE_ACTIVE: u32 = 1;
const STATE_DEFUNCT: u32 = 6;
const STATE_FOCUSED: u32 = 12;

/// Subtrees never searched: web pages and menus.
const SKIPPED: &[u32] = &[
    ROLE_DOCUMENT_WEB,
    ROLE_DOCUMENT_FRAME,
    ROLE_MENU,
    ROLE_MENU_BAR,
    ROLE_POPUP_MENU,
];

type Node = (String, dbus::Path<'static>);

fn has_state(states: &[u32], state: u32) -> bool {
    states
        .get((state / 32) as usize)
        .is_some_and(|word| word & (1 << (state % 32)) != 0)
}

/// What an address bar looks like, from its role and attributes: 2 for a sure match (Firefox's
/// `urlbar-input`, Chromium's omnibox), 1 for any entry (a fallback), 0 for none.
pub fn address_bar_score(role: u32, attributes: &HashMap<String, String>) -> u8 {
    if attributes.get("id").is_some_and(|id| id == "urlbar-input")
        || attributes
            .get("class")
            .is_some_and(|class| class == "OmniboxViewViews")
    {
        return 2;
    }
    u8::from(role == ROLE_ENTRY)
}

/// The accessibility bus's address: `AT_SPI_BUS_ADDRESS`, else asked of `org.a11y.Bus` on the
/// session bus.
fn bus_address() -> Option<String> {
    if let Ok(address) = std::env::var("AT_SPI_BUS_ADDRESS")
        && !address.is_empty()
    {
        return Some(address);
    }
    let session = Connection::new_session().ok()?;
    let proxy = session.with_proxy("org.a11y.Bus", "/org/a11y/bus", CALL_TIMEOUT);
    let (address,): (String,) = proxy.method_call("org.a11y.Bus", "GetAddress", ()).ok()?;
    (!address.is_empty()).then_some(address)
}

fn connect() -> Option<Connection> {
    let mut channel = Channel::open_private(&bus_address()?).ok()?;
    channel.register().ok()?;
    Some(Connection::from(channel))
}

/// Whether website rules can work here, for Keybard's App Layers panel and the log: "ready" when
/// the accessibility bus answers, else "off" with the reason. Port of `atspi.status`.
pub fn status(source_knows_windows: bool) -> (&'static str, Option<&'static str>) {
    if !source_knows_windows {
        return (
            "off",
            Some("this desktop does not say which window is in front"),
        );
    }
    match connect() {
        Some(_) => ("ready", None),
        None => (
            "off",
            Some("no AT-SPI accessibility bus (install and start at-spi2-core)"),
        ),
    }
}

#[derive(Clone)]
struct Found {
    frame: Node,
    entry: Node,
}

pub struct AtspiAddressBar {
    conn: Option<Connection>,
    found: HashMap<u64, Found>,
    order: VecDeque<u64>,
}

impl Default for AtspiAddressBar {
    fn default() -> Self {
        Self::new()
    }
}

impl AtspiAddressBar {
    /// Connects on first use, so it can be made before accessibility is on.
    pub fn new() -> Self {
        AtspiAddressBar {
            conn: None,
            found: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn conn(&mut self) -> Option<&Connection> {
        if self.conn.is_none() {
            self.conn = connect();
        }
        self.conn.as_ref()
    }

    fn call<R: dbus::arg::ReadAll>(
        conn: &Connection,
        node: &Node,
        method: &str,
    ) -> Result<R, dbus::Error> {
        conn.with_proxy(node.0.as_str(), node.1.clone(), CALL_TIMEOUT)
            .method_call(ACCESSIBLE, method, ())
    }

    /// A node's children, without the null references Chromium gives for children it hasn't
    /// made yet (asking for each by index sometimes makes them).
    fn children(conn: &Connection, node: &Node) -> Vec<Node> {
        let mut children = Self::call::<(Vec<Node>,)>(conn, node, "GetChildren")
            .map(|(c,)| c)
            .unwrap_or_default();
        for (index, child) in children.iter_mut().enumerate() {
            if &*child.1 == NULL
                && let Ok(i) = i32::try_from(index)
                && let Ok((made,)) = conn
                    .with_proxy(node.0.as_str(), node.1.clone(), CALL_TIMEOUT)
                    .method_call::<(Node,), _, _, _>(ACCESSIBLE, "GetChildAtIndex", (i,))
            {
                *child = made;
            }
        }
        children.retain(|child| &*child.1 != NULL);
        children
    }

    fn states(conn: &Connection, node: &Node) -> Result<Vec<u32>, dbus::Error> {
        Self::call::<(Vec<u32>,)>(conn, node, "GetState").map(|(s,)| s)
    }

    /// The address bar in a window's controls, by a breadth-first walk that skips web pages and
    /// menus (the toolbar comes before the page, so the walk is short).
    fn search(conn: &Connection, frame: &Node) -> Option<Node> {
        // A tree just woken up (see `find`) may take a moment to fill in.
        for _ in 0..4 {
            if !Self::children(conn, frame).is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        let mut queue = VecDeque::from([(frame.clone(), 0usize)]);
        let mut fallback = None;
        let mut seen = 0;
        while let Some((node, depth)) = queue.pop_front() {
            seen += 1;
            if seen > SEARCH_NODES {
                break;
            }
            let Ok((role,)) = Self::call::<(u32,)>(conn, &node, "GetRole") else {
                continue;
            };
            if SKIPPED.contains(&role) {
                continue;
            }
            if role == ROLE_ENTRY || role == ROLE_COMBO_BOX {
                let attributes =
                    Self::call::<(HashMap<String, String>,)>(conn, &node, "GetAttributes")
                        .map(|(a,)| a)
                        .unwrap_or_default();
                match address_bar_score(role, &attributes) {
                    2 => return Some(node),
                    1 if fallback.is_none() => fallback = Some(node.clone()),
                    _ => {}
                }
            }
            if depth < SEARCH_DEPTH {
                queue.extend(
                    Self::children(conn, &node)
                        .into_iter()
                        .map(|child| (child, depth + 1)),
                );
            }
        }
        fallback
    }

    /// A frame's name (its window's title) as a [`title_hash`]; None for no name.
    fn name_hash(conn: &Connection, node: &Node) -> Option<u64> {
        let proxy = conn.with_proxy(node.0.as_str(), node.1.clone(), CALL_TIMEOUT);
        let name: String = proxy.get(ACCESSIBLE, "Name").ok()?;
        (!name.is_empty()).then(|| title_hash(&name))
    }

    fn alive(conn: &Connection, node: &Node) -> Option<Vec<u32>> {
        Self::states(conn, node)
            .ok()
            .filter(|s| !has_state(s, STATE_DEFUNCT))
    }

    /// Chromium builds its tree only once something asks for an object's attributes (it takes
    /// that as a screen reader at work). Asked of the browser's app alone, never of every app:
    /// other Chromium-based apps (Electron) would build theirs for nothing.
    fn wake(conn: &Connection, app: &Node) {
        let _ = Self::call::<(HashMap<String, String>,)>(conn, app, "GetAttributes");
    }

    /// The browser window's frame and its address bar, among every app on the bus: the frame
    /// named as the window in front is titled, else the frame with the ACTIVE state. (Chromium
    /// reports ACTIVE only once its tree is awake, so the title comes first.)
    fn find(conn: &Connection, title: u64) -> Option<Found> {
        let own = conn.unique_name().to_string();
        let root: Node = (REGISTRY.to_string(), dbus::Path::from(ROOT));
        let mut active = None;
        for app in Self::children(conn, &root) {
            if app.0 == own {
                continue;
            }
            for frame in Self::children(conn, &app) {
                if Self::name_hash(conn, &frame) == Some(title) {
                    Self::wake(conn, &app);
                    if let Some(entry) = Self::search(conn, &frame) {
                        return Some(Found { frame, entry });
                    }
                }
                if active.is_none()
                    && Self::states(conn, &frame).is_ok_and(|s| has_state(&s, STATE_ACTIVE))
                {
                    active = Some((app.clone(), frame));
                }
            }
        }
        // The window in front: its address bar, or none (not a browser window).
        let (app, frame) = active?;
        Self::wake(conn, &app);
        Self::search(conn, &frame).map(|entry| Found { frame, entry })
    }

    fn keep(&mut self, window: u64, found: Found) {
        if !self.found.contains_key(&window) {
            if self.found.len() >= KEPT
                && let Some(oldest) = self.order.pop_front()
            {
                self.found.remove(&oldest);
            }
            self.order.push_back(window);
        }
        self.found.insert(window, found);
    }

    /// The address bar for this window: the one kept for it while its frame is still there and
    /// still the window (its name is the title, or it is active), else found again.
    fn locate(&mut self, window: u64, title: u64) -> Option<Found> {
        let kept = self.found.get(&window).cloned();
        let conn = self.conn()?;
        let kept_alive = kept
            .as_ref()
            .and_then(|k| Self::alive(conn, &k.frame).map(|states| (k, states)));
        if let Some((kept, states)) = &kept_alive
            && (has_state(states, STATE_ACTIVE)
                || Self::name_hash(conn, &kept.frame) == Some(title))
        {
            return Some((*kept).clone());
        }
        match Self::find(conn, title) {
            Some(found) => {
                self.keep(window, found.clone());
                Some(found)
            }
            // Nothing matches (the browser hasn't caught up with the title yet): the one kept for
            // this window, while it is still there.
            None => kept_alive.map(|(kept, _)| kept.clone()),
        }
    }

    fn read(conn: &Connection, entry: &Node) -> Result<Address, dbus::Error> {
        let states = Self::states(conn, entry)?;
        if has_state(&states, STATE_DEFUNCT) {
            return Err(dbus::Error::new_failed("gone"));
        }
        if has_state(&states, STATE_FOCUSED) {
            return Ok(Address::Keep);
        }
        let proxy = conn.with_proxy(entry.0.as_str(), entry.1.clone(), CALL_TIMEOUT);
        let count: i32 = proxy.get(TEXT, "CharacterCount")?;
        let (text,): (String,) = proxy.method_call(TEXT, "GetText", (0i32, count.max(0)))?;
        Ok(Address::Host(host_of_address(&text)))
    }
}

impl AddressReader for AtspiAddressBar {
    /// The host name in the address bar of the browser window in front, Keep while the person
    /// types in it, or no host (accessibility off, not found, not a web page, or a failed call).
    fn host(&mut self, window: u64, _browser: &str, title: u64) -> Address {
        if window == 0 {
            return Address::Host(None);
        }
        for attempt in 0..2 {
            let Some(found) = self.locate(window, title) else {
                // The bus may have gone (a new login, the bus restarted): connect again next time.
                if self
                    .conn
                    .as_ref()
                    .is_some_and(|c| Self::children(c, &(REGISTRY.into(), ROOT.into())).is_empty())
                {
                    self.conn = None;
                }
                return Address::Host(None);
            };
            let Some(conn) = self.conn.as_ref() else {
                return Address::Host(None);
            };
            match Self::read(conn, &found.entry) {
                Ok(address) => return address,
                // The browser rebuilt its toolbar: find the address bar again, once.
                Err(_) if attempt == 0 => self.forget(window),
                Err(_) => break,
            }
        }
        Address::Host(None)
    }

    fn forget(&mut self, window: u64) {
        self.found.remove(&window);
        self.order.retain(|w| *w != window);
    }
}

// ---------------------------------------------------------------- turning accessibility on

/// Turns the desktop's accessibility on (`org.a11y.Status.IsEnabled`) while website rules need
/// it, and back off afterwards. It never touches a setting it didn't change: when accessibility
/// is already on (a screen reader, or the person's choice), it leaves it alone.
///
/// On GNOME-style desktops the bus keeps this in the `org.gnome.desktop.interface
/// toolkit-accessibility` setting, which outlives the session; a marker file records that the
/// Overlay turned it on, so a crashed or killed Overlay puts it back the next time it starts.
/// `ScreenReaderEnabled` is never touched: on GNOME it starts the Orca screen reader.
pub struct Accessibility {
    marker: Option<PathBuf>,
    ours: bool,
}

fn status_proxy(session: &Connection) -> dbus::blocking::Proxy<'_, &Connection> {
    session.with_proxy("org.a11y.Bus", "/org/a11y/bus", Duration::from_millis(500))
}

fn is_enabled() -> Option<bool> {
    let session = Connection::new_session().ok()?;
    status_proxy(&session)
        .get::<bool>("org.a11y.Status", "IsEnabled")
        .ok()
}

fn set_enabled(on: bool) -> bool {
    let Ok(session) = Connection::new_session() else {
        return false;
    };
    status_proxy(&session)
        .set("org.a11y.Status", "IsEnabled", on)
        .is_ok()
}

fn marker_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(
        state
            .join("keybard-overlay")
            .join("accessibility-turned-on"),
    )
}

impl Default for Accessibility {
    fn default() -> Self {
        Self::new()
    }
}

impl Accessibility {
    /// Puts back what an Overlay that didn't quit properly left on.
    pub fn new() -> Self {
        let marker = marker_path();
        if let Some(marker) = &marker
            && marker.exists()
        {
            if is_enabled() == Some(true) {
                let _ = set_enabled(false);
            }
            let _ = std::fs::remove_file(marker);
        }
        Accessibility {
            marker,
            ours: false,
        }
    }

    pub fn want(&mut self, on: bool) {
        if on && !self.ours {
            if is_enabled() != Some(false) {
                return; // already on (not ours to turn off), or no accessibility bus at all
            }
            if let Some(marker) = &self.marker {
                if let Some(dir) = marker.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(
                    marker,
                    b"Keybard Overlay turned accessibility on for website rules\n",
                );
            }
            self.ours = set_enabled(true);
            if !self.ours
                && let Some(marker) = &self.marker
            {
                let _ = std::fs::remove_file(marker);
            }
        } else if !on && self.ours {
            let _ = set_enabled(false);
            self.ours = false;
            if let Some(marker) = &self.marker {
                let _ = std::fs::remove_file(marker);
            }
        }
    }
}

impl Drop for Accessibility {
    fn drop(&mut self) {
        self.want(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_bits() {
        assert!(has_state(&[1 << STATE_ACTIVE, 0], STATE_ACTIVE));
        assert!(!has_state(&[0, 0], STATE_ACTIVE));
        assert!(has_state(&[1 << STATE_FOCUSED, 0], STATE_FOCUSED));
        assert!(!has_state(&[], STATE_FOCUSED));
        assert!(has_state(&[0, 1 << (33 - 32)], 33));
    }

    #[test]
    fn address_bars_by_id_and_class() {
        let attrs = |k: &str, v: &str| HashMap::from([(k.to_string(), v.to_string())]);
        assert_eq!(
            address_bar_score(ROLE_COMBO_BOX, &attrs("id", "urlbar-input")),
            2
        );
        assert_eq!(
            address_bar_score(ROLE_ENTRY, &attrs("class", "OmniboxViewViews")),
            2
        );
        assert_eq!(address_bar_score(ROLE_ENTRY, &attrs("id", "searchbar")), 1);
        assert_eq!(address_bar_score(ROLE_COMBO_BOX, &HashMap::new()), 0);
    }

    #[test]
    fn no_window_is_no_host_and_never_fails() {
        let mut bar = AtspiAddressBar::new();
        assert_eq!(bar.host(0, "firefox", 0), Address::Host(None));
        // Whatever this machine's bus has, a read never panics.
        let _ = bar.host(1, "firefox", 0);
    }
}
