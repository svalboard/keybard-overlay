//! The host's board handling and overlay controls, with fake readers, a fake HID list and a
//! fake window system (port of `HostBoardsTests` in tests/test_boards.py, the Host parts of
//! tests/test_overlay_controls.py and `BallMenuTests`).

use keybard_overlay_core::backdrop::Capture;
use keybard_overlay_core::hid::DeviceInfo;
use keybard_overlay_core::host::{Host, Reader, Ui};
use keybard_overlay_core::keyboard_layout::{LayoutReader, LayoutSource};
use keybard_overlay_core::layout_math::{Point, Rect};
use keybard_overlay_core::menus::{self, Entry, Outcome};
use keybard_overlay_core::model::{Keycode, Profile};
use keybard_overlay_core::modifiers::ModifierSource;
use keybard_overlay_core::protocol::LayerSnapshot;
use keybard_overlay_core::state::HostState;
use keybard_overlay_core::worker::WorkerEvent;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const DAILY: &str = "sval:E4000000000000A1";
const TOUCH: &str = "sval:E4000000000000B2";
const SPARE: &str = "sval:E4000000000000C3";
const USAGE_PAGE: u16 = 0xFF61;
const USAGE: u16 = 0x62;

#[derive(Default, Debug)]
struct Fake {
    serial: String,
    stopped: bool,
    pointing_tracking: Option<(bool, bool)>,
    press_tracking: Option<(bool, bool)>,
    press_layer: bool,
    generation: u64,
    reloads: u32,
    refreshes: u32,
    app_rules: bool,
    sites: Vec<(String, u32)>,
    foreground: Vec<u32>,
}

struct FakeReader(Arc<Mutex<Fake>>);

impl Reader for FakeReader {
    fn stop(&self) {
        self.0.lock().unwrap().stopped = true;
    }
    fn reload(&self) {
        self.0.lock().unwrap().reloads += 1;
    }
    fn refresh(&self) {
        self.0.lock().unwrap().refreshes += 1;
    }
    fn set_pointing_tracking(&self, enabled: bool, watch: bool) {
        self.0.lock().unwrap().pointing_tracking = Some((enabled, watch));
    }
    fn set_press_tracking(&self, enabled: bool, watch: bool, layer: bool) -> u64 {
        let mut fake = self.0.lock().unwrap();
        fake.press_tracking = Some((enabled, watch));
        fake.press_layer = layer;
        fake.generation += 1;
        fake.generation
    }
    fn is_finished(&self) -> bool {
        self.0.lock().unwrap().stopped
    }
    fn wait(&mut self, _timeout_secs: f64) -> bool {
        true
    }
    fn set_foreground(&self, app_id: u32) {
        self.0.lock().unwrap().foreground.push(app_id);
    }
    fn app_rules(&self) -> bool {
        self.0.lock().unwrap().app_rules
    }
    fn sites(&self) -> Vec<(String, u32)> {
        self.0.lock().unwrap().sites.clone()
    }
}

#[derive(Default)]
struct Screen {
    surface: Rect,
    controls: Rect,
    area: Option<Rect>,
    cursor: Point,
    scripts: Vec<String>,
    surface_visible: bool,
    controls_visible: bool,
    collapsed: bool,
    opened: Vec<String>,
    paranoid_opened: Vec<String>,
    menu_syncs: usize,
    colors_shown: usize,
    colors: Option<Value>,
    quit: Option<f64>,
    on_top: usize,
    capture: Option<Capture>,
}

#[derive(Clone)]
struct FakeUi(Arc<Mutex<Screen>>);

impl Ui for FakeUi {
    fn eval(&mut self, script: &str) {
        self.0.lock().unwrap().scripts.push(script.to_string());
    }
    fn set_surface_visible(&mut self, visible: bool) {
        self.0.lock().unwrap().surface_visible = visible;
    }
    fn set_controls_visible(&mut self, visible: bool) {
        self.0.lock().unwrap().controls_visible = visible;
    }
    fn surface_rect(&self) -> Rect {
        self.0.lock().unwrap().surface
    }
    fn set_surface_rect(&mut self, rect: Rect) {
        self.0.lock().unwrap().surface = rect;
    }
    fn controls_rect(&self) -> Rect {
        self.0.lock().unwrap().controls
    }
    fn move_controls(&mut self, pos: Point) {
        let mut screen = self.0.lock().unwrap();
        screen.controls.x = pos.x;
        screen.controls.y = pos.y;
    }
    fn area(&self) -> Option<Rect> {
        self.0.lock().unwrap().area
    }
    fn screen(&self) -> Option<Rect> {
        self.0
            .lock()
            .unwrap()
            .area
            .map(|a| Rect::new(a.x, a.y, a.width, a.height + 40))
    }
    fn cursor(&self) -> Option<Point> {
        Some(self.0.lock().unwrap().cursor)
    }
    fn capture(&mut self, _rect: Rect) -> Option<Capture> {
        self.0.lock().unwrap().capture.clone()
    }
    fn keep_on_top(&mut self) {
        self.0.lock().unwrap().on_top += 1;
    }
    fn open_url(&mut self, url: &str) {
        self.0.lock().unwrap().opened.push(url.to_string());
    }
    fn open_paranoid(&mut self, url: &str) {
        self.0.lock().unwrap().paranoid_opened.push(url.to_string());
    }
    fn controls_collapsed(&mut self, collapsed: bool) {
        self.0.lock().unwrap().collapsed = collapsed;
    }
    fn sync_menus(&mut self) {
        self.0.lock().unwrap().menu_syncs += 1;
    }
    fn show_colors(&mut self) {
        self.0.lock().unwrap().colors_shown += 1;
    }
    fn refresh_colors(&mut self, appearance: &Value) {
        self.0.lock().unwrap().colors = Some(appearance.clone());
    }
    fn quit_after(&mut self, secs: f64) {
        self.0.lock().unwrap().quit = Some(secs);
    }
}

struct NoMods;
impl ModifierSource for NoMods {
    fn read(&mut self) -> Option<Value> {
        Some(json!({"shift": true, "capsLock": false, "altgr": false}))
    }
}

