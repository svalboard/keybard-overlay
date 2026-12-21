#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Keybard Overlay: a tray app that draws your Svalboard's keys over other windows.
//!
//! This is the app shell: start-up rules, windows, tray and menus on Tauri 2. Everything
//! that decides something (the server's origin and token rules, the read-only board
//! protocol, which board is shown, settings) is in `keybard-overlay-core`, a port of the
//! Python app in svalboard/keybard (`companion/overlay-host`).

mod diagnose;
#[cfg_attr(windows, allow(dead_code))]
mod native_menu;
#[cfg(windows)]
mod page_watch;
mod settings;
mod ui;
mod update;

use keybard_overlay_core::build_info::{build_info, build_label};
use keybard_overlay_core::handoff::{
    self, Action, KEYBARD_URL, controls_url, hand_off_default, instance_folder, running_mode,
};
use keybard_overlay_core::hid::{DeviceInfo, HidBackend};
use keybard_overlay_core::host::{Host, Reader};
use keybard_overlay_core::log::log;
use keybard_overlay_core::menus::{self, Extras, Outcome};
use keybard_overlay_core::page_health::{RendererLosses, renderer_line};
use keybard_overlay_core::server::{
    self, Assets, DirAssets, load_paranoid_page, make_server, web_base_problem,
};
use keybard_overlay_core::state::{HostState, defaults};
use keybard_overlay_core::watchdog::{self, Watchdog};
use keybard_overlay_core::worker::{DeviceWorker, WorkerEvent, monotonic};
use keybard_overlay_core::{browser, layout_math::CONTROLS_SIZE};
use keybard_overlay_platform::hid_backend::HidapiBackend;
use keybard_overlay_platform::lock::InstanceLock;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::image::Image;
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::utils::assets::AssetKey;
use tauri::webview::PageLoadEvent;
use tauri::{RunEvent, WebviewUrl, WebviewWindowBuilder, Wry};
#[cfg(not(windows))]
use tauri_plugin_autostart::ManagerExt;

/// Everything the host thread is told.
pub enum Msg {
    Worker(u64, WorkerEvent),
    /// A command the server accepted (`{"op": ...}`).
    Command(Value),
    /// A chosen menu entry, by id.
    Menu(String),
    /// The overlay page finished loading.
    Loaded(bool),
    /// The controls page: a grip, the collapse button or the ⋯ button.
    Controls(String, Option<(f64, f64)>),
    /// The colors panel changed the look.
    Appearance(Value),
    /// Another window came to the front (its keyboard layout may differ).
    Foreground,
    MenuDirty,
    /// The tray icon was right-clicked: show its menu.
    TrayMenu,
    /// A board scan on its own thread finished.
    ScanDone,
    /// The overlay's renderer crashed, was killed or stopped answering: (what, exit code).
    RendererGone(String, i64),
    /// Testing (--offscreen only): block the host thread this many seconds.
    Stall(f64),
    Quit,
}

struct Tx(Sender<Msg>);
struct Shared(Arc<Mutex<HostState>>);

/// Test runs never show a dialog or open a browser.
static QUIET: AtomicBool = AtomicBool::new(false);

/// Says why a start will not go ahead. A dialog, because the app has no window to say it in.
pub fn refuse(message: &str, title: &str, exit: bool) {
    eprintln!("{title}: {message}");
    if !QUIET.load(Ordering::Relaxed) {
        #[cfg(windows)]
        keybard_overlay_platform::windows::message_box(title, message);
    }
    if exit {
        std::process::exit(handoff::REFUSED);
    }
}

#[derive(Default)]
pub struct Args {
    port: u16,
    no_open: bool,
    assets: Option<PathBuf>,
    settings: Option<PathBuf>,
    allow_origin: Vec<String>,
    paranoid: bool,
    keybard_url: String,
    demo_pointing: bool,
    demo_velocity: bool,
    show_pointing: bool,
    diagnose: bool,
    install_gnome_extension: bool,
    // Testing.
    instance: Option<String>,
    data_dir: Option<PathBuf>,
    only_serial: Option<Vec<String>>,
    offscreen: bool,
    exit_after: Option<f64>,
    update_feed: Option<String>,
}

const USAGE: &str = "Keybard Overlay

  --port N             port to serve on (default 5178)
  --no-open            don't open Keybard in the browser at start
  --paranoid           serve Keybard Paranoid and accept no website origins
  --diagnose           print a report of the system and the boards it can see, then exit
  --install-gnome-extension
                       GNOME on Wayland: install and turn on Keybard Overlay's GNOME
                       extension, which tells it which window is in front for App Layers,
                       then exit
  --demo-pointing      review: an illustration board with pointing devices (no board needed)
  --demo-velocity      review: --demo-pointing with Velocity Scroll held
  --show-pointing      review: turn on Show pointing devices for this run, without saving it

