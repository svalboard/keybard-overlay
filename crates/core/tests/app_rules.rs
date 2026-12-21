//! Port of tests/test_app_rules.py: telling the board which app is in front (APP_FOREGROUND,
//! 0x40) and /api/host/apps. The app ID and the sender's timing are tested in app_rules.rs.

mod common;
#[path = "common_server/mod.rs"]
mod common_server;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::FakeDevice;
use keybard_overlay_core::app_rules::{RESEND, app_id};
use keybard_overlay_core::hid::{DeviceInfo, HidBackend, HidIo};
use keybard_overlay_core::model::{Profile, demo_profile};
use keybard_overlay_core::protocol::{
    APP_RULES_FLAG5, BoardReader, Error, LayerSnapshot, SvalReader, USAGE, USAGE_PAGE,
};
use keybard_overlay_core::site_rules::{site_id, site_rules};
use keybard_overlay_core::worker::{LoopEnv, WorkerControl, run_loop};
use serde_json::{Value, json};

// --- the packets ---

fn app_requests(device: &FakeDevice) -> Vec<Vec<u8>> {
    device
        .writes()
        .into_iter()
        .filter(|w| w[6..8] == [0xDF, 0x40] && w[2..6] != [0; 4])
        .map(|w| w[8..].to_vec())
        .collect()
}

#[test]
fn set_and_clear_packets() {
    let device = FakeDevice::new();
    device.s().feature_flags5 = APP_RULES_FLAG5;
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    assert!(reader.app_rules());
    assert_eq!(reader.app_foreground(0xB884_A32C).unwrap(), (0, 0xFF, 0));
    assert_eq!(reader.app_clear().unwrap(), 0);
    let requests = app_requests(&device);
    assert_eq!(requests[0][..6], [1, 0x2C, 0xA3, 0x84, 0xB8, 0]);
    assert_eq!(requests[1][0], 2);
    assert!(requests[1][1..].iter().all(|b| *b == 0));
}

#[test]
fn nothing_sent_without_the_feature_bit() {
    let device = FakeDevice::new();
    device.s().feature_flags5 = 0xFE; // other bits of the fifth byte are not app rules
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    let writes = device.writes().len();
    assert!(!reader.app_rules());
    assert!(matches!(
        reader.app_foreground(1),
        Err(Error::Unsupported(_))
    ));
    assert!(matches!(reader.app_clear(), Err(Error::Unsupported(_))));
    assert_eq!(device.writes().len(), writes);
}

#[test]
fn clear_is_sent_while_the_reader_is_being_stopped() {
    let device = FakeDevice::new();
    device.s().feature_flags5 = APP_RULES_FLAG5;
    let stopping = Arc::new(Mutex::new(false));
    let flag = stopping.clone();
    let mut reader = SvalReader::new(device.boxed()).with_cancelled(move || *flag.lock().unwrap());
    reader.info().unwrap();
    reader.app_foreground(5).unwrap();
    *stopping.lock().unwrap() = true;
    assert!(matches!(reader.layer_state(), Err(Error::Cancelled)));
    assert_eq!(reader.app_clear().unwrap(), 0);
}

// --- the rules' sites (APP_RULES INFO and READ) ---

fn record(rules: &[(u32, &str)]) -> Vec<u8> {
    let mut out = vec![1, rules.len() as u8, 0, 0];
    for (id, label) in rules {
        let mut rule = vec![0u8; 24];
        rule[..4].copy_from_slice(&id.to_le_bytes());
        rule[4] = 0xFF;
        rule[5] = 0xFF;
        rule[11..11 + label.len()].copy_from_slice(label.as_bytes());
        out.extend_from_slice(&rule);
    }
    out
}

#[test]
fn reads_the_labels_in_chunks_that_fit_the_report() {
    let rules = [
        (app_id("notepad.exe"), "Notepad"),
        (site_id("onshape.com"), "onshape.com"),
        (site_id("github.com"), "github.com"),
    ];
    for size in [32usize, 64] {
        let device = FakeDevice::new();
        {
            let mut s = device.s();
            s.feature_flags5 = APP_RULES_FLAG5;
            s.app_record = record(&rules);
            s.size = size;
        }
        let mut reader = SvalReader::new(device.boxed());
        reader.info().unwrap();
        let read = reader.app_rules_read().unwrap();
        assert_eq!(
            read,
            rules
                .iter()
                .map(|(i, l)| (*i, l.to_string()))
                .collect::<Vec<_>>(),
            "{size}"
        );
        let ops: BTreeSet<u8> = device.s().app_rules_ops.iter().copied().collect();
        assert_eq!(
            ops,
            BTreeSet::from([0, 1]),
            "{size}: INFO and READ only, never a write"
        );
        assert_eq!(
            site_rules(&read),
            vec![
                ("onshape.com".to_string(), 0xB2AF_5B45),
                ("github.com".to_string(), site_id("github.com"))
            ]
        );
    }
}