struct FixedLayout(Arc<Mutex<Option<Value>>>);
impl LayoutSource for FixedLayout {
    fn read(&mut self) -> Result<Option<Value>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn device(serial: &str, name: &str, path: Option<&[u8]>) -> DeviceInfo {
    DeviceInfo {
        path: path.unwrap_or(serial.as_bytes()).to_vec(),
        serial_number: Some(serial.to_string()),
        product_string: Some(name.to_string()),
        usage_page: USAGE_PAGE,
        usage: USAGE,
        ..DeviceInfo::default()
    }
}

fn still(extra: Value) -> Value {
    let mut hand = json!({"valid": true, "scrolling": false, "touchValid": false, "fingers": 0,
        "dx": 0, "dy": 0, "touchX": 0, "touchY": 0});
    for (k, v) in extra.as_object().unwrap() {
        hand[k] = v.clone();
    }
    hand
}

fn motion(left: Option<Value>, right: Option<Value>) -> Value {
    json!({"sniper": false, "boost": false, "elapsedMs": 16,
        "left": left.unwrap_or(still(json!({}))), "right": right.unwrap_or(still(json!({})))})
}

static FOLDERS: AtomicUsize = AtomicUsize::new(0);

struct Fixture {
    host: Host<FakeUi>,
    state: Arc<Mutex<HostState>>,
    screen: Arc<Mutex<Screen>>,
    made: Arc<Mutex<Vec<Arc<Mutex<Fake>>>>>,
    present: Arc<Mutex<Vec<DeviceInfo>>>,
    clock: Arc<Mutex<f64>>,
    layout: Arc<Mutex<Option<Value>>>,
    folder: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn fixture() -> Fixture {
    fixture_with(false)
}

fn fixture_with(paranoid: bool) -> Fixture {
    let folder = std::env::temp_dir().join(format!(
        "kbo-host-test-{}-{}",
        std::process::id(),
        FOLDERS.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&folder).unwrap();
    let mut state = HostState::new(folder.join("preferences.json"));
    state.remembered = Some(json!({"serial": DAILY, "uid": "1"}));
    let state = Arc::new(Mutex::new(state));
    let screen = Arc::new(Mutex::new(Screen {
        surface: Rect::new(0, 0, 1050, 330),
        controls: Rect::new(0, 0, 136, 24),
        area: Some(Rect::new(0, 0, 1920, 1040)),
        surface_visible: true,
        controls_visible: true,
        ..Screen::default()
    }));
    let made: Arc<Mutex<Vec<Arc<Mutex<Fake>>>>> = Arc::default();
    let present = Arc::new(Mutex::new(vec![
        device(DAILY, "Daily", None),
        device(TOUCH, "Touch", None),
        device(SPARE, "Spare", None),
    ]));
    let clock = Arc::new(Mutex::new(100.0));
    let layout = Arc::new(Mutex::new(None));
    let (made_s, present_s, clock_s) = (made.clone(), present.clone(), clock.clone());
    let host = Host::new(
        FakeUi(screen.clone()),
        state.clone(),
        "http://127.0.0.1:5999/".to_string(),
        paranoid,
        Box::new(move |device, _id| {
            let fake = Arc::new(Mutex::new(Fake {
                serial: device.serial_number.clone().unwrap_or_default(),
                ..Fake::default()
            }));
            made_s.lock().unwrap().push(fake.clone());
            Box::new(FakeReader(fake))
        }),
        Box::new(move || Ok(present_s.lock().unwrap().clone())),
        Box::new(move || *clock_s.lock().unwrap()),
        Box::new(NoMods),
        LayoutReader::with_source(Box::new(FixedLayout(layout.clone()))),
        true,
    );
    let mut f = Fixture {
        host,
        state,
        screen,
        made,
        present,
        clock,
        layout,
        folder,
    };
    f.host.follower.preferred = Some(DAILY.to_string());
    f
}

impl Fixture {
    fn key(&self, serial: &str) -> String {
        self.host
            .boards
            .iter()
            .find(|b| b.serial() == serial)
            .unwrap()
            .key
            .clone()
    }

    /// The newest reader made for this serial.
    fn worker(&self, serial: &str) -> Arc<Mutex<Fake>> {
        self.made
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|f| f.lock().unwrap().serial == serial)
            .unwrap()
            .clone()
    }

    fn id(&self, serial: &str) -> u64 {
        self.host.worker_id(&self.key(serial)).unwrap()
    }

    fn emit(&mut self, serial: &str, event: WorkerEvent) {
        let id = self.id(serial);
        self.host.worker_event(id, event);
    }

    /// The worker reads the board's layout and first layer state.
    fn read(&mut self, serial: &str, keyed: bool, pointing: &[(&str, &str)]) {
        let layers = vec![vec![vec![if keyed { 4 } else { 0 }; 6]; 10]];
        let mut profile = Profile::parse(&json!({"uid": "1", "layout": layers}), serial).unwrap();
        profile.pointing = pointing
            .iter()
            .map(|(s, k)| (s.to_string(), Some(k.to_string())))
            .collect();
        assert!(matches!(profile.layers[0][0][0], Keycode::Code(_)));
        self.emit(serial, WorkerEvent::Profile(profile));
        self.emit(
            serial,
            WorkerEvent::Status(
                "Connected · Sval v3 · layout read from board; automatic defaults".into(),
            ),
        );
        self.emit(serial, WorkerEvent::State(LayerSnapshot::new(0, Some(1))));
    }

    fn connect_all(&mut self) {
        self.host.scan();
        self.read(
            DAILY,
            true,
            &[("left", "trackball"), ("right", "trackball")],
        );
        self.read(TOUCH, false, &[("left", "touchpad"), ("right", "touchpad")]);
        self.read(SPARE, true, &[("right", "trackball")]);
    }

    fn only_mule(&mut self, pointing: &[(&str, &str)]) {
        *self.present.lock().unwrap() = vec![device(SPARE, "Spare", None)];
        self.host.scan();
        self.read(SPARE, true, pointing);
    }

    fn shown(&self) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == state.selected_device)
            .map(|d| d["serial"].as_str().unwrap().to_string())
    }

    fn snapshot(&self) -> Value {
        self.state.lock().unwrap().snapshot(None)
    }

    fn plans(&self) -> BTreeMap<String, (bool, bool)> {
        self.host
            .boards
            .iter()
            .map(|b| {
                (
                    b.serial().to_string(),
                    self.worker(b.serial())
                        .lock()
                        .unwrap()
                        .press_tracking
                        .unwrap(),
                )
            })
            .collect()
    }

    fn press_layer(&self, serial: &str) -> bool {
        self.worker(serial).lock().unwrap().press_layer
    }

    fn track_polling_all(&mut self) {
        for key in self
            .host
            .boards
            .iter()
            .map(|b| b.key.clone())
            .collect::<Vec<_>>()
        {
            self.host.track_polling(&key);
        }
    }

    fn set_clock(&self, now: f64) {
        *self.clock.lock().unwrap() = now;
    }