Testing:
  --assets DIR         serve this Keybard web build instead of the bundled one
  --settings FILE      preferences file
  --instance NAME      run as a separate Keybard Overlay with its own settings, lock and
                       browser data (under Keybard Host <name>), alongside an installed
                       one; use with --port and --no-open
  --data-dir DIR       folder for settings, the lock and browser data
  --allow-origin URL   extra hosted Keybard origin allowed to use the API
  --keybard-url URL    Keybard page that Open Keybard opens
  --only-serial S      open only boards with this USB serial (repeatable; 'none' opens none)
  --only-board S       the same as --only-serial (the Python app's name)
  --offscreen          keep every window off-screen; no dialogs, no browser
  --exit-after S       quit after S seconds
  --update-feed URL    read updates from this feed
";

fn parse_args() -> Args {
    let mut a = Args {
        port: 5178,
        keybard_url: KEYBARD_URL.to_string(),
        ..Args::default()
    };
    let mut it = std::env::args().skip(1);
    let fail = |message: String| -> ! {
        eprintln!("{message}\n\n{USAGE}");
        std::process::exit(2)
    };
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .unwrap_or_else(|| fail(format!("{name} needs a value")))
        };
        match arg.as_str() {
            "--port" => {
                a.port = value("--port")
                    .parse()
                    .unwrap_or_else(|_| fail("--port needs a number".into()))
            }
            "--no-open" => a.no_open = true,
            "--assets" => a.assets = Some(value("--assets").into()),
            "--settings" => a.settings = Some(value("--settings").into()),
            "--data-dir" => a.data_dir = Some(value("--data-dir").into()),
            "--allow-origin" => a.allow_origin.push(value("--allow-origin")),
            "--paranoid" => a.paranoid = true,
            "--keybard-url" => a.keybard_url = value("--keybard-url"),
            "--demo-pointing" => a.demo_pointing = true,
            "--demo-velocity" => a.demo_velocity = true,
            "--show-pointing" => a.show_pointing = true,
            "--diagnose" => a.diagnose = true,
            "--install-gnome-extension" => a.install_gnome_extension = true,
            "--instance" => a.instance = Some(value("--instance")),
            "--only-serial" | "--only-board" => {
                let serial = value(&arg);
                a.only_serial.get_or_insert_default().push(serial)
            }
            "--offscreen" => a.offscreen = true,
            "--exit-after" => a.exit_after = value("--exit-after").parse().ok(),
            "--update-feed" => a.update_feed = Some(value("--update-feed")),
            "--help" | "-h" => {
                println!("{USAGE}");
                std::process::exit(0)
            }
            other => fail(format!("Unknown argument {other}")),
        }
    }
    if a.paranoid && !a.allow_origin.is_empty() {
        fail("--paranoid accepts no extra origins".into());
    }
    if let Err(e) = instance_folder(a.instance.as_deref()) {
        fail(e);
    }
    a
}

/// 'Keybard Host' is the app's earlier name. It names the settings folder and the lock, so
/// keep it: settings carry over, and the Python app and this one never run at once.
/// (Qt's AppLocalDataLocation for an app named "Keybard Host" with no organization.)
fn default_data_dir(instance: Option<&str>) -> PathBuf {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let base = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        var("XDG_DATA_HOME").or_else(|| var("HOME").map(|home| home.join(".local/share")))
    };
    // A test instance (--instance) has a folder of its own beside the installed one's.
    let name = instance_folder(instance).unwrap_or_else(|_| "Keybard Host".to_string());
    base.unwrap_or_else(std::env::temp_dir).join(name)
}

/// Watches the window (main) thread and the host thread from a thread of its own; writes every
/// thread's stack to overlay.log when either stops answering (core `watchdog`).
struct Watched {
    main: Arc<Watchdog>,
    host: Arc<Watchdog>,
}

/// How long a quit asked for by another start may take before the app ends itself.
const QUIT_BACKSTOP: Duration = Duration::from_secs(8);

/// A newer start asked this one to quit (the hand-off). The host thread ends the app, but a host
/// thread that is stuck never would, and the other start, waiting 10 s for the lock, would give
/// up. So the app also ends itself from here once the backstop runs out. Boards are only ever
/// read, so ending without the host's goodbye loses nothing.
fn quit_backstop() {
    static ARMED: AtomicBool = AtomicBool::new(false);
    if ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("quit-backstop".into())
        .spawn(|| {
            std::thread::sleep(QUIT_BACKSTOP);
            log(&format!(
                "Asked to quit, and the host thread hadn't ended the app after {} s: ending it now",
                QUIT_BACKSTOP.as_secs()
            ));
            std::process::exit(0);
        });
}

fn start_watchdog(app: tauri::AppHandle) -> Watched {
    let now = monotonic();
    let watched = Watched {
        main: Arc::new(Watchdog::new(now)),
        host: Arc::new(Watchdog::new(now)),
    };
    let (main, host) = (watched.main.clone(), watched.host.clone());
    let _ = std::thread::Builder::new()
        .name("watchdog".into())
        .spawn(move || {
            let me = keybard_overlay_platform::stacks::current_thread();
            // One beat waits on the window thread at a time: a blocked thread doesn't pile them up.
            let waiting = Arc::new(AtomicBool::new(false));
            let mut checked_at = monotonic();
            loop {
                std::thread::sleep(Duration::from_secs_f64(watchdog::BEAT));
                if !waiting.swap(true, Ordering::SeqCst) {
                    let (dog, waiting) = (main.clone(), waiting.clone());
                    let posted = app.run_on_main_thread(move || {
                        dog.beat(monotonic());
                        waiting.store(false, Ordering::SeqCst);
                    });
                    if posted.is_err() {
                        return; // the app is ending
                    }
                }
                let now = monotonic();
                if now - checked_at < watchdog::CHECK {
                    continue;
                }
                checked_at = now;
                for (dog, thread) in [
                    (&main, "window thread (main)"),
                    (&host, "host thread (keybard-host)"),
                ] {
                    if let Some(report) = dog.check(now) {
                        log(&watchdog::report_line(thread, report, &|| {
                            keybard_overlay_platform::stacks::all(&[me])
                        }));
                    }
                }
            }
        });
    watched
}

/// The Keybard web build inside the program, under a folder of Tauri's embedded files.
struct Embedded {
    resolver: tauri::AssetResolver<Wry>,
    folder: &'static str,
}

impl Assets for Embedded {
    fn read(&self, rel: &str) -> Option<Vec<u8>> {
        self.resolver
            .get(format!("{}/{rel}", self.folder))
            .map(|asset| asset.bytes)
    }
}

fn open_paranoid(url: &str, folder: &Path) {
    if QUIET.load(Ordering::Relaxed) {
        eprintln!("[open-paranoid] {url} (not opened: test run)");
    } else if !browser::open_contained(url, &folder.join("paranoid-browser-profile")) {
        refuse(
            "Keybard Paranoid needs Google Chrome or Microsoft Edge, which were not found. Nothing was opened.",
            "Keybard Overlay (paranoid mode)",
            false,
        );
    }
}

