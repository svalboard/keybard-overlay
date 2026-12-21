//! The Overlay's coordinator: every connected board, which one is on show, and what the
//! overlay page is told (port of `Host` in keybard_host/__main__.py).
//!
//! Nothing here touches a window system or a HID device. Windows, menus and the screen are
//! behind [`Ui`]; board readers are behind [`Reader`]; time is a clock passed in. One thread
//! owns the `Host` and feeds it events (worker events, server commands, menu choices) and
//! runs its timers with [`Host::run_timers`].

use crate::app_rules::{AppSource, app_id};
use crate::backdrop;
use crate::boards::{Board, Follower, composite, device_keys, kinds, lent_sides, motion_used};
use crate::handoff::{KEYBARD_URL, controls_url};
use crate::hid::DeviceInfo;
use crate::host_pointing::demo_motion;
use crate::keyboard_layout::LayoutReader;
use crate::layout_math::{self, Point, Rect, ResizeStart, Size};
use crate::log::log;
use crate::model::{demo_profile, serialize_profile};
use crate::modifiers::ModifierSource;
use crate::protocol::{LayerSnapshot, candidates};
use crate::site_rules::{SiteHost, SiteWatcher, choose_id};
use crate::state::{BALL_NAMES, EFFECTS, HostState, PRESETS, defaults, token_hex};
use crate::worker::{DeviceWorker, WorkerEvent, moving};
use serde_json::{Map, Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};

/// One board's reader, as the host drives it (`DeviceWorker`; tests use a fake).
pub trait Reader: Send {
    fn stop(&self);
    fn reload(&self);
    fn refresh(&self);
    fn set_pointing_tracking(&self, enabled: bool, watch: bool);
    fn set_press_tracking(&self, enabled: bool, watch: bool, layer: bool) -> u64;
    fn is_finished(&self) -> bool;
    fn wait(&mut self, timeout_secs: f64) -> bool;
    /// App rules: the app in front changed (an app ID, 0 for none).
    fn set_foreground(&self, _app_id: u32) {}
    /// Whether this reader's board takes the app in front.
    fn app_rules(&self) -> bool {
        false
    }
    /// Site rules: (site, app ID) among this board's rules.
    fn sites(&self) -> Vec<(String, u32)> {
        Vec::new()
    }
}

impl Reader for DeviceWorker {
    fn stop(&self) {
        DeviceWorker::stop(self)
    }
    fn reload(&self) {
        DeviceWorker::reload(self)
    }
    fn refresh(&self) {
        DeviceWorker::refresh(self)
    }
    fn set_pointing_tracking(&self, enabled: bool, watch: bool) {
        DeviceWorker::set_pointing_tracking(self, enabled, watch)
    }
    fn set_press_tracking(&self, enabled: bool, watch: bool, layer: bool) -> u64 {
        DeviceWorker::set_press_tracking(self, enabled, watch, layer)
    }
    fn is_finished(&self) -> bool {
        DeviceWorker::is_finished(self)
    }
    fn wait(&mut self, timeout_secs: f64) -> bool {
        DeviceWorker::wait(self, timeout_secs)
    }
    fn set_foreground(&self, app_id: u32) {
        DeviceWorker::set_foreground(self, app_id)
    }
    fn app_rules(&self) -> bool {
        DeviceWorker::app_rules(self)
    }
    fn sites(&self) -> Vec<(String, u32)> {
        DeviceWorker::sites(self)
    }
}

/// The windows and the screen. Every rectangle and point is in the logical pixels of the
/// overlay's screen (what Qt calls device-independent pixels), with Qt's conventions
/// (see `layout_math::Rect`).
pub trait Ui {
    /// Runs a script in the overlay page.
    fn eval(&mut self, script: &str);
    fn set_surface_visible(&mut self, visible: bool);
    fn set_controls_visible(&mut self, visible: bool);
    fn surface_rect(&self) -> Rect;
    fn set_surface_rect(&mut self, rect: Rect);
    fn controls_rect(&self) -> Rect;
    fn move_controls(&mut self, pos: Point);
    /// The available area (without the taskbar) of the overlay's screen; None mid-change.
    fn area(&self) -> Option<Rect>;
    /// The whole geometry of the overlay's screen.
    fn screen(&self) -> Option<Rect>;
    /// Where the mouse pointer is.
    fn cursor(&self) -> Option<Point>;
    /// The pixels on screen in this rectangle (RGBA, in device pixels), for adaptive contrast.
    fn capture(&mut self, rect: Rect) -> Option<backdrop::Capture>;
    /// Puts the overlay and its controls back above ordinary windows if they were buried.
    fn keep_on_top(&mut self);
    /// Opens a page in the user's browser.
    fn open_url(&mut self, url: &str);
    /// Opens the local Keybard Paranoid page in the contained browser.
    fn open_paranoid(&mut self, url: &str);
    /// The controls page shows the collapsed or expanded state.
    fn controls_collapsed(&mut self, collapsed: bool);
    /// The menus' check marks and lines may have changed.
    fn sync_menus(&mut self);
    /// Shows the colors panel beside the controls (the panel asks for its position itself).
    fn show_colors(&mut self);
    /// The colors panel shows these settings, if it is open.
    fn refresh_colors(&mut self, appearance: &Value);
    /// Quits the app after a moment (long enough to answer the request that asked).
    fn quit_after(&mut self, secs: f64);
}

/// The host's repeating jobs and how often each runs (seconds).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Timer {
    Modifiers,
    Demo,
    Tick,
    Layout,
    Backdrop,
    OnTop,
    Scan,
    Foreground,
}

const TIMERS: &[(Timer, f64)] = &[
    (Timer::Modifiers, 0.016),
    (Timer::Demo, 0.016),
    (Timer::Tick, 0.1),
    (Timer::Layout, 0.25),
    // Adaptive contrast samples the screen under the overlay this often.
    (Timer::Backdrop, 0.5),
    // Windows can stack the overlay under ordinary windows despite its always-on-top style; check and fix.
    (Timer::OnTop, 1.0),
    (Timer::Scan, 2.5),
    // App rules: which app is in front, while a connected board takes it.
    (Timer::Foreground, 0.25),
];

struct Slot {
    id: u64,
    reader: Box<dyn Reader>,
}

struct Drag {
    cursor: Point,
    origin: Point,
}

/// A page drawing the overlay polls /api/host/state with overlay=1 every 80 ms (about once a
/// second in a background tab): one that polled this recently is taken as showing it.
pub const POLL_SHOWN: f64 = 1.5;

pub type Spawn = Box<dyn FnMut(&DeviceInfo, u64) -> Box<dyn Reader> + Send>;
pub type Enumerate = Box<dyn FnMut() -> Result<Vec<DeviceInfo>, String> + Send>;

/// Longer than this between ticks (100 ms) is logged: the overlay page pauses itself after 1.2 s
/// without news.
pub const STALL: f64 = 1.0;
/// A board scan running longer than this is logged once, with where it is stuck.
pub const SCAN_SLOW: f64 = 10.0;

/// Looking for boards on a thread of its own (see [`Host::scan_in_background`]): the result
/// waits here for the host thread, which `wake` tells.
///
/// Every scan runs on the same thread, which lives as long as the host. On macOS hidapi ties its
/// device manager to the run loop of the thread that first lists devices; a thread per scan ended
/// that run loop after the first scan, and the next one crashed the app.
struct BackgroundScan {
    enumerate: Arc<Mutex<Enumerate>>,
    /// Asks the scan thread for a scan; None until the first request starts the thread.
    requests: Option<mpsc::Sender<()>>,
    result: Arc<Mutex<Option<Result<Vec<DeviceInfo>, String>>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    /// Where the scan thread is: its stack, for the log (the platform crate's).
    stack: Box<dyn Fn() -> String + Send>,
    scanning: bool,
    again: bool,
    started: f64,
    slow_logged: bool,
}