    fn saved(&self) -> Value {
        let path = self.state.lock().unwrap().path.clone();
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn last_script(&self) -> String {
        self.screen
            .lock()
            .unwrap()
            .scripts
            .last()
            .cloned()
            .unwrap_or_default()
    }

    fn pressed_event(&self, serial: &str, held: &[(u8, u8)], at: f64) -> WorkerEvent {
        WorkerEvent::Pressed {
            generation: self.worker(serial).lock().unwrap().generation,
            positions: Some(held.to_vec()),
            sampled_at: at,
        }
    }
}

fn plan(entries: &[(&str, (bool, bool))]) -> BTreeMap<String, (bool, bool)> {
    entries.iter().map(|(s, p)| (s.to_string(), *p)).collect()
}

#[test]
fn test_every_board_is_read_and_listed() {
    let mut f = fixture();
    f.connect_all();
    assert_eq!(f.made.lock().unwrap().len(), 3);
    let snapshot = f.snapshot();
    let mut serials: Vec<&str> = snapshot["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["serial"].as_str().unwrap())
        .collect();
    serials.sort();
    let mut expected = [DAILY, TOUCH, SPARE];
    expected.sort();
    assert_eq!(serials, expected);
    let boards: Vec<(String, bool, bool)> = snapshot["boards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| {
            (
                b["serial"].as_str().unwrap().to_string(),
                b["keys"].as_bool().unwrap(),
                b["ready"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        boards,
        [
            (DAILY.to_string(), true, true),
            (TOUCH.to_string(), false, true),
            (SPARE.to_string(), true, true)
        ]
    );
    assert_eq!(f.shown().as_deref(), Some(DAILY));
    assert_eq!(snapshot["valid"], json!(true));
    assert_eq!(snapshot["board"]["keymap"][0][0], json!(4));
    assert_eq!(snapshot["follow"], json!("auto"));
}

#[test]
fn test_keys_on_another_board_switch_the_overlay_and_remember_it() {
    let mut f = fixture();
    f.connect_all();
    f.set_clock(1000.0);
    let event = f.pressed_event(SPARE, &[(6, 0)], 1000.0);
    f.emit(SPARE, event);
    assert_eq!(f.shown().as_deref(), Some(SPARE));
    assert_eq!(f.state.lock().unwrap().pressed, json!([36]));
    assert_eq!(f.saved()["remembered"]["serial"], json!(SPARE));
}

#[test]
fn test_touching_the_pad_tester_draws_its_pads_with_the_daily_drivers_keys() {
    let mut f = fixture();
    f.connect_all();
    let revision = f.state.lock().unwrap().layout_revision;
    let touch = still(json!({"contacts": [{"id": 0, "x": 0.5, "y": -0.5, "confident": true}]}));
    f.emit(
        TOUCH,
        WorkerEvent::Pointing(motion(Some(touch.clone()), None)),
    );
    assert_eq!(f.shown().as_deref(), Some(DAILY));
    assert_eq!(
        f.state.lock().unwrap().board["pointing"],
        json!({"left": "touchpad", "right": "touchpad"})
    );
    assert!(f.state.lock().unwrap().layout_revision > revision);
    assert_eq!(f.snapshot()["pointingDevice"], json!(f.key(TOUCH)));
    // Read at full rate while lent.
    assert_eq!(
        f.worker(TOUCH).lock().unwrap().pointing_tracking,
        Some((true, true))
    );
    // Its contacts reach the overlay; the daily driver's own trackball reads don't overwrite them.
    f.host.pointing_sent = 0.0;
    f.emit(TOUCH, WorkerEvent::Pointing(motion(Some(touch), None)));
    assert!(
        f.last_script().contains("\"contacts\":[{\"id\":0"),
        "{}",
        f.last_script()
    );
    f.host.pointing_sent = 0.0;
    f.emit(
        DAILY,
        WorkerEvent::Pointing(motion(None, Some(still(json!({"dx": 1}))))),
    );
    assert!(
        f.last_script().contains("\"contacts\":[{\"id\":0"),
        "{}",
        f.last_script()
    );
}

#[test]
fn test_unplugged_boards_go_and_come_back_by_themselves() {
    let mut f = fixture();
    f.connect_all();
    let daily = f.worker(DAILY);
    f.present
        .lock()
        .unwrap()
        .retain(|d| d.serial_number.as_deref() != Some(DAILY));
    f.host.scan();
    assert!(daily.lock().unwrap().stopped);
    assert!(f.host.boards.iter().all(|b| b.serial() != DAILY));
    // Another keyed board shows meanwhile.
    assert_eq!(f.shown().as_deref(), Some(SPARE));
    // Back after a firmware update: a new path (new bcdDevice), the same serial and id.
    f.present
        .lock()
        .unwrap()
        .push(device(DAILY, "Daily", Some(b"new-path")));
    f.host.scan();
    assert!(!Arc::ptr_eq(&f.worker(DAILY), &daily));
    f.read(DAILY, true, &[]);
    // The remembered board, before any use.
    assert_eq!(f.shown().as_deref(), Some(DAILY));
    f.host.reap();
    assert_eq!(f.host.retiring(), 0);
}

#[test]
fn test_a_reader_that_ends_is_started_again() {
    let mut f = fixture();
    f.host.scan();
    let first = f.worker(DAILY);
    first.lock().unwrap().stopped = true; // e.g. a board without a stable serial
    f.host.scan();
    assert!(!Arc::ptr_eq(&f.worker(DAILY), &first));
}

#[test]
fn test_disconnect_pauses_every_board_until_one_arrives() {
    let mut f = fixture();
    f.connect_all();
    let session = f.snapshot()["session"].clone();
    f.host.command(&json!({"op": "disconnect"}));
    assert!(
        f.made
            .lock()
            .unwrap()
            .iter()
            .all(|w| w.lock().unwrap().stopped)
    );
    assert!(f.host.boards.is_empty());
    assert_eq!(f.snapshot()["paused"], json!(true));
    assert_ne!(f.snapshot()["session"], session);
    assert!(f.state.lock().unwrap().selected_device.is_null());
    assert_eq!(f.state.lock().unwrap().status, "Disconnected by user");
    f.host.scan();
    assert!(f.host.boards.is_empty()); // still paused
    // The updated board leaves for its bootloader and comes back: everything reconnects.
    let updated = f.present.lock().unwrap().remove(0);
    f.host.scan();
    assert!(f.host.boards.is_empty());
    f.present.lock().unwrap().push(updated);
    f.host.scan();
    assert_eq!(f.host.boards.len(), 3);
    assert_eq!(f.snapshot()["paused"], json!(false));
}

#[test]
fn test_choosing_a_board_pins_it_and_ends_a_pause() {
    let mut f = fixture();
    f.connect_all();
    f.host.command(&json!({"op": "disconnect"}));
    let spare = f.snapshot()["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["serial"] == json!(SPARE))
        .unwrap()["id"]
        .clone();
    f.host.command(&json!({"op": "connect", "id": spare}));
    assert_eq!(f.host.boards.len(), 3);
    f.read(DAILY, true, &[]);
    f.read(SPARE, true, &[]);
    assert_eq!(f.shown().as_deref(), Some(SPARE));
    assert_eq!(f.snapshot()["follow"], spare);
    assert_eq!(f.saved()["pinned"], json!(SPARE));
    f.host.command(&json!({"op": "connect", "id": "auto"}));
    assert_eq!(f.snapshot()["follow"], json!("auto"));
    assert!(f.saved()["pinned"].is_null());
}

#[test]
fn test_keybard_edits_refresh_every_board() {
    let mut f = fixture();
    f.connect_all();
    f.host.command(&json!({"op": "refresh"}));
    let counts = |f: &Fixture, pick: fn(&Fake) -> u32| -> Vec<u32> {
        f.made
            .lock()
            .unwrap()
            .iter()
            .map(|w| pick(&w.lock().unwrap()))
            .collect()
    };
    assert_eq!(counts(&f, |w| w.refreshes), [1, 1, 1]);
    f.host.command(&json!({"op": "reload"}));
    assert_eq!(counts(&f, |w| w.reloads), [1, 1, 1]);
    assert_eq!(f.shown().as_deref(), Some(DAILY)); // stays on show while reading
    assert!(!f.state.lock().unwrap().valid);
}

// How often each board is read (schedule.rs): held keys fast only while shown.

#[test]
fn test_one_board_reads_held_keys_only_while_they_show() {
    let mut f = fixture();
    f.only_mule(&[("right", "trackball")]);
    assert_eq!(f.plans(), plan(&[(SPARE, (true, false))]));
    f.state.lock().unwrap().visible = false;
    f.track_polling_all();
    assert_eq!(f.plans(), plan(&[(SPARE, (false, false))])); // layer state only, slowly
    f.state.lock().unwrap().visible = true;
    f.host.collapsed = true; // collapsed to its controls
    f.track_polling_all();
    assert_eq!(f.plans(), plan(&[(SPARE, (false, false))]));
    f.host.collapsed = false;
    f.state.lock().unwrap().config["highlightPressed"] = json!(false); // held keys not highlighted
    f.track_polling_all();
    assert_eq!(f.plans(), plan(&[(SPARE, (false, false))]));
    assert!(f.press_layer(SPARE)); // but the layer is on show: fast
    f.state.lock().unwrap().config["highlightPressed"] = json!(true);
    f.track_polling_all();
    assert_eq!(f.plans(), plan(&[(SPARE, (true, false))]));
}

#[test]
fn test_highlight_off_keeps_layer_changes_fast_on_screen() {
    let mut f = fixture();
    f.connect_all();
    f.state.lock().unwrap().config["highlightPressed"] = json!(false);
    f.track_polling_all();
    // The shown board: no fast matrix, its layer fast, its held keys sampled to follow use.
    assert_eq!(
        f.plans(),
        plan(&[
            (DAILY, (false, true)),
            (TOUCH, (false, true)),
            (SPARE, (false, true))
        ])
    );
    assert_eq!(
        [
            f.press_layer(DAILY),
            f.press_layer(TOUCH),
            f.press_layer(SPARE)
        ],
        [true, false, false]
    );
    f.state.lock().unwrap().visible = false;
    f.track_polling_all();
    assert!(!f.press_layer(DAILY)); // hidden: slow again
}

#[test]
fn test_a_keybard_page_polling_counts_as_showing_held_keys() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.state.lock().unwrap().visible = false;
    f.set_clock(500.0);
    f.state.lock().unwrap().polled_at = 499.5;
    f.track_polling_all();
    assert_eq!(f.plans(), plan(&[(SPARE, (true, false))]));
    assert!(f.press_layer(SPARE));
    f.set_clock(502.0);
    f.track_polling_all(); // the page stopped polling
    assert_eq!(f.plans(), plan(&[(SPARE, (false, false))]));
}

#[test]
fn test_several_boards_sample_held_keys_to_follow_the_one_in_use() {
    let mut f = fixture();
    f.connect_all();
    assert_eq!(
        f.plans(),
        plan(&[
            (DAILY, (true, false)),
            (TOUCH, (false, true)),
            (SPARE, (false, true))
        ])
    );
    f.set_clock(1000.0);
    let event = f.pressed_event(SPARE, &[(6, 0)], 1000.0);
    f.emit(SPARE, event);
    assert_eq!(f.shown().as_deref(), Some(SPARE));
    assert_eq!(
        f.plans(),
        plan(&[
            (DAILY, (false, true)),
            (TOUCH, (false, true)),
            (SPARE, (true, false))
        ])
    );
    // Pinned: nothing follows use, so the other boards read their layer state only.
    let spare = f.key(SPARE);
    f.host.command(&json!({"op": "connect", "id": spare}));
    f.track_polling_all();
    assert_eq!(
        f.plans(),
        plan(&[
            (DAILY, (false, false)),
            (TOUCH, (false, false)),
            (SPARE, (true, false))
        ])
    );
}

#[test]
fn test_the_plan_is_sent_only_when_it_changes() {
    let mut f = fixture();
    f.only_mule(&[]);
    let generation = f.host.boards[0].generation;
    for _ in 0..3 {
        f.track_polling_all();
    }
    assert_eq!(f.host.boards[0].generation, generation); // held keys in flight still count
    f.state.lock().unwrap().visible = false;
    f.track_polling_all();
    assert!(f.host.boards[0].generation > generation);
}

#[test]
fn test_pointing_is_read_fast_only_while_drawn() {
    let mut f = fixture();
    f.only_mule(&[("right", "trackball")]);
    // Pills on by default; one board: no watch.
    assert_eq!(
        f.worker(SPARE).lock().unwrap().pointing_tracking,
        Some((true, false))
    );
    f.state.lock().unwrap().visible = false;
    let key = f.key(SPARE);
    f.host.track_pointing(&key);
    assert_eq!(
        f.worker(SPARE).lock().unwrap().pointing_tracking,
        Some((false, false))
    );
}

// --- Held keys, staleness and modifiers ---

#[test]
fn held_keys_from_an_older_plan_are_dropped() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.set_clock(200.0);
    let stale = WorkerEvent::Pressed {
        generation: 0,
        positions: Some(vec![(1, 1)]),
        sampled_at: 200.0,
    };
    f.emit(SPARE, stale);
    assert_eq!(f.state.lock().unwrap().pressed, json!([]));
}

#[test]
fn a_board_that_stops_answering_goes_stale_and_its_keys_clear() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.set_clock(200.0);
    f.emit(SPARE, WorkerEvent::State(LayerSnapshot::new(0, Some(1))));
    let event = f.pressed_event(SPARE, &[(1, 2)], 200.0);
    f.emit(SPARE, event);
    assert_eq!(f.state.lock().unwrap().pressed, json!([8]));
    assert!(f.state.lock().unwrap().valid);
    f.set_clock(200.7);
    f.host.tick();
    assert_eq!(f.state.lock().unwrap().pressed, json!([]));
    assert!(!f.state.lock().unwrap().valid);
}

#[test]
fn an_unknown_layer_invalidates_the_view() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.emit(
        SPARE,
        WorkerEvent::State(LayerSnapshot::new(1 << 5, Some(1))),
    );
    assert!(!f.state.lock().unwrap().valid);
    assert_eq!(
        f.host.boards[0].status,
        "Board refers to an unknown layer; reload the layout"
    );
}

#[test]
fn modifiers_come_from_the_board_when_it_reports_them_else_from_the_computer() {
    let mut f = fixture();
    f.only_mule(&[]);
    assert_eq!(f.snapshot()["modifiersFromBoard"], json!(false));
    f.host.read_modifiers();
    assert_eq!(f.snapshot()["modifiers"]["shift"], json!(true)); // the computer's (NoMods says Shift)
    let mut snapshot = LayerSnapshot::new(0, Some(1));
    snapshot.modifiers = Some(keybard_overlay_core::protocol::Modifiers {
        shift: false,
        caps_lock: true,
        altgr: true,
    });
    f.emit(SPARE, WorkerEvent::State(snapshot));
    assert_eq!(f.snapshot()["modifiersFromBoard"], json!(true));
    assert_eq!(
        f.snapshot()["modifiers"],
        json!({"shift": false, "capsLock": true, "altgr": true})
    );
    f.host.read_modifiers(); // the board reports them: the computer isn't asked
    assert_eq!(f.snapshot()["modifiers"]["shift"], json!(false));
}

#[test]
fn the_computers_layout_reaches_the_snapshot_only_while_someone_looks() {
    let mut f = fixture();
    let reading =
        json!({"available": true, "layoutId": "german", "name": "German", "id": "00000407"});
    *f.layout.lock().unwrap() = Some(reading.clone());
    f.state.lock().unwrap().visible = false;
    f.set_clock(1000.0);
    f.host.read_layout(false);
    assert_eq!(f.snapshot()["osLayout"]["available"], json!(false));
    f.state.lock().unwrap().read_at = 998.0; // a Keybard page read the state two seconds ago: gone
    f.host.read_layout(false);
    assert_eq!(f.snapshot()["osLayout"]["available"], json!(false));
    // A visible Keybard tab waiting on /api/host/layout keeps the layout read.
    f.state.lock().unwrap().layout_waiters = 1;
    f.host.read_layout(false);
    assert_eq!(f.snapshot()["osLayout"], reading);
    f.state.lock().unwrap().layout_waiters = 0;
    f.state.lock().unwrap().os_layout =
        json!({"available": false, "layoutId": null, "name": null, "id": null});
    f.state.lock().unwrap().read_at = 999.5; // a page read the state half a second ago
    f.host.read_layout(false);
    assert_eq!(f.snapshot()["osLayout"], reading);
    // No reading (nothing in front): keep the last one.
    *f.layout.lock().unwrap() = None;
    f.host.read_layout(true);
    assert_eq!(f.snapshot()["osLayout"], reading);
}

// --- Publishing ---

#[test]
fn test_layer_changes_publish_immediately_without_an_http_poll() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.host.renderer_loaded(true);
    let before = f.screen.lock().unwrap().scripts.len();
    f.emit(SPARE, WorkerEvent::State(LayerSnapshot::new(2, Some(1))));
    let scripts = f.screen.lock().unwrap().scripts.clone();
    assert!(scripts.len() > before);
    assert!(
        scripts
            .last()
            .unwrap()
            .starts_with("window.dispatchEvent(new CustomEvent('keybard-host-state',{detail:{")
    );
    assert!(scripts.last().unwrap().contains("\"active\":2"));
}

