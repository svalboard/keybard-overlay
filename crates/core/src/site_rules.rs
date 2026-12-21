//! Site rules: app rules for a website, so a rule can follow Onshape in Chrome rather than
//! Chrome. Port of `keybard_host/site_rules.py` and the portable half of `address_bar.py`.
//!
//! A site rule's app key is `site:<site>` (`site:onshape.com`): the board stores its hash as the
//! rule's app ID like any other, and the site itself as the rule's text (format 2: the whole
//! site; format 1: a 13-byte label), so the Overlay reads the sites back from the board. A rule
//! counts as a site rule only when its ID is the hash of `site:` + its text, so a program rule
//! whose text looks like a site never does.
//!
//! The site matches its host name and every host under it: `onshape.com` matches `onshape.com`,
//! `cad.onshape.com` and `www.onshape.com`, never `notonshape.com`. Where several match, the
//! most specific (longest) wins. Keybard's `src/services/app-rules.ts` normalizes the same way.
//!
//! Privacy: only host names come out of an [`AddressReader`], never addresses; titles are kept
//! only as a hash; nothing here logs.

use crate::app_rules::{app_id, app_key};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

pub const SITE_PREFIX: &str = "site:";
pub const LABEL_BYTES: usize = 13;

/// Browsers whose address bar is read, by program key: Chromium-based ones name the address
/// bar's edit box first in their tree; Firefox's has the automation ID `urlbar-input`.
pub const CHROMIUM: &[&str] = &[
    "chrome.exe",
    "msedge.exe",
    "brave.exe",
    "vivaldi.exe",
    "chromium.exe",
];
pub const FIREFOX: &[&str] = &["firefox.exe"];

/// macOS browsers whose front tab's address can be asked for through Apple Events, by bundle ID
/// (lowered, as app keys compare). Safari has its own words for it; the rest are Chromium-based.
/// Firefox has no such words on macOS, so there it counts as its program.
pub const MAC_SAFARI: &[&str] = &["com.apple.safari", "com.apple.safaritechnologypreview"];
pub const MAC_CHROMIUM: &[&str] = &[
    "com.google.chrome",
    "com.google.chrome.beta",
    "com.google.chrome.dev",
    "com.google.chrome.canary",
    "com.microsoft.edgemac",
    "com.microsoft.edgemac.beta",
    "com.microsoft.edgemac.dev",
    "com.brave.browser",
    "com.brave.browser.beta",
    "company.thebrowser.browser",
    "com.vivaldi.vivaldi",
    "org.chromium.chromium",
];

/// Linux browsers whose address bar is read through AT-SPI, by X11 class or Wayland app_id
/// (lowered), for deb/rpm, Flatpak and Snap builds. Firefox-based and Chromium-based alike: the
/// reader finds the address bar the same way in both.
pub const LINUX: &[&str] = &[
    "firefox",
    "firefox-esr",
    "firefox_firefox",
    "firefox-nightly",
    "firefox-developer-edition",
    "firefoxdeveloperedition",
    "org.mozilla.firefox",
    "librewolf",
    "io.gitlab.librewolf-community",
    "google-chrome",
    "google-chrome-beta",
    "google-chrome-unstable",
    "google-chrome-for-testing",
    "chromium",
    "chromium-browser",
    "org.chromium.chromium",
    "brave-browser",
    "brave-browser-beta",
    "com.brave.browser",
    "microsoft-edge",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "com.microsoft.edge",
    "vivaldi-stable",
    "vivaldi",
    "com.vivaldi.vivaldi",
];

pub fn is_browser(program: &str) -> bool {
    let key = app_key(program);
    let key = key.as_str();
    // The lists name different keys (`chrome.exe`, `com.google.chrome`, `google-chrome`), so one
    // check serves every platform: each only ever sees its own kind.
    // Linux's list only on Linux: Flatpak Firefox's app_id is also Firefox's macOS bundle ID,
    // and macOS can't read Firefox's address.
    [CHROMIUM, FIREFOX, MAC_SAFARI, MAC_CHROMIUM]
        .iter()
        .any(|list| list.contains(&key))
        || (cfg!(target_os = "linux") && LINUX.contains(&key))
}

pub fn is_firefox(program: &str) -> bool {
    FIREFOX.contains(&app_key(program).as_str())
}

/// What one address-bar read found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Address {
    /// The host name, or None (not found, not a web page, or the read failed).
    Host(Option<String>),
    /// The address bar has the keyboard: the person is typing, so keep the last host.
    Keep,
}

