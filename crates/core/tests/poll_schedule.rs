//! Port of tests/test_poll_schedule.py: when a board's reader reads the layer state and the
//! switch matrix (schedule.rs), and the read loop that follows it (worker.rs).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use keybard_overlay_core::hid::{DeviceInfo, HidBackend, HidIo};
use keybard_overlay_core::model::{Profile, demo_profile};
use keybard_overlay_core::protocol::{BoardReader, Error, LayerSnapshot, USAGE, USAGE_PAGE};
use keybard_overlay_core::schedule::{FAST, HELD_IDLE, IDLE, PollScheduler, Positions, SETTLE};
use keybard_overlay_core::worker::{DeviceWorker, LoopEnv, WorkerControl, WorkerEvent, run_loop};
use serde_json::Value;

const IDLE_LAYER: LayerSnapshot = LayerSnapshot {
    active: 1,
    default: Some(1),
    modifiers: None,
};

fn none() -> Positions {
    BTreeSet::new()
}

/// Drive the scheduler as the worker does, each read taking no time; return the read times.
fn run(
    s: &mut PollScheduler,
    seconds: f64,
    start: f64,
    layer: &dyn Fn(f64) -> LayerSnapshot,
    keys: &dyn Fn(f64) -> Positions,
) -> Vec<f64> {
    let mut t = start.max(s.next_at);
    let mut reads = Vec::new();
    while t < start + seconds {
        reads.push(t);
        let positions = if s.reads_matrix(t) {
            Some(keys(t))
        } else {
            None
        };
        s.done(layer(t), positions, t);
        t = s.next_at;
    }
    reads
}

fn run_idle(s: &mut PollScheduler, seconds: f64) -> Vec<f64> {
    run(s, seconds, 0.0, &|_| IDLE_LAYER, &|_| none())
}

fn round6(x: f64) -> f64 {
    format!("{x:.6}").parse().unwrap()
}

fn gaps(reads: &[f64]) -> Vec<f64> {
    reads.windows(2).map(|w| round6(w[1] - w[0])).collect()
}

/// (read time, gap to the next read) pairs, as Python's zip(reads, gaps(reads)).
fn with_gaps(reads: &[f64]) -> Vec<(f64, f64)> {
    reads.iter().copied().zip(gaps(reads)).collect()
}

fn max(values: impl IntoIterator<Item = f64>) -> f64 {
    values.into_iter().fold(f64::NEG_INFINITY, f64::max)
}

#[test]
fn test_shown_held_keys_read_fast_then_back_off_one_frame() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(true, false, 0.0, None);
    let reads = run_idle(&mut s, 3.0);
    assert_eq!(gaps(&reads)[0], FAST);
    let settled: Vec<f64> = with_gaps(&reads)
        .into_iter()
        .filter(|(r, _)| *r > SETTLE + 0.05)
        .map(|(_, g)| g)
        .collect();
    assert!(!settled.is_empty());
    assert_eq!(max(settled), HELD_IDLE); // never slower than a frame
    assert!(s.wants_matrix());
}

#[test]
fn test_idle_and_unshown_backs_off_to_four_reads_a_second() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, false, 0.0, None);
    assert!(!s.wants_matrix());
    let reads = run_idle(&mut s, 60.0);
    assert!(max(gaps(&reads)) <= IDLE);
    let late = reads.iter().filter(|&&r| r > 10.0).count();
    assert!((late as f64 / 50.0 - 1.0 / IDLE).abs() <= 0.2); // about 4/s once settled
    assert!(reads.len() < 60 * 6); // was 125/s (0x16 every 8 ms)
}

#[test]
fn test_any_change_returns_to_the_fast_rate_at_once() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, false, 0.0, None);
    run_idle(&mut s, 5.0);
    assert_eq!(s.interval, IDLE);
    // A layer change at 5 s: seen within IDLE, then read fast for SETTLE.
    let layer = |t: f64| {
        if t < 5.0 {
            IDLE_LAYER
        } else {
            LayerSnapshot::new(2, Some(1))
        }
    };
    let reads = run(&mut s, 2.0, 5.0, &layer, &|_| none());
    assert!(reads[0] - 5.0 <= IDLE);
    assert_eq!(gaps(&reads)[0], FAST);
    let fast: Vec<f64> = with_gaps(&reads)
        .into_iter()
        .filter(|(r, _)| *r < reads[0] + SETTLE - 0.01)
        .map(|(_, g)| g)
        .collect();
    assert!(!fast.is_empty() && fast.iter().all(|&g| g == FAST));
}