/// A format 2 record: (app ID, text, flags), packed, with the header flags.
fn record2(rules: &[(u32, &str, u8)], header_flags: u8) -> Vec<u8> {
    let mut out = vec![2, rules.len() as u8, header_flags, 0];
    for (id, text, flags) in rules {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&[0xFF, 0xFF, 0, 0, 0, 0, *flags, text.len() as u8]);
        out.extend_from_slice(text.as_bytes());
    }
    out
}

#[test]
fn reads_format_2_full_names_and_skips_rules_that_are_off() {
    let long = "a-very-long-subdomain.engineering.example.com";
    let rules = [
        (app_id("notepad.exe"), "notepad.exe", 0u8),
        (site_id("onshape.com"), "onshape.com", 2),
        (site_id(long), long, 2),
        (site_id("github.com"), "github.com", 3), // a website rule that is off
    ];
    for size in [32usize, 64] {
        let device = FakeDevice::new();
        {
            let mut s = device.s();
            s.feature_flags5 = APP_RULES_FLAG5;
            s.app_record = record2(&rules, 0);
            s.size = size;
        }
        let mut reader = SvalReader::new(device.boxed());
        reader.info().unwrap();
        let read = reader.app_rules_read().unwrap();
        assert_eq!(
            read,
            vec![
                (app_id("notepad.exe"), "notepad.exe".to_string()),
                (site_id("onshape.com"), "onshape.com".to_string()),
                (site_id(long), long.to_string()),
            ],
            "{size}"
        );
        assert_eq!(
            site_rules(&read),
            vec![
                ("onshape.com".to_string(), 0xB2AF_5B45),
                (long.to_string(), site_id(long))
            ]
        );
        let ops: BTreeSet<u8> = device.s().app_rules_ops.iter().copied().collect();
        assert_eq!(ops, BTreeSet::from([0, 1]), "{size}: INFO and READ only");
    }
}

#[test]
fn format_2_with_app_layers_off_has_no_rules() {
    let device = FakeDevice::new();
    {
        let mut s = device.s();
        s.feature_flags5 = APP_RULES_FLAG5;
        s.app_record = record2(&[(site_id("onshape.com"), "onshape.com", 2)], 1);
    }
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    assert!(reader.app_rules_read().unwrap().is_empty());
}

#[test]
fn a_cut_short_format_2_record_is_an_error() {
    use keybard_overlay_core::protocol::app_rules_parse;
    let mut bytes = record2(&[(site_id("onshape.com"), "onshape.com", 2)], 0);
    bytes.truncate(bytes.len() - 3);
    assert!(app_rules_parse(&bytes).is_err());
    assert!(app_rules_parse(&[2, 0, 0, 0]).unwrap().is_empty());
    assert!(app_rules_parse(&[9, 1, 0, 0]).is_err());
}

#[test]
fn a_board_with_no_rules_and_one_without_the_bit() {
    let device = FakeDevice::new();
    device.s().feature_flags5 = APP_RULES_FLAG5;
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    assert!(reader.app_rules_read().unwrap().is_empty());

    let device = FakeDevice::new();
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    assert!(matches!(
        reader.app_rules_read(),
        Err(Error::Unsupported(_))
    ));
    assert!(device.s().app_rules_ops.is_empty());
}

// --- the read loop on a fake clock ---

type Log = Arc<Mutex<Vec<(String, f64)>>>;

#[derive(Clone)]
struct Clock(Arc<Mutex<(f64, f64, Vec<(f64, Box<dyn FnOnce() + Send>)>)>>);

impl Clock {
    fn now(&self) -> f64 {
        self.0.lock().unwrap().0
    }
    fn advance(&self, seconds: f64) {
        let due: Vec<_> = {
            let mut s = self.0.lock().unwrap();
            s.0 += seconds;
            let t = s.0;
            let split = s.2.iter().take_while(|e| e.0 <= t).count();
            s.2.drain(..split).collect()
        };
        for (_, event) in due {
            event();
        }
    }
    fn wait(&self, control: &WorkerControl, timeout: f64) -> bool {
        if control.is_woken() {
            return true;
        }
        let step = {
            let s = self.0.lock().unwrap();
            s.2.first()
                .map_or(timeout, |(at, _)| timeout.min((at - s.0).max(0.0)))
        };
        self.advance(step);
        if self.now() >= self.0.lock().unwrap().1 {
            control.stop();
        }
        control.is_woken()
    }
}