fn open_browser(url: &str) {
    if QUIET.load(Ordering::Relaxed) {
        eprintln!("[open] {url} (not opened: test run)");
    } else {
        let _ = open::that_detached(url);
    }
}

fn tray_icon() -> Image<'static> {
    // The Svalboard glyph in whichever color contrasts with the taskbar.
    let bytes: &[u8] = if keybard_overlay_platform::taskbar_is_light() {
        include_bytes!("../icons/tray-on-light.png")
    } else {
        include_bytes!("../icons/tray-on-dark.png")
    };
    Image::from_bytes(bytes).expect("tray icon")
}

/// Extra page script for the web views of macOS and Linux; nothing on Windows, where the
/// overlay page runs exactly as Keybard wrote it. The page tells the app every two seconds that
/// it is alive, so the app can load it again if the web view has dropped it.
#[cfg(not(windows))]
const WEBKIT_SCRIPT: &str = "setInterval(() => { fetch('/api/host/state?alive=1', { cache: 'no-store' }).catch(() => {}); }, 2000);";
#[cfg(windows)]
const WEBKIT_SCRIPT: &str = "";

/// Whether the app starts at login.
fn login_item_on(app: &tauri::AppHandle) -> bool {
    #[cfg(windows)]
    {
        keybard_overlay_platform::windows::login_item(&app.package_info().name).is_some()
    }
    #[cfg(not(windows))]
    {
        app.autolaunch().is_enabled().unwrap_or(false)
    }
}

/// Turns starting at login on or off. Started at login, the app stays in the tray: no browser
/// tab each morning.
fn set_login_item(app: &tauri::AppHandle, on: bool) {
    #[cfg(windows)]
    {
        use keybard_overlay_platform::windows::{login_command, set_login_item};
        let command = std::env::current_exe()
            .ok()
            .map(|exe| login_command(&exe, &["--no-open"]));
        set_login_item(&app.package_info().name, command.as_deref().filter(|_| on));
    }
    #[cfg(not(windows))]
    {
        let launcher = app.autolaunch();
        let _ = if on {
            launcher.enable()
        } else {
            launcher.disable()
        };
    }
}

/// macOS: the keyboard layout selected in the menu bar. Text Input Sources answers on the
/// main thread only, so the read is sent there and waited for briefly.
#[cfg(target_os = "macos")]
struct MacLayout(tauri::AppHandle);

#[cfg(target_os = "macos")]
impl keybard_overlay_core::keyboard_layout::LayoutSource for MacLayout {
    fn read(&mut self) -> Result<Option<Value>, String> {
        let (tx, rx) = mpsc::channel();
        self.0
            .run_on_main_thread(move || {
                let _ = tx.send(keybard_overlay_platform::macos::current_input_source());
            })
            .map_err(|e| e.to_string())?;
        Ok(match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(Some((id, name))) => Some(keybard_overlay_core::keyboard_layout::mac_reading(
                &id,
                name.as_deref(),
            )),
            // No answer in time (the app is still starting) or no source: keep the last reading.
            _ => None,
        })
    }
}

fn layout_reader(app: &tauri::AppHandle) -> keybard_overlay_core::keyboard_layout::LayoutReader {
    #[cfg(target_os = "macos")]
    {
        keybard_overlay_core::keyboard_layout::LayoutReader::with_source(Box::new(MacLayout(
            app.clone(),
        )))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        keybard_overlay_platform::layout_reader()
    }
}

/// The menus' Turn on App Layers for GNOME: off the host thread, then says how it went.
fn turn_on_gnome() {
    #[cfg(target_os = "linux")]
    std::thread::spawn(|| {
        let mut focus = keybard_overlay_platform::gnome::GnomeFocus::new();
        let (ok, message) = keybard_overlay_platform::gnome::install(Some(&mut focus));
        log(&format!("app rules: {message}"));
        if !QUIET.load(Ordering::Relaxed) {
            keybard_overlay_platform::unix::notify("Keybard Overlay", &message, !ok);
        }
    });
}

#[tauri::command]
fn controls(
    window: tauri::WebviewWindow,
    action: String,
    at: Option<(f64, f64)>,
    tx: tauri::State<'_, Tx>,
) {
    if window.label() == "controls" {
        let _ = tx.0.send(Msg::Controls(action, at));
    }
}

#[tauri::command]
fn colors_get(
    window: tauri::WebviewWindow,
    shared: tauri::State<'_, Shared>,
) -> Result<Value, String> {
    if window.label() != "colors" {
        return Err("not allowed".into());
    }
    let appearance = shared.0.lock().unwrap().config["appearance"].clone();
    Ok(json!({"appearance": appearance, "defaults": defaults()["appearance"]}))
}

#[tauri::command]
fn colors_set(window: tauri::WebviewWindow, appearance: Value, tx: tauri::State<'_, Tx>) {
    if window.label() == "colors" {
        let _ = tx.0.send(Msg::Appearance(appearance));
    }
}