#[test]
fn test_held_keys_keep_the_fast_rate_while_held() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(true, false, 0.0, None);
    let held = |t: f64| {
        if (2.0..4.0).contains(&t) {
            BTreeSet::from([(0, 1)])
        } else {
            none()
        }
    };
    let reads = run(&mut s, 5.0, 0.0, &|_| IDLE_LAYER, &held);
    let pairs = with_gaps(&reads);
    let during: Vec<f64> = pairs
        .iter()
        .filter(|(r, _)| (2.02..3.98).contains(r))
        .map(|(_, g)| *g)
        .collect();
    assert!(!during.is_empty() && during.iter().all(|&g| g == FAST));
    let first = *reads.iter().find(|&&r| r >= 2.0).unwrap();
    assert!(first - 2.0 <= HELD_IDLE); // a press after a quiet spell
    let after: Vec<f64> = pairs
        .iter()
        .filter(|(r, _)| (4.0..4.0 + SETTLE - 0.01).contains(r))
        .map(|(_, g)| *g)
        .collect();
    assert!(!after.is_empty() && after.iter().all(|&g| g == FAST)); // letting go is a change too
}

#[test]
fn test_watch_samples_the_matrix_slowly_and_speeds_up_on_a_key() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, true, 0.0, None);
    assert!(s.wants_matrix());
    run_idle(&mut s, 5.0);
    assert_eq!(s.interval, IDLE);
    let held = |t: f64| {
        if t >= 5.0 {
            BTreeSet::from([(6, 0)])
        } else {
            none()
        }
    };
    let reads = run(&mut s, 1.0, 5.0, &|_| IDLE_LAYER, &held);
    assert!(reads[0] - 5.0 <= IDLE);
    assert_eq!(gaps(&reads)[0], FAST);
}

#[test]
fn test_a_shown_layer_reads_fast_without_the_matrix() {
    // Highlight held keys off, overlay on screen: layer changes as fast as with it on.
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, false, 0.0, Some(true));
    assert!(!s.reads_matrix(0.0));
    let layer = |t: f64| {
        if t < 5.0 {
            IDLE_LAYER
        } else {
            LayerSnapshot::new(2, Some(1))
        }
    };
    let reads = run(&mut s, 6.0, 0.0, &layer, &|_| none());
    assert!(max(gaps(&reads)) <= HELD_IDLE);
    assert!(reads.iter().find(|&&r| r >= 5.0).unwrap() - 5.0 <= HELD_IDLE);
}

#[test]
fn test_watching_a_shown_layer_samples_the_matrix_slowly() {
    // Several boards, Highlight held keys off: the layer fast, held keys only sampled.
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, true, 0.0, Some(true));
    let held = |t: f64| {
        if (8.0..9.0).contains(&t) {
            BTreeSet::from([(1, 1)])
        } else {
            none()
        }
    };
    let (mut samples, mut t) = (Vec::new(), 0.0);
    while t < 10.0 {
        let keys = if s.reads_matrix(t) {
            Some(held(t))
        } else {
            None
        };
        if keys.is_some() {
            samples.push(t);
        }
        s.done(IDLE_LAYER, keys, t);
        t = s.next_at;
    }
    let quiet = samples.iter().filter(|&&x| (2.0..7.9).contains(&x)).count();
    assert!((quiet as f64 / 5.9 - 1.0 / IDLE).abs() <= 0.5); // about 4/s, not 60/s
    let during: Vec<f64> = samples
        .windows(2)
        .filter(|w| (8.3..8.9).contains(&w[0]))
        .map(|w| w[1] - w[0])
        .collect();
    assert!(!during.is_empty() && max(during) <= HELD_IDLE); // every read while held
}

#[test]
fn test_showing_held_keys_reads_at_once_and_fast() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, false, 0.0, None);
    run_idle(&mut s, 5.0);
    assert!(s.next_at > 5.0);
    s.set_plan(true, false, 5.0, None);
    assert!(s.due(5.0));
    assert_eq!(s.interval, FAST);
}

