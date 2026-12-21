# Linux and macOS

Windows is done. macOS now builds and starts on a build machine, and waits for a tester with a Mac (see "macOS test build" below). Linux builds and starts under Xvfb (see "Linux under Xvfb" below), and a `.deb` and AppImage are built for testers (see "Linux test build"), but it has not been run on a real desktop. Nothing below is a promise. Linux stays on the Python AppImage until the work here is proven on real desktops.

## macOS test build

`.github/workflows/macos-test-build.yml` builds a universal app (Apple Silicon and Intel) in a `.dmg`, ad-hoc signed, on a macOS runner. It runs by hand or on a `mac-test-*` tag only, never on an ordinary push, and publishes nothing: the `.dmg` is a workflow artifact.

Checked on the runner (macOS 15, Apple Silicon): the Rust tests pass; the app is universal, has `LSUIElement` and an ad-hoc signature that `codesign --verify` accepts; started without a board, it serves its API with the origin rules, loads the overlay page in WKWebView, reads the keyboard layout (`com.apple.keylayout.US`) and quits cleanly.

A first tester ran 0.9.4 on a Mac: it stays on top with clicks passing through, finds the board, connects through Keybard, and the grips and menus work. Three faults came back, fixed in 0.9.5 without a Mac to confirm on:

- **Legends piled in the top-left corner.** Keybard drew legends as HTML in an SVG `<foreignObject>`; WebKit paints such HTML at the SVG's corner once it has a filter, opacity, clipping or positioning. Fixed in Keybard itself, which now draws the legends as HTML over the SVG, the same in every engine (a pull request to svalboard/keybard, with a WebKit picture test). The Mac build bundles that Keybard, and `tests/webkit/check_legends.py` checks the bundled page in WebKit on the build machine.
- **Controls left behind on a second display.** macOS positions windows in points; the window library converts device pixels with the scale of the display each window is on, so two windows on displays of different scale given the same device pixels part ways. On macOS windows are now placed in points.
- **The overlay vanishing until a setting changed.** Not reproduced. App Nap is turned off for the app, the page is sent its whole state every two seconds, and a page silent for eight seconds is loaded again.

Not checked by anyone, because it needs a Mac with a screen and a board: that the overlay is transparent, above other windows and on every Space; click-through; the menu bar icon and menus; a board over HID; held keys, layers and modifiers; start at login; whether macOS asks for Input Monitoring.

In place for macOS: no Dock icon (activation policy and `LSUIElement`), the overlay on every Space, a template menu bar icon whose menu opens on a click, the layout read through Text Input Sources on the main thread (`crates/platform/src/macos.rs`), Shift and Caps Lock from the system, HID opened shared, start at login as a launch agent. From 0.9.4 the overlay and its controls also ask to float over full-screen apps (a window level above full screen, and the collection behavior for every Space and full-screen apps): written blind, like the rest. Not done: a refusal dialog, adaptive contrast, and the machine id in the lock file, so the lock is not yet proven against the Python app's on a Mac.

## Linux test build

`.github/workflows/linux-test-build.yml` builds a `.deb` and an AppImage (x86-64) on Ubuntu 22.04, so the program needs glibc 2.35 at most. It runs by hand only and publishes nothing: both are workflow artifacts, with no update feed. The workflow runs the Rust tests and clippy, checks that hidapi is built with hidraw and not libusb, installs the `.deb` and starts it and the AppImage once under Xvfb with `--offscreen --only-serial none` (`scripts/linux_smoke.sh`): the API answers with its origin rules, the overlay page loads, it quits cleanly.