fn main() {
    // Linux: the overlay window under X11 (XWayland on Wayland) unless GDK_BACKEND is set.
    #[cfg(target_os = "linux")]
    if keybard_overlay_core::modifiers::wants_x11_backend(&|name| std::env::var(name).ok()) {
        // SAFETY: the first thing main does, before any other thread exists.
        unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    }
    let started = Instant::now();
    keybard_overlay_platform::stacks::mark_main_thread();
    let args = parse_args();
    QUIET.store(args.offscreen, Ordering::Relaxed);
    if args.install_gnome_extension {
        #[cfg(windows)]
        keybard_overlay_platform::windows::attach_parent_console();
        #[cfg(target_os = "linux")]
        let (ok, message) = keybard_overlay_platform::gnome::install(None);
        #[cfg(not(target_os = "linux"))]
        let (ok, message) = (
            false,
            "GNOME extensions are for GNOME on Linux.".to_string(),
        );
        println!("{message}");
        std::process::exit(if ok { 0 } else { 1 });
    }
    let context = tauri::generate_context!();
    let embedded = |path: &str| {
        context
            .assets()
            .get(&AssetKey::from(path))
            .map(|bytes| bytes.into_owned())
    };

    // Which release this is and which Keybard it serves: build.json, written when the app is
    // packaged. A folder given with --assets has its own beside it, or is a development build.
    let build = match &args.assets {
        Some(dir) => build_info(&dir.parent().unwrap_or(dir).join("build.json")),
        None => {
            let file = std::env::temp_dir()
                .join(format!("keybard-overlay-build-{}.json", std::process::id()));
            let _ = std::fs::write(&file, embedded("build.json").unwrap_or_default());
            let info = build_info(&file);
            let _ = std::fs::remove_file(&file);
            info
        }
    };
    if args.diagnose {
        #[cfg(windows)]
        keybard_overlay_platform::windows::attach_parent_console();
        print!("{}", diagnose::report(&build, args.only_serial.as_deref()));
        return;
    }

    let folder = args
        .data_dir
        .clone()
        .unwrap_or_else(|| default_data_dir(args.instance.as_deref()));
    let _ = std::fs::create_dir_all(&folder);
    let lock_path = folder.join("host.lock");
    let url = format!("http://127.0.0.1:{}/", args.port);
    let mut lock = InstanceLock::try_lock(&lock_path);
    if lock.is_none() {
        if args.paranoid {
            // Never hand a paranoid start over to a normal Overlay that trusts websites.
            if running_mode(&url) != Some(true) {
                return refuse(
                    &format!(
                        "Another Keybard Overlay is already running and could not be confirmed to be in paranoid mode on port {}. Quit it from the tray icon, then start paranoid mode again.",
                        args.port
                    ),
                    "Keybard Overlay (paranoid mode)",
                    false,
                );
            }
            return open_paranoid(&url, &folder);
        }
        // A paranoid Overlay only ever opens in the contained browser profile.
        if running_mode(&url) == Some(true) {
            return open_paranoid(&url, &folder);
        }
        // Another normal Overlay holds the lock: same build, show its controls; another
        // build (the Python app, or another version of this one), ask it to quit.
        let outcome = hand_off_default(&url, &build, || {
            lock = InstanceLock::try_lock(&lock_path);
            lock.is_some()
        });
        match outcome.action {
            Action::Open => return open_browser(&controls_url(false, &url, &args.keybard_url)),
            Action::Refuse => return refuse(&outcome.message, "Keybard Overlay", true),
            // The old one quit and this start now holds the lock.
            Action::Start => {}
        }
    }
    // Held until the app quits; released by the host thread once the boards are let go.
    let lock = Arc::new(Mutex::new(lock));

    // The web build must be there and loadable from the server's root: a blank overlay with
    // no word why is worse than not starting.
    let index = match &args.assets {
        Some(dir) => std::fs::read(dir.join("index.html")).ok(),
        None => embedded(if args.paranoid {
            "web-paranoid/index.html"
        } else {
            "web/index.html"
        }),
    };
    let Some(index) = index else {
        return refuse(
            "Keybard Overlay will not start: its Keybard web build is missing.",
            "Keybard Overlay",
            true,
        );
    };
    if !args.paranoid
        && let Some(problem) = web_base_problem(&String::from_utf8_lossy(&index))
    {
        return refuse(
            &format!("Keybard Overlay will not start: {problem}."),
            "Keybard Overlay",
            true,
        );
    }

    // overlay.log: a trace of the overlay's health that outlives the console.
    keybard_overlay_core::log::set_file(Some(&folder.join("overlay.log")));
    log(&format!(
        "Keybard Overlay started: {}",
        build_label(Some(&build))
    ));

    let state = Arc::new(Mutex::new(HostState::new(
        args.settings
            .clone()
            .unwrap_or(folder.join("preferences.json")),
    )));
    if args.show_pointing {
        state.lock().unwrap().config["showPointing"] = json!(true);
    }
    let (tx, rx) = mpsc::channel::<Msg>();
    let rx = Mutex::new(Some(rx));
    // A test run's browser data stays in its own folder (--data-dir, --instance).
    let webview_data =
        (args.data_dir.is_some() || args.instance.is_some()).then(|| folder.join("webview"));

    let (state_s, tx_s, build_s, folder_s) =
        (state.clone(), tx.clone(), build.clone(), folder.clone());
    let lock_s = lock.clone();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            // Started at login, the Overlay stays in the tray: no browser tab each morning.
            Some(vec!["--no-open"]),
        ))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(Tx(tx.clone()))
        .manage(Shared(state.clone()))
        .invoke_handler(tauri::generate_handler![controls, colors_get, colors_set])
        .setup(move |app| {
            let (state, tx, build, folder, lock) = (state_s, tx_s, build_s, folder_s, lock_s);
            let handle = app.handle().clone();
            // macOS: never napped. A napping app's timers run late, the overlay page hears nothing
            // for a while and blanks itself.
            #[cfg(target_os = "macos")]
            keybard_overlay_platform::macos::stay_awake();
            // macOS: a menu bar app, with no Dock icon and no app menu.
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            // The server: the bundled web build (or --assets), the exact origins, the token.
            let assets: Arc<dyn Assets> = match &args.assets {
                Some(dir) => Arc::new(DirAssets::new(dir.canonicalize()?)),
                None => Arc::new(Embedded {
                    resolver: app.asset_resolver(),
                    folder: if args.paranoid { "web-paranoid" } else { "web" },
                }),
            };
            let page = if args.paranoid {
                match load_paranoid_page(assets.as_ref()) {
                    Ok(page) => Some(page),
                    Err(e) => {
                        refuse(
                            &format!("Paranoid mode will not start: {e}."),
                            "Keybard Overlay (paranoid mode)",
                            true,
                        );
                        unreachable!()
                    }
                }
            } else {
                None
            };
            // Paranoid mode trusts no website, only the Keybard this app serves itself.
            let origins = if args.paranoid {
                Vec::new()
            } else {
                server::remote_origins()
                    .into_iter()
                    .chain(args.allow_origin.iter().cloned())
                    .collect()
            };
            let dispatch_tx = tx.clone();
            let dispatch = Arc::new(move |value: Value| {
                if value["op"] == "quit" {
                    quit_backstop();
                }
                let _ = dispatch_tx.send(Msg::Command(value));
            });
            let http = match make_server(
                state.clone(),
                assets,
                dispatch,
                args.port,
                origins,
                args.paranoid,
                page,
                build.clone(),
            ) {
                Ok(server) => server,
                Err(e) => {
                    refuse(
                        &format!(
                            "Keybard Overlay will not start: port {} is in use ({e}).",
                            args.port
                        ),
                        "Keybard Overlay",
                        true,
                    );
                    unreachable!()
                }
            };
            // App rules: the app in front and the apps with windows, for Keybard's app picker.
            let apps_source = std::sync::Mutex::new(keybard_overlay_platform::app_source());
            http.set_apps(Arc::new(move || {
                let mut source = apps_source.lock().unwrap_or_else(|e| e.into_inner());
                keybard_overlay_core::app_rules::apps_snapshot(
                    source.as_mut(),
                    keybard_overlay_core::app_rules::platform_name(),
                )
            }));
            // GNOME on Wayland: Keybard's App Layers panel can turn on the extension (gnome.rs).
            #[cfg(target_os = "linux")]
            let gnome_session = keybard_overlay_platform::gnome::is_gnome_wayland();
            #[cfg(not(target_os = "linux"))]
            let gnome_session = false;
            #[cfg(target_os = "linux")]
            if gnome_session {
                let focus = Arc::new(Mutex::new(keybard_overlay_platform::gnome::GnomeFocus::new()));
                http.set_gnome_install(Arc::new(move || {
                    let mut focus = focus.lock().unwrap_or_else(|e| e.into_inner());
                    let (ok, message) = keybard_overlay_platform::gnome::install(Some(&mut focus));
                    log(&format!("app rules: {message}"));
                    (ok, message)
                }));
            }
            http.serve(4);
            let url = format!("http://127.0.0.1:{}/", http.port());
            eprintln!(
                "[startup] serving {url} after {} ms",
                started.elapsed().as_millis()
            );

            // The overlay: frameless, transparent, always on top, never focused, click-through.
            // It shows only this app's own Keybard build and can navigate nowhere else.
            let prefix = url.clone();
            let loaded_tx = tx.clone();
            let mut overlay = WebviewWindowBuilder::new(
                app,
                "overlay",
                WebviewUrl::External(format!("{url}?hostOverlay=1").parse()?),
            )
            .title("Keybard · Overlay")
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false)
            .focusable(false)
            .resizable(false)
            .shadow(false)
            .visible(false)
            .inner_size(1050.0, 330.0)
            .position(-32000.0, -32000.0)
            .initialization_script("window.__keybardNativeState = true;")
            .initialization_script(WEBKIT_SCRIPT)
            .on_navigation(move |target| target.as_str().starts_with(&prefix))
            .on_page_load(move |_window, payload| {
                if payload.event() == PageLoadEvent::Finished {
                    eprintln!(
                        "[startup] overlay page loaded after {} ms",
                        started.elapsed().as_millis()
                    );
                    let _ = loaded_tx.send(Msg::Loaded(true));
                }
            });
            // The controls: a separate small window that takes clicks, since the overlay passes
            // every click through to the window underneath.
            let mut controls = WebviewWindowBuilder::new(
                app,
                "controls",
                WebviewUrl::App("ui/controls.html".into()),
            )
            .title("Keybard · Overlay controls")
            .decorations(false)
            .transparent(true)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false)
            .focusable(false)
            // Linux: GTK sizes a fixed-size window from its content (200 x 200 for a web view) and
            // ignores the size asked for, so there the window stays resizable. It has no frame to drag.
            .resizable(cfg!(target_os = "linux"))
            .shadow(false)
            .visible(false)
            .inner_size(CONTROLS_SIZE.width as f64, CONTROLS_SIZE.height as f64)
            // Smaller than Windows lets a window be by default: say so, or it grows.
            .min_inner_size(CONTROLS_SIZE.width as f64, CONTROLS_SIZE.height as f64)
            .position(-32000.0, -32000.0);
            if let Some(dir) = &webview_data {
                overlay = overlay.data_directory(dir.clone());
                controls = controls.data_directory(dir.clone());
            }
            // macOS: on every Space, so the overlay doesn't stay behind on the desktop it started on.
            #[cfg(target_os = "macos")]
            {
                overlay = overlay.visible_on_all_workspaces(true);
                controls = controls.visible_on_all_workspaces(true);
            }
            let overlay = overlay.build()?;
            let controls = controls.build()?;
            // Windows: a lost renderer loads again; the page's warnings and errors go to overlay.log.
            #[cfg(windows)]
            {
                let watch_tx = tx.clone();
                let _ = overlay.with_webview(move |view| {
                    if let Ok(core) = unsafe { view.controller().CoreWebView2() } {
                        page_watch::watch(core, watch_tx);
                    }
                });
            }
            // Linux: a renderer that crashed or was killed loads again.
            #[cfg(target_os = "linux")]
            {
                let watch_tx = tx.clone();
                let _ = overlay.with_webview(move |view| {
                    use webkit2gtk::WebViewExt;
                    view.inner().connect_web_process_terminated(move |_, reason| {
                        let _ = watch_tx.send(Msg::RendererGone(format!("{reason:?}"), -1));
                    });
                });
            }
            // The window thread and the host thread are watched for hangs from here on.
            let watched = start_watchdog(handle.clone());
            // Linux: the window library can only do this once the window is on screen (it fails
            // outright before), so there it follows the first show.
            #[cfg(not(target_os = "linux"))]
            overlay.set_ignore_cursor_events(true)?;

            // The tray icon. Its menu comes from the host; a double click opens Keybard.
            let (menu_tx, click_tx) = (tx.clone(), tx.clone());
            let tray = TrayIconBuilder::with_id("main")
                .icon(tray_icon())
                // macOS tints a template image for a light or dark menu bar itself.
                .icon_as_template(cfg!(target_os = "macos"))
                .tooltip(build_label(Some(&build)))
                // A menu bar icon opens its menu on a plain click; a Windows tray icon on a right click.
                .show_menu_on_left_click(cfg!(target_os = "macos"))
                .on_tray_icon_event(move |_tray, event| match event {
                    TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    } => drop(click_tx.send(Msg::Menu("open".into()))),
                    TrayIconEvent::Click {
                        button: MouseButton::Right,
                        button_state: MouseButtonState::Up,
                        ..
                    } => drop(click_tx.send(Msg::TrayMenu)),
                    _ => {}
                })
                .build(app)?;
            app.on_menu_event(move |_app, event| {
                let _ = menu_tx.send(Msg::Menu(event.id().as_ref().to_string()));
            });

            // Another window coming to the front may bring another keyboard layout.
            #[cfg(windows)]
            {
                let hook_tx = tx.clone();
                let hook = keybard_overlay_platform::windows::ForegroundHook::install(move || {
                    let _ = hook_tx.send(Msg::Foreground);
                });
                // Lives as long as the app, on this (the UI) thread.
                std::mem::forget(hook);
            }

            let updater = update::Updater::new(
                handle.clone(),
                tx.clone(),
                &build,
                folder.join("overlay-app.json"),
                args.update_feed.clone(),
                args.paranoid,
            );
            // A test instance (--instance) never updates the installed program on its own.
            if let Some(updater) = &updater
                && ((!args.offscreen && args.instance.is_none()) || args.update_feed.is_some())
            {
                updater.check_daily();
            }

            // Boards: every Svalboard, or only the serials named for a test.
            let backend: Arc<dyn HidBackend> = Arc::new(HidapiBackend::new());
            let only = args.only_serial.clone();
            let enumerate_backend = backend.clone();
            let enumerate = Box::new(move || -> Result<Vec<DeviceInfo>, String> {
                let mut found = enumerate_backend.enumerate()?;
                if let Some(only) = &only {
                    found.retain(|d| d.serial_number.as_ref().is_some_and(|s| only.contains(s)));
                }
                Ok(found)
            });
            let spawn_tx = tx.clone();
            let spawn = Box::new(move |device: &DeviceInfo, id: u64| -> Box<dyn Reader> {
                let events = spawn_tx.clone();
                Box::new(DeviceWorker::spawn(
                    backend.clone(),
                    device.clone(),
                    Box::new(move |event| {
                        let _ = events.send(Msg::Worker(id, event));
                    }),
                ))
            });

            let ui = ui::TauriUi::new(
                handle.clone(),
                overlay.clone(),
                controls.clone(),
                tx.clone(),
                args.offscreen,
                folder.join("paranoid-browser-profile"),
                webview_data.clone(),
            );
            let mut host = Host::new(
                ui,
                state.clone(),
                url.clone(),
                args.paranoid,
                spawn,
                enumerate,
                Box::new(monotonic),
                keybard_overlay_platform::modifier_source(),
                layout_reader(&handle),
                cfg!(windows),
            );
            host.keybard_url = args.keybard_url.clone();
            host.gnome_session = gnome_session;
            // Listing HID devices takes about 0.1 s, and a device that doesn't answer (seen after the
            // computer wakes) can hold it up for seconds or more: never on the host thread.
            let scan_tx = tx.clone();
            let scan_tx = Mutex::new(scan_tx);
            host.scan_in_background(
                Arc::new(move || {
                    let _ = scan_tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::ScanDone);
                }),
                Box::new(|| keybard_overlay_platform::stacks::named("board-scan")),
            );
            // App rules: which app is in front, for boards that take it.
            host.app_source = Some(keybard_overlay_platform::app_source());
            // Site rules: the browser's address, read only while a board has a site rule.
            host.site_watcher = Some(keybard_overlay_platform::site_watcher());

            // Test runs are driven from standard input: `menu <id>` chooses a menu entry, since
            // no test may open a real menu (it would take the focus).
            if args.offscreen {
                let tx = tx.clone();
                let main_thread = handle.clone();
                std::thread::spawn(move || {
                    for line in std::io::stdin().lines().map_while(Result::ok) {
                        match line.trim().split_once(' ') {
                            Some(("menu", id)) => drop(tx.send(Msg::Menu(id.to_string()))),
                            // The watchdog's tests: hold a thread up this many seconds.
                            Some(("stall-main", secs)) => {
                                let secs = secs.parse().unwrap_or(0.0);
                                let _ = main_thread.run_on_main_thread(move || {
                                    std::thread::sleep(Duration::from_secs_f64(secs));
                                });
                            }
                            Some(("stall-host", secs)) => {
                                drop(tx.send(Msg::Stall(secs.parse().unwrap_or(0.0))))
                            }
                            _ if line.trim() == "tray" => drop(tx.send(Msg::TrayMenu)),
                            _ if line.trim() == "quit" => drop(tx.send(Msg::Quit)),
                            _ => {}
                        }
                    }
                });
            }
            if let Some(secs) = args.exit_after {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_secs_f64(secs));
                    let _ = tx.send(Msg::Quit);
                });
            }

            #[cfg(windows)]
            let menu_choice_tx = tx.clone();
            let rx = rx.lock().unwrap().take().expect("setup runs once");
            let (demo, velocity, no_open, offscreen, paranoid, instance) = (
                args.demo_pointing || args.demo_velocity,
                args.demo_velocity,
                args.no_open,
                args.offscreen,
                args.paranoid,
                args.instance.is_some(),
            );
            // GNOME on Wayland: bring an older copy of the extension up to the bundled one, and say
            // in the log when App Layers can't see the window in front.
            #[cfg(target_os = "linux")]
            if gnome_session {
                std::thread::spawn(|| {
                    if let Some(line) = keybard_overlay_platform::gnome::update_installed() {
                        log(&format!("app rules: {line}"));
                    }
                    std::thread::sleep(Duration::from_secs(1)); // the extension's first FocusChanged
                    let mut focus = keybard_overlay_platform::gnome::GnomeFocus::new();
                    let state = keybard_overlay_platform::gnome::status(Some(&mut focus));
                    if state != "active" {
                        log(&format!("app rules: {}", keybard_overlay_core::gnome::line(state)));
                    }
                });
            }
            std::thread::Builder::new()
                .name("keybard-host".into())
                .spawn(move || {
                    // Windows' Text size setting makes the web view draw pages larger. The overlay is
                    // drawn at the display's scale alone, as the Python app draws it: same legends,
                    // same pill sizes.
                    let overlay_zoom = 1.0 / keybard_overlay_platform::text_scale();
                    let _ = overlay.set_zoom(overlay_zoom);
                    host.start();
                    let _ = overlay.show();
                    let _ = controls.show();
                    #[cfg(target_os = "linux")]
                    {
                        // Shown on the UI thread a moment from now; ask once it is.
                        std::thread::sleep(Duration::from_millis(300));
                        let _ = overlay.set_ignore_cursor_events(true);
                    }
                    ui::tool_window(&overlay);
                    ui::tool_window(&controls);
                    eprintln!(
                        "[startup] windows placed after {} ms: {}",
                        started.elapsed().as_millis(),
                        host.ui.describe()
                    );
                    if demo {
                        host.start_demo_pointing(velocity);
                    }
                    if !no_open {
                        host.open_controls();
                    }
                    // Every start shows the overlay, as the Python app's does. The × hides it for
                    // this run only: a hidden state kept across starts made a start look like a
                    // crash (shown for a moment, then gone, from a close weeks before).
                    // Starting at login can't be offered in paranoid mode (a login start is a
                    // normal one), and test runs leave the registry alone unless the one test
                    // of this entry asks (it removes what it adds).
                    let test_autostart =
                        std::env::var_os("KEYBARD_OVERLAY_TEST_AUTOSTART").is_some();
                    // A test instance (--instance) leaves the installed one's login item alone.
                    let mut autostart = (!paranoid && !instance && (!offscreen || test_autostart))
                        .then(|| login_item_on(&handle));
                    // A renderer lost: when to load the page again (see `page_health`).
                    let mut renderer_losses = RendererLosses::default();
                    let mut reload_at: Option<Instant> = None;
                    // Menus are shown from a thread of their own (Windows), never from the UI
                    // thread: the window library holds back every event while one of its own
                    // menus is open, and the overlay would go blank until it closed.
                    #[cfg(windows)]
                    let menu_thread = {
                        let tx = menu_choice_tx;
                        keybard_overlay_platform::popup_menu::MenuThread::spawn(move |id| {
                            let _ = tx.send(Msg::Menu(id));
                        })
                    };
                    #[cfg(not(windows))]
                    let mut synced = native_menu::Synced::new();
                    #[cfg(not(windows))]
                    let mut last_view = None;
                    let mut icon_light = keybard_overlay_platform::taskbar_is_light();
                    let mut icon_check = Instant::now();
                    let force_menu = std::cell::Cell::new(false);
                    // macOS and Linux: keep the overlay page alive (see `keep_page_alive`).
                    #[cfg(not(windows))]
                    let mut page_checked = Instant::now();
                    #[cfg(not(windows))]
                    let mut page_reloaded = Instant::now();
                    let mut wait = 0.0;
                    #[cfg(target_os = "linux")]
                    keybard_overlay_platform::unix::catch_quit_signals();
                    loop {
                        watched.host.beat(monotonic());
                        let first = match rx.recv_timeout(Duration::from_secs_f64(wait)) {
                            Ok(msg) => Some(msg),
                            Err(RecvTimeoutError::Timeout) => None,
                            Err(RecvTimeoutError::Disconnected) => break,
                        };
                        let mut quit = false;
                        // Everything waiting, in order, before the timers run: after any stall,
                        // what the boards said meanwhile is heard before anything is judged stale.
                        for msg in first
                            .into_iter()
                            .chain(std::iter::from_fn(|| rx.try_recv().ok()).take(256))
                        {
                            match msg {
                                Msg::Worker(id, event) => host.worker_event(id, event),
                                Msg::Command(value) => host.command(&value),
                                Msg::Loaded(ok) => {
                                    let _ = overlay.set_zoom(overlay_zoom);
                                    host.renderer_loaded(ok)
                                }
                                Msg::Foreground => {
                                    host.read_layout(false);
                                    host.poll_foreground();
                                }
                                Msg::MenuDirty => force_menu.set(true),
                                Msg::ScanDone => host.scan_finished(),
                                Msg::RendererGone(status, code) => {
                                    let delay = renderer_losses.lost(monotonic());
                                    log(&renderer_line(&status, code, delay));
                                    if delay == 0.0 {
                                        host.ui.reload_overlay();
                                    } else {
                                        reload_at =
                                            Some(Instant::now() + Duration::from_secs_f64(delay));
                                    }
                                }
                                Msg::Stall(secs) => {
                                    std::thread::sleep(Duration::from_secs_f64(secs))
                                }
                                Msg::TrayMenu => {
                                    let extras = Extras {
                                        build: build.clone(),
                                        autostart,
                                        updates: updater.as_ref().map(update::Updater::view),
                                    };
                                    let entries = menus::tray_menu(&host.menu_view(), &extras);
                                    if offscreen {
                                        eprintln!(
                                            "[tray-menu] {} entries (not shown: test run)",
                                            entries.len()
                                        );
                                    } else {
                                        #[cfg(windows)]
                                        menu_thread.show(entries);
                                    }
                                }
                                Msg::Appearance(appearance) => host.set_appearance(appearance),
                                Msg::Quit => quit = true,
                                Msg::Controls(action, at) => match action.as_str() {
                                    _ if host.ui.pointer_from_page(at) => {}
                                    "ready" => {
                                        let collapsed = host.collapsed;
                                        keybard_overlay_core::host::Ui::controls_collapsed(
                                            &mut host.ui,
                                            collapsed,
                                        );
                                    }
                                    "drag-start" => host.drag_start(),
                                    "drag-move" => host.drag_move(),
                                    "drag-end" => host.drag_end(),
                                    "resize-start" => host.resize_start(),
                                    "resize-move" => host.resize_move(),
                                    "resize-end" => host.resize_end(),
                                    "collapse" => host.set_collapsed(!host.collapsed),
                                    // The Reload button: what Reload board layout in the menu does.
                                    "reload" => {
                                        force_menu.set(true);
                                        host.menu_action("reload");
                                    }
                                    // The × hides the overlay and its controls at once; the app keeps running.
                                    "close" => host.command(&json!({"op": "show", "value": false})),
                                    "menu" => {
                                        let entries = menus::controls_menu(&host.menu_view());
                                        if offscreen {
                                            eprintln!(
                                                "[menu] {} entries (not shown: test run)",
                                                entries.len()
                                            );
                                        } else {
                                            #[cfg(windows)]
                                            menu_thread.show(entries);
                                            #[cfg(not(windows))]
                                            if let Ok((menu, _items)) =
                                                native_menu::build(&handle, &entries)
                                            {
                                                // On its own thread: the menu blocks until it closes.
                                                let window = controls.clone();
                                                std::thread::spawn(move || {
                                                    let _ = window.popup_menu(&menu);
                                                });
                                            }
                                        }
                                    }
                                    _ => {}
                                },
                                Msg::Menu(id) => {
                                    force_menu.set(true);
                                    match host.menu_action(&id) {
                                        Outcome::App(id) => match id.as_str() {
                                            "quit" => quit = true,
                                            "autostart" => {
                                                if let Some(on) = autostart {
                                                    set_login_item(&handle, !on);
                                                    autostart = Some(login_item_on(&handle));
                                                    eprintln!("[autostart] {autostart:?}");
                                                }
                                            }
                                            "update:check" => {
                                                if let Some(updater) = &updater {
                                                    updater.check();
                                                }
                                            }
                                            "update:install" => {
                                                if let Some(updater) = &updater {
                                                    updater.install();
                                                }
                                            }
                                            "gnome" => turn_on_gnome(),
                                            "channel:stable" | "channel:unstable" => {
                                                if let Some(updater) = &updater {
                                                    updater.set_channel(
                                                        id.trim_start_matches("channel:"),
                                                    );
                                                }
                                            }
                                            _ => {}
                                        },
                                        Outcome::Done | Outcome::Unknown => {}
                                    }
                                }
                            }
                        }
                        // Linux: a logout or `kill` ends the app as Quit does (see `catch_quit_signals`).
                        #[cfg(target_os = "linux")]
                        if keybard_overlay_platform::unix::quit_signaled() {
                            quit = true;
                        }
                        if quit {
                            break;
                        }
                        // Elsewhere the tray's menu is the window library's, attached to the
                        // icon and kept in step. On Windows it is built when it is asked for.
                        #[cfg(not(windows))]
                        if host.ui.menu_dirty || force_menu.get() {
                            let view = host.menu_view();
                            let extras = Extras {
                                build: build.clone(),
                                autostart,
                                updates: updater.as_ref().map(update::Updater::view),
                            };
                            let now = (view, extras);
                            if force_menu.get() || last_view.as_ref() != Some(&now) {
                                let entries = menus::tray_menu(&now.0, &now.1);
                                if let Some(menu) = synced.sync(&handle, entries, force_menu.get())
                                {
                                    let _ = tray.set_menu(Some(menu));
                                }
                                last_view = Some(now);
                            }
                        }
                        host.ui.menu_dirty = false;
                        force_menu.set(false);
                        // Follow light and dark taskbars. Windows sends no event for the taskbar's own setting, so check it.
                        if icon_check.elapsed() > Duration::from_secs(3) {
                            icon_check = Instant::now();
                            let light = keybard_overlay_platform::taskbar_is_light();
                            if light != icon_light {
                                icon_light = light;
                                let _ = tray.set_icon(Some(tray_icon()));
                            }
                        }
                        // macOS and Linux: every two seconds the page is sent the whole state again,
                        // board included, so a page that lost what it had (its web view paused it,
                        // or it judged the connection stale) draws again by itself. A page that has
                        // said nothing for eight seconds while the overlay is shown has stopped:
                        // it is loaded again.
                        #[cfg(not(windows))]
                        if page_checked.elapsed() > Duration::from_secs(2) {
                            page_checked = Instant::now();
                            host.renderer_loaded(true);
                            let quiet = monotonic() - state.lock().unwrap().alive_at;
                            if host.surface_shown() && quiet > 8.0 && page_reloaded.elapsed() > Duration::from_secs(20) {
                                eprintln!("[overlay] the page has been quiet for {quiet:.0} s: loading it again");
                                page_reloaded = Instant::now();
                                host.ui.reload_overlay();
                            }
                        }
                        if reload_at.is_some_and(|at| Instant::now() >= at) {
                            reload_at = None;
                            host.ui.reload_overlay();
                        }
                        wait = (host.run_timers() - monotonic()).clamp(0.0, 0.1);
                    }
                    host.shutdown();
                    http.shutdown();
                    drop(lock.lock().unwrap().take());
                    eprintln!(
                        "[exit] boards released after {} ms",
                        started.elapsed().as_millis()
                    );
                    handle.exit(0);
                })?;
            Ok(())
        })
        .build(context)
        .expect("Keybard Overlay could not start");

    app.run(move |_app, event| {
        // Closing the colors panel leaves the app running in the tray; only Quit ends it.
        if let RunEvent::ExitRequested { api, code, .. } = event
            && code.is_none()
        {
            api.prevent_exit();
        }
    });
}