#[test]
fn test_showing_the_layer_reads_at_once_and_fast() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, false, 0.0, None);
    run_idle(&mut s, 5.0);
    s.set_plan(false, false, 5.0, Some(true));
    assert!(s.due(5.0));
    assert_eq!(s.ceiling(), HELD_IDLE);
}

#[test]
fn test_hiding_held_keys_keeps_the_current_slow_read_and_forgets_the_matrix() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(true, false, 0.0, None);
    run(&mut s, 2.0, 0.0, &|_| IDLE_LAYER, &|_| {
        BTreeSet::from([(0, 0)])
    });
    s.set_plan(false, false, 2.0, None);
    assert!(!s.wants_matrix());
    assert_eq!(s.last.as_ref().unwrap().1, None);
    assert!(s.next_at <= 2.0 + IDLE);
    // Showing again: the first matrix read compares with nothing, so it isn't a "change".
    s.set_plan(true, false, 3.0, None);
    assert!(!s.done(IDLE_LAYER, Some(none()), 3.0));
}

#[test]
fn test_read_now_reads_without_changing_the_rate() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, false, 0.0, None);
    run_idle(&mut s, 5.0);
    s.read_now(5.0);
    assert!(s.due(5.0));
    assert_eq!(s.interval, IDLE);
}

#[test]
fn test_the_same_plan_again_changes_nothing() {
    let mut s = PollScheduler::new(0.0);
    s.set_plan(false, false, 0.0, None);
    run_idle(&mut s, 5.0);
    let before = (s.interval, s.next_at, s.last_change);
    s.set_plan(false, false, 5.0, None);
    assert_eq!((s.interval, s.next_at, s.last_change), before);
}

// The read loop on a fake clock (ReadLoopTests).

type Event = (f64, Box<dyn FnOnce() + Send>);

/// The read loop's clock and sleep: time moves only when the loop sleeps or a read takes time.
#[derive(Clone)]
struct FakeClock(Arc<Mutex<ClockState>>);

struct ClockState {
    t: f64,
    until: f64,
    events: Vec<Event>,
}

impl FakeClock {
    fn now(&self) -> f64 {
        self.0.lock().unwrap().t
    }

    fn advance(&self, seconds: f64) {
        let due: Vec<Event> = {
            let mut s = self.0.lock().unwrap();
            s.t += seconds;
            let t = s.t;
            let split = s.events.iter().take_while(|e| e.0 <= t).count();
            s.events.drain(..split).collect()
        };
        for (_, event) in due {
            event();
        }
    }

    fn wait(&self, control: &WorkerControl, timeout: f64) -> bool {
        if control.is_woken() {
            return true; // woken: the real wait returns at once
        }
        let step = {
            let s = self.0.lock().unwrap();
            match s.events.first() {
                None => timeout,
                Some((at, _)) => timeout.min((at - s.t).max(0.0)),
            }
        };
        self.advance(step);
        if self.now() >= self.0.lock().unwrap().until {
            control.stop();
        }
        control.is_woken()
    }
}

/// Enough of SvalReader for the read loop: logs each read at the fake time. A round trip
/// takes RTT and a profile read PROFILE (Keybard's refresh estimate).
const RTT: f64 = 0.003;
const PROFILE: f64 = 0.6;