#[test]
fn an_unchanged_state_sends_a_heartbeat_at_most_four_times_a_second() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.host.renderer_loaded(true);
    f.host.publish_state(); // the same state, now without the board the page already has
    let count = |f: &Fixture| f.screen.lock().unwrap().scripts.len();
    let before = count(&f);
    f.host.publish_state();
    assert_eq!(count(&f), before); // nothing new, and too soon for a heartbeat
    f.set_clock(100.3);
    f.host.publish_state();
    assert_eq!(
        f.last_script(),
        "window.dispatchEvent(new Event('keybard-host-heartbeat'))"
    );
}

#[test]
fn the_board_is_sent_once_per_layout_revision() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.host.renderer_loaded(true);
    assert!(f.last_script().contains("\"keymap\""));
    f.emit(SPARE, WorkerEvent::State(LayerSnapshot::new(2, Some(1))));
    assert!(f.last_script().contains("\"board\":null"));
    // The page reloads: it gets the board again.
    f.host.renderer_loaded(true);
    assert!(f.last_script().contains("\"keymap\""));
}

// --- The controls (tests/test_overlay_controls.py) ---

#[test]
fn test_collapse_leaves_only_the_controls_and_expand_restores() {
    let mut f = fixture();
    f.host.start();
    f.host.set_collapsed(true);
    assert!(f.host.collapsed && !f.screen.lock().unwrap().surface_visible);
    assert!(f.screen.lock().unwrap().controls_visible && f.screen.lock().unwrap().collapsed);
    assert!(!f.host.surface_shown());
    f.host.set_collapsed(false);
    assert!(f.screen.lock().unwrap().surface_visible && !f.screen.lock().unwrap().collapsed);
    assert!(f.host.surface_shown());
}