/// The length of a URL scheme at the start of `text` (`https`), if there is one.
fn scheme_len(text: &str) -> Option<usize> {
    let mut chars = text.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    for (i, c) in chars {
        if c == ':' {
            return Some(i);
        }
        if !(c.is_ascii_alphanumeric() || c == '+' || c == '.' || c == '-') {
            return None;
        }
    }
    None
}

fn lower_ascii(text: &str) -> String {
    text.chars().map(|c| c.to_ascii_lowercase()).collect()
}

/// The text before the first `/`, `?`, `#` or `\`.
fn before_path(text: &str) -> &str {
    text.split(['/', '?', '#', '\\']).next().unwrap_or("")
}

/// The host name in an address bar's text, lowercased (ASCII only; an IDN stays as the browser
/// shows it), without port or user. None for search text, a browser page (chrome://) or a file.
pub fn host_of_address(text: &str) -> Option<String> {
    let mut text = text.trim();
    if text.is_empty() || text.chars().any(char::is_whitespace) {
        return None;
    }
    if let Some(end) = scheme_len(text) {
        let rest = &text[end + 1..];
        let slashes = rest.starts_with("//");
        // "localhost:5173/..." is a host and port, not a scheme.
        let port = !slashes && rest.chars().next().is_some_and(|c| c.is_ascii_digit());
        if !port {
            let scheme = text[..end].to_ascii_lowercase();
            if !(scheme == "http" || scheme == "https") || !slashes {
                return None;
            }
            text = &rest[2..];
        }
    }
    let host = before_path(text);
    let host = host.rsplit('@').next().unwrap_or("");
    if host.starts_with('[') {
        return None; // an IPv6 address: no site rule names one
    }
    let host = host.split(':').next().unwrap_or("").trim_end_matches('.');
    let host = lower_ascii(host);
    (!host.is_empty() && host.contains('.') || host == "localhost").then_some(host)
}

/// A site as typed ("https://www.Onshape.com/documents", "*.onshape.com:443") as the bare name
/// it matches ("onshape.com"): no scheme, user, port, path, `www.`, `*.` or trailing dot; ASCII
/// lowercased (an IDN stays as typed, punycode or not). "" when nothing is left.
pub fn normalize_site(text: &str) -> String {
    let mut text = text.trim_matches(|c| c == ' ' || c == '\t');
    if text.len() >= SITE_PREFIX.len()
        && text.is_char_boundary(SITE_PREFIX.len())
        && text[..SITE_PREFIX.len()].eq_ignore_ascii_case(SITE_PREFIX)
    {
        text = text[SITE_PREFIX.len()..].trim_matches(|c| c == ' ' || c == '\t');
    }
    if let Some(end) = scheme_len(text)
        && text[end + 1..].starts_with("//")
    {
        text = &text[end + 3..];
    }
    let text = before_path(text);
    let text = text.rsplit('@').next().unwrap_or("");
    // A trailing ":<digits>" (a port, or a bare colon) goes.
    let text = match text.rfind(':') {
        Some(i) if text[i + 1..].chars().all(|c| c.is_ascii_digit()) => &text[..i],
        _ => text,
    };
    let mut text = app_key(text);
    while let Some(rest) = text.strip_prefix("*.") {
        text = rest.to_string();
    }
    let mut text = text.trim_matches('.').trim_start_matches('*').to_string();
    if text.starts_with("www.") && text.matches('.').count() > 1 {
        text = text[4..].to_string();
    }
    text.trim_matches('.').to_string()
}

/// The app key of a site rule: `site:onshape.com`, "" for no site.
pub fn site_key(site: &str) -> String {
    let site = normalize_site(site);
    if site.is_empty() {
        String::new()
    } else {
        format!("{SITE_PREFIX}{site}")
    }
}

pub fn site_id(site: &str) -> u32 {
    let key = site_key(site);
    if key.is_empty() { 0 } else { app_id(&key) }
}

/// The site rules among a board's rules (app ID, label), in board order: (site, app ID).
pub fn site_rules(rules: &[(u32, String)]) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = Vec::new();
    for (id, label) in rules {
        let site = normalize_site(label);
        if !site.is_empty()
            && *id != 0
            && site_id(&site) == *id
            && !out.iter().any(|(s, i)| *s == site && i == id)
        {
            out.push((site, *id));
        }
    }
    out
}

pub fn host_matches(host: &str, site: &str) -> bool {
    !host.is_empty()
        && !site.is_empty()
        && (host == site
            || host
                .strip_suffix(site)
                .is_some_and(|rest| rest.ends_with('.')))
}

