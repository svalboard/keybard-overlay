# Keybard Overlay

Keybard Overlay draws your Svalboard's keys, layers and pointing devices over other windows. This repository is its port from Python and Qt to one native program on Tauri 2, Windows first. The Python app in `svalboard/keybard` (`companion/overlay-host`) is still the released product; Linux stays on the Python AppImage until the Linux work here is proven (see [docs/platforms.md](docs/platforms.md)).

The web side is unchanged: the app serves the same Keybard web build over the same loopback API, so `keybard.svalboard.com` and the overlay page need no changes.

## Layout

| Path | What it is |
| --- | --- |
| `crates/core` | Everything that decides something, with no window system: the server and its origin and token rules, the read-only board protocol, key positions and legends, which board is shown, settings, menus as data, release versions. A port of `keybard_host`, with its tests. |
| `crates/platform` | The OS pieces behind the core's traits: HID (hidapi), the single-instance lock, and on Windows window stacking, modifier and keyboard-layout reads, screen sampling and the taskbar theme. |
| `src/` | The app shell on Tauri 2: start-up rules, the overlay, controls and colors windows, tray and menus, the updater. |
| `ui/` | The app's own two pages: the overlay's controls and the colors panel. |
| `scripts/` | `stage.py` (the files the app embeds), `release.py` (installers and update feed), `sign.ps1` (Authenticode). |
| `tests/e2e` | End-to-end tests of the built app, off-screen. |
| `docs/` | Signing, releases and updates, Linux and macOS. |

## Rules this port keeps

- **Origins.** Only `https://keybard.svalboard.com` and `https://next.keybard.svalboard.com` may use the API from a browser (`REMOTE_ORIGINS` in `crates/core/src/server.rs`). Never a `*.github.io` origin: every Pages site of an account shares it. To try the app with another site, start it with `--allow-origin <origin>`.
- **Token and DNS rebinding.** Every write needs the session token; requests addressed to any host name but `127.0.0.1` or `localhost` on the app's port are refused.
- **Paranoid mode** (`--paranoid`). Only the bundled Keybard Paranoid page is served, after its checksum and content policy are checked; no website origin is accepted; the app takes no quit request; there is no updater and the app makes no network request.
- **Boards are only read.** Every request to a board is on a fixed allowlist of read commands (`READ_COMMANDS` in `crates/core/src/protocol.rs`); a write can't be expressed.
- **The overlay page has no channel to the app but the server.** Tauri's commands answer only the app's own two pages, checked by window.

## Build

Requirements: Rust (stable), Node (for the Tauri CLI: `npm ci`), Python 3 (scripts and end-to-end tests), and a Keybard checkout with its builds:

```sh
# in the Keybard checkout (from PowerShell, or in Git Bash with MSYS_NO_PATHCONV=1)
npm ci
npm run build:svalboard
npm run build:paranoid
```

```sh
# here
python scripts/stage.py --keybard <keybard checkout>
cargo build
```

`stage.py` fills `dist/`, which the program embeds: the web build, Keybard Paranoid with its checksum, the app's own pages and `build.json`. Run it again after changing `ui/` or rebuilding Keybard.

## Test