/// What a pointing report says apart from its timing, when nothing moves or is touched; None for
/// one with motion, a touch or Velocity Scroll held. Modes (sniper, boost, a hand set to scroll,
/// Velocity Scroll's settings) are part of what it says.
pub fn idle_key(pending: &Value) -> Option<String> {
    if moving(pending) {
        return None;
    }
    let mut copy = pending.clone();
    if let Some(object) = copy.as_object_mut() {
        object.shift_remove("elapsedMs");
    }
    Some(canonical(&copy))
}

/// JSON with every object's keys in order, so equal values give equal text.
fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let fields: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical(&map[k])))
                .collect();
            format!("{{{}}}", fields.join(","))
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        other => other.to_string(),
    }
}

/// Whether this report can be left out: nothing moves, nothing is touched, and the overlay was
/// last sent exactly this. Boards are read about 60 times a second while the overlay draws their
/// pointing devices; sending each still report too woke the overlay page 60 times a second for
/// nothing. The first still report after motion is still sent, so the page sees it stop.
pub fn idle_motion(pending: &Value, last_idle: Option<&str>) -> bool {
    idle_key(pending).is_some_and(|key| Some(key.as_str()) == last_idle)
}

pub struct Host<U: Ui> {
    pub ui: U,
    pub state: Arc<Mutex<HostState>>,
    pub auto_connect: bool,
    /// The Svalboards present at the last scan, by id.
    pub devices: Vec<(String, DeviceInfo)>,
    /// Every connected Svalboard, each with its own reader (see boards.rs), in arrival order.
    pub boards: Vec<Board>,
    workers: HashMap<String, Slot>,
    /// Readers told to stop, kept until their thread ends.
    retiring: Vec<Box<dyn Reader>>,
    next_worker: u64,
    board_order: i64,
    /// Disconnect: the ids present then; None while connecting.
    pub paused: Option<BTreeSet<String>>,
    pub follower: Follower,
    shown_signature: Option<(String, u64, Option<String>, u64)>,
    pub demo: bool,
    demo_at: f64,
    demo_started: f64,
    demo_last: f64,
    demo_velocity: bool,
    /// Measurement hook (KBO_TEST_STATE): state set by testState, never by boards.
    test_freeze: bool,
    // Pointing: motion waiting to go to the overlay.
    pointing_pending: Option<Value>,
    pointing_source: Option<String>,
    pointing_sides: Map<String, Value>,
    pub pointing_sent: f64,
    /// The still report the overlay was last sent (see [`idle_motion`]); None after motion.
    pointing_idle: Option<String>,
    /// When the timers last ran the tick (see [`STALL`]).
    last_tick: Option<f64>,
    background_scan: Option<BackgroundScan>,
    /// GNOME on Wayland: the menus offer to turn on App Layers (gnome.rs).
    pub gnome_session: bool,
    /// Paranoid mode trusts no website, only the Keybard this host serves itself.
    pub paranoid: bool,
    pub keybard_url: String,
    /// This host's own address, `http://127.0.0.1:<port>/`.
    pub url: String,
    published_layout: i64,
    published_state: Option<String>,
    last_publish: f64,
    /// Collapsed: only the controls show; the overlay's window is hidden.
    pub collapsed: bool,
    sampling: bool,
    pub backdrop_supported: bool,
    drag: Option<Drag>,
    resize: Option<(ResizeStart, i32)>,
    spawn: Spawn,
    enumerate: Enumerate,
    pub clock: Box<dyn Fn() -> f64 + Send>,
    pub modifier_source: Box<dyn ModifierSource>,
    pub layout_reader: LayoutReader,
    /// App rules: which app is in front. None: never asked (tests, or a platform without one).
    pub app_source: Option<Box<dyn AppSource>>,
    /// The ID last given to the readers, None while no board takes it.
    pub foreground_id: Option<u32>,
    /// Site rules: the host name in the browser in front, read off this thread, only while a
    /// connected board has a site rule. None: never read (tests, or no reader built).
    pub site_watcher: Option<SiteWatcher>,
    due: HashMap<Timer, f64>,
}

fn find<'a>(boards: &'a [Board], key: Option<&str>) -> Option<&'a Board> {
    let key = key?;
    boards.iter().find(|b| b.key == key)
}

fn dispatch(name: &str, detail: &str) -> String {
    format!("window.dispatchEvent(new CustomEvent('{name}',{{detail:{detail}}}))")
}

impl<U: Ui> Host<U> {
    pub fn new(
        ui: U,
        state: Arc<Mutex<HostState>>,
        url: String,
        paranoid: bool,
        spawn: Spawn,
        enumerate: Enumerate,
        clock: Box<dyn Fn() -> f64 + Send>,
        modifier_source: Box<dyn ModifierSource>,
        layout_reader: LayoutReader,
        backdrop_supported: bool,
    ) -> Host<U> {
        let (preferred, pinned) = {
            let s = state.lock().unwrap();
            let preferred = s
                .remembered
                .as_ref()
                .and_then(|r| r.get("serial"))
                .and_then(Value::as_str)
                .map(str::to_string);
            (preferred, s.pinned.clone())
        };
        let now = clock();
        let mut host = Host {
            ui,
            state,
            auto_connect: true,
            devices: Vec::new(),
            boards: Vec::new(),
            workers: HashMap::new(),
            retiring: Vec::new(),
            next_worker: 0,
            board_order: 0,
            paused: None,
            follower: Follower::new(preferred, pinned),
            shown_signature: None,
            demo: false,
            demo_at: 0.0,
            demo_started: 0.0,
            demo_last: 0.0,
            demo_velocity: false,
            test_freeze: false,
            pointing_pending: None,
            pointing_source: None,
            pointing_sides: Map::new(),
            pointing_sent: 0.0,
            pointing_idle: None,
            last_tick: None,
            background_scan: None,
            gnome_session: false,
            paranoid,
            keybard_url: KEYBARD_URL.to_string(),
            url,
            published_layout: -1,
            published_state: None,
            last_publish: 0.0,
            collapsed: false,
            sampling: false,
            backdrop_supported,
            drag: None,
            resize: None,
            spawn,
            enumerate,
            clock,
            modifier_source,
            layout_reader,
            app_source: None,
            foreground_id: None,
            site_watcher: None,
            due: HashMap::new(),
        };
        // The first scan runs at once; the rest after their first interval.
        for (timer, every) in TIMERS {
            host.due.insert(
                *timer,
                if *timer == Timer::Scan {
                    now
                } else {
                    now + every
                },
            );
        }
        host
    }

    /// Shows the windows where they belong and reads the computer's layout once (the end of
    /// Python's `Host.__init__`).
    pub fn start(&mut self) {
        self.place();
        self.ui.controls_collapsed(false);
        self.read_layout(true);
    }

    fn now(&self) -> f64 {
        (self.clock)()
    }