type Log = Arc<Mutex<Vec<(&'static str, f64)>>>;

struct FakeReader {
    clock: Option<FakeClock>,
    log: Log,
    /// Fail the next layer read (instance 0 only), as the Python test patches it.
    fail: Option<Arc<Mutex<bool>>>,
    counter: Option<Arc<Mutex<usize>>>,
    /// Keys held between these fake times (else none).
    held: Option<(f64, f64, Positions)>,
    /// Pointing motion: rolling (dx 3) between these fake times, still otherwise; None: none.
    rolling: Option<(f64, f64)>,
}

impl FakeReader {
    fn took(&mut self, kind: &'static str, seconds: f64) {
        if let Some(counter) = &self.counter {
            *counter.lock().unwrap() += 1;
            return;
        }
        let clock = self.clock.as_ref().unwrap();
        self.log.lock().unwrap().push((kind, clock.now()));
        clock.advance(seconds);
    }
}

impl BoardReader for FakeReader {
    fn info(&mut self) -> Result<(u32, u64), Error> {
        Ok((3, 1))
    }
    fn checkpoint(&mut self) -> Result<(), Error> {
        Ok(())
    }
    fn layer_snapshot(&mut self) -> Result<LayerSnapshot, Error> {
        if let Some(fail) = &self.fail {
            let mut fail = fail.lock().unwrap();
            if *fail {
                *fail = false;
                return Err(Error::Protocol("Svalboard response timed out".into()));
            }
        }
        self.took("layer", RTT);
        Ok(IDLE_LAYER)
    }
    fn pressed_keys(&mut self) -> Result<BTreeSet<(u8, u8)>, Error> {
        self.took("matrix", RTT);
        let now = self.clock.as_ref().map_or(0.0, FakeClock::now);
        Ok(match &self.held {
            Some((from, to, keys)) if *from <= now && now < *to => keys.clone(),
            _ => none(),
        })
    }
    fn read_profile(
        &mut self,
        _uid: u64,
        _progress: &mut dyn FnMut(&str),
        _reuse: bool,
    ) -> Result<Profile, Error> {
        self.took("profile", PROFILE);
        Ok(demo_profile())
    }
    fn pointing_motion(&mut self) -> Result<Option<Value>, Error> {
        let Some((from, to)) = self.rolling else {
            return Ok(None);
        };
        self.took("pointing", RTT);
        let now = self.clock.as_ref().map_or(0.0, FakeClock::now);
        let dx = if from <= now && now < to { 3 } else { 0 };
        let still =
            serde_json::json!({"valid": true, "dx": 0, "dy": 0, "touchValid": false, "fingers": 0});
        let mut right = still.clone();
        right["dx"] = serde_json::json!(dx);
        Ok(Some(
            serde_json::json!({"sniper": false, "boost": false, "elapsedMs": 16, "left": still, "right": right}),
        ))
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
        if self.rolling.is_some() {
            keybard_overlay_core::protocol::POINTING_MOTION_FLAG2
        } else {
            0
        }
    }
}

struct NoDevice;

impl HidIo for NoDevice {
    fn write(&mut self, _data: &[u8]) -> Result<usize, String> {
        unreachable!("the fake reader never writes")
    }
    fn read_timeout(&mut self, _buf: &mut [u8], _timeout_ms: i32) -> Result<usize, String> {
        unreachable!("the fake reader never reads")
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

struct FakeBackend;

impl HidBackend for FakeBackend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>, String> {
        Ok(vec![selected()])
    }
    fn open(&self, _path: &[u8]) -> Result<Box<dyn HidIo>, String> {
        Ok(Box::new(NoDevice))
    }
}

struct ReadLoop {
    control: Arc<WorkerControl>,
    logs: Arc<Mutex<Vec<Log>>>,
    statuses: Arc<Mutex<Vec<String>>>,
    fail: Arc<Mutex<bool>>,
    clock: FakeClock,
    /// Every State and Pressed event, at the fake time: (kind, time, held keys).
    events: Arc<Mutex<Vec<(&'static str, f64, Option<Vec<(u8, u8)>>)>>>,
    held: Option<(f64, f64, Positions)>,
    rolling: Option<(f64, f64)>,
}

impl ReadLoop {
    fn new() -> ReadLoop {
        ReadLoop {
            control: Arc::new(WorkerControl::new()),
            logs: Arc::new(Mutex::new(Vec::new())),
            statuses: Arc::new(Mutex::new(Vec::new())),
            fail: Arc::new(Mutex::new(false)),
            events: Arc::new(Mutex::new(Vec::new())),
            held: None,
            rolling: None,
            clock: FakeClock(Arc::new(Mutex::new(ClockState {
                t: 100.0,
                until: f64::INFINITY,
                events: Vec::new(),
            }))),
        }
    }

    /// The real run loop on a fake clock: the same result however loaded the machine.
    /// Returns once the clock passes the end and stops it.
    fn run_loop(&mut self, seconds: f64, events: Vec<Event>) -> Vec<(&'static str, f64)> {
        let clock = self.clock.clone();
        {
            let mut state = clock.0.lock().unwrap();
            state.until = 100.0 + seconds;
            state.events = events.into_iter().map(|(t, f)| (100.0 + t, f)).collect();
        }
        let control = self.control.clone();
        let statuses = self.statuses.clone();
        let (events, event_clock) = (self.events.clone(), clock.clone());
        let emit = move |event: WorkerEvent| {
            let t = event_clock.now();
            match event {
                WorkerEvent::Status(s) => statuses.lock().unwrap().push(s),
                WorkerEvent::State(_) => events.lock().unwrap().push(("state", t, None)),
                WorkerEvent::Pressed { positions, .. } => {
                    events.lock().unwrap().push(("pressed", t, positions))
                }
                WorkerEvent::Pointing(_) => events.lock().unwrap().push(("pointing", t, None)),
                WorkerEvent::Profile(_) => {}
            }
        };
        let (c1, c2, c3) = (clock.clone(), clock.clone(), clock.clone());
        let clock_fn = move || c1.now();
        let wait_control = control.clone();
        let mut wait = move |timeout: f64| c2.wait(&wait_control, timeout);
        let stop_control = control.clone();
        let mut wait_for_stop = move |_retry: f64| stop_control.is_stopped();
        let (logs, fail) = (self.logs.clone(), self.fail.clone());
        let (held, rolling) = (self.held.clone(), self.rolling);
        let mut open = move |_device: Box<dyn HidIo>,
                             _cancelled: Box<dyn Fn() -> bool + Send>|
              -> Box<dyn BoardReader> {
            let log: Log = Arc::new(Mutex::new(Vec::new()));
            let first = logs.lock().unwrap().is_empty();
            logs.lock().unwrap().push(log.clone());
            Box::new(FakeReader {
                clock: Some(c3.clone()),
                log,
                fail: first.then(|| fail.clone()),
                counter: None,
                held: held.clone(),
                rolling,
            })
        };
        let backend = FakeBackend;
        let selected = selected();
        let mut env = LoopEnv {
            control,
            backend: &backend,
            selected: &selected,
            emit: &emit,
            clock: &clock_fn,
            wait_for_wake: &mut wait,
            wait_for_stop: &mut wait_for_stop,
            open_reader: &mut open,
        };
        run_loop(&mut env);
        self.logs.lock().unwrap()[0].lock().unwrap().clone()
    }

    fn now(&self) -> f64 {
        self.clock.now()
    }
}

fn reads(log: &[(&str, f64)], kind: &str, start: f64, end: f64) -> Vec<f64> {
    log.iter()
        .filter(|(k, t)| *k == kind && 100.0 + start <= *t && *t < 100.0 + end)
        .map(|(_, t)| *t)
        .collect()
}

#[test]
fn test_unshown_board_reads_its_layer_slowly_and_never_the_matrix() {
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, false);
    let log = l.run_loop(10.0, Vec::new());
    assert!(reads(&log, "matrix", 0.0, 10.0).is_empty());
    let rate = reads(&log, "layer", 5.0, 10.0).len() as f64 / 5.0;
    assert!((rate - 1.0 / IDLE).abs() <= 0.3, "{rate}");
}

#[test]
fn test_a_new_plan_applies_at_once() {
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, false);
    let control = l.control.clone();
    let log = l.run_loop(
        6.0,
        vec![(
            3.0,
            Box::new(move || {
                control.set_press_tracking(true, false, false);
            }),
        )],
    );
    assert!(reads(&log, "matrix", 0.0, 3.0).is_empty());
    assert!(reads(&log, "matrix", 3.0, 6.0)[0] - 103.0 < 0.01); // not after the 250 ms sleep
    assert!(reads(&log, "matrix", 4.0, 6.0).len() as f64 / 2.0 > 50.0); // then about 60/s
}

#[test]
fn test_a_shown_layer_with_highlight_off_is_read_fast_without_the_matrix() {
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, true);
    let log = l.run_loop(5.0, Vec::new());
    assert!(reads(&log, "matrix", 0.0, 5.0).is_empty());
    let layers = reads(&log, "layer", 2.0, 5.0);
    assert!(max(layers.windows(2).map(|w| w[1] - w[0])) <= HELD_IDLE + 0.001);
}