/// The app ID of the most specific site rule that matches the host name, or None.
pub fn match_site(host: &str, sites: &[(String, u32)]) -> Option<u32> {
    sites
        .iter()
        .filter(|(site, _)| host_matches(host, site))
        .fold(None::<&(String, u32)>, |best, rule| match best {
            Some(b) if b.0.len() >= rule.0.len() => Some(b),
            _ => Some(rule),
        })
        .map(|(_, id)| *id)
}

/// The app ID to send: the site rule's for a matching host, else the program's (0: none).
pub fn choose_id(program: Option<&str>, host: Option<&str>, sites: &[(String, u32)]) -> u32 {
    if let Some(host) = host
        && let Some(id) = match_site(host, sites)
    {
        return id;
    }
    program.map_or(0, app_id)
}

// ---------------------------------------------------------------- reading the address bar

/// Reads the host name in a browser window's address bar. Implementations live in
/// keybard-overlay-platform (Windows: UI Automation); they may be slow or fail. `title` is the
/// window title's [`title_hash`] (0: unknown), for a reader that finds the window by its title
/// (Linux): the title itself never reaches a reader.
pub trait AddressReader {
    fn host(&mut self, window: u64, browser: &str, title: u64) -> Address;
    fn forget(&mut self, _window: u64) {}
}

/// Where the address can't be read (macOS and Linux for now): every browser is its program.
pub struct NoAddressBar;

impl AddressReader for NoAddressBar {
    fn host(&mut self, _window: u64, _browser: &str, _title: u64) -> Address {
        Address::Host(None)
    }
}

/// Starts reads without waiting for them: [`TimedReader`], or a test double.
pub trait Requester: Send {
    /// Start a read unless one is running or waiting. Returns whether it was started.
    fn request(&self, token: u64, window: u64, browser: &str, title: u64) -> bool;
    fn forget(&self, window: u64);
}

pub type Done = Arc<dyn Fn(u64, Address) + Send + Sync>;

#[derive(Default)]
struct TimedState {
    job: Option<(u64, u64, String, u64)>,
    busy: bool,
    forgotten: Vec<u64>,
    closing: bool,
}

/// Runs address-bar reads one at a time on a thread of its own (COM objects stay on the thread
/// that made them). The caller never waits: `request` starts a read if none is running, and the
/// answer arrives through `done` on the reader's thread. No new read starts until a slow one ends.
pub struct TimedReader {
    shared: Arc<(Mutex<TimedState>, Condvar)>,
}

impl TimedReader {
    /// `make` builds the reader on the new thread.
    pub fn new(make: impl FnOnce() -> Box<dyn AddressReader> + Send + 'static, done: Done) -> Self {
        let shared = Arc::new((Mutex::new(TimedState::default()), Condvar::new()));
        let thread_shared = shared.clone();
        let _ = std::thread::Builder::new()
            .name("address-bar".into())
            .spawn(move || {
                let (lock, wake) = &*thread_shared;
                let mut reader = make();
                loop {
                    let (job, forgotten) = {
                        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while !state.closing && state.job.is_none() && state.forgotten.is_empty() {
                            state = wake.wait(state).unwrap_or_else(|e| e.into_inner());
                        }
                        if state.closing {
                            break;
                        }
                        let job = state.job.take();
                        state.busy = job.is_some();
                        (job, std::mem::take(&mut state.forgotten))
                    };
                    for window in forgotten {
                        reader.forget(window);
                    }
                    if let Some((token, window, browser, title)) = job {
                        let found = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            reader.host(window, &browser, title)
                        }))
                        .unwrap_or(Address::Host(None)); // a failed read is the program, never an error
                        lock.lock().unwrap_or_else(|e| e.into_inner()).busy = false;
                        done(token, found);
                    }
                }
            });
        TimedReader { shared }
    }
}

impl Requester for TimedReader {
    fn request(&self, token: u64, window: u64, browser: &str, title: u64) -> bool {
        let (lock, wake) = &*self.shared;
        let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
        if state.closing || state.busy || state.job.is_some() {
            return false;
        }
        state.job = Some((token, window, browser.to_string(), title));
        wake.notify_all();
        true
    }

    fn forget(&self, window: u64) {
        let (lock, wake) = &*self.shared;
        lock.lock()
            .unwrap_or_else(|e| e.into_inner())
            .forgotten
            .push(window);
        wake.notify_all();
    }
}

impl Drop for TimedReader {
    fn drop(&mut self) {
        let (lock, wake) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).closing = true;
        wake.notify_all();
    }
}

// ---------------------------------------------------------------- which host is in front