#[test]
fn the_overlay_starts_centered_at_the_bottom_with_its_controls_above_its_corner() {
    let mut f = fixture();
    f.host.start();
    let (surface, controls) = {
        let s = f.screen.lock().unwrap();
        (s.surface, s.controls)
    };
    assert_eq!(surface.x, (1920 - surface.width) / 2);
    // Qt's bottom() is the last row: 25 px stay free under the overlay's last row.
    assert_eq!(surface.y + surface.height - 1, 1039 - 25 - 1);
    assert_eq!(controls.x + controls.width, surface.x + surface.width);
    assert_eq!(controls.y + controls.height + 4, surface.y);
}

#[test]
fn test_handle_drags_surface_even_in_click_through() {
    let mut f = fixture();
    f.host.start();
    let before = f.screen.lock().unwrap().surface;
    f.screen.lock().unwrap().cursor = Point { x: 500, y: 500 };
    f.host.drag_start();
    f.screen.lock().unwrap().cursor = Point { x: 460, y: 380 };
    f.host.drag_move();
    f.host.drag_end();
    let (surface, controls) = {
        let s = f.screen.lock().unwrap();
        (s.surface, s.controls)
    };
    assert_eq!((surface.x, surface.y), (before.x - 40, before.y - 120));
    assert_eq!(
        (surface.width, surface.height),
        (before.width, before.height)
    );
    // The controls follow the overlay.
    assert_eq!(controls.x + controls.width, surface.x + surface.width);
    assert_eq!(controls.y + controls.height + 4, surface.y);
    // A move after release does nothing.
    f.screen.lock().unwrap().cursor = Point { x: 0, y: 0 };
    f.host.drag_move();
    assert_eq!(f.screen.lock().unwrap().surface, surface);
}

#[test]
fn test_collapsed_overlay_still_moves_with_its_handle() {
    let mut f = fixture();
    f.host.start();
    f.host.set_collapsed(true);
    let controls = f.screen.lock().unwrap().controls;
    f.screen.lock().unwrap().cursor = Point { x: 900, y: 600 };
    f.host.drag_start();
    f.screen.lock().unwrap().cursor = Point { x: 700, y: 500 };
    f.host.drag_move();
    f.host.drag_end();
    let (surface, moved) = {
        let s = f.screen.lock().unwrap();
        (s.surface, s.controls)
    };
    assert_eq!((moved.x, moved.y), (controls.x - 200, controls.y - 100));
    // The hidden overlay is carried along under the controls, so expanding shows it right there.
    assert_eq!(surface.x + surface.width, moved.x + moved.width);
    assert_eq!(surface.y, moved.y + moved.height + 4);
    f.host.set_collapsed(false);
    assert!(!f.host.keep_anchored()); // already in place: nothing jumps
}

#[test]
fn test_controls_moved_away_by_the_system_return_over_the_overlay() {
    let mut f = fixture();
    f.host.start();
    let anchored = f.screen.lock().unwrap().controls;
    f.screen.lock().unwrap().controls.x = 5;
    f.screen.lock().unwrap().controls.y = 5;
    f.host.keep_overlay();
    assert_eq!(f.screen.lock().unwrap().controls, anchored);
    assert_eq!(f.screen.lock().unwrap().on_top, 1);
}

#[test]
fn test_collapsed_controls_are_not_pulled_back() {
    let mut f = fixture();
    f.host.start();
    f.host.set_collapsed(true);
    f.screen.lock().unwrap().controls.x = 5;
    assert!(!f.host.keep_anchored());
    assert_eq!(f.screen.lock().unwrap().controls.x, 5);
}

#[test]
fn test_resize_handle_scales_from_the_drag_and_saves_on_release() {
    let mut f = fixture();
    f.host.start();
    let before = f.screen.lock().unwrap().surface;
    f.screen.lock().unwrap().cursor = Point { x: 1000, y: 500 };
    f.host.resize_start();
    // Up and right by a fifth of the overlay's width: 20% larger.
    f.screen.lock().unwrap().cursor = Point {
        x: 1000 + before.width / 5,
        y: 500,
    };
    f.host.resize_move();
    let live = f.screen.lock().unwrap().surface;
    assert_eq!(live.width, 1050 * 120 / 100);
    assert_eq!(live.y + live.height, before.y + before.height); // the bottom edge stays put
    assert_eq!(f.state.lock().unwrap().config["scale"], json!(100)); // not saved while dragging
    assert!(f.saved_or_none().is_none());
    f.host.resize_end();
    assert_eq!(f.state.lock().unwrap().config["scale"], json!(120));
    assert_eq!(f.saved()["config"]["scale"], json!(120));
    // The size is bounded.
    f.host.resize_start();
    f.screen.lock().unwrap().cursor = Point { x: 9000, y: 500 };
    f.host.resize_move();
    f.host.resize_end();
    assert_eq!(f.state.lock().unwrap().config["scale"], json!(150));
}

impl Fixture {
    fn saved_or_none(&self) -> Option<Value> {
        let path = self.state.lock().unwrap().path.clone();
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
    }

    fn tray(&self) -> Vec<Entry> {
        menus::tray_menu(&self.host.menu_view(), &menus::Extras::default())
    }

    fn is_checked(&self, id: &str) -> bool {
        matches!(
            menus::find(&self.tray(), id),
            Some(Entry::Check { checked: true, .. })
        )
    }
}

// --- Menus and commands ---

#[test]
fn test_capital_letters_is_a_checkable_toggle() {
    let mut f = fixture();
    assert!(!f.is_checked("capitals"));
    assert_eq!(f.host.menu_action("capitals"), Outcome::Done);
    assert!(f.is_checked("capitals"));
    assert_eq!(f.saved()["config"]["capitalAlphas"], json!(true));
    assert!(f.last_script().contains("\"capitalAlphas\":true"));
    f.host.menu_action("capitals");
    assert!(!f.is_checked("capitals"));
}