#[test]
fn test_a_slow_refresh_keeps_layer_reads_inside_the_overlays_staleness_check() {
    // Host.tick blanks a board after 0.6 s without a layer state; a refresh read takes ~0.6 s.
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, false);
    let control = l.control.clone();
    let log = l.run_loop(8.0, vec![(5.0, Box::new(move || control.refresh()))]);
    let refresh = log
        .iter()
        .find(|(k, t)| *k == "profile" && *t > 104.0)
        .unwrap()
        .1;
    let before = max(log
        .iter()
        .filter(|(k, t)| *k == "layer" && *t <= refresh)
        .map(|(_, t)| *t));
    let after = log
        .iter()
        .filter(|(k, t)| *k == "layer" && *t > refresh)
        .map(|(_, t)| *t)
        .fold(f64::INFINITY, f64::min);
    assert!(refresh - before < 0.01); // read just before the profile
    assert!(after - refresh <= PROFILE + 0.01); // and again right after it
    let layers: Vec<f64> = log
        .iter()
        .filter(|(k, _)| *k == "layer")
        .map(|(_, t)| *t)
        .collect();
    assert!(max(layers.windows(2).map(|w| w[1] - w[0])) <= PROFILE + RTT + 0.001); // no wider gap anywhere
}

#[test]
fn test_a_failed_layer_read_before_a_refresh_reconnects_rather_than_deferring() {
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, false);
    let (control, fail) = (l.control.clone(), l.fail.clone());
    l.run_loop(
        8.0,
        vec![(
            5.0,
            Box::new(move || {
                *fail.lock().unwrap() = true;
                control.refresh();
            }),
        )],
    );
    let statuses = l.statuses.lock().unwrap().clone();
    assert!(
        !statuses
            .iter()
            .any(|s| s.starts_with("Layout refresh deferred"))
    );
    assert!(statuses.iter().any(|s| s.starts_with("Disconnected")));
    assert!(
        statuses.contains(&"Disconnected · Svalboard response timed out · retrying".to_string())
    );
    assert_eq!(l.logs.lock().unwrap().len(), 2); // connected again
}