/// What [`SiteWatcher::host_for`] knows of the browser in front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SiteHost {
    /// Not a browser, nothing read, or the read failed or took too long: the program applies.
    Program,
    /// A read under the timeout is running: keep what the board has.
    Pending,
    Host(String),
}

#[derive(Clone)]
struct Entry {
    title: u64,
    host: Option<String>,
    /// The title (hash) of the tab the host was read on.
    host_title: u64,
    known: bool,
    read_at: f64,
    asked_at: f64,
    asked_title: u64,
    token: Option<u64>,
}

#[derive(Default)]
struct Windows {
    entries: HashMap<u64, Entry>,
    order: VecDeque<u64>,
}

/// Which host the browser in front shows, read off the caller's thread. Reads again when another
/// window or tab comes to the front (the title changes with the tab), and every `reread`
/// seconds. Titles are kept only as a hash, hosts only per window, in memory.
pub struct SiteWatcher {
    clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    timeout: f64,
    reread: f64,
    windows: Arc<Mutex<Windows>>,
    serial: u64,
    reader: Box<dyn Requester>,
    /// Told when site rules start or stop being wanted (a board has a website rule), so a
    /// platform can turn on what its reader needs (Linux: accessibility) only meanwhile.
    wanted_hook: Option<Box<dyn FnMut(bool) + Send>>,
    wanted: bool,
}

pub fn title_hash(title: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    title.hash(&mut hasher);
    hasher.finish()
}