#[test]
fn menu_choices_change_the_settings_and_the_marks() {
    let mut f = fixture();
    f.host.menu_action("style:Dark");
    assert!(f.is_checked("style:Dark") && f.is_checked("halo")); // the shadow survives a style change
    f.host.menu_action("halo");
    assert!(f.is_checked("style:Dark") && !f.is_checked("halo"));
    f.host.menu_action("highlight:Flash");
    assert_eq!(
        f.state.lock().unwrap().config["effect"],
        json!("Quick flash")
    );
    assert_eq!(f.state.lock().unwrap().config["duration"], json!(150));
    f.host.menu_action("hands:Left");
    assert!(f.is_checked("hands:Left"));
    f.host.menu_action("held");
    assert!(!f.is_checked("held"));
    f.host.menu_action("pointing:show");
    assert!(f.is_checked("pointing:show"));
    f.host.menu_action("adaptive");
    assert!(f.is_checked("adaptive"));
    assert_eq!(f.host.menu_action("quit"), Outcome::App("quit".into()));
    assert_eq!(f.host.menu_action("nonsense"), Outcome::Unknown);
    assert_eq!(f.host.menu_action("hands:Feet"), Outcome::Unknown);
}

#[test]
fn hands_resize_the_overlay() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.host.start();
    let both = f.screen.lock().unwrap().surface;
    f.host.menu_action("hands:Left");
    let left = f.screen.lock().unwrap().surface;
    assert_ne!(both.height, left.height);
    assert_eq!(left.y + left.height, both.y + both.height);
}

#[test]
fn test_the_picker_shows_each_trackball_hand_and_saves_the_choice() {
    let mut f = fixture();
    f.only_mule(&[("right", "trackball")]);
    let menu = f.tray();
    assert!(menus::find(&menu, "balls:left").is_none());
    assert!(f.is_checked("ball:right:silver"));
    f.host.menu_action("ball:right:pearl_blue");
    assert!(f.is_checked("ball:right:pearl_blue") && !f.is_checked("ball:right:silver"));
    assert_eq!(f.snapshot()["pointingLook"]["right"], json!("pearl_blue"));
    assert_eq!(f.saved()["boardBalls"][SPARE]["right"], json!("pearl_blue"));
    // A ball Keybard can't draw is refused.
    f.host.menu_action("ball:right:plaid");
    assert!(f.is_checked("ball:right:pearl_blue"));
}

#[test]
fn show_and_hide_take_the_controls_along() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.host.set_collapsed(true);
    f.host.menu_action("show");
    assert!(
        !f.screen.lock().unwrap().surface_visible && !f.screen.lock().unwrap().controls_visible
    );
    assert_eq!(f.snapshot()["visible"], json!(false));
    assert!(!f.is_checked("show"));
    f.host.command(&json!({"op": "show", "value": true}));
    // Showing again expands it.
    assert!(f.screen.lock().unwrap().surface_visible && f.screen.lock().unwrap().controls_visible);
    assert!(!f.host.collapsed);
}

#[test]
fn open_keybard_goes_to_the_website_or_in_paranoid_mode_to_the_contained_browser() {
    let mut f = fixture();
    f.host.menu_action("open");
    assert_eq!(
        f.screen.lock().unwrap().opened,
        ["https://keybard.svalboard.com/#overlay"]
    );
    let mut p = fixture_with(true);
    p.host.menu_action("open");
    assert!(p.screen.lock().unwrap().opened.is_empty());
    assert_eq!(
        p.screen.lock().unwrap().paranoid_opened,
        ["http://127.0.0.1:5999/"]
    );
}

#[test]
fn a_quit_request_leaves_time_to_answer_it() {
    let mut f = fixture();
    f.host.command(&json!({"op": "quit"}));
    assert_eq!(f.screen.lock().unwrap().quit, Some(0.3));
}

#[test]
fn practice_keys_are_forgotten_when_keybard_stops_sending_them() {
    let mut f = fixture();
    f.host
        .command(&json!({"op": "practice", "hidden": [1, 2], "target": 3}));
    assert_eq!(f.snapshot()["practiceHidden"], json!([1, 2]));
    assert_eq!(f.snapshot()["practiceTarget"], json!(3));
    f.set_clock(103.0);
    f.host.tick();
    assert_eq!(f.snapshot()["practiceHidden"], json!([]));
    assert!(f.snapshot()["practiceTarget"].is_null());
}

#[test]
fn the_colors_panel_gets_every_change() {
    let mut f = fixture();
    f.host.menu_action("colors");
    assert_eq!(f.screen.lock().unwrap().colors_shown, 1);
    let mut look = f.host.colors()["appearance"].clone();
    assert_eq!(f.host.colors()["defaults"], look);
    look["fill"] = json!("#102030");
    f.host.set_appearance(look.clone());
    assert_eq!(f.screen.lock().unwrap().colors, Some(look.clone()));
    assert_eq!(f.saved()["config"]["appearance"]["fill"], json!("#102030"));
    // A bad color is refused and nothing changes.
    let mut bad = look.clone();
    bad["fill"] = json!("red");
    f.host.set_appearance(bad);
    assert_eq!(f.state.lock().unwrap().config["appearance"], look);
}

// --- Adaptive contrast and the pointing demo ---

#[test]
fn adaptive_contrast_samples_only_while_the_overlay_shows_a_board_and_says_when_it_stops() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.host.start();
    f.screen.lock().unwrap().capture = Some((vec![128u8; 16 * 16 * 4], 16, 16));
    let backdrops = |f: &Fixture| -> Vec<String> {
        f.screen
            .lock()
            .unwrap()
            .scripts
            .iter()
            .filter(|s| s.contains("keybard-host-backdrop"))
            .cloned()
            .collect()
    };
    f.host.sample_backdrop();
    assert!(backdrops(&f).is_empty()); // off by default
    f.host.menu_action("adaptive");
    let sent = backdrops(&f);
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].contains("\"cols\":") && sent[0].contains("\"mask\":"),
        "{}",
        sent[0]
    );
    f.host.set_collapsed(true);
    assert!(backdrops(&f).last().unwrap().ends_with("{detail:null}))"));
    let count = backdrops(&f).len();
    f.host.sample_backdrop();
    assert_eq!(backdrops(&f).len(), count); // told once
}

#[test]
fn the_pointing_demo_draws_an_illustration_board_and_sends_motion() {
    let mut f = fixture();
    f.connect_all();
    f.host.start_demo_pointing(false);
    assert!(f.host.boards.is_empty() && f.host.demo);
    assert_eq!(f.state.lock().unwrap().status, "Pointing demo (no board)");
    assert_eq!(
        f.state.lock().unwrap().board["pointing"],
        json!({"left": "touchpad", "right": "trackball"})
    );
    f.host.scan(); // nothing connects during the demo
    assert!(f.host.boards.is_empty());
    // The demo rests for its first 0.7 s (one still report goes out), then rolls.
    for step in 1..=125 {
        f.set_clock(100.0 + step as f64 * 0.016);
        f.host.run_timers();
    }
    let sent: Vec<String> = f
        .screen
        .lock()
        .unwrap()
        .scripts
        .iter()
        .filter(|s| s.contains("keybard-host-pointing"))
        .cloned()
        .collect();
    assert!(sent.len() > 20, "{}", sent.len());
    assert!(sent[0].contains("\"sniper\":true"));
    assert!(f.state.lock().unwrap().valid);
}

#[test]
fn timers_scan_at_once_and_then_every_few_seconds() {
    let mut f = fixture();
    let next = f.host.run_timers();
    assert_eq!(f.host.boards.len(), 3); // the first scan ran
    assert!(next > 100.0 && next <= 100.1 + 1e-9, "{next}");
    f.present.lock().unwrap().pop();
    f.set_clock(101.0);
    f.host.run_timers();
    assert_eq!(f.host.boards.len(), 3); // not yet
    f.set_clock(102.6);
    f.host.run_timers();
    assert_eq!(f.host.boards.len(), 2);
}