#[test]
fn test_stop_ends_the_loop_at_once_even_while_idle() {
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, false);
    let stopped_at = Arc::new(Mutex::new(Vec::new()));
    let (control, stops, clock) = (l.control.clone(), stopped_at.clone(), l.clock.clone());
    let log = l.run_loop(
        30.0,
        vec![(
            5.0,
            Box::new(move || {
                control.stop();
                stops.lock().unwrap().push(clock.now());
            }),
        )],
    );
    assert_eq!(*stopped_at.lock().unwrap(), [105.0]);
    assert!(log.iter().all(|(_, t)| *t <= 105.0));
    let end = l.now();
    assert!(end - 105.0 < 0.01, "{end}"); // didn't sleep out the interval
}

#[test]
fn a_status_trail_like_python() {
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, false);
    l.run_loop(1.0, Vec::new());
    let statuses = l.statuses.lock().unwrap().clone();
    assert_eq!(statuses[0], "Connecting…");
    assert_eq!(
        statuses[1],
        "Connected · Sval v3 · layout read from board; manual default (older firmware)"
    );
    assert_eq!(l.control.expected_uid(), Some(1));
}

#[test]
fn a_board_without_a_serial_is_not_retried() {
    struct Missing;
    impl HidBackend for Missing {
        fn enumerate(&self) -> Result<Vec<DeviceInfo>, String> {
            Ok(Vec::new())
        }
        fn open(&self, _path: &[u8]) -> Result<Box<dyn HidIo>, String> {
            unreachable!()
        }
    }
    let control = Arc::new(WorkerControl::new());
    let statuses = Mutex::new(Vec::new());
    let emit = |event: WorkerEvent| {
        if let WorkerEvent::Status(s) = event {
            statuses.lock().unwrap().push(s);
        }
    };
    let selected = DeviceInfo {
        path: b"p".to_vec(),
        ..DeviceInfo::default()
    };
    let mut env = LoopEnv {
        control,
        backend: &Missing,
        selected: &selected,
        emit: &emit,
        clock: &|| 0.0,
        wait_for_wake: &mut |_| false,
        wait_for_stop: &mut |_| false,
        open_reader: &mut |_, _| unreachable!(),
    };
    run_loop(&mut env);
    assert_eq!(
        *statuses.lock().unwrap(),
        [
            "Connecting…",
            "Disconnected · Selected Svalboard is unavailable or ambiguous · retrying",
            "Disconnected · no stable serial; rescan and select the device"
        ]
    );
}