struct AppReader {
    clock: Clock,
    log: Log,
    rules: bool,
    status: u8,
}

impl AppReader {
    fn took(&mut self, kind: String, seconds: f64) {
        self.log.lock().unwrap().push((kind, self.clock.now()));
        self.clock.advance(seconds);
    }
}

impl BoardReader for AppReader {
    fn info(&mut self) -> Result<(u32, u64), Error> {
        Ok((3, 1))
    }
    fn checkpoint(&mut self) -> Result<(), Error> {
        Ok(())
    }
    fn layer_snapshot(&mut self) -> Result<LayerSnapshot, Error> {
        self.took("layer".into(), 0.003);
        Ok(LayerSnapshot {
            active: 1,
            default: Some(1),
            modifiers: None,
        })
    }
    fn pressed_keys(&mut self) -> Result<BTreeSet<(u8, u8)>, Error> {
        Ok(BTreeSet::new())
    }
    fn read_profile(
        &mut self,
        _uid: u64,
        _progress: &mut dyn FnMut(&str),
        _reuse: bool,
    ) -> Result<Profile, Error> {
        self.took("profile".into(), 0.6);
        Ok(demo_profile())
    }
    fn pointing_motion(&mut self) -> Result<Option<Value>, Error> {
        Ok(None)
    }
    fn pointing_watching(&mut self) -> bool {
        false
    }
    fn pointing_settled(&mut self) -> Result<bool, Error> {
        Ok(false)
    }
    fn feature_flags(&self) -> u8 {
        0
    }
    fn feature_flags2(&self) -> u8 {
        0
    }
    fn app_rules(&self) -> bool {
        self.rules
    }
    fn app_foreground(&mut self, app_id: u32) -> Result<(u8, u8, u8), Error> {
        self.took(format!("set {app_id}"), 0.003);
        Ok((self.status, 0xFF, 0))
    }
    fn app_clear(&mut self) -> Result<u8, Error> {
        self.log
            .lock()
            .unwrap()
            .push(("clear".into(), self.clock.now()));
        Ok(0)
    }
    fn app_rules_read(&mut self) -> Result<Vec<(u32, String)>, Error> {
        self.took("rules".into(), 0.003);
        Ok(vec![
            (app_id("notepad.exe"), "Notepad".into()),
            (site_id("onshape.com"), "onshape.com".into()),
        ])
    }
}

struct NoDevice;
impl HidIo for NoDevice {
    fn write(&mut self, _data: &[u8]) -> Result<usize, String> {
        unreachable!()
    }
    fn read_timeout(&mut self, _buf: &mut [u8], _timeout_ms: i32) -> Result<usize, String> {
        unreachable!()
    }
    fn report_descriptor(&mut self) -> Option<Vec<u8>> {
        None
    }
}

fn selected() -> DeviceInfo {
    DeviceInfo {
        path: b"p".to_vec(),
        serial_number: Some("sval:TEST".into()),
        usage_page: USAGE_PAGE,
        usage: USAGE,
        ..DeviceInfo::default()
    }
}

struct Backend;
impl HidBackend for Backend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>, String> {
        Ok(vec![selected()])
    }
    fn open(&self, _path: &[u8]) -> Result<Box<dyn HidIo>, String> {
        Ok(Box::new(NoDevice))
    }
}

/// Runs the real loop for `seconds` of fake time; returns the log and the control.
fn run(
    rules: bool,
    status: u8,
    setup: impl FnOnce(&Arc<WorkerControl>),
    seconds: f64,
    events: Vec<(f64, Box<dyn FnOnce() + Send>)>,
) -> (Vec<(String, f64)>, Arc<WorkerControl>) {
    let control = Arc::new(WorkerControl::new());
    control.set_press_tracking(false, false, false);
    setup(&control);
    let clock = Clock(Arc::new(Mutex::new((
        100.0,
        100.0 + seconds,
        events.into_iter().map(|(t, f)| (100.0 + t, f)).collect(),
    ))));
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let (c1, c2, c3, l) = (clock.clone(), clock.clone(), clock.clone(), log.clone());
    let clock_fn = move || c1.now();
    let wait_control = control.clone();
    let mut wait = move |timeout: f64| c2.wait(&wait_control, timeout);
    let stop_control = control.clone();
    let mut wait_for_stop = move |_retry: f64| stop_control.is_stopped();
    let mut open = move |_device: Box<dyn HidIo>,
                         _cancelled: Box<dyn Fn() -> bool + Send>|
          -> Box<dyn BoardReader> {
        Box::new(AppReader {
            clock: c3.clone(),
            log: l.clone(),
            rules,
            status,
        })
    };
    let emit = |_| {};
    let backend = Backend;
    let selected = selected();
    let mut env = LoopEnv {
        control: control.clone(),
        backend: &backend,
        selected: &selected,
        emit: &emit,
        clock: &clock_fn,
        wait_for_wake: &mut wait,
        wait_for_stop: &mut wait_for_stop,
        open_reader: &mut open,
    };
    run_loop(&mut env);
    let log = log.lock().unwrap().clone();
    (log, control)
}