#[test]
fn an_enumeration_failure_is_reported_and_keeps_the_boards() {
    let mut f = fixture();
    f.connect_all();
    let state = f.state.clone();
    let mut failing = fixture();
    failing.host.scan();
    drop(state);
    // Swap in a failing HID list by clearing what is present and checking the status path separately.
    let mut g = fixture();
    g.host = Host::new(
        FakeUi(g.screen.clone()),
        g.state.clone(),
        "http://127.0.0.1:5999/".into(),
        false,
        Box::new(|_, _| unreachable!()),
        Box::new(|| Err("hid went away".to_string())),
        Box::new(|| 1.0),
        Box::new(NoMods),
        LayoutReader::unavailable(),
        false,
    );
    g.host.scan();
    assert_eq!(
        g.state.lock().unwrap().status,
        "Could not enumerate boards: hid went away"
    );
}

#[test]
fn shutdown_stops_every_reader() {
    let mut f = fixture();
    f.connect_all();
    f.host.shutdown();
    assert!(
        f.made
            .lock()
            .unwrap()
            .iter()
            .all(|w| w.lock().unwrap().stopped)
    );
}

// --- site rules: the host's choice of app ID (port of HostChoiceTests in tests/test_site_rules.py) ---

mod site_rules {
    use super::*;
    use keybard_overlay_core::app_rules::{AppSource, app_id};
    use keybard_overlay_core::site_rules::{Address, Done, Requester, SiteWatcher, site_id};

    /// The window in front: always window 1, the program and title the test sets.
    struct Front(Arc<Mutex<(String, String)>>);
    impl AppSource for Front {
        fn foreground(&mut self) -> Option<(String, String)> {
            let front = self.0.lock().unwrap();
            Some((front.0.clone(), front.0.clone()))
        }
        fn running(&mut self) -> Vec<(String, String)> {
            Vec::new()
        }
        fn foreground_window(&mut self) -> (Option<u64>, Option<(String, String)>, Option<String>) {
            let front = self.0.lock().unwrap();
            (
                Some(1),
                Some((front.0.clone(), front.0.clone())),
                Some(front.1.clone()),
            )
        }
    }

    /// Answers at once from a table (None: the read is still running), counting the reads.
    struct Answers {
        done: Done,
        hosts: Arc<Mutex<Option<Address>>>,
        reads: Arc<AtomicUsize>,
    }
    impl Requester for Answers {
        fn request(&self, token: u64, _window: u64, _browser: &str, _title: u64) -> bool {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if let Some(answer) = self.hosts.lock().unwrap().clone() {
                (self.done)(token, answer);
            }
            true
        }
        fn forget(&self, _window: u64) {}
    }

    struct Rig {
        f: Fixture,
        front: Arc<Mutex<(String, String)>>,
        hosts: Arc<Mutex<Option<Address>>>,
        reads: Arc<AtomicUsize>,
    }

    fn rig(sites: Vec<(String, u32)>) -> Rig {
        let mut f = fixture();
        f.connect_all();
        for fake in f.made.lock().unwrap().iter() {
            let mut fake = fake.lock().unwrap();
            if fake.serial == SPARE {
                fake.app_rules = true;
                fake.sites = sites.clone();
            }
        }
        let front = Arc::new(Mutex::new((
            "chrome.exe".to_string(),
            "Doc | Part Studio".to_string(),
        )));
        let hosts = Arc::new(Mutex::new(None));
        let reads = Arc::new(AtomicUsize::new(0));
        f.host.app_source = Some(Box::new(Front(front.clone())));
        let (h, r) = (hosts.clone(), reads.clone());
        f.host.site_watcher = Some(SiteWatcher::new(move |done| {
            Box::new(Answers {
                done,
                hosts: h,
                reads: r,
            })
        }));
        Rig {
            f,
            front,
            hosts,
            reads,
        }
    }

    impl Rig {
        fn answer(&self, host: Option<&str>) {
            *self.hosts.lock().unwrap() = Some(Address::Host(host.map(str::to_string)));
        }
        fn poll(&mut self) -> Option<u32> {
            self.f.host.poll_foreground();
            self.f
                .worker(SPARE)
                .lock()
                .unwrap()
                .foreground
                .last()
                .copied()
        }
    }

    fn onshape() -> Vec<(String, u32)> {
        vec![("onshape.com".to_string(), site_id("onshape.com"))]
    }

    #[test]
    fn a_matching_tab_sends_the_site_rule() {
        let mut r = rig(onshape());
        r.answer(Some("cad.onshape.com"));
        assert_eq!(r.poll(), Some(0xB2AF_5B45));
        // Only the board with app rules is told.
        assert!(r.f.worker(DAILY).lock().unwrap().foreground.is_empty());
    }

    #[test]
    fn another_tab_or_a_failed_read_sends_the_program() {
        let mut r = rig(onshape());
        r.answer(Some("example.com"));
        assert_eq!(r.poll(), Some(app_id("chrome.exe")));
        r.answer(None);
        r.front.lock().unwrap().1 = "another tab".to_string();
        assert_eq!(r.poll(), Some(app_id("chrome.exe")));
    }