    fn lock(&self) -> MutexGuard<'_, HostState> {
        self.state.lock().unwrap()
    }

    // --- Timers ---

    fn timer_active(&self, timer: Timer) -> bool {
        match timer {
            Timer::Demo => self.demo,
            // Only a board whose firmware doesn't report modifiers needs the computer's.
            Timer::Modifiers => self
                .shown_board()
                .is_some_and(|b| b.ready && b.modifiers.is_none()),
            Timer::Foreground => self.app_source.is_some(),
            _ => true,
        }
    }

    /// Runs every job that is due and returns when the next one is.
    pub fn run_timers(&mut self) -> f64 {
        let now = self.now();
        for (timer, every) in TIMERS {
            if !self.timer_active(*timer) {
                self.due.insert(*timer, now + every);
                continue;
            }
            if self.due.get(timer).copied().unwrap_or(0.0) > now {
                continue;
            }
            self.due.insert(*timer, now + every);
            match timer {
                Timer::Modifiers => self.read_modifiers(),
                Timer::Demo => self.demo_step(),
                Timer::Tick => self.tick(),
                Timer::Layout => self.read_layout(false),
                Timer::Backdrop => self.sample_backdrop(),
                Timer::OnTop => self.keep_overlay(),
                Timer::Scan => self.request_scan(),
                Timer::Foreground => self.poll_foreground(),
            }
        }
        TIMERS
            .iter()
            .filter(|(timer, _)| self.timer_active(*timer))
            .filter_map(|(timer, _)| self.due.get(timer).copied())
            .fold(f64::INFINITY, f64::min)
    }

    /// App rules: read which app is in front and give it to every reader whose board takes it
    /// (each sends it on a change and every 5 s). Nothing is read while no board takes it.
    pub fn poll_foreground(&mut self) {
        let readers: Vec<&Box<dyn Reader>> = self
            .workers
            .values()
            .map(|slot| &slot.reader)
            .filter(|reader| reader.app_rules())
            .collect();
        let Some(source) = self.app_source.as_mut() else {
            return;
        };
        if readers.is_empty() {
            self.foreground_id = None;
            if let Some(watcher) = self.site_watcher.as_mut() {
                watcher.set_wanted(false);
            }
            return;
        }
        let (window, front, title) = source.foreground_window();
        let program = front.map(|(key, _)| key);
        // Site rules: the host name in the browser in front, only if some board has a site rule.
        let sites: Vec<Vec<(String, u32)>> = readers.iter().map(|reader| reader.sites()).collect();
        let wanted = sites.iter().any(|s| !s.is_empty());
        if let Some(watcher) = self.site_watcher.as_mut() {
            watcher.set_wanted(wanted);
        }
        let host = match self.site_watcher.as_mut() {
            Some(watcher) if program.is_some() && wanted => {
                watcher.host_for(window, program.as_deref(), title.as_deref())
            }
            _ => SiteHost::Program,
        };
        let host = match host {
            // Reading the address bar: the board keeps the app it has, for at most 150 ms.
            SiteHost::Pending => return,
            SiteHost::Host(host) => Some(host),
            SiteHost::Program => None,
        };
        let mut id = program.as_deref().map_or(0, app_id);
        for (reader, sites) in readers.into_iter().zip(&sites) {
            id = choose_id(program.as_deref(), host.as_deref(), sites);
            reader.set_foreground(id);
        }
        self.foreground_id = Some(id);
    }

    /// Once a second: the controls over the overlay, and both above ordinary windows.
    pub fn keep_overlay(&mut self) {
        self.ui.keep_on_top();
        self.keep_anchored();
    }

    pub fn shown_board(&self) -> Option<&Board> {
        find(&self.boards, self.follower.shown.as_deref())
    }

    pub fn read_modifiers(&mut self) {
        if !self
            .shown_board()
            .is_some_and(|b| b.ready && b.modifiers.is_none())
        {
            return;
        }
        let value = self.modifier_source.read().unwrap_or(Value::Null);
        {
            let mut state = self.lock();
            if value == state.modifiers {
                return;
            }
            state.modifiers = value;
        }
        self.publish_state();
    }

    /// Key legends: Automatic. The window in front's keyboard layout, read while the overlay is
    /// on screen, a visible Keybard tab waits on /api/host/layout, or a page read the state in
    /// the last second; nothing while no one looks.
    pub fn read_layout(&mut self, force: bool) {
        let (read_at, waiters) = {
            let state = self.lock();
            (state.read_at, state.layout_waiters)
        };
        if !(force || self.surface_shown() || waiters > 0 || self.now() - read_at < 1.0) {
            return;
        }
        let Some(value) = self.layout_reader.read() else {
            return;
        };
        {
            let mut state = self.lock();
            if value == state.os_layout {
                return;
            }
            state.os_layout = value;
        }
        if !force {
            self.publish_state();
        }
    }

    /// The overlay page finished loading (or failed to).
    pub fn renderer_loaded(&mut self, ok: bool) {
        self.published_layout = -1;
        self.published_state = None;
        // A new page has no motion state: send the next report whatever it is.
        self.pointing_idle = None;
        if ok {
            self.publish_state();
        } else {
            log("overlay page did not load");
        }
    }

    /// After a gap between ticks (a sleep, or a slow step) the overlay page may have paused and
    /// dropped its layout: log it, and send the whole layout with the next state. Returns
    /// whether there was one.
    pub fn note_stall(&mut self, now: f64) -> bool {
        let last = self.last_tick.replace(now);
        let Some(last) = last.filter(|last| now - last > STALL) else {
            return false;
        };
        log(&format!(
            "Host was held up {:.1} s (a sleep, or a slow step); sending the overlay its whole state again",
            now - last
        ));
        self.published_layout = -1;
        true
    }

    pub fn publish_state(&mut self) {
        // Native delivery avoids browser timer throttling and a second polling cycle.
        let snapshot = self.lock().snapshot(Some(self.published_layout));
        let encoded = snapshot.to_string();
        let now = self.now();
        let script = if self.published_state.as_deref() == Some(encoded.as_str()) {
            if now - self.last_publish < 0.25 {
                return;
            }
            "window.dispatchEvent(new Event('keybard-host-heartbeat'))".to_string()
        } else {
            self.published_layout = snapshot["layoutRevision"].as_i64().unwrap_or(-1);
            let script = dispatch("keybard-host-state", &encoded);
            self.published_state = Some(encoded);
            script
        };
        self.last_publish = now;
        self.ui.eval(&script);
    }

    pub fn open_controls(&mut self) {
        if self.paranoid {
            let url = self.url.clone();
            return self.ui.open_paranoid(&url);
        }
        let url = controls_url(false, &self.url, &self.keybard_url);
        self.ui.open_url(&url);
    }

    /// The resize handle: follow the pointer live, then save the size as the overlay preference.
    pub fn resize_overlay(&mut self, scale: i32, last: bool) {
        self.size_surface(Some(scale));
        if !last {
            return;
        }
        {
            let mut state = self.lock();
            if state.config["scale"] == json!(scale) {
                return;
            }
            let mut config = state.config.clone();
            config["scale"] = json!(scale);
            let revision = json!(state.revision);
            if state.configure(&config, &revision).is_err() {
                drop(state);
                return self.size_surface(None);
            }
        }
        self.publish_state();
    }

    /// A menu choice, saved with the Overlay's settings; held-key tracking and the size follow.
    pub fn set_config(&mut self, fields: Map<String, Value>) {
        let changed = {
            let mut state = self.lock();
            let mut config = state.config.clone();
            let mut changed = false;
            for (key, value) in fields {
                if config.get(&key) != Some(&value) {
                    config[key] = value;
                    changed = true;
                }
            }
            let revision = json!(state.revision);
            changed && state.configure(&config, &revision).is_ok()
        };
        if changed {
            self.command(&json!({"op": "configure"}));
        }
        self.sync_menu();
        self.publish_state();
    }

    pub fn set_flag(&mut self, name: &str, value: bool) {
        self.set_config(Map::from_iter([(name.to_string(), json!(value))]));
    }

    fn appearance(&self) -> Value {
        self.lock().config["appearance"].clone()
    }

    /// A style sets the colors; the outline shadow (halo) is its own toggle and survives a style change.
    pub fn set_style(&mut self, name: &str) {
        let Some(preset) = PRESETS.get(name) else {
            return;
        };
        let mut appearance = preset.clone();
        appearance["halo"] = self.appearance()["halo"].clone();
        self.set_appearance(appearance);
    }

    pub fn set_appearance(&mut self, appearance: Value) {
        self.set_config(Map::from_iter([("appearance".to_string(), appearance)]));
    }

    pub fn set_halo(&mut self, value: bool) {
        let mut appearance = self.appearance();
        appearance["halo"] = json!(value);
        self.set_appearance(appearance);
    }

    /// Layer highlight: each choice sets the effect and its duration together.
    pub fn set_highlight(&mut self, name: &str) {
        if let Some(Value::Object(fields)) = EFFECTS.get(name) {
            self.set_config(fields.clone());
        }
    }

    /// A ball chosen in the Overlay: kept for the board on show until it or Keybard chooses again.
    pub fn set_ball(&mut self, side: &str, ball: &str) {
        {
            let mut state = self.lock();
            let Some(serial) = state.shown_serial.clone().filter(|s| !s.is_empty()) else {
                return;
            };
            let _ = state.set_board_ball(&serial, side, ball);
        }
        self.ui.sync_menus();
        self.publish_state();
    }

    pub fn set_adaptive(&mut self, value: bool) {
        self.set_flag("adaptiveContrast", value);
        self.sample_backdrop();
    }

    /// The color setup panel, beside the overlay's controls.
    pub fn open_colors(&mut self) {
        self.ui.show_colors();
        let appearance = self.appearance();
        self.ui.refresh_colors(&appearance);
    }

    /// What the colors panel needs: the current look and the default one.
    pub fn colors(&self) -> Value {
        json!({"appearance": self.appearance(), "defaults": defaults()["appearance"]})
    }

    /// Keep the menus and the colors panel in step with the settings, however they changed.
    pub fn sync_menu(&mut self) {
        self.ui.sync_menus();
        let appearance = self.appearance();
        self.ui.refresh_colors(&appearance);
    }

    /// Adaptive contrast: send the overlay what's on screen under it; tell it to stop when off.
    pub fn sample_backdrop(&mut self) {
        let active = {
            let state = self.lock();
            self.backdrop_supported
                && state.config["adaptiveContrast"] == json!(true)
                && state.visible
                && !self.collapsed
                && state.valid
                && !state.board.is_null()
        };
        if active != self.sampling {
            self.sampling = active;
            if !active {
                self.ui.eval(&dispatch("keybard-host-backdrop", "null"));
            }
        }
        if !active {
            return;
        }
        let (surface, screen, controls) = (
            self.ui.surface_rect(),
            self.ui.screen(),
            self.ui.controls_rect(),
        );
        let ui = &mut self.ui;
        let grid = backdrop::sample(surface, screen, &[controls], |x, y, w, h| {
            ui.capture(Rect::new(x, y, w, h))
        });
        if let Some(grid) = grid {
            self.ui
                .eval(&dispatch("keybard-host-backdrop", &grid.to_string()));
        }
    }

    /// Size the overlay for the scale, hands and layout, keeping its bottom edge put and on screen.
    pub fn size_surface(&mut self, scale: Option<i32>) {
        let Some(area) = self.ui.area() else { return };
        let rect = {
            let state = self.lock();
            let scale = scale
                .map(f64::from)
                .or_else(|| state.config["scale"].as_f64())
                .unwrap_or(100.0);
            let hands = state.config["hands"].as_str().unwrap_or("Both");
            layout_math::size_surface(
                scale,
                hands,
                state.board.get("keylayout"),
                area,
                self.ui.surface_rect(),
            )
        };
        self.move_surface(rect);
    }

    fn move_surface(&mut self, rect: Rect) {
        if rect != self.ui.surface_rect() {
            self.ui.set_surface_rect(rect);
        }
        self.reposition();
    }

    pub fn place(&mut self) {
        self.size_surface(None);
        let Some(area) = self.ui.area() else { return };
        let rect = self.ui.surface_rect();
        let pos = layout_math::place(area, rect.size());
        self.move_surface(Rect::new(pos.x, pos.y, rect.width, rect.height));
    }

    // --- The controls: move, resize, collapse ---

    fn anchor(&self) -> Point {
        let controls = self.ui.controls_rect();
        layout_math::controls_anchor(
            self.ui.surface_rect(),
            controls.size(),
            self.ui.area(),
            controls.pos(),
        )
    }

    fn reposition(&mut self) {
        let target = self.anchor();
        if self.ui.controls_rect().pos() != target {
            self.ui.move_controls(target);
        }
    }

    /// Put the controls back over the overlay if something else moved them. Collapsed, the
    /// controls lead instead.
    pub fn keep_anchored(&mut self) -> bool {
        if !layout_math::needs_reanchor(
            self.collapsed,
            self.ui.controls_rect().pos(),
            self.anchor(),
        ) {
            return false;
        }
        self.reposition();
        true
    }

    /// Collapsed: only the controls show. The overlay's window is hidden; the move grip still
    /// moves it and the controls stay put above its corner.
    pub fn set_collapsed(&mut self, value: bool) {
        self.collapsed = value;
        self.ui.set_surface_visible(!value);
        self.ui.controls_collapsed(value);
        // Expanding shows the overlay's adapted colors at once rather than at the next sample.
        self.sample_backdrop();
        self.track_all();
    }

    /// The move grip went down. It drags the overlay, or while it's collapsed (hidden) the
    /// controls themselves, which carry the hidden overlay along.
    pub fn drag_start(&mut self) {
        let Some(cursor) = self.ui.cursor() else {
            return;
        };
        let origin = if self.collapsed {
            self.ui.controls_rect().pos()
        } else {
            self.ui.surface_rect().pos()
        };
        self.drag = Some(Drag { cursor, origin });
    }

    pub fn drag_move(&mut self) {
        let (Some(drag), Some(cursor)) = (&self.drag, self.ui.cursor()) else {
            return;
        };
        let pos = Point {
            x: drag.origin.x + cursor.x - drag.cursor.x,
            y: drag.origin.y + cursor.y - drag.cursor.y,
        };
        let surface = self.ui.surface_rect();
        if self.collapsed {
            // Collapsed, the controls are what moves: keep the hidden overlay under them, so
            // expanding shows it right there.
            if self.ui.controls_rect().pos() != pos {
                self.ui.move_controls(pos);
            }
            let controls = self.ui.controls_rect();
            let under = layout_math::collapsed_surface_pos(
                Rect::new(pos.x, pos.y, controls.width, controls.height),
                surface.size(),
            );
            self.ui
                .set_surface_rect(Rect::new(under.x, under.y, surface.width, surface.height));
        } else {
            self.move_surface(Rect::new(pos.x, pos.y, surface.width, surface.height));
        }
    }

    pub fn drag_end(&mut self) {
        self.drag = None;
    }

    /// The resize grip went down: drag up and right to grow the overlay, down and left to
    /// shrink it; the bottom-left corner stays put.
    pub fn resize_start(&mut self) {
        if self.collapsed {
            return;
        }
        let Some(origin) = self.ui.cursor() else {
            return;
        };
        let surface = self.ui.surface_rect();
        let scale = self.lock().config["scale"].as_i64().unwrap_or(100) as i32;
        let start = ResizeStart {
            origin,
            scale,
            width: surface.width,
            height: surface.height,
        };
        self.resize = Some((start, scale));
    }

    pub fn resize_move(&mut self) {
        let (Some((start, current)), Some(cursor)) = (self.resize, self.ui.cursor()) else {
            return;
        };
        let scale = layout_math::scale_at(start, cursor);
        if scale != current {
            self.resize = Some((start, scale));
            self.resize_overlay(scale, false);
        }
    }

    pub fn resize_end(&mut self) {
        if let Some((_, scale)) = self.resize.take() {
            self.resize_overlay(scale, true);
        }
    }

    /// Where the colors panel goes for its size.
    pub fn colors_position(&self, panel: Size) -> Option<Point> {
        Some(layout_math::colors_panel_pos(
            self.ui.controls_rect(),
            panel,
            self.ui.area()?,
        ))
    }

    // --- Boards ---

    /// Look for boards on a thread of their own from now on: listing HID devices takes about
    /// 0.1 s, and a device that doesn't answer (seen after the computer wakes) can hold it up for
    /// seconds or more. `wake` tells the host thread a result waits ([`Host::scan_finished`]);
    /// `stack` says where the scan thread is, for a scan that takes too long.
    pub fn scan_in_background(
        &mut self,
        wake: Arc<dyn Fn() + Send + Sync>,
        stack: Box<dyn Fn() -> String + Send>,
    ) {
        let enumerate = std::mem::replace(&mut self.enumerate, Box::new(|| Ok(Vec::new())));
        self.background_scan = Some(BackgroundScan {
            enumerate: Arc::new(Mutex::new(enumerate)),
            requests: None,
            result: Arc::new(Mutex::new(None)),
            wake,
            stack,
            scanning: false,
            again: false,
            started: 0.0,
            slow_logged: false,
        });
    }

    /// Whether a background scan is running.
    pub fn scanning(&self) -> bool {
        self.background_scan.as_ref().is_some_and(|b| b.scanning)
    }

    /// Look for boards: on the scan thread when there is one (one scan at a time; a request
    /// during a scan runs once that scan ends), else here and now.
    pub fn request_scan(&mut self) {
        let now = self.now();
        let Some(bg) = self.background_scan.as_mut() else {
            return self.scan();
        };
        if bg.scanning {
            bg.again = true;
            let slow = now - bg.started;
            if slow > SCAN_SLOW && !bg.slow_logged {
                bg.slow_logged = true;
                log(&format!(
                    "Looking for boards has taken {slow:.0} s: listing HID devices is held up (a device not answering). Where:\n{}",
                    (bg.stack)()
                ));
            }
            return;
        }
        bg.scanning = true;
        bg.again = false;
        bg.started = now;
        bg.slow_logged = false;
        if bg.requests.is_none() {
            let (tx, rx) = mpsc::channel::<()>();
            let (enumerate, result, wake) =
                (bg.enumerate.clone(), bg.result.clone(), bg.wake.clone());
            let spawned = std::thread::Builder::new()
                .name("board-scan".into())
                .spawn(move || {
                    // Ends when the host lets go of its end of the channel.
                    while rx.recv().is_ok() {
                        let found = (enumerate.lock().unwrap_or_else(|e| e.into_inner()))();
                        *result.lock().unwrap_or_else(|e| e.into_inner()) = Some(found);
                        wake();
                    }
                });
            match spawned {
                Ok(_) => bg.requests = Some(tx),
                Err(e) => {
                    bg.scanning = false;
                    self.lock().status = format!("Could not enumerate boards: {e}");
                    return;
                }
            }
        }
        let sent = bg.requests.as_ref().is_some_and(|tx| tx.send(()).is_ok());
        if !sent {
            // The scan thread is gone (it panicked): start a new one with the next request.
            bg.requests = None;
            bg.scanning = false;
            self.lock().status = "Could not enumerate boards: the scan thread ended".into();
        }
    }

    /// Takes a finished background scan's result, if one waits (the host thread, when woken).
    pub fn scan_finished(&mut self) {
        let now = self.now();
        let Some(bg) = self.background_scan.as_mut() else {
            return;
        };
        let Some(found) = bg.result.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        bg.scanning = false;
        if bg.slow_logged {
            log(&format!(
                "Looking for boards answered again after {:.0} s",
                now - bg.started
            ));
        }
        let again = bg.again;
        self.apply_scan(found);
        if again {
            self.request_scan();
        }
    }

    /// Find every Svalboard here and now: start a reader for each new one, let go of the ones
    /// unplugged. With a scan thread, the boards last found (no HID listing on this thread).
    pub fn scan(&mut self) {
        let found = match &self.background_scan {
            Some(_) => Ok(self.devices.iter().map(|(_, d)| d.clone()).collect()),
            None => (self.enumerate)(),
        };
        self.apply_scan(found);
    }

    fn apply_scan(&mut self, found: Result<Vec<DeviceInfo>, String>) {
        match found {
            Ok(found) => self.devices = device_keys(&candidates(&found)),
            Err(e) => {
                self.lock().status = format!("Could not enumerate boards: {e}");
                return;
            }
        }
        let present =
            |key: &str, devices: &[(String, DeviceInfo)]| devices.iter().any(|(k, _)| k == key);
        let gone: Vec<String> = self
            .boards
            .iter()
            .filter(|b| !present(&b.key, &self.devices))
            .map(|b| b.key.clone())
            .collect();
        for key in gone {
            self.boards.retain(|b| b.key != key);
            if let Some(slot) = self.workers.remove(&key) {
                self.retire(slot.reader);
            }
        }
        if let Some(paused) = &mut self.paused {
            // Paused by Disconnect until a board arrives: a new one, or one back after a firmware update.
            paused.retain(|key| present(key, &self.devices));
            if self.devices.iter().any(|(key, _)| !paused.contains(key)) {
                self.paused = None;
            }
        }
        if self.paused.is_none() && self.auto_connect {
            for (key, device) in self.devices.clone() {
                match self.boards.iter_mut().find(|b| b.key == key) {
                    Some(board) => board.device = device,
                    None => {
                        self.board_order += 1;
                        self.boards
                            .push(Board::new(key.clone(), device, self.board_order));
                    }
                }
                // A board without a serial can't be found again after a drop: its reader ends; start another.
                if self
                    .workers
                    .get(&key)
                    .is_none_or(|slot| slot.reader.is_finished())
                {
                    self.start_reader(&key);
                }
            }
        }
        let devices: Vec<Value> = self
            .devices
            .iter()
            .map(|(key, d)| {
                json!({
                    "id": key,
                    "name": d.product_string.clone().filter(|s| !s.is_empty()).unwrap_or("Svalboard".into()),
                    "serial": d.serial_number.clone().unwrap_or_default(),
                })
            })
            .collect();
        self.lock().devices = Value::Array(devices);
        self.follow(None);
    }

    fn start_reader(&mut self, key: &str) {
        if let Some(slot) = self.workers.remove(key) {
            self.retire(slot.reader);
        }
        let Some(index) = self.boards.iter().position(|b| b.key == key) else {
            return;
        };
        self.next_worker += 1;
        let id = self.next_worker;
        let reader = (self.spawn)(&self.boards[index].device, id);
        self.workers.insert(key.to_string(), Slot { id, reader });
        let board = &mut self.boards[index];
        board.ready = false;
        board.valid = false;
        board.loading = false;
        board.poll_plan = None;
        self.track_polling(key);
        self.track_pointing(key);
    }

    /// Stop a reader without waiting; reaped once its thread ends.
    fn retire(&mut self, reader: Box<dyn Reader>) {
        reader.stop();
        self.retiring.push(reader);
    }

    pub fn reap(&mut self) {
        self.retiring.retain(|reader| !reader.is_finished());
    }

    pub fn retiring(&self) -> usize {
        self.retiring.len()
    }

    /// The reader's id for a board (tests and event routing).
    pub fn worker_id(&self, key: &str) -> Option<u64> {
        self.workers.get(key).map(|slot| slot.id)
    }

    fn board_of(&self, worker: u64) -> Option<String> {
        self.workers
            .iter()
            .find(|(_, slot)| slot.id == worker)
            .map(|(key, _)| key.clone())
    }

    fn board_mut(&mut self, key: &str) -> Option<&mut Board> {
        self.boards.iter_mut().find(|b| b.key == key)
    }

    /// Show this board only ("auto": follow the board in use), and end a pause.
    pub fn connect(&mut self, key: &str) {
        let pinned = if key == "auto" {
            None
        } else if let Some((_, device)) = self.devices.iter().find(|(k, _)| k == key) {
            Some(
                device
                    .serial_number
                    .clone()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(key.to_string()),
            )
        } else {
            return;
        };
        {
            let mut state = self.lock();
            state.pinned = pinned.clone();
            let _ = state.save();
        }
        self.follower.pinned = pinned;
        if self.paused.is_some() {
            self.paused = None;
            self.scan();
        }
        self.follow(None);
    }

    /// Let go of every board (Keybard asks this before a firmware update), until a board
    /// arrives or one is chosen in the Board menu. Waits briefly for the readers to close.
    pub fn disconnect(&mut self) -> bool {
        let mut readers: Vec<Box<dyn Reader>> =
            self.workers.drain().map(|(_, slot)| slot.reader).collect();
        for reader in &readers {
            reader.stop();
        }
        let deadline = self.now() + 1.6;
        let mut stopped = true;
        for reader in &mut readers {
            let left = (deadline - (self.clock)()).max(0.0);
            stopped &= reader.wait(left);
        }
        for reader in readers {
            self.retire(reader);
        }
        self.boards.clear();
        self.paused = Some(self.devices.iter().map(|(key, _)| key.clone()).collect());
        self.lock().session = token_hex();
        self.follow(None);
        stopped
    }

    /// Pick the board on show (boards.rs) and put its state where the overlay reads it.
    pub fn follow(&mut self, now: Option<f64>) {
        if self.demo || self.test_freeze {
            return;
        }
        let now = now.unwrap_or_else(|| self.now());
        let (shown_key, lender_key) = self.follower.choose(self.boards.iter(), now);
        let shown = find(&self.boards, shown_key.as_deref());
        let lender = find(&self.boards, lender_key.as_deref());
        let signature = shown.map(|s| {
            (
                s.key.clone(),
                s.revision,
                lender.map(|l| l.key.clone()),
                lender.map_or(0, |l| l.revision),
            )
        });
        let changed = signature != self.shown_signature;
        {
            let mut guard = self.state.lock().unwrap();
            let state = &mut *guard;
            if changed {
                self.shown_signature = signature;
                state.board = composite(shown, lender).unwrap_or(Value::Null);
                state.layout_revision += 1;
            }
            state.selected_device = shown.map_or(Value::Null, |s| json!(s.key));
            state.shown_serial = shown.map(|s| {
                if s.serial().is_empty() {
                    s.key.clone()
                } else {
                    s.serial().to_string()
                }
            });
            state.pointing_device = lender.map_or(Value::Null, |l| json!(l.key));
            let all: Vec<&Board> = self.boards.iter().collect();
            state.follow = match &state.pinned {
                None => "auto".to_string(),
                Some(pinned) => self
                    .follower
                    .pinned_board(&all)
                    .map_or(pinned.clone(), |b| b.key.clone()),
            };
            state.paused = self.paused.is_some();
            let mut ordered = all.clone();
            ordered.sort_by_key(|b| b.order);
            state.boards = Value::Array(ordered.iter().map(|b| b.summary()).collect());
            if let Some(shown) = shown {
                state.active = shown.active;
                state.default = shown.default.map_or(Value::Null, |d| json!(d));
                state.valid = shown.valid;
                state.matrix_available = shown.matrix_available;
                state.pressed = if state.config["highlightPressed"] == json!(true) {
                    Value::Array(shown.pressed.clone())
                } else {
                    json!([])
                };
                if let Some(modifiers) = &shown.modifiers {
                    state.modifiers = modifiers.clone();
                }
                state.modifiers_reported = shown.modifiers_reported;
                state.status = if self.boards.len() < 2 {
                    shown.status.clone()
                } else {
                    format!("{} · {}", shown.name(), shown.status)
                };
            } else {
                state.active = 0;
                state.default = Value::Null;
                state.valid = false;
                state.pressed = json!([]);
                state.matrix_available = None;
                state.modifiers_reported = None;
                state.status = if self.paused.is_some() {
                    "Disconnected by user".to_string()
                } else if state.pinned.is_some() {
                    "Waiting for the chosen board".to_string()
                } else {
                    self.boards
                        .first()
                        .map_or("Waiting for a Svalboard".to_string(), |b| b.status.clone())
                };
            }
            // Remembered when chosen by use, not when it stands in for a board unplugged.
            if let Some(shown) = shown.filter(|_| changed) {
                let uid = shown.board.as_ref().and_then(|b| b.get("uid")).cloned();
                let has_uid = uid
                    .as_ref()
                    .is_some_and(|u| u.as_str().is_some_and(|s| !s.is_empty()));
                if shown.used != 0.0 && shown.keyed() && !shown.serial().is_empty() && has_uid {
                    let remembered = json!({"serial": shown.serial(), "uid": uid});
                    if state.remembered.as_ref() != Some(&remembered) {
                        state.remembered = Some(remembered);
                        self.follower.preferred = Some(shown.serial().to_string());
                        let _ = state.save();
                    }
                }
            }
        }
        if changed {
            self.pointing_pending = None;
            self.pointing_sides.clear();
            self.pointing_idle = None;
            self.track_all();
            self.size_surface(None);
            self.publish_state();
        }
    }

    fn track_all(&mut self) {
        let keys: Vec<String> = self.boards.iter().map(|b| b.key.clone()).collect();
        for key in keys {
            self.track_pointing(&key);
            self.track_polling(&key);
        }
    }

    /// Something a board's reader reported.
    pub fn worker_event(&mut self, worker: u64, event: WorkerEvent) {
        match event {
            WorkerEvent::Profile(profile) => {
                let Some(key) = self.board_of(worker) else {
                    return;
                };
                let mut serialized = serialize_profile(&profile);
                let board = self.board_mut(&key).unwrap();
                let name = board
                    .device
                    .product_string
                    .clone()
                    .filter(|s| !s.is_empty());
                serialized["name"] = json!(name.unwrap_or(profile.name.clone()));
                board.board = Some(serialized);
                board.ready = true;
                board.loading = false;
                board.revision += 1;
                self.track_pointing(&key);
                self.follow(None);
                self.publish_state();
            }
            WorkerEvent::State(snapshot) => self.layers(worker, snapshot),
            WorkerEvent::Pressed {
                generation,
                positions,
                sampled_at,
            } => self.pressed(worker, generation, positions, sampled_at),
            WorkerEvent::Status(status) => self.status(worker, status),
            WorkerEvent::Pointing(motion) => self.pointing_motion(Some(worker), &motion),
        }
    }

    fn layers(&mut self, worker: u64, snapshot: LayerSnapshot) {
        let Some(key) = self.board_of(worker) else {
            return;
        };
        let now = self.now();
        let manual = self.lock().config["manualDefault"].as_u64().unwrap_or(1);
        let board = self.board_mut(&key).unwrap();
        if !board.ready || board.loading {
            return;
        }
        board.last_state = now;
        board.active = i64::from(snapshot.active);
        board.default = snapshot.default.map(i64::from);
        // Shift and Caps Lock come from this board alone when it reports them.
        board.modifiers = snapshot.modifiers.map(|m| serde_json::to_value(m).unwrap());
        board.modifiers_reported = Some(snapshot.modifiers.is_some());
        let mask = u64::from(snapshot.active) | snapshot.default.map_or(manual, u64::from);
        let layers = board
            .board
            .as_ref()
            .and_then(|b| b["keymap"].as_array())
            .map_or(0, Vec::len);
        board.valid = layers >= 64 || (mask >> layers) == 0;
        if !board.valid {
            board.status = "Board refers to an unknown layer; reload the layout".to_string();
        }
        if self.follower.shown.as_deref() == Some(key.as_str()) {
            self.follow(None);
            self.publish_state();
        }
    }

    fn pressed(
        &mut self,
        worker: u64,
        generation: u64,
        positions: Option<Vec<(u8, u8)>>,
        sampled_at: f64,
    ) {
        let Some(key) = self.board_of(worker) else {
            return;
        };
        let now = self.now();
        let board = self.board_mut(&key).unwrap();
        if generation != board.generation {
            return;
        }
        board.matrix_available = Some(positions.is_some());
        board.pressed = match &positions {
            Some(held) if board.valid && now - sampled_at <= 0.5 => held
                .iter()
                .map(|(row, col)| json!(u32::from(*row) * 6 + u32::from(*col)))
                .collect(),
            _ => Vec::new(),
        };
        board.last_press = sampled_at;
        if positions.is_some_and(|held| !held.is_empty()) && board.ready {
            board.used = sampled_at;
        }
        let shown = self.follower.shown.clone();
        self.follow(None);
        if shown.as_deref() == Some(key.as_str())
            || self.follower.shown.as_deref() == Some(key.as_str())
        {
            self.publish_state();
        }
    }

    fn status(&mut self, worker: u64, status: String) {
        let Some(key) = self.board_of(worker) else {
            return;
        };
        let board = self.board_mut(&key).unwrap();
        board.status = status.clone();
        if !status.starts_with("Connected") {
            board.valid = false;
            board.pressed.clear();
            if ["Connecting", "Disconnected", "Stopped"]
                .iter()
                .any(|p| status.starts_with(p))
            {
                board.ready = false;
                board.default = None;
                self.follow(None);
            }
        }
    }

    pub fn tick(&mut self) {
        let now = self.now();
        self.note_stall(now);
        for board in &mut self.boards {
            if now - board.last_state > 0.6 {
                board.valid = false;
                board.pressed.clear();
            }
            if now - board.last_press > 0.5 {
                board.pressed.clear();
            }
        }
        {
            let demo_stale = self.demo && now - self.demo_at > 0.6;
            let mut state = self.lock();
            if demo_stale {
                state.valid = false;
            }
            if now - state.practice_at > 2.5 {
                state.practice_hidden = json!([]);
                state.practice_target = Value::Null;
            }
        }
        self.reap();
        self.follow(Some(now));
        // What is on show changes outside follow() too: shown, collapsed, a page polling.
        self.track_all();
        self.sync_menu();
        self.publish_state();
    }

    /// A command from the server, a menu or the host itself (the validated object the server
    /// accepted, `{"op": ...}`).
    pub fn command(&mut self, value: &Value) {
        match value["op"].as_str().unwrap_or("") {
            "configure" => {
                for board in &mut self.boards {
                    board.pressed.clear();
                }
                self.track_all();
                self.lock().pressed = json!([]);
                self.size_surface(None);
            }
            "show" => {
                let show = value["value"].as_bool().unwrap_or(true);
                if show {
                    self.collapsed = false;
                    self.ui.controls_collapsed(false);
                }
                self.lock().visible = show;
                self.ui.set_surface_visible(show);
                self.ui.set_controls_visible(show);
                self.ui.sync_menus();
                self.track_all();
            }
            "place" => self.place(),
            "testState" => {
                self.test_freeze = true;
                let mut state = self.lock();
                state.pressed = value["pressed"].clone();
                state.active = value["active"].as_i64().unwrap_or(0);
                state.valid = true;
                state.config["effect"] = json!("Off");
                state.config["highlightPressed"] = json!(true);
            }
            "quit" => self.ui.quit_after(0.3),
            "practice" => {
                let now = self.now();
                let mut state = self.lock();
                state.practice_hidden = value["hidden"].clone();
                state.practice_target = value.get("target").cloned().unwrap_or(Value::Null);
                state.practice_at = now;
            }
            "scan" => self.request_scan(),
            "connect" => {
                self.auto_connect = true;
                let id = value["id"].as_str().unwrap_or("").to_string();
                self.connect(&id);
            }
            "disconnect" => {
                self.disconnect();
            }
            op @ ("reload" | "refresh") => {
                // The overlay page gets the whole layout with the next state, even if no board answers.
                self.published_layout = -1;
                // Keybard doesn't say which board it changed: every board reads its layout again.
                for board in &mut self.boards {
                    let Some(slot) = self.workers.get(&board.key) else {
                        continue;
                    };
                    if op == "refresh" && board.ready {
                        // The current layout stays on show until the new one arrives.
                        slot.reader.refresh();
                    } else {
                        board.valid = false;
                        board.loading = true;
                        slot.reader.reload();
                    }
                }
                self.follow(None);
            }
            _ => {}
        }
        self.publish_state();
    }

    /// Read a board's pointing motion: often while the overlay draws it (the shown board, and
    /// keyless boards whose devices it may borrow), now and then otherwise, to see it's in use.
    pub fn track_pointing(&mut self, key: &str) {
        let (Some(board), Some(slot)) = (find(&self.boards, Some(key)), self.workers.get(key))
        else {
            return;
        };
        let drawn = {
            let state = self.lock();
            state.config["showPointing"] == json!(true)
                || state.config["pointingPills"] == json!(true)
        } && self.surface_shown();
        let has_module = board.board.is_none() || !kinds(board.board.as_ref()).is_empty();
        let candidate = self.follower.shown.as_deref() == Some(key)
            || self.follower.lender.as_deref() == Some(key)
            || (board.board.is_some() && !board.keyed());
        // Watching motion only tells which board is in use: needed only while following one of several.
        slot.reader.set_pointing_tracking(
            has_module && drawn && candidate,
            has_module && self.following(),
        );
    }

    /// Whether the overlay is on screen: shown, and not collapsed to its controls.
    pub fn surface_shown(&self) -> bool {
        self.lock().visible && !self.collapsed
    }

    /// Whether the board in use picks the board on show: several boards, none pinned.
    pub fn following(&self) -> bool {
        self.lock().pinned.is_none() && self.boards.len() > 1
    }

    /// Whether anything shows the shown board's layer: the overlay on screen, or a page
    /// drawing it (Keybard's ?hostOverlay page) polling the Overlay.
    pub fn layer_shown(&self) -> bool {
        let polled_at = self.lock().polled_at;
        self.surface_shown() || self.now() - polled_at < POLL_SHOWN
    }

    /// How often a board's reader reads its layer and held keys (schedule.rs): fast while its
    /// layer is shown, with the matrix only while held keys are highlighted; otherwise slowly,
    /// sampling held keys only while they pick the board on show.
    pub fn track_polling(&mut self, key: &str) {
        if !self.workers.contains_key(key) {
            return;
        }
        let on_show = self.follower.shown.as_deref() == Some(key) && self.layer_shown();
        let held = on_show && self.lock().config["highlightPressed"] == json!(true);
        let plan = (held, !held && self.following(), on_show);
        let Some(board) = self.boards.iter_mut().find(|b| b.key == key) else {
            return;
        };
        if board.poll_plan != Some(plan) {
            board.poll_plan = Some(plan);
            board.generation = self.workers[key]
                .reader
                .set_press_tracking(plan.0, plan.1, plan.2);
        }
    }

    /// Motion from a board: to the overlay at up to 60 Hz, from the board on show and, on its
    /// hands, a keyless board whose devices are borrowed. `worker` None is the demo.
    pub fn pointing_motion(&mut self, worker: Option<u64>, motion: &Value) {
        let Some(worker) = worker else {
            return self.forward_pointing(motion, &["left", "right"], true, None);
        };
        let Some(key) = self.board_of(worker) else {
            return;
        };
        let now = self.now();
        let board = self.board_mut(&key).unwrap();
        if motion_used(Some(motion)) && board.ready {
            board.used = now;
            board.moved = now;
            self.follow(None);
        }
        let lender = find(&self.boards, self.follower.lender.as_deref());
        let lent = lent_sides(lender);
        let is_shown = self.follower.shown.as_deref() == Some(key.as_str());
        let is_lender = lender.is_some_and(|l| l.key == key);
        if is_shown {
            let sides: Vec<&str> = ["left", "right"]
                .into_iter()
                .filter(|s| !lent.contains(s))
                .collect();
            if !sides.is_empty() {
                self.forward_pointing(motion, &sides, true, Some(&key));
            }
        } else if is_lender && let Some(shown) = self.shown_board() {
            let modes = kinds(shown.board.as_ref()).is_empty();
            self.forward_pointing(motion, &lent, modes, Some(&key));
        }
    }

    /// Add this motion to what goes to the overlay next: dx and dy add up, the rest is the newest.
    pub fn forward_pointing(
        &mut self,
        motion: &Value,
        sides: &[&str],
        modes: bool,
        source: Option<&str>,
    ) {
        if self.pointing_pending.is_none() {
            let mut pending =
                json!({"sniper": motion["sniper"], "boost": motion["boost"], "elapsedMs": 0});
            for side in ["left", "right"] {
                let mut hand = self
                    .pointing_sides
                    .get(side)
                    .cloned()
                    .unwrap_or(motion[side].clone());
                hand["dx"] = json!(0);
                hand["dy"] = json!(0);
                pending[side] = hand;
            }
            self.pointing_pending = Some(pending);
            self.pointing_source = source.map(str::to_string);
        }
        let pending = self.pointing_pending.as_mut().unwrap();
        for side in sides {
            for key in ["dx", "dy"] {
                let sum = pending[side][key].as_i64().unwrap_or(0)
                    + motion[side][key].as_i64().unwrap_or(0);
                pending[side][key] = json!(sum);
            }
            for key in [
                "valid",
                "touchValid",
                "touchX",
                "touchY",
                "fingers",
                "scrolling",
            ] {
                pending[side][key] = motion[side][key].clone();
            }
            // The newest only: contacts are where the fingers are now.
            for key in ["cpi", "contacts"] {
                match motion[side].get(key) {
                    Some(value) => pending[side][key] = value.clone(),
                    None => {
                        pending[side].as_object_mut().unwrap().shift_remove(key);
                    }
                }
            }
            let mut still = motion[side].clone();
            still["dx"] = json!(0);
            still["dy"] = json!(0);
            self.pointing_sides.insert(side.to_string(), still);
        }
        if modes {
            pending["sniper"] = motion["sniper"].clone();
            pending["boost"] = motion["boost"].clone();
            // Velocity Scroll is a mode too: the newest state, and gone when the board stops sending it.
            match motion.get("velocityScroll") {
                Some(value) => pending["velocityScroll"] = value.clone(),
                None => {
                    pending
                        .as_object_mut()
                        .unwrap()
                        .shift_remove("velocityScroll");
                }
            }
        }
        // The board's own time between reads, from one board only, or the overlay's speeds double.
        if source.map(str::to_string) == self.pointing_source {
            let sum = pending["elapsedMs"].as_i64().unwrap_or(0)
                + motion["elapsedMs"].as_i64().unwrap_or(0);
            pending["elapsedMs"] = json!(sum);
        }
        let now = self.now();
        if now - self.pointing_sent < 0.015 {
            return;
        }
        let pending = self.pointing_pending.take().unwrap();
        if idle_motion(&pending, self.pointing_idle.as_deref()) {
            return;
        }
        self.pointing_idle = idle_key(&pending);
        self.pointing_sent = now;
        let drawn = {
            let state = self.lock();
            state.visible
                && (state.config["showPointing"] == json!(true)
                    || state.config["pointingPills"] == json!(true))
        };
        if drawn {
            self.ui
                .eval(&dispatch("keybard-host-pointing", &pending.to_string()));
        }
    }

    /// --demo-pointing: an illustration board with a left touchpad and a right trackball,
    /// rolling, sniper on. --demo-velocity: the same board with Velocity Scroll held on the
    /// trackball, its offset moving.
    pub fn start_demo_pointing(&mut self, velocity: bool) {
        let mut profile = demo_profile();
        profile.pointing = vec![
            ("left".to_string(), Some("touchpad".to_string())),
            ("right".to_string(), Some("trackball".to_string())),
        ];
        self.auto_connect = false;
        self.disconnect();
        self.demo = true;
        self.demo_velocity = velocity;
        {
            let mut state = self.lock();
            state.board = serialize_profile(&profile);
            state.layout_revision += 1;
            state.valid = true;
            state.status = "Pointing demo (no board)".to_string();
        }
        self.size_surface(None);
        let now = self.now();
        self.demo_started = now;
        self.demo_last = now;
        self.demo_at = now;
        self.publish_state();
    }

    fn demo_step(&mut self) {
        let now = self.now();
        self.demo_at = now;
        self.lock().valid = true;
        let motion = demo_motion(
            now - self.demo_started,
            now - self.demo_last,
            self.demo_velocity,
        );
        self.demo_last = now;
        self.pointing_motion(None, &motion);
    }

    /// Stops every reader and waits for them (the app is quitting).
    pub fn shutdown(&mut self) {
        // Whatever site rules turned on (Linux: accessibility) is turned off again.
        self.site_watcher = None;
        self.modifier_source.close();
        self.layout_reader.close();
        let mut readers: Vec<Box<dyn Reader>> =
            self.workers.drain().map(|(_, slot)| slot.reader).collect();
        readers.append(&mut self.retiring);
        for reader in &readers {
            reader.stop();
        }
        for reader in &mut readers {
            reader.wait(5.0);
        }
    }

    /// The balls for each hand of the board on show that has a trackball: `(side, chosen id)`.
    pub fn ball_choices(&self) -> Vec<(&'static str, String)> {
        let state = self.lock();
        let look = state.pointing_look(None, None);
        ["left", "right"]
            .into_iter()
            .filter(|side| state.board["pointing"][*side] == json!("trackball"))
            .map(|side| {
                let ball = look[side]
                    .as_str()
                    .unwrap_or(crate::state::DEFAULT_BALL)
                    .to_string();
                (side, ball)
            })
            .collect()
    }

    /// Whether `ball` is one Keybard can draw.
    pub fn is_ball(ball: &str) -> bool {
        BALL_NAMES.iter().any(|(id, _)| *id == ball)
    }
}