- **The udev rule.** The `.deb` installs `packaging/linux/60-svalboard.rules` (the Python app's rule) into `/usr/lib/udev/rules.d/` and reloads udev after installing. The AppImage can't install anything: testers copy the rule into `/etc/udev/rules.d/` themselves (`packaging/linux/TESTERS.txt`, which comes with the build).
- **Wayland.** At start the app sets `GDK_BACKEND=x11` for itself when a `DISPLAY` is there and the user hasn't set `GDK_BACKEND`, so on Wayland the window runs under XWayland and the always-on-top hint works, as with the Python app. `GDK_BACKEND=wayland` starts it native instead. Without a `DISPLAY` (no XWayland) it is left alone. App rules and the modifier and layout readings still see a Wayland session and behave as described below.
- **The AppImage** carries WebKitGTK 4.1 and its helper processes (Tauri's bundler), so it is large; the `.deb` uses the system's.

## Linux under Xvfb

Checked in WSL (Ubuntu 24.04, WebKitGTK 2.52, X11 through Xvfb, no board):

- `cargo build`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass with no changes.
- Started with `--offscreen --only-serial none`, it serves its API with the origin, token and host-name rules, loads the overlay page in WebKitGTK and quits cleanly from standard input.
- Started on the Xvfb screen, the overlay page draws the keys, the trackball (WebGL, in software) and the touchpad with their pills, and the controls. The legends pile up in the top-left corner unless the bundled Keybard draws them over the key drawing (svalboard/keybard#158), as on the Mac.
- The keyboard layout reads as unavailable: the X11 layout source is not written yet (`unix.rs`), so Key legends: Automatic keeps the layout chosen in Keybard.
- In WSL, start-up waits about 25 s for the desktop portal, which never answers there; under `dbus-run-session` the server is up in about 5 s.

The end-to-end tests in `tests/e2e` need WebView2's DevTools port and Win32 window calls, so they run on Windows only.

## What is already portable

`crates/core` has no OS calls and its tests run anywhere: the server, the board protocol, key positions, legends, board following, settings, menus, versions. The app shell uses Tauri's own windows, tray, menus, updater and autostart, which exist on all three systems. HID is hidapi everywhere.

Linux compiles with no changes; on macOS the build machine builds it.

## Where the OS work goes

| Piece | Windows (done) | Linux | macOS |
| --- | --- | --- | --- |
| HID | `crates/platform/src/hid_backend.rs` | Same file. hidapi must use its hidraw backend, never libusb (which reports no usage pages and can detach the keyboard driver); the crate features are set for that. Needs the udev rule from the Python app's `packaging/linux/60-svalboard.rules`. | Same file. Devices must be opened non-exclusively so Chrome can share the board; the call is there behind `cfg(target_os = "macos")`. |
| Single-instance lock | `crates/platform/src/lock.rs`, Qt-compatible | Same file, the Unix half of Qt's format (`O_EXCL` and `flock`). Written, not run. | Same. |
| Modifiers when the board doesn't report them | `windows.rs`: `GetAsyncKeyState` | `crates/platform/src/unix.rs`: X11 `XkbGetState`. Nothing on Wayland, as today. | `unix.rs`: `CGEventSourceFlagsState`. |
| Keyboard layout for Automatic legends | `windows.rs`: the window in front's layout | `unix.rs`: X11 group plus `setxkbmap -query`; the portable half (`xkb_reading`) is in core and tested. Unavailable on Wayland. | Unavailable, as in the Python app. |
| Keeping the overlay above other windows | `windows.rs` behind `core::ontop` | Not needed on X11 beyond the always-on-top hint. | `src/ui.rs`: window level and collection behavior, so the overlay floats on every Space and over full-screen apps (`keybard_host/macos.py` has the calls). Needs `objc2`. |
| Click-through | Tauri's `set_ignore_cursor_events` | Same call; on X11 it must be asked for before the first show (see `overlay_flags` in the Python app). | Same call. |
| No Dock icon, no app menu | Not applicable | Not applicable | `src/main.rs`: activation policy Accessory (`LSUIElement`). |
| Adaptive contrast | `windows.rs`: `BitBlt` | Off (needs a screen-capture permission), as today | Off, as today |
| Tray icon color | `windows.rs`: the taskbar's theme | `src/main.rs`: the desktop's color scheme | A template image |
| App rules: the app in front | `apps.rs`: the program's file name | `linux_apps.rs`: X11 `WM_CLASS`, sway, Hyprland, KDE (`kdotool`); not GNOME on Wayland | `mac_apps.rs`: the bundle ID |
| Website rules: the browser's address | `address_bar.rs`: UI Automation | `atspi.rs`: AT-SPI, with accessibility on only while a board has a website rule (see the README) | `mac_apps.rs`: Apple Events; not Firefox |
| Refusal dialog | `windows.rs`: `MessageBoxW` | `src/main.rs`: prints only, for now | Same |

## Linux: what has to be proven

1. **The overlay page in WebKitGTK.** Tauri's web view on Linux is WebKitGTK, not Chromium. Keybard's overlay page, with its WebGL trackballs, has never been run in it. This is the largest risk and the first thing to test.
2. **Transparency and stacking** on GNOME, KDE and a wlroots desktop. Wayland has no portable always-on-top or window placement; the Python app effectively runs under XWayland, and this app would have to as well (`GDK_BACKEND=x11`).
3. **The tray.** It needs AppIndicator; GNOME needs an extension for it. The overlay's own controls already carry every tray entry for desktops without one.
4. **Packaging.** WebKitGTK is a system library (`libwebkit2gtk-4.1`) and hard to carry inside an AppImage, so a `.deb` and `.rpm` are more realistic than today's self-contained AppImage. Linux needs no code signing.

## macOS: what has to be proven

1. **The overlay page in WKWebView** (Safari's engine), including WebGL.
2. **A transparent window.** It needs Tauri's `macOSPrivateApi` (already set), which rules out the App Store but not notarized distribution.
3. **Floating over every Space and full-screen apps**, and never taking the focus.
4. **Signing and notarization** (see [signing.md](signing.md)).

It needs a Mac to build on, and a tester. The gain over today is real: no "install Python 3.10 or newer" step.

## What it takes

A Linux tester and a Mac tester, each for an afternoon, before any of this is scheduled.