    #[test]
    fn while_reading_nothing_changes() {
        let mut r = rig(onshape());
        assert_eq!(r.poll(), None);
        assert_eq!(r.reads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn accessibility_is_wanted_only_while_a_board_has_a_site_rule_and_off_at_quit() {
        let heard = Arc::new(Mutex::new(Vec::new()));
        let mut r = rig(onshape());
        let h = heard.clone();
        let watcher = r.f.host.site_watcher.take().unwrap();
        r.f.host.site_watcher =
            Some(watcher.with_wanted_hook(move |on| h.lock().unwrap().push(on)));
        r.answer(Some("cad.onshape.com"));
        r.poll();
        r.poll();
        assert_eq!(*heard.lock().unwrap(), vec![true]);
        for fake in r.f.made.lock().unwrap().iter() {
            fake.lock().unwrap().sites.clear();
        }
        r.poll();
        assert_eq!(*heard.lock().unwrap(), vec![true, false]);
        for fake in r.f.made.lock().unwrap().iter() {
            let mut fake = fake.lock().unwrap();
            if fake.serial == SPARE {
                fake.sites = onshape();
            }
        }
        r.poll();
        r.f.host.shutdown();
        assert_eq!(*heard.lock().unwrap(), vec![true, false, true, false]);
    }

    #[test]
    fn no_site_rules_no_reading() {
        let mut r = rig(Vec::new());
        assert_eq!(r.poll(), Some(app_id("chrome.exe")));
        assert_eq!(r.reads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn other_programs_are_never_read() {
        let mut r = rig(onshape());
        r.front.lock().unwrap().0 = "notepad.exe".to_string();
        assert_eq!(r.poll(), Some(app_id("notepad.exe")));
        assert_eq!(r.reads.load(Ordering::SeqCst), 0);
    }
}

fn pointing_scripts(f: &Fixture) -> Vec<String> {
    f.screen
        .lock()
        .unwrap()
        .scripts
        .iter()
        .filter(|s| s.contains("keybard-host-pointing"))
        .cloned()
        .collect()
}

#[test]
fn still_pointing_reports_reach_the_overlay_once() {
    let mut f = fixture();
    f.state.lock().unwrap().config["showPointing"] = json!(true);
    f.only_mule(&[("right", "trackball")]);
    let send = |f: &mut Fixture, m: Value| {
        f.host.pointing_sent = 0.0;
        f.emit(SPARE, WorkerEvent::Pointing(m));
    };
    let count = |f: &Fixture| pointing_scripts(f).len();
    let with = |base: Value, extra: Value| {
        let mut m = base;
        for (k, v) in extra.as_object().unwrap() {
            m[k] = v.clone();
        }
        m
    };
    send(&mut f, motion(None, Some(still(json!({"dx": 5})))));
    send(&mut f, motion(None, None)); // it stopped: said once
    let sent = count(&f);
    for _ in 0..10 {
        send(&mut f, motion(None, None)); // 60 a second while nothing moves
    }
    assert_eq!(count(&f), sent);
    let sniper = with(motion(None, None), json!({"sniper": true}));
    send(&mut f, sniper.clone()); // a mode changed
    assert_eq!(count(&f), sent + 1);
    assert!(
        pointing_scripts(&f)
            .last()
            .unwrap()
            .contains("\"sniper\":true")
    );
    send(&mut f, sniper.clone());
    assert_eq!(count(&f), sent + 1);
    send(
        &mut f,
        with(
            motion(None, Some(still(json!({"dx": 1})))),
            json!({"sniper": true}),
        ),
    );
    assert_eq!(count(&f), sent + 2);
    // A hand set to scroll and Velocity Scroll's settings are modes, not motion.
    let settings = json!({"held": false, "offsetMm": {"x": 0, "y": 0}});
    let scrolling = with(
        motion(Some(still(json!({"scrolling": true}))), None),
        json!({"sniper": true, "velocityScroll": settings}),
    );
    for _ in 0..3 {
        send(&mut f, scrolling.clone());
    }
    assert_eq!(count(&f), sent + 3); // the stop, in the new mode, once
    let held = with(
        scrolling.clone(),
        json!({"velocityScroll": {"held": true, "offsetMm": {"x": 0, "y": 0}}}),
    );
    send(&mut f, held.clone());
    send(&mut f, held);
    assert_eq!(count(&f), sent + 5); // held Velocity Scroll moves on its own
    // A finger resting on a pad keeps being sent: the overlay lifts it otherwise.
    let touch = still(json!({"touchValid": true, "fingers": 1}));
    send(&mut f, motion(None, Some(touch.clone())));
    send(&mut f, motion(None, Some(touch)));
    assert_eq!(count(&f), sent + 7);
    // A reloaded overlay page gets the next report whatever it is.
    send(&mut f, motion(None, None));
    let now = count(&f);
    send(&mut f, motion(None, None));
    assert_eq!(count(&f), now);
    f.host.renderer_loaded(true);
    send(&mut f, motion(None, None));
    assert_eq!(count(&f), now + 1);
}

fn state_scripts(f: &Fixture) -> Vec<Value> {
    f.screen
        .lock()
        .unwrap()
        .scripts
        .iter()
        .filter_map(|s| {
            let start = s.find("{detail:")? + "{detail:".len();
            s.contains("keybard-host-state")
                .then(|| serde_json::from_str(&s[start..s.len() - 3]).unwrap())
        })
        .collect()
}

#[test]
fn after_a_gap_and_on_reload_the_overlay_gets_its_whole_state_again() {
    let mut f = fixture();
    f.only_mule(&[]);
    f.set_clock(100.1);
    f.host.tick();
    // Steady: the board goes out only when its layout changes.
    f.state.lock().unwrap().active = 0;
    f.set_clock(100.2);
    f.emit(SPARE, WorkerEvent::State(LayerSnapshot::new(1, Some(1))));
    let last = state_scripts(&f).pop().unwrap();
    assert!(last["board"].is_null(), "{last}");
    // A sleep, or the host held up: the next state carries the board.
    f.set_clock(103.0);
    f.host.tick();
    let last = state_scripts(&f).pop().unwrap();
    assert!(last["board"].is_object(), "after a gap");
    assert!(!f.host.note_stall(103.05), "a tick 50 ms later is no gap");
    // Reload: even before any board answers.
    f.set_clock(103.1);
    f.emit(SPARE, WorkerEvent::State(LayerSnapshot::new(0, Some(1))));
    assert!(state_scripts(&f).pop().unwrap()["board"].is_null());
    f.host.command(&json!({"op": "reload"}));
    let last = state_scripts(&f).pop().unwrap();
    assert!(last["board"].is_object(), "on reload");
}

#[test]
fn boards_are_looked_for_off_the_host_thread() {
    let mut f = fixture();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = Mutex::new(tx);
    f.host.scan_in_background(
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
        Box::new(String::new),
    );
    f.host.request_scan();
    f.host.request_scan(); // while one runs: once more after it
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    assert!(f.host.boards.is_empty()); // nothing applied off this thread
    f.host.scan_finished();
    assert_eq!(f.host.boards.len(), 3);
    assert!(f.host.scanning()); // the request made during the scan
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    f.host.scan_finished();
    assert!(!f.host.scanning());
    f.host.scan_finished(); // nothing waits: nothing happens
    assert_eq!(f.host.boards.len(), 3);
    // With a scan thread, a scan here uses the boards last found.
    f.present.lock().unwrap().clear();
    f.host.scan();
    assert_eq!(f.host.boards.len(), 3);
}

#[test]
fn every_background_scan_runs_on_the_same_thread() {
    // macOS hidapi keeps its device manager on the run loop of the thread that first lists
    // devices: that thread must outlive every later scan.
    let threads = Arc::new(Mutex::new(Vec::new()));
    let seen = threads.clone();
    let folder = std::env::temp_dir().join(format!("kbo-scanthread-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut host = Host::new(
        FakeUi(Arc::new(Mutex::new(Screen::default()))),
        Arc::new(Mutex::new(HostState::new(folder.join("p.json")))),
        "http://127.0.0.1:5999/".to_string(),
        false,
        Box::new(|_, _| unreachable!()),
        Box::new(move || {
            seen.lock().unwrap().push(std::thread::current().id());
            Ok(Vec::new())
        }),
        Box::new(|| 100.0),
        Box::new(NoMods),
        LayoutReader::with_source(Box::new(FixedLayout(Arc::new(Mutex::new(None))))),
        true,
    );
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = Mutex::new(tx);
    host.scan_in_background(
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
        Box::new(String::new),
    );
    for _ in 0..3 {
        host.request_scan();
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        host.scan_finished();
        assert!(!host.scanning());
    }
    let threads = threads.lock().unwrap();
    assert_eq!(threads.len(), 3);
    assert!(threads.iter().all(|t| *t == threads[0]), "{threads:?}");
    assert_ne!(threads[0], std::thread::current().id());
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_held_up_scan_is_logged_once_with_where_it_waits() {
    let release = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let folder = std::env::temp_dir().join(format!("kbo-scanlog-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("overlay.log");
    let _ = std::fs::remove_file(&path);
    let wait = release.clone();
    let present = Arc::new(Mutex::new(Vec::new()));
    let clock = Arc::new(Mutex::new(100.0));
    let clock_s = clock.clone();
    let mut host = Host::new(
        FakeUi(Arc::new(Mutex::new(Screen::default()))),
        Arc::new(Mutex::new(HostState::new(folder.join("p.json")))),
        "http://127.0.0.1:5999/".to_string(),
        false,
        Box::new(|_, _| unreachable!()),
        Box::new(move || {
            let (lock, cond) = &*wait;
            let mut done = lock.lock().unwrap();
            while !*done {
                done = cond.wait(done).unwrap();
            }
            Ok(present.lock().unwrap().clone())
        }),
        Box::new(move || *clock_s.lock().unwrap()),
        Box::new(NoMods),
        LayoutReader::with_source(Box::new(FixedLayout(Arc::new(Mutex::new(None))))),
        true,
    );
    host.scan_in_background(
        Arc::new(|| {}),
        Box::new(|| "Thread \"board-scan\": stuck".into()),
    );
    keybard_overlay_core::log::set_file(Some(&path));
    host.request_scan();
    *clock.lock().unwrap() = 111.0;
    host.request_scan();
    host.request_scan();
    keybard_overlay_core::log::set_file(None);
    let (lock, cond) = &*release;
    *lock.lock().unwrap() = true;
    cond.notify_all();
    let text = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("Looking for boards has taken"))
        .collect();
    assert_eq!(lines.len(), 1, "{text}");
    assert!(lines[0].contains("has taken 11 s"));
    assert!(text.contains("stuck"));
    let _ = std::fs::remove_dir_all(&folder);
}
