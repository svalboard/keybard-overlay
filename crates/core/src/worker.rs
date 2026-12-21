//! One HID owner per board; read the board profile before publishing live layer state.
//! Port of `keybard_host/device/worker.py`.
//!
//! [`DeviceWorker::spawn`] runs [`run_loop`] on its own thread. The loop itself is a plain
//! function over a [`LoopEnv`], so tests drive it with a fake backend, reader, clock and wait.

use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::app_rules::AppSender;
use crate::hid::{DeviceInfo, HidBackend, HidIo};
use crate::model::Profile;
use crate::protocol::{
    APP_STATUS_NOT_USB_HALF, BoardReader, DEFAULT_LAYER_STATE_FLAG, Error, LayerSnapshot,
    POINTING_MOTION_FLAG2, POINTING_MOTION_READERS_FLAG2, SvalReader, candidates,
};
use crate::schedule::PollScheduler;
use crate::site_rules::site_rules;

/// Seconds on one process-wide monotonic clock (Python's `time.monotonic`). The worker
/// stamps held keys with it, so the host can compare against the same clock.
pub fn monotonic() -> f64 {
    crate::server::monotonic()
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Whether a pointing read shows motion, a touch, or Velocity Scroll held.
pub fn moving(motion: &Value) -> bool {
    if truthy(motion.get("velocityScroll").and_then(|v| v.get("held"))) {
        return true;
    }
    ["left", "right"].iter().any(|side| {
        let Some(hand) = motion.get(*side) else {
            return false;
        };
        ["dx", "dy", "touchValid", "fingers", "contacts"]
            .iter()
            .any(|key| truthy(hand.get(*key)))
    })
}

/// What the worker reports, in the order it happens.
#[derive(Clone, Debug, PartialEq)]
pub enum WorkerEvent {
    Profile(Profile),
    State(LayerSnapshot),
    /// The held keys read under plan `generation`; None when the board can't read its matrix.
    Pressed {
        generation: u64,
        positions: Option<Vec<(u8, u8)>>,
        sampled_at: f64,
    },
    Status(String),
    /// Each hand's pointing motion (POINTING_MOTION, a read), only while the overlay draws pointing.
    Pointing(Value),
}

/// About 60 reads a second; the firmware counts motion only while someone reads within 1.5 s.
pub const POINTING_INTERVAL: f64 = 0.016;
/// After [`POINTING_SETTLE`] seconds without motion or a touch, about 20 reads a second until the
/// next: the first movement after a rest is drawn up to 50 ms later, and nothing is lost (the
/// board adds up the motion between reads). Reading 60 times a second while nothing moves was
/// the largest part of the Overlay's CPU use at rest.
pub const POINTING_IDLE: f64 = 0.05;
pub const POINTING_SETTLE: f64 = 1.0;
/// A layer state or held keys the same as last sent go to the host again only this often: it
/// blanks a board after 0.6 s without a layer state and drops held keys after 0.5 s. Sending
/// every read (about 60 a second while the overlay is on screen) kept the host thread busy
/// doing nothing.
pub const RESEND: f64 = 0.2;
/// Watching only (the overlay draws no pointing): enough to tell the board is in use. Only on
/// firmware that keeps the Overlay's own motion counts, so Keybard's are never taken.
pub const WATCH_INTERVAL: f64 = 0.25;
/// How often to look again for a pointing module the board didn't know yet (one 0x18 read).
pub const SETTLE_INTERVAL: f64 = 1.0;

#[derive(Default)]
struct Flags {
    stop: bool,
    reload: bool,
    refresh: bool,
    wake: bool,
    press_enabled: bool,
    press_watch: bool,
    press_layer: bool,
    press_generation: u64,
    pointing_enabled: bool,
    pointing_watch: bool,
    expected_uid: Option<u64>,
    /// App rules: the ID of the app in front (None until the host knows it), set by the host.
    foreground: Option<u32>,
    /// While this connection's board takes APP_FOREGROUND (GET_INFO fifth feature byte).
    app_rules: bool,
    /// Site rules: (site, app ID) among the board's rules (site_rules.rs), read at connect,
    /// after a layout refresh (Keybard saved something) and every RULES_INTERVAL seconds.
    sites: Vec<(String, u32)>,
}

/// The worker's events and plans, shared between its thread and its owner.
#[derive(Default)]
pub struct WorkerControl {
    flags: Mutex<Flags>,
    changed: Condvar,
}

impl WorkerControl {
    pub fn new() -> Self {
        Self::default()
    }

    fn with<T>(&self, f: impl FnOnce(&mut Flags) -> T) -> T {
        let mut flags = self.flags.lock().unwrap_or_else(|e| e.into_inner());
        let result = f(&mut flags);
        self.changed.notify_all();
        result
    }

    fn get<T>(&self, f: impl FnOnce(&Flags) -> T) -> T {
        f(&self.flags.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// `enabled`: read motion for the overlay to draw. `watch`: otherwise read it now and
    /// then, to see the board is in use (only where the board keeps per-reader counts).
    pub fn set_pointing_tracking(&self, enabled: bool, watch: bool) {
        self.with(|f| {
            let changed = (enabled, watch) != (f.pointing_enabled, f.pointing_watch);
            f.pointing_enabled = enabled;
            f.pointing_watch = watch;
            if changed {
                f.wake = true;
            }
        });
    }

    /// `enabled`: something shows this board's held keys; read the matrix fast. `watch`: they
    /// aren't shown, but which board is in use matters; sample the matrix slowly. `layer`: the
    /// overlay shows this board's layer; read it fast. Otherwise the layer state is read about
    /// 4 times a second (schedule.rs). Returns the generation that tags the held keys read
    /// under this plan.
    pub fn set_press_tracking(&self, enabled: bool, watch: bool, layer: bool) -> u64 {
        self.with(|f| {
            f.press_enabled = enabled;
            f.press_watch = watch;
            f.press_layer = layer;
            f.press_generation += 1;
            f.wake = true;
            f.press_generation
        })
    }

    /// The app in front changed (an app ID, 0 for none). Sent at once to a board with app rules.
    pub fn set_foreground(&self, app_id: u32) {
        self.with(|f| {
            if f.foreground != Some(app_id) {
                f.foreground = Some(app_id);
                if f.app_rules {
                    f.wake = true;
                }
            }
        });
    }

    pub fn foreground(&self) -> Option<u32> {
        self.get(|f| f.foreground)
    }

    /// Whether this connection's board takes the app in front.
    pub fn app_rules(&self) -> bool {
        self.get(|f| f.app_rules)
    }

    fn set_app_rules(&self, value: bool) {
        self.with(|f| f.app_rules = value);
    }

    /// The board's site rules, as last read (empty while disconnected).
    pub fn sites(&self) -> Vec<(String, u32)> {
        self.get(|f| f.sites.clone())
    }

    fn set_sites(&self, sites: Vec<(String, u32)>) {
        self.with(|f| f.sites = sites);
    }

    pub fn stop(&self) {
        self.with(|f| {
            f.stop = true;
            f.wake = true;
        });
    }

    pub fn reload(&self) {
        self.with(|f| {
            f.reload = true;
            f.wake = true;
        });
    }

    /// Re-read the layout after an edit, keeping the board definition and the current layout on show.
    pub fn refresh(&self) {
        self.with(|f| {
            f.refresh = true;
            f.wake = true;
        });
    }

    pub fn is_stopped(&self) -> bool {
        self.get(|f| f.stop)
    }

    pub fn is_woken(&self) -> bool {
        self.get(|f| f.wake)
    }

    pub fn is_refresh_set(&self) -> bool {
        self.get(|f| f.refresh)
    }

    /// The definition UID last seen. A different one after a reconnect is new firmware on
    /// the same board (same serial): its layout is read again, as on every connect.
    pub fn expected_uid(&self) -> Option<u64> {
        self.get(|f| f.expected_uid)
    }

    /// Waits until woken or `timeout` seconds pass; returns whether it was woken.
    pub fn wait_for_wake(&self, timeout: f64) -> bool {
        self.wait_until(timeout, |f| f.wake)
    }

    /// Waits until stopped or `timeout` seconds pass; returns whether it was stopped.
    pub fn wait_for_stop(&self, timeout: f64) -> bool {
        self.wait_until(timeout, |f| f.stop)
    }

    fn wait_until(&self, timeout: f64, done: impl Fn(&Flags) -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs_f64(timeout.clamp(0.0, 1e6));
        let mut flags = self.flags.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if done(&flags) {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            flags = self
                .changed
                .wait_timeout(flags, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    fn clear_wake(&self) {
        self.with(|f| f.wake = false);
    }

    fn set_expected_uid(&self, uid: u64) {
        self.with(|f| f.expected_uid = Some(uid));
    }

    /// Takes the reload flag (clearing refresh with it), as `reload_event.is_set()` then clear.
    fn take_reload(&self) -> bool {
        self.with(|f| {
            let set = f.reload;
            if set {
                f.reload = false;
                f.refresh = false;
            }
            set
        })
    }

    fn set_reload(&self) {
        self.with(|f| f.reload = true);
    }

    fn set_refresh_flag(&self, value: bool) {
        self.with(|f| f.refresh = value);
    }

    fn press_plan(&self) -> (bool, bool, bool, u64) {
        self.get(|f| {
            (
                f.press_enabled,
                f.press_watch,
                f.press_layer,
                f.press_generation,
            )
        })
    }

    fn pointing_plan(&self) -> (bool, bool) {
        self.get(|f| (f.pointing_enabled, f.pointing_watch))
    }
}

/// Opens a reader over a newly opened device: the cancelled check is the worker's stop.
pub type OpenReader<'a> =
    dyn FnMut(Box<dyn HidIo>, Box<dyn Fn() -> bool + Send>) -> Box<dyn BoardReader> + 'a;

/// Everything the read loop touches outside itself.
pub struct LoopEnv<'a> {
    pub control: Arc<WorkerControl>,
    pub backend: &'a dyn HidBackend,
    pub selected: &'a DeviceInfo,
    pub emit: &'a dyn Fn(WorkerEvent),
    /// The read loop's clock (seconds).
    pub clock: &'a dyn Fn() -> f64,
    /// Sleeps until woken or the timeout passes (`wake_event.wait`).
    pub wait_for_wake: &'a mut dyn FnMut(f64) -> bool,
    /// Waits before a reconnect; true when stopped (`stop_event.wait`).
    pub wait_for_stop: &'a mut dyn FnMut(f64) -> bool,
    pub open_reader: &'a mut OpenReader<'a>,
}

/// The real reader: [`SvalReader`] on the process clock.
pub fn open_sval_reader(
    device: Box<dyn HidIo>,
    cancelled: Box<dyn Fn() -> bool + Send>,
) -> Box<dyn BoardReader> {
    Box::new(SvalReader::new(device).with_cancelled(cancelled))
}

fn non_empty(serial: &Option<String>) -> Option<&str> {
    serial.as_deref().filter(|s| !s.is_empty())
}

/// The worker's read loop: connect, read the profile, then the layer state, held keys and
/// pointing as the plans ask, reconnecting after failures until stopped.
pub fn run_loop(env: &mut LoopEnv<'_>) {
    let mut retry: f64 = 0.5;
    while !env.control.is_stopped() {
        match connection(env, &mut retry) {
            Err(Error::Cancelled) => return,
            Err(error) => (env.emit)(WorkerEvent::Status(format!(
                "Disconnected · {error} · retrying"
            ))),
            Ok(()) => {}
        }
        if non_empty(&env.selected.serial_number).is_none() {
            (env.emit)(WorkerEvent::Status(
                "Disconnected · no stable serial; rescan and select the device".into(),
            ));
            return;
        }
        if (env.wait_for_stop)(retry) {
            return;
        }
        retry = (retry * 2.0).min(5.0);
    }
}

/// One connection, from opening the device until stopped (Ok) or a failure (Err). The
/// device closes when the reader is dropped.
fn connection(env: &mut LoopEnv<'_>, retry: &mut f64) -> Result<(), Error> {
    let control = env.control.clone();
    let emit = env.emit;
    emit(WorkerEvent::Status("Connecting…".into()));
    let serial = non_empty(&env.selected.serial_number);
    let devices = candidates(&env.backend.enumerate().map_err(Error::Hid)?);
    let matches: Vec<&DeviceInfo> = devices
        .iter()
        .filter(|d| match serial {
            Some(serial) => d.serial_number.as_deref() == Some(serial),
            None => d.path == env.selected.path,
        })
        .collect();
    if matches.len() != 1 {
        return Err(Error::Protocol(
            "Selected Svalboard is unavailable or ambiguous".into(),
        ));
    }
    let device = env.backend.open(&matches[0].path).map_err(Error::Hid)?;
    let stopped = env.control.clone();
    let mut reader = (env.open_reader)(device, Box::new(move || stopped.is_stopped()));
    let (version, uid) = reader.info()?;
    control.set_expected_uid(uid);
    control.set_reload();
    *retry = 0.5;
    let mut sender = AppSender::new();
    control.set_app_rules(reader.app_rules());
    let result = read_loop(env, reader.as_mut(), &mut sender, version, uid);
    // The host is leaving this board (quit, Disconnect, unplugged): say no app is in front,
    // so its rules let go now rather than when the lifetime runs out. Best effort.
    if control.app_rules() && sender.sent_id.is_some() && control.is_stopped() {
        let _ = reader.app_clear();
    }
    control.set_app_rules(false);
    control.set_sites(Vec::new());
    result
}

/// How often the board's rules are read again for their sites.
pub const RULES_INTERVAL: f64 = 5.0;

/// Reads the board's rules for their sites. A failed read keeps the last ones.
fn read_sites(reader: &mut dyn BoardReader, control: &WorkerControl) -> Result<(), Error> {
    match reader.app_rules_read() {
        Ok(rules) => control.set_sites(site_rules(&rules)),
        Err(error) if error.is_protocol() => {}
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Tells the board the app in front, if it's due. Returns false once this connection should
/// stop sending: the board refuses the command, or is the half without USB.
fn send_foreground(
    reader: &mut dyn BoardReader,
    sender: &mut AppSender,
    app_id: Option<u32>,
    now: f64,
) -> Result<bool, Error> {
    let Some(id) = app_id.filter(|_| sender.due(app_id, now)) else {
        return Ok(true);
    };
    match reader.app_foreground(id) {
        Err(Error::Unsupported(_)) => Ok(false),
        Err(error) => Err(error),
        Ok((status, _, _)) if status == APP_STATUS_NOT_USB_HALF => Ok(false),
        Ok((status, _, _)) => {
            sender.sent(id, now, status == 0);
            Ok(true)
        }
    }
}

fn read_loop(
    env: &mut LoopEnv<'_>,
    reader: &mut dyn BoardReader,
    sender: &mut AppSender,
    version: u32,
    uid: u64,
) -> Result<(), Error> {
    let control = env.control.clone();
    let emit = env.emit;
    let clock = env.clock;
    let mut unavailable_generation: Option<u64> = None;
    let mut refresh_after = 0.0;
    let mut refresh_failures = 0;
    let mut pointing_next = 0.0;
    let mut pointing_supported = true;
    let mut pointing_moved = clock();
    // (what, when) last emitted; a changed one goes at once, the same one every RESEND seconds.
    let mut sent_state: (Option<LayerSnapshot>, f64) = (None, -1.0);
    let mut sent_pressed: (Option<(u64, Vec<(u8, u8)>)>, f64) = (None, -1.0);
    let mut settle_next = 0.0;
    let mut rules_next = 0.0;
    let mut schedule = PollScheduler::new(clock());
    let mut status = |message: &str| emit(WorkerEvent::Status(message.to_string()));
    while !control.is_stopped() {
        if control.take_reload() {
            // A profile read can take most of a second: a fresh layer state first, so
            // the overlay's 0.6 s staleness check (Host.tick) doesn't blank it meanwhile.
            emit(WorkerEvent::State(reader.layer_snapshot()?));
            let profile = reader.read_profile(uid, &mut status, false)?;
            reader.checkpoint()?;
            emit(WorkerEvent::Profile(profile));
            schedule.read_now(clock()); // the new layout's layer state at once
            // and sent, changed or not
            sent_state = (None, -1.0);
            sent_pressed = (None, -1.0);
            let mode = if reader.feature_flags() & DEFAULT_LAYER_STATE_FLAG != 0 {
                "automatic defaults"
            } else {
                "manual default (older firmware)"
            };
            status(&format!(
                "Connected · Sval v{version} · layout read from board; {mode}"
            ));
        } else if control.is_refresh_set() && clock() >= refresh_after {
            control.set_refresh_flag(false);
            // As before a reload; outside the match, so a protocol failure here reconnects.
            emit(WorkerEvent::State(reader.layer_snapshot()?));
            match reader.read_profile(uid, &mut |_| {}, true) {
                Err(error) if error.is_protocol() => {
                    // Usually Keybard still writing: keep the shown layout and try again shortly.
                    refresh_failures += 1;
                    if refresh_failures > 3 {
                        return Err(error);
                    }
                    status(&format!("Layout refresh deferred · {error}"));
                    refresh_after = clock() + 0.5;
                    control.set_refresh_flag(true);
                }
                Err(error) => return Err(error),
                Ok(profile) => {
                    refresh_failures = 0;
                    rules_next = 0.0;
                    reader.checkpoint()?;
                    emit(WorkerEvent::Profile(profile));
                    schedule.read_now(clock());
                    sent_state = (None, -1.0);
                    sent_pressed = (None, -1.0);
                    status(&format!(
                        "Connected · Sval v{version} · layout refreshed from board"
                    ));
                }
            }
        }
        let (enabled, watch, layer, generation) = control.press_plan();
        let now = clock();
        schedule.set_plan(enabled, watch, now, Some(layer));
        if schedule.due(now) {
            // Timed from the read's start, so round trips don't stretch the interval.
            let snapshot = reader.layer_snapshot()?;
            if sent_state.0 != Some(snapshot) || now - sent_state.1 >= RESEND {
                emit(WorkerEvent::State(snapshot));
                sent_state = (Some(snapshot), now);
            }
            let mut positions = None;
            if schedule.reads_matrix(now) && Some(generation) != unavailable_generation {
                match reader.pressed_keys() {
                    Err(Error::Unsupported(_)) => {
                        // Keep layer tracking available on firmware without matrix reads.
                        emit(WorkerEvent::Pressed {
                            generation,
                            positions: None,
                            sampled_at: monotonic(),
                        });
                        unavailable_generation = Some(generation);
                    }
                    Err(error) => return Err(error),
                    Ok(pressed) => {
                        let held: Vec<(u8, u8)> = pressed.iter().copied().collect();
                        let same = sent_pressed
                            .0
                            .as_ref()
                            .is_some_and(|(g, p)| *g == generation && *p == held);
                        if !same || now - sent_pressed.1 >= RESEND {
                            emit(WorkerEvent::Pressed {
                                generation,
                                positions: Some(held.clone()),
                                sampled_at: monotonic(),
                            });
                            sent_pressed = (Some((generation, held)), now);
                        }
                        positions = Some(pressed);
                    }
                }
            }
            schedule.done(snapshot, positions, now);
        }
        // A half that hadn't reported its pointing module at the profile read, or
        // reported none in the first 35 s (the firmware probes again until 30 s after
        // power-on): look again each second, and re-read the profile once it changes.
        if reader.pointing_watching() && !control.is_refresh_set() && clock() >= settle_next {
            settle_next = clock() + SETTLE_INTERVAL;
            if reader.pointing_settled()? {
                control.set_refresh_flag(true);
            }
        }
        let (pointing_enabled, pointing_watch) = control.pointing_plan();
        let watching = !pointing_enabled
            && pointing_watch
            && reader.feature_flags2() & POINTING_MOTION_READERS_FLAG2 != 0;
        if (pointing_enabled || watching) && pointing_supported && clock() >= pointing_next {
            let read_at = clock();
            let mut motion = None;
            match reader.pointing_motion() {
                Err(Error::Unsupported(_)) => pointing_supported = false,
                Err(error) => return Err(error),
                Ok(m) => motion = m,
            }
            if reader.feature_flags2() & POINTING_MOTION_FLAG2 == 0 {
                pointing_supported = false; // older firmware: still devices, nothing said
            }
            if let Some(motion) = motion {
                if moving(&motion) {
                    pointing_moved = read_at;
                }
                emit(WorkerEvent::Pointing(motion));
            }
            let resting = read_at - pointing_moved >= POINTING_SETTLE;
            pointing_next = read_at
                + if watching {
                    WATCH_INTERVAL
                } else if resting {
                    POINTING_IDLE
                } else {
                    POINTING_INTERVAL
                };
        }
        if control.app_rules() && clock() >= rules_next {
            rules_next = clock() + RULES_INTERVAL;
            read_sites(reader, &control)?;
        }
        if control.app_rules() && !send_foreground(reader, sender, control.foreground(), clock())? {
            control.set_app_rules(false);
        }
        // Sleep until the next read is due, or a new plan, reload, refresh or stop.
        let mut wake_at = schedule.next_at;
        if control.app_rules() {
            wake_at = wake_at.min(sender.next_at).min(rules_next);
        }
        if (pointing_enabled || watching) && pointing_supported {
            wake_at = wake_at.min(pointing_next);
        }
        if reader.pointing_watching() && !control.is_refresh_set() {
            wake_at = wake_at.min(settle_next);
        }
        if control.is_refresh_set() {
            wake_at = wake_at.min(refresh_after);
        }
        (env.wait_for_wake)((wake_at - clock()).max(0.0));
        control.clear_wake();
    }
    Ok(())
}

/// One board's reader thread.
pub struct DeviceWorker {
    control: Arc<WorkerControl>,
    finished: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl DeviceWorker {
    /// Starts reading `selected` on its own thread; events arrive through `events`.
    pub fn spawn(
        backend: Arc<dyn HidBackend>,
        selected: DeviceInfo,
        events: Box<dyn Fn(WorkerEvent) + Send>,
    ) -> DeviceWorker {
        Self::spawn_with(backend, selected, events, Box::new(open_sval_reader))
    }

    /// [`DeviceWorker::spawn`] with another reader (tests).
    pub fn spawn_with(
        backend: Arc<dyn HidBackend>,
        selected: DeviceInfo,
        events: Box<dyn Fn(WorkerEvent) + Send>,
        mut open_reader: Box<
            dyn FnMut(Box<dyn HidIo>, Box<dyn Fn() -> bool + Send>) -> Box<dyn BoardReader> + Send,
        >,
    ) -> DeviceWorker {
        let control = Arc::new(WorkerControl::new());
        let finished = Arc::new((Mutex::new(false), Condvar::new()));
        let (thread_control, thread_finished) = (control.clone(), finished.clone());
        let handle = std::thread::Builder::new()
            .name("keybard-device".into())
            .spawn(move || {
                let control = thread_control.as_ref();
                let mut wait_for_wake = |timeout: f64| control.wait_for_wake(timeout);
                let mut wait_for_stop = |timeout: f64| control.wait_for_stop(timeout);
                let loop_control = thread_control.clone();
                let mut open = |device: Box<dyn HidIo>, cancelled: Box<dyn Fn() -> bool + Send>| {
                    open_reader(device, cancelled)
                };
                let mut env = LoopEnv {
                    control: loop_control,
                    backend: backend.as_ref(),
                    selected: &selected,
                    emit: &*events,
                    clock: &monotonic,
                    wait_for_wake: &mut wait_for_wake,
                    wait_for_stop: &mut wait_for_stop,
                    open_reader: &mut open,
                };
                run_loop(&mut env);
                let (lock, cond) = &*thread_finished;
                *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                cond.notify_all();
            })
            .expect("spawn the device thread");
        DeviceWorker {
            control,
            finished,
            handle: Some(handle),
        }
    }

    pub fn control(&self) -> &Arc<WorkerControl> {
        &self.control
    }

    pub fn stop(&self) {
        self.control.stop();
    }

    pub fn reload(&self) {
        self.control.reload();
    }

    pub fn refresh(&self) {
        self.control.refresh();
    }

    pub fn set_pointing_tracking(&self, enabled: bool, watch: bool) {
        self.control.set_pointing_tracking(enabled, watch);
    }

    pub fn set_press_tracking(&self, enabled: bool, watch: bool, layer: bool) -> u64 {
        self.control.set_press_tracking(enabled, watch, layer)
    }

    pub fn expected_uid(&self) -> Option<u64> {
        self.control.expected_uid()
    }

    pub fn set_foreground(&self, app_id: u32) {
        self.control.set_foreground(app_id);
    }

    pub fn app_rules(&self) -> bool {
        self.control.app_rules()
    }

    pub fn sites(&self) -> Vec<(String, u32)> {
        self.control.sites()
    }

    pub fn is_finished(&self) -> bool {
        *self.finished.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits up to `timeout_secs` for the thread to end; true when it has.
    pub fn wait(&mut self, timeout_secs: f64) -> bool {
        let (lock, cond) = &*self.finished;
        let deadline = Instant::now() + Duration::from_secs_f64(timeout_secs.clamp(0.0, 1e6));
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !*done {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            done = cond
                .wait_timeout(done, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(done);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        true
    }
}

impl Drop for DeviceWorker {
    fn drop(&mut self) {
        // Never leave a thread holding the device: stop it. The thread ends on its own.
        self.control.stop();
    }
}