fn monotonic() -> f64 {
    use std::sync::OnceLock;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

impl SiteWatcher {
    pub const TIMEOUT: f64 = 0.15;
    pub const REREAD: f64 = 5.0;

    /// `make_reader` gets the completion callback and returns the requester (a [`TimedReader`]).
    pub fn new(make_reader: impl FnOnce(Done) -> Box<dyn Requester>) -> Self {
        Self::with_clock(make_reader, Arc::new(monotonic))
    }

    /// How long a read may run before the program applies, and how often the address is read
    /// again while the same window and title stay in front. macOS asks the browser through Apple
    /// Events (slower, and with no tab title to notice a tab change), so it waits longer and reads
    /// again more often.
    pub fn with_timing(mut self, timeout: f64, reread: f64) -> Self {
        self.timeout = timeout;
        self.reread = reread;
        self
    }

    /// `hook(true)` when a board first has a website rule, `hook(false)` when none has one any
    /// more and when the watcher is dropped (the app quits).
    pub fn with_wanted_hook(mut self, hook: impl FnMut(bool) + Send + 'static) -> Self {
        self.wanted_hook = Some(Box::new(hook));
        self
    }

    /// Whether any board has a website rule now; the hook hears only changes.
    pub fn set_wanted(&mut self, wanted: bool) {
        if wanted != self.wanted {
            self.wanted = wanted;
            if let Some(hook) = self.wanted_hook.as_mut() {
                hook(wanted);
            }
        }
    }

    pub fn with_clock(
        make_reader: impl FnOnce(Done) -> Box<dyn Requester>,
        clock: Arc<dyn Fn() -> f64 + Send + Sync>,
    ) -> Self {
        let windows = Arc::new(Mutex::new(Windows::default()));
        let done_windows = windows.clone();
        let done_clock = clock.clone();
        let done: Done = Arc::new(move |token, found| {
            let mut windows = done_windows.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = windows
                .entries
                .values_mut()
                .find(|e| e.token == Some(token))
            else {
                return;
            };
            entry.token = None;
            entry.read_at = done_clock();
            if entry.asked_title != entry.title {
                return; // another tab came up meanwhile: read again
            }
            match found {
                Address::Host(host) => {
                    entry.host = host;
                    entry.host_title = entry.title;
                }
                // Keep is the person typing an address: the last host stands only for the tab it
                // was read on. Another tab (a new tab, a tab whose address bar has the keyboard)
                // has no host yet, so the program applies until its address is read: never the
                // last tab's site rule.
                Address::Keep if entry.host_title != entry.title => {
                    entry.host = None;
                    entry.host_title = entry.title;
                }
                Address::Keep => {}
            }
            entry.known = true;
        });
        SiteWatcher {
            clock,
            timeout: Self::TIMEOUT,
            reread: Self::REREAD,
            windows,
            serial: 0,
            reader: make_reader(done),
            wanted_hook: None,
            wanted: false,
        }
    }

    pub fn host_for(
        &mut self,
        window: Option<u64>,
        program: Option<&str>,
        title: Option<&str>,
    ) -> SiteHost {
        let (Some(window), Some(program)) = (window, program) else {
            return SiteHost::Program;
        };
        if window == 0 || !is_browser(program) {
            return SiteHost::Program;
        }
        let browser = app_key(program);
        let now = (self.clock)();
        let title = title_hash(title.unwrap_or(""));
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        if !windows.entries.contains_key(&window) {
            if windows.entries.len() >= 32
                && let Some(oldest) = windows.order.pop_front()
            {
                windows.entries.remove(&oldest);
            }
            windows.order.push_back(window);
            let entry = Entry {
                title,
                host: None,
                host_title: 0,
                known: false,
                read_at: 0.0,
                asked_at: 0.0,
                asked_title: 0,
                token: None,
            };
            windows.entries.insert(window, entry);
        }
        let entry = windows.entries.get_mut(&window).expect("inserted above");
        if entry.title != title {
            entry.title = title;
            entry.known = false;
        }
        let due = !entry.known || now - entry.read_at >= self.reread;
        if due && entry.token.is_none() {
            self.serial += 1;
            let token = self.serial;
            // Marked before asking: the answer can arrive before request() returns.
            entry.token = Some(token);
            entry.asked_at = now;
            entry.asked_title = title;
            drop(windows);
            let started = self.reader.request(token, window, &browser, title);
            windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
            if !started
                && let Some(entry) = windows.entries.get_mut(&window)
                && entry.token == Some(token)
            {
                entry.token = None;
            }
        }
        let Some(entry) = windows.entries.get(&window) else {
            return SiteHost::Program;
        };
        if entry.known {
            return entry.host.clone().map_or(SiteHost::Program, SiteHost::Host);
        }
        if entry.token.is_some() && now - entry.asked_at <= self.timeout {
            return SiteHost::Pending;
        }
        SiteHost::Program // the read failed, timed out, or couldn't start
    }

    pub fn forget(&mut self, window: u64) {
        let mut windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        windows.entries.remove(&window);
        windows.order.retain(|w| *w != window);
        drop(windows);
        self.reader.forget(window);
    }

    /// Testing: whether a title is stored anywhere as text (it never is).
    pub fn debug_state(&self) -> String {
        let windows = self.windows.lock().unwrap_or_else(|e| e.into_inner());
        windows
            .entries
            .iter()
            .map(|(w, e)| format!("{w}:{:x}:{:?}:{}", e.title, e.host, e.known))
            .collect::<Vec<_>>()
            .join(",")
    }
}

impl Drop for SiteWatcher {
    /// The app is quitting: whatever was turned on for site rules is turned off again.
    fn drop(&mut self) {
        self.set_wanted(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn onshape() -> u32 {
        site_id("onshape.com")
    }

    #[test]
    fn vectors_shared_with_keybard() {
        assert_eq!(site_key("onshape.com"), "site:onshape.com");
        assert_eq!(onshape(), 0xB2AF_5B45);
        assert_eq!(onshape(), app_id("site:onshape.com"));
        assert_eq!(site_id("cad.onshape.com"), 0x7E36_4D67);
    }

    #[test]
    fn what_people_type_comes_down_to_the_site() {
        for typed in [
            "onshape.com",
            "Onshape.COM",
            " onshape.com\t",
            "https://www.onshape.com/documents?x=1",
            "http://onshape.com:8080",
            "*.onshape.com",
            "site:onshape.com",
            "SITE: onshape.com",
            "onshape.com.",
            "user@onshape.com",
            "onshape.com#top",
            "www.onshape.com",
        ] {
            assert_eq!(normalize_site(typed), "onshape.com", "{typed}");
        }
        assert_eq!(normalize_site("www.com"), "www.com");
        assert_eq!(normalize_site("cad.onshape.com"), "cad.onshape.com");
        assert_eq!(normalize_site("localhost:5173"), "localhost");
        for typed in ["", "   ", "site:", "https://", "*."] {
            assert_eq!(normalize_site(typed), "", "{typed}");
            assert_eq!(site_id(typed), 0);
        }
    }

    #[test]
    fn idn_is_plain_text() {
        assert_eq!(normalize_site("xn--bcher-kva.de"), "xn--bcher-kva.de");
        assert_eq!(normalize_site("bücher.de"), "bücher.de");
        assert_ne!(site_id("bücher.de"), site_id("xn--bcher-kva.de"));
    }

    #[test]
    fn host_of_what_browsers_show() {
        for (text, host) in [
            ("cad.onshape.com/documents/abc/w/def", "cad.onshape.com"),
            ("https://cad.onshape.com/documents", "cad.onshape.com"),
            ("http://Example.COM:8080/x?y#z", "example.com"),
            ("https://user:pw@example.com/", "example.com"),
            ("example.com", "example.com"),
            ("example.com.", "example.com"),
            ("localhost:5173/keybard/", "localhost"),
            ("xn--bcher-kva.de/x", "xn--bcher-kva.de"),
            ("bücher.de", "bücher.de"),
        ] {
            assert_eq!(host_of_address(text).as_deref(), Some(host), "{text}");
        }
        for text in [
            "",
            "how to onshape",
            "chrome://settings",
            "edge://flags",
            "about:blank",
            "file:///C:/x.html",
            "view-source:https://example.com",
            "onshape",
            "[::1]:8080/x",
        ] {
            assert_eq!(host_of_address(text), None, "{text}");
        }
    }

    #[test]
    fn the_site_and_hosts_under_it_most_specific_first() {
        assert!(host_matches("onshape.com", "onshape.com"));
        assert!(host_matches("www.onshape.com", "onshape.com"));
        assert!(host_matches("a.b.onshape.com", "onshape.com"));
        assert!(!host_matches("notonshape.com", "onshape.com"));
        assert!(!host_matches("onshape.com.evil.net", "onshape.com"));
        assert!(!host_matches("onshape.co", "onshape.com"));
        assert!(!host_matches("", "onshape.com"));
        let sites = vec![
            ("onshape.com".to_string(), onshape()),
            ("cad.onshape.com".to_string(), site_id("cad.onshape.com")),
        ];
        assert_eq!(
            match_site("cad.onshape.com", &sites),
            Some(site_id("cad.onshape.com"))
        );
        assert_eq!(match_site("www.onshape.com", &sites), Some(onshape()));
        assert_eq!(match_site("example.com", &sites), None);
    }

    #[test]
    fn the_program_otherwise() {
        let sites = vec![("onshape.com".to_string(), onshape())];
        assert_eq!(
            choose_id(Some("chrome.exe"), Some("cad.onshape.com"), &sites),
            onshape()
        );
        assert_eq!(
            choose_id(Some("chrome.exe"), Some("example.com"), &sites),
            app_id("chrome.exe")
        );
        assert_eq!(
            choose_id(Some("chrome.exe"), None, &sites),
            app_id("chrome.exe")
        );
        assert_eq!(
            choose_id(Some("chrome.exe"), Some("onshape.com"), &[]),
            app_id("chrome.exe")
        );
        assert_eq!(choose_id(None, None, &[]), 0);
    }

    #[test]
    fn mac_browsers_by_bundle_id() {
        assert!(is_browser("com.apple.Safari"));
        assert!(is_browser("com.google.Chrome"));
        assert!(is_browser("company.thebrowser.Browser"));
        #[cfg(not(target_os = "linux"))]
        assert!(!is_browser("org.mozilla.firefox"));
        assert!(!is_browser("com.apple.TextEdit"));
    }

    #[test]
    fn sites_come_back_from_the_labels() {
        let rules = vec![
            (app_id("notepad.exe"), "Notepad".to_string()),
            (onshape(), "onshape.com".to_string()),
            (site_id("github.com"), "github.com".to_string()),
            (app_id("chrome.exe"), "onshape.com".to_string()), // only looks like a site
            (0, String::new()),
            (onshape(), String::new()),
        ];
        assert_eq!(
            site_rules(&rules),
            vec![
                ("onshape.com".to_string(), onshape()),
                ("github.com".to_string(), site_id("github.com"))
            ]
        );
    }

    // ---- the watcher, with a manual reader and clock

    #[derive(Default)]
    struct Manual {
        jobs: Mutex<Vec<(u64, u64, String)>>,
        busy: Mutex<bool>,
    }

    struct ManualRequester(Arc<Manual>);

    impl Requester for ManualRequester {
        fn request(&self, token: u64, window: u64, browser: &str, _title: u64) -> bool {
            let mut busy = self.0.busy.lock().unwrap();
            if *busy {
                return false;
            }
            *busy = true;
            self.0
                .jobs
                .lock()
                .unwrap()
                .push((token, window, browser.to_string()));
            true
        }
        fn forget(&self, _window: u64) {}
    }

    struct Rig {
        watcher: SiteWatcher,
        manual: Arc<Manual>,
        done: Arc<Mutex<Option<Done>>>,
        time: Arc<Mutex<f64>>,
    }

    impl Rig {
        fn new() -> Self {
            let manual = Arc::new(Manual::default());
            let done = Arc::new(Mutex::new(None));
            let time = Arc::new(Mutex::new(100.0));
            let (m, d, t) = (manual.clone(), done.clone(), time.clone());
            let watcher = SiteWatcher::with_clock(
                move |callback| {
                    *d.lock().unwrap() = Some(callback);
                    Box::new(ManualRequester(m))
                },
                Arc::new(move || *t.lock().unwrap()),
            );
            Rig {
                watcher,
                manual,
                done,
                time,
            }
        }
        fn answer(&self, found: Address) {
            let token = self.manual.jobs.lock().unwrap().last().unwrap().0;
            *self.manual.busy.lock().unwrap() = false;
            (self.done.lock().unwrap().as_ref().unwrap())(token, found);
        }
        fn host(&self, host: &str) -> Address {
            Address::Host(Some(host.to_string()))
        }
        fn at(&mut self, window: u64, program: &str, title: &str) -> SiteHost {
            self.watcher
                .host_for(Some(window), Some(program), Some(title))
        }
        fn advance(&self, seconds: f64) {
            *self.time.lock().unwrap() += seconds;
        }
        fn jobs(&self) -> usize {
            self.manual.jobs.lock().unwrap().len()
        }
    }

    fn h(host: &str) -> SiteHost {
        SiteHost::Host(host.to_string())
    }

    #[test]
    fn programs_that_are_not_browsers_are_never_read() {
        let mut rig = Rig::new();
        assert_eq!(rig.at(1, "notepad.exe", "x"), SiteHost::Program);
        assert_eq!(
            rig.watcher.host_for(None, Some("chrome.exe"), None),
            SiteHost::Program
        );
        assert_eq!(rig.jobs(), 0);
    }

    #[test]
    fn pending_then_the_host_then_cached() {
        let mut rig = Rig::new();
        assert_eq!(
            rig.at(1, "chrome.exe", "Doc | Part Studio"),
            SiteHost::Pending
        );
        assert_eq!(rig.manual.jobs.lock().unwrap()[0].1, 1);
        rig.answer(rig.host("cad.onshape.com"));
        assert_eq!(
            rig.at(1, "chrome.exe", "Doc | Part Studio"),
            h("cad.onshape.com")
        );
        assert_eq!(rig.jobs(), 1);
    }

    #[test]
    fn slow_failed_and_stuck_reads_are_the_program() {
        let mut rig = Rig::new();
        rig.at(1, "chrome.exe", "A");
        rig.advance(0.2);
        assert_eq!(rig.at(1, "chrome.exe", "A"), SiteHost::Program);
        rig.answer(rig.host("cad.onshape.com")); // late, but it counts once it comes
        assert_eq!(rig.at(1, "chrome.exe", "A"), h("cad.onshape.com"));

        let mut rig = Rig::new();
        rig.at(1, "chrome.exe", "A");
        rig.answer(Address::Host(None));
        assert_eq!(rig.at(1, "chrome.exe", "A"), SiteHost::Program);

        let mut rig = Rig::new();
        *rig.manual.busy.lock().unwrap() = true;
        assert_eq!(rig.at(1, "chrome.exe", "A"), SiteHost::Program);
    }

    #[test]
    fn another_tab_reads_again_even_mid_read() {
        let mut rig = Rig::new();
        rig.at(1, "chrome.exe", "Onshape");
        rig.answer(rig.host("cad.onshape.com"));
        assert_eq!(rig.at(1, "chrome.exe", "Inbox - Gmail"), SiteHost::Pending);
        rig.answer(rig.host("mail.google.com"));
        assert_eq!(
            rig.at(1, "chrome.exe", "Inbox - Gmail"),
            h("mail.google.com")
        );

        let mut rig = Rig::new();
        rig.at(1, "chrome.exe", "Onshape");
        rig.at(1, "chrome.exe", "Gmail");
        rig.answer(rig.host("cad.onshape.com")); // for the old tab: not used
        assert_eq!(rig.at(1, "chrome.exe", "Gmail"), SiteHost::Pending);
        assert_eq!(rig.jobs(), 2);
    }

    #[test]
    fn reread_every_five_seconds_and_keep_while_typing() {
        let mut rig = Rig::new();
        rig.at(1, "chrome.exe", "A");
        rig.answer(rig.host("cad.onshape.com"));
        rig.advance(4.9);
        rig.at(1, "chrome.exe", "A");
        assert_eq!(rig.jobs(), 1);
        rig.advance(0.2);
        assert_eq!(rig.at(1, "chrome.exe", "A"), h("cad.onshape.com"));
        assert_eq!(rig.jobs(), 2);
        rig.answer(Address::Keep);
        assert_eq!(rig.at(1, "chrome.exe", "A"), h("cad.onshape.com"));
    }

    #[test]
    fn a_new_tab_with_the_address_bar_in_hand_never_keeps_the_last_site() {
        let mut rig = Rig::new();
        rig.at(1, "chrome.exe", "Onshape");
        rig.answer(rig.host("cad.onshape.com"));
        // Ctrl+T: a new tab, its address bar has the keyboard.
        assert_eq!(rig.at(1, "chrome.exe", "New Tab"), SiteHost::Pending);
        rig.answer(Address::Keep);
        assert_eq!(rig.at(1, "chrome.exe", "New Tab"), SiteHost::Program);
        // Back on the Onshape tab, typing in its address bar: its site stays.
        assert_eq!(rig.at(1, "chrome.exe", "Onshape"), SiteHost::Pending);
        rig.answer(rig.host("cad.onshape.com"));
        rig.advance(5.1);
        rig.at(1, "chrome.exe", "Onshape");
        rig.answer(Address::Keep);
        assert_eq!(rig.at(1, "chrome.exe", "Onshape"), h("cad.onshape.com"));
    }

    #[test]
    fn the_wanted_hook_hears_changes_and_the_last_word_is_off() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let h2 = heard.clone();
        let mut rig = Rig::new();
        let watcher = std::mem::replace(&mut rig.watcher, Rig::new().watcher);
        let mut watcher = watcher.with_wanted_hook(move |on| h2.lock().unwrap().push(on));
        watcher.set_wanted(false);
        watcher.set_wanted(true);
        watcher.set_wanted(true);
        watcher.set_wanted(false);
        watcher.set_wanted(true);
        drop(watcher);
        assert_eq!(*heard.lock().unwrap(), vec![true, false, true, false]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_browsers_by_class() {
        for class in [
            "firefox",
            "Firefox",
            "Google-chrome",
            "Chromium",
            "chromium-browser",
            "Brave-browser",
            "Microsoft-edge",
            "org.mozilla.firefox",
        ] {
            assert!(is_browser(class), "{class}");
        }
        assert!(!is_browser("gnome-terminal-server"));
        assert!(!is_browser("navigator"));
    }

    #[test]
    fn windows_are_kept_apart_and_titles_only_as_hashes() {
        let mut rig = Rig::new();
        rig.at(1, "chrome.exe", "Secret document title");
        rig.answer(rig.host("a.com"));
        rig.at(2, "msedge.exe", "A");
        rig.answer(rig.host("b.com"));
        assert_eq!(rig.at(1, "chrome.exe", "Secret document title"), h("a.com"));
        assert_eq!(rig.at(2, "msedge.exe", "A"), h("b.com"));
        assert!(!rig.watcher.debug_state().contains("Secret"));
    }

    #[test]
    fn timed_reader_answers_on_its_own_thread_and_never_piles_up() {
        struct Slow(Arc<(Mutex<bool>, Condvar)>);
        impl AddressReader for Slow {
            fn host(&mut self, _w: u64, _b: &str, _t: u64) -> Address {
                let (lock, cv) = &*self.0;
                let mut go = lock.lock().unwrap();
                while !*go {
                    go = cv.wait(go).unwrap();
                }
                Address::Host(Some("x.com".into()))
            }
        }
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let g = gate.clone();
        let reader = TimedReader::new(
            move || Box::new(Slow(g)),
            Arc::new(move |t, a| tx.lock().unwrap().send((t, a)).unwrap()),
        );
        let start = Instant::now();
        assert!(reader.request(7, 1, "chrome.exe", 0));
        assert!(start.elapsed().as_secs_f64() < 0.05); // the caller never waits
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!reader.request(8, 1, "chrome.exe", 0)); // busy: no pile-up behind it
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let got = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(got, (7, Address::Host(Some("x.com".into()))));
    }

    #[test]
    fn timed_reader_a_panicking_read_is_no_host() {
        struct Boom;
        impl AddressReader for Boom {
            fn host(&mut self, _w: u64, _b: &str, _t: u64) -> Address {
                panic!("UI Automation failed")
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let tx = Mutex::new(tx);
        let reader = TimedReader::new(
            || Box::new(Boom),
            Arc::new(move |t, a| tx.lock().unwrap().send((t, a)).unwrap()),
        );
        assert!(reader.request(1, 1, "chrome.exe", 0));
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
            (1, Address::Host(None))
        );
    }
}