/// One smoke test on the real clock and wait, with loose bounds for loaded CI runners.
#[test]
fn test_runs_reads_and_stops() {
    let counter = Arc::new(Mutex::new(0usize));
    let reads = counter.clone();
    let mut worker = DeviceWorker::spawn_with(
        Arc::new(FakeBackend),
        selected(),
        Box::new(|_| {}),
        Box::new(move |_, _| {
            Box::new(FakeReader {
                clock: None,
                log: Arc::new(Mutex::new(Vec::new())),
                fail: None,
                counter: Some(reads.clone()),
                held: None,
                rolling: None,
            })
        }),
    );
    worker.set_press_tracking(true, false, false);
    std::thread::sleep(std::time::Duration::from_millis(500));
    worker.stop();
    assert!(worker.wait(5.0));
    assert!(worker.is_finished());
    assert!(*counter.lock().unwrap() > 5);
}

#[test]
fn an_unchanged_state_reaches_the_host_only_every_resend_interval() {
    // The overlay on screen reads about 60 times a second; the host needs a still state only
    // often enough not to blank the board (0.6 s) or drop held keys (0.5 s).
    use keybard_overlay_core::worker::RESEND;
    let mut l = ReadLoop::new();
    let held: Positions = [(1u8, 2u8)].into_iter().collect();
    l.held = Some((103.0, 103.5, held.clone()));
    l.control.set_press_tracking(true, false, true);
    let log = l.run_loop(6.0, Vec::new());
    assert!(reads(&log, "layer", 4.0, 6.0).len() as f64 / 2.0 > 50.0); // still read fast
    let events = l.events.lock().unwrap().clone();
    let quiet: Vec<f64> = events
        .iter()
        .filter(|(k, t, _)| *k == "state" && (104.0..106.0).contains(t))
        .map(|(_, t, _)| *t)
        .collect();
    assert!(quiet.len() as f64 <= 2.0 / RESEND + 1.0, "{}", quiet.len()); // but sent ~5 times a second
    assert!(max(quiet.windows(2).map(|w| w[1] - w[0])) <= RESEND + HELD_IDLE + 0.01);
    // A key pressed and let go reaches the host at the first read that sees it.
    let held: Vec<(u8, u8)> = held.into_iter().collect();
    let down = events
        .iter()
        .find(|(k, _, p)| *k == "pressed" && p.as_ref() == Some(&held))
        .unwrap()
        .1;
    assert!(down - 103.0 < HELD_IDLE + 0.01, "{down}");
    let up = events
        .iter()
        .find(|(k, t, p)| *k == "pressed" && *t > down && p.as_ref() == Some(&Vec::new()))
        .unwrap()
        .1;
    assert!(up - 103.5 < FAST + 0.01, "{up}");
}

#[test]
fn the_first_state_after_a_layout_read_goes_at_once() {
    let mut l = ReadLoop::new();
    l.control.set_press_tracking(false, false, true);
    let control = l.control.clone();
    l.run_loop(3.0, vec![(2.0, Box::new(move || control.refresh()))]);
    let events = l.events.lock().unwrap().clone();
    let profile_done = 102.0 + PROFILE;
    // Right after the refreshed profile, a state goes out though nothing changed.
    assert!(
        events
            .iter()
            .any(|(k, t, _)| *k == "state" && (profile_done..profile_done + 0.02).contains(t))
    );
}

#[test]
fn pointing_is_read_every_frame_while_it_moves_and_slower_at_rest() {
    use keybard_overlay_core::worker::POINTING_IDLE;
    let mut l = ReadLoop::new();
    l.rolling = Some((103.0, 104.0));
    l.control.set_press_tracking(false, false, false);
    l.control.set_pointing_tracking(true, false);
    let log = l.run_loop(8.0, Vec::new());
    let rate = |a: f64, b: f64| reads(&log, "pointing", a, b).len() as f64 / (b - a);
    assert!(
        (rate(1.5, 3.0) - 1.0 / POINTING_IDLE).abs() <= 3.0,
        "{}",
        rate(1.5, 3.0)
    ); // at rest: ~20/s
    assert!(rate(3.1, 4.0) > 50.0, "{}", rate(3.1, 4.0)); // rolling: ~60/s
    let first = reads(&log, "pointing", 3.0, 4.0)[0];
    assert!(first - 103.0 <= POINTING_IDLE + 0.01); // noticed within 50 ms
    assert!(rate(4.1, 4.9) > 50.0); // still fast for a second
    assert!((rate(5.5, 8.0) - 1.0 / POINTING_IDLE).abs() <= 3.0); // then at rest again
}