fn sets(log: &[(String, f64)]) -> Vec<(u32, f64)> {
    log.iter()
        .filter_map(|(k, t)| {
            k.strip_prefix("set ")
                .map(|id| (id.parse().unwrap(), t - 100.0))
        })
        .collect()
}

#[test]
fn sends_at_once_on_change_and_again_every_five_seconds() {
    let (a, b) = (app_id("notepad.exe"), app_id("chrome.exe"));
    let late = Arc::new(Mutex::new(None::<Arc<WorkerControl>>));
    let hook = late.clone();
    let (log, _) = run(
        true,
        0,
        move |control| {
            control.set_foreground(a);
            *hook.lock().unwrap() = Some(control.clone());
        },
        16.0,
        vec![(
            7.0,
            Box::new(move || late.lock().unwrap().as_ref().unwrap().set_foreground(b)),
        )],
    );
    let sets = sets(&log);
    assert_eq!(sets.iter().map(|s| s.0).collect::<Vec<_>>(), [a, a, b, b]);
    assert!(sets[0].1 < 1.0);
    assert!((sets[1].1 - sets[0].1 - RESEND).abs() < 0.02);
    assert!(sets[2].1 - 7.0 < 0.01);
    assert!((sets[3].1 - sets[2].1 - RESEND).abs() < 0.02);
    assert_eq!(log.last().unwrap().0, "clear");
}

#[test]
fn site_rules_are_read_at_connect_and_every_five_seconds() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let late = Arc::new(Mutex::new(None::<Arc<WorkerControl>>));
    let (hook, look, s) = (late.clone(), late.clone(), seen.clone());
    let (log, control) = run(
        true,
        0,
        move |control| {
            control.set_foreground(5);
            *hook.lock().unwrap() = Some(control.clone());
        },
        11.0,
        vec![(
            3.0,
            Box::new(move || {
                s.lock()
                    .unwrap()
                    .push(look.lock().unwrap().as_ref().unwrap().sites())
            }),
        )],
    );
    assert_eq!(
        *seen.lock().unwrap(),
        vec![vec![("onshape.com".to_string(), 0xB2AF_5B45)]]
    );
    assert_eq!(log.iter().filter(|(k, _)| k == "rules").count(), 3); // at 0, 5 and 10 s
    assert!(control.sites().is_empty()); // forgotten once disconnected
}

#[test]
fn nothing_when_the_board_lacks_the_bit() {
    let (log, control) = run(false, 0, |c| c.set_foreground(5), 12.0, Vec::new());
    assert!(sets(&log).is_empty());
    assert!(log.iter().all(|(k, _)| k != "clear"));
    assert!(!control.app_rules());
}

#[test]
fn nothing_until_the_app_in_front_is_known() {
    let (log, _) = run(true, 0, |_| {}, 6.0, Vec::new());
    assert!(sets(&log).is_empty());
    assert!(log.iter().all(|(k, _)| k != "clear"));
}

#[test]
fn the_half_without_usb_is_not_asked_again() {
    let (log, control) = run(true, 2, |c| c.set_foreground(5), 12.0, Vec::new());
    assert_eq!(sets(&log).len(), 1);
    assert!(!control.app_rules());
}

// --- /api/host/apps ---