Run all of this before each push. GitHub Actions is for releases only.

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python -m unittest discover -s tests/e2e
```

The end-to-end tests start the built program with its windows parked off-screen, on its own port and data folder, and look inside its web views over the DevTools protocol. No window is shown, the mouse pointer never moves and nothing takes the focus. They need `pip install websocket-client`.

Three groups are skipped unless asked for:

| Tests | Set |
| --- | --- |
| A real board, read-only (`test_board.py`) | `KEYBARD_OVERLAY_TEST_SERIAL` to the test board's USB serial. Only that board is opened. Also `KEYBARD_PYTHON_OVERLAY` to compare the layout read with the Python app's. |
| Two real boards at once (`test_board.py`) | Also `KEYBARD_OVERLAY_TEST_SERIAL_2`, a second test board. |
| Hand-off with the Python app (`test_python_handoff.py`) | `KEYBARD_PYTHON_OVERLAY` to a `companion/overlay-host` folder and `KEYBARD_PYTHON_EXE` to a Python with PySide6. |
| The updater against a local feed (`test_update.py`) | `KEYBARD_OVERLAY_UPDATE_TEST_EXE` to a build that accepts a plain-HTTP feed; the file says how to make one. |

`KEYBARD_OVERLAY_EXE` points the tests at another build, such as the release program.

`test_autostart.py` is the one test that writes outside its own folder: it turns Start at login on and off, which adds and removes one value in the current user's Run key. It skips if such a value already exists, and removes whatever it added in every case.

`tests/e2e/measure.py` measures start-up time and memory beside the Python app.

## Run

```
keybard-overlay [--port N] [--no-open] [--paranoid] [--diagnose]
```

`keybard-overlay --help` lists the rest, including the options for testing. The ones that keep a test run to itself:

| Option | What it does |
| --- | --- |
| `--data-dir DIR` | Settings, the lock and browser data go here, not in the user's own folder |
| `--instance NAME` | As the Python app's: settings, the lock, browser data and overlay.log under `Keybard Host NAME` beside the installed one's, so a second copy runs alongside it without handing off. It never touches the login item or checks for updates on its own. Use with `--port` |
| `--port N` | Never use 5178 for a test: that is the user's own Overlay |
| `--only-serial S`, `--only-board S` | Opens only boards with this USB serial; `none` opens none |
| `--offscreen` | Keeps every window off-screen, shows no dialog and opens no browser |

Without `--only-serial` the app opens every Svalboard it finds, as the Python app does. A second copy against one test board, off-screen, beside a running Overlay:

```
keybard-overlay --instance test --port 5279 --no-open --offscreen --only-board sval:XXXXXXXXXXXXXXXX
```

## overlay.log and hangs

`overlay.log` in the settings folder (512 KiB, then the older lines move to `overlay.log.1`) keeps what explains a vanished or frozen overlay, after the console is gone: the start, the overlay page's warnings and errors (Windows), a renderer that crashed or was killed and is loaded again, a page that didn't load, a stall of the host thread (the page then gets its whole state again), a board scan held up more than 10 s, and hangs. Never a web address, a window title or anything typed.

A watchdog thread checks the window (main) thread and the host thread. When either hasn't answered for 5 s, every thread's stack goes to the log (again each minute, three times at most), and a line when it answers again; a computer asleep isn't counted. On Windows (x86-64) each thread is stopped for a moment and its frames are walked; system DLLs are named by their exports, this program by its own function names when `keybard_overlay.pdb` from the same build is beside the program (release builds keep line tables in it; `scripts/release.py` leaves it in `symbols/` under `--out`), else as `keybard-overlay.exe+offset`. Linux logs each thread's state and kernel wait instead, macOS the thread names.

## App Layers

A board with App Layers rules is told which app is in front (`APP_FOREGROUND`), and for a browser, which website: a website rule matches the hash of `site:<site>`, tried on the full host name and then each shorter ending, most specific first. Only a host name is ever matched; addresses and window titles are never logged or stored (titles are kept only as a hash, to notice a tab change), and the board only gets the ID.

| | Program rules | Website rules |
| --- | --- | --- |
| Windows | yes | Chrome, Edge, Brave, Vivaldi, Firefox (UI Automation) |
| macOS | yes | Safari, Chrome, Edge, Brave, Arc, Vivaldi (Apple Events, once allowed); not Firefox |
| Linux, X11 session | yes | Firefox, Chromium-based browsers (AT-SPI) |
| Linux, sway | yes | Firefox, Chromium-based browsers (AT-SPI), untested |
| Linux, Hyprland | yes, untested | Firefox, Chromium-based browsers (AT-SPI), untested |
| Linux, KDE Plasma on Wayland | with `kdotool`, untested | Firefox, Chromium-based browsers (AT-SPI), untested |
| Linux, GNOME on Wayland | with Keybard Overlay's GNOME Shell extension | Firefox, Chromium-based browsers (AT-SPI), with the extension |

Tested on Linux (X11, in WSL with Xvfb): Firefox 160 and Chromium (Chrome for Testing 158), including tab switches, new tabs and a Firefox started before the Overlay. Brave, Edge and Vivaldi use Chromium's address bar and are expected to work the same way, but are untested; Vivaldi draws its own address bar in a web page and may not be found.

### Linux website rules and accessibility

On Linux the address is read through AT-SPI, the desktop's accessibility bus, as a screen reader would (`crates/platform/src/atspi.rs`). No browser extension is involved. Browsers only build their accessibility tree while accessibility is on, so:

- **While a board has a website rule**, the Overlay turns accessibility on (`org.a11y.Status.IsEnabled`), and turns it off again when no board has one, when the Overlay quits, or when it is ended by a logout or `kill`. If the Overlay is killed outright (`kill -9`, a crash), it turns it off the next time it starts. When accessibility was already on (a screen reader, or the person's own choice), the Overlay leaves it alone. It never touches `ScreenReaderEnabled` (on GNOME that starts the Orca screen reader).
- **Side effect:** while it is on, other apps may turn on their accessibility support too (GTK and Qt apps started meanwhile, Firefox, Chromium-based browsers), which costs them a little memory and CPU. On GNOME-style desktops the setting is GSettings' `org.gnome.desktop.interface toolkit-accessibility`, so the desktop's own accessibility settings show it on meanwhile.
- **Firefox** notices at once, even when it was started before the Overlay.
- **Chromium-based browsers** (Chrome, Chromium, Brave, Edge) only look when they start: one started before accessibility was turned on counts as its program until it is restarted. To skip the restart, start the browser with accessibility forced on, for example `ACCESSIBILITY_ENABLED=1 google-chrome`. (`--force-renderer-accessibility` alone isn't enough on Linux: the browser's own window still isn't on the accessibility bus.)
- **Snap and Flatpak browsers** reach the accessibility bus through their sandbox (Flatpak's accessibility bus proxy, Snap's desktop interface); untested. Deb, RPM and tarball builds are what was tested.
- **Wayland:** AT-SPI works the same there; which window is in front comes from sway, Hyprland or KDE (with `kdotool`), as for program rules. On KDE Plasma `kdotool` gives no stable window ID, so a browser's windows share one and the address is read again whenever the title changes. GNOME on Wayland says which window is in front only through Keybard Overlay's own GNOME Shell extension (below).
- Any failure (no accessibility bus, the browser doesn't answer within 150 ms, no address bar found) and the browser counts as its program.

### GNOME on Wayland

GNOME on Wayland tells other programs nothing about the window in front. Keybard Overlay bundles a tiny GNOME Shell extension (`assets/gnome-shell/`, `keybard-overlay-focus@svalboard.com`, the same files as the Python app's) that shares the front window's app ID, title, process ID and window number on the session bus (`com.svalboard.KeybardOverlay.Focus`: `GetFocus`, `FocusChanged`), and nothing else. The app follows `FocusChanged` (`crates/platform/src/gnome.rs`) and uses the same app key as sway, Hyprland and KDE.

It installs the bundled copy itself, as the person: "Turn on App Layers for GNOME" in the tray and overlay menus, Turn on in Keybard's App Layers panel (`POST /api/host/gnome-extension`, with the session token), or `keybard-overlay --install-gnome-extension`. That runs `gnome-extensions install --force` and `gnome-extensions enable`, nothing else. An older installed copy is updated at start (`install --force` only). GNOME starts a newly installed extension at the next login. `/api/host/apps` says `gnome`: `active`, `needs-login`, `off` or `missing`; `--diagnose` says the same.

To check a desktop by hand: `cargo run -p keybard-overlay-platform --example probe_address_bar`, with accessibility on and a browser in front, prints only the host name and how long the read took.

## Settings and the Python app

The app uses the Python app's settings folder (`Keybard Host` under the user's local app data; the name is the app's earlier one), its `preferences.json` format and its lock file, so:

- settings carry over in both directions;
- the two never run at once: a start finds the other, asks it to quit over loopback with its session token, and takes over. The same happens between two versions of this app. No process is ever killed.

## Release

See [docs/release.md](docs/release.md) for release tags, channels, the update feeds and what the release workflow has to do, and [docs/signing.md](docs/signing.md) for code signing.