#[test]
fn apps_endpoint_needs_the_token_and_an_allowed_origin() {
    let s = common_server::serve(common_server::Options::default());
    let snapshot = json!({"platform": "windows", "foreground": {"key": "notepad.exe", "name": "Notepad"},
                          "apps": [{"key": "notepad.exe", "name": "Notepad"}]});
    let reply = snapshot.clone();
    s.server.set_apps(Arc::new(move || reply.clone()));
    let token = s.token();
    let prod = "https://keybard.svalboard.com";
    let r = s.get("/api/host/apps", &[("X-Keybard-Token", &token)]);
    assert_eq!(r.status, 200);
    assert_eq!(common_server::json(&r), snapshot);
    let r = s.get(
        "/api/host/apps",
        &[("X-Keybard-Token", &token), ("Origin", prod)],
    );
    assert_eq!(r.status, 200);
    for headers in [
        vec![],
        vec![("X-Keybard-Token", "wrong")],
        vec![("Origin", prod)],
        vec![
            ("X-Keybard-Token", token.as_str()),
            ("Origin", "https://evil.example"),
        ],
        vec![
            ("X-Keybard-Token", token.as_str()),
            ("Origin", "https://svalboard.github.io"),
        ],
    ] {
        assert_eq!(s.get("/api/host/apps", &headers).status, 403, "{headers:?}");
    }
}

#[test]
fn shown_layers_follow_the_rule() {
    // A rule's layers show (STATUS); 0x16 still gives the modifiers.
    let device = FakeDevice::new();
    {
        let mut s = device.s();
        s.feature_flags5 = APP_RULES_FLAG5;
        s.size = 64;
        s.feature_flags = 0x40;
        s.mask = 1;
        s.app_layers = (1 << 4) | (1 << 2);
        s.app_default = 1 << 1;
    }
    let mut reader = SvalReader::new(device.boxed());
    reader.info().unwrap();
    let snapshot = reader.layer_snapshot().unwrap();
    assert_eq!(
        (snapshot.active, snapshot.default),
        ((1 << 4) | (1 << 2), Some(1 << 1))
    );
    assert_eq!(reader.layer_state().unwrap(), (1 << 4) | (1 << 2));
}

#[test]
fn shown_layers_fall_back_to_0x16() {
    // Without the bit nothing is sent; a 32-byte report is too short for STATUS.
    for (flags5, size) in [(0u8, 64usize), (APP_RULES_FLAG5, 32)] {
        let device = FakeDevice::new();
        {
            let mut s = device.s();
            s.feature_flags5 = flags5;
            s.size = size;
            s.feature_flags = 0x40;
            s.mask = 1 << 3;
            s.default_mask = 1;
            s.app_layers = 1 << 9;
        }
        let mut reader = SvalReader::new(device.boxed());
        reader.info().unwrap();
        let snapshot = reader.layer_snapshot().unwrap();
        assert_eq!(
            (snapshot.active, snapshot.default),
            (1 << 3, Some(1)),
            "{flags5} {size}"
        );
        if flags5 == 0 {
            assert!(app_requests(&device).is_empty());
        }
    }
}

// --- POST /api/host/gnome-extension ---

#[test]
fn gnome_extension_endpoint_only_on_gnome_and_only_with_the_token() {
    let s = common_server::serve(common_server::Options::default());
    // Not on GNOME on Wayland: nothing to install.
    let r = s.post("/api/host/gnome-extension", &json!({}), &[]);
    assert_eq!(r.status, 404);
    let installs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = installs.clone();
    s.server.set_gnome_install(Arc::new(move || {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (
            true,
            "Installed. Log out and back in once: GNOME on Wayland starts new extensions at login."
                .to_string(),
        )
    }));
    s.server.set_apps(Arc::new(|| {
        json!({"platform": "linux", "foreground": null, "apps": [], "sites": "off", "gnome": "needs-login"})
    }));
    let r = s.post(
        "/api/host/gnome-extension",
        &json!({}),
        &[("Origin", "https://keybard.svalboard.com")],
    );
    assert_eq!(r.status, 200);
    let body = common_server::json(&r);
    assert_eq!(body["ok"], json!(true));
    assert_eq!(body["gnome"], json!("needs-login"));
    assert!(body["message"].as_str().unwrap().starts_with("Installed."));
    assert_eq!(installs.load(std::sync::atomic::Ordering::SeqCst), 1);
    // Never without the token, nor from another site.
    let wrong = [
        ("X-Keybard-Token", "wrong"),
        ("Content-Type", "application/json"),
    ];
    assert_eq!(
        s.post_with("/api/host/gnome-extension", &json!({}), &wrong)
            .status,
        403
    );
    let evil = s.post(
        "/api/host/gnome-extension",
        &json!({}),
        &[("Origin", "https://evil.example")],
    );
    assert_eq!(evil.status, 403);
    assert_eq!(installs.load(std::sync::atomic::Ordering::SeqCst), 1);
}
