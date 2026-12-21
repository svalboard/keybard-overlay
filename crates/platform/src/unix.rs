//! Linux and macOS: not implemented yet. These are notes for where the work goes; nothing
//! here pretends to work. Until it's done, `crate::layout_reader` reports the layout
//! unavailable, `crate::modifier_source` reports modifiers unknown (None, so Keybard keeps
//! static legends), `crate::taskbar_is_light` is false, and there is no window stacking,
//! foreground hook or screen capture (`capture_screen` below returns None).
//!
//! Linux (X11; Wayland lets no app read these, so it stays unavailable there):
//! * Layout: implement `keybard_overlay_core::keyboard_layout::X11LayoutApi`: open the
//!   display with `XOpenDisplay(NULL)` from libX11.so.6 (no display is unavailable), read the
//!   group with `XkbGetState(display, XkbUseCoreKbd = 0x100, &state)`, and run
//!   `setxkbmap -query` (2 s timeout) for the layout list. `X11Source` already asks
//!   setxkbmap only when the group changes. `XCloseDisplay` on close.
//! * Modifiers: the same `XkbGetState`, then
//!   `keybard_overlay_core::modifiers::x11_modifiers(state.mods, state.locked_mods)`; only
//!   when `x11_usable(env)` (a DISPLAY and no WAYLAND_DISPLAY).
//! * Click-through: X11 window managers drop the overlay's stay-on-top state when the input
//!   shape is changed after the first show, so the overlay asks for an empty input shape
//!   before it is first shown (Qt's `WindowTransparentForInput` set in the initial flags,
//!   `overlay_flags('linux')` in `__main__.py`).
//!
//! macOS (`keybard_host/macos.py`, `modifiers.py`):
//! * Modifiers: `CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState = 0)` from
//!   CoreGraphics, then `keybard_overlay_core::modifiers::mac_modifiers(flags)`.
//! * Overlay windows: `setCollectionBehavior:` with CanJoinAllSpaces (1 << 0) | Stationary
//!   (1 << 4) | IgnoresCycle (1 << 6) | FullScreenAuxiliary (1 << 8), and
//!   `setHidesOnDeactivate:NO`, each time a window is shown (the native window can be
//!   recreated); a window level above normal windows for always-on-top.
//! * Menu bar app: `[NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory (1)]`,
//!   no Dock icon.
//! * The layout isn't readable by other apps: unavailable. Screen capture needs the
//!   screen-recording permission, so adaptive contrast stays Windows only.

/// No screen capture off Windows yet.
pub fn capture_screen(_x: i32, _y: i32, _width: i32, _height: i32) -> Option<(Vec<u8>, u32, u32)> {
    None
}

/// Linux: SIGTERM, SIGINT and SIGHUP (a logout, `kill`, Ctrl+C) end the Overlay the way Quit
/// does, so what it turned on for website rules (accessibility) is turned off again.
#[cfg(target_os = "linux")]
static QUIT_SIGNALED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "linux")]
extern "C" fn on_quit_signal(_signal: libc::c_int) {
    QUIT_SIGNALED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Linux: from now on a quit signal only marks [`quit_signaled`]; the host loop ends the app.
#[cfg(target_os = "linux")]
pub fn catch_quit_signals() {
    let handler = on_quit_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe { libc::signal(signal, handler) };
    }
}

#[cfg(target_os = "linux")]
pub fn quit_signaled() -> bool {
    QUIT_SIGNALED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Linux: a short message for the person, as a desktop notification (`notify-send`), else a
/// dialog (`zenity`), else nothing (the line is in overlay.log). Neither blocks the caller.
#[cfg(target_os = "linux")]
pub fn notify(title: &str, message: &str, warning: bool) {
    use std::process::{Command, Stdio};
    let quiet = |command: &mut Command| {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
    };
    let urgency = if warning { "critical" } else { "normal" };
    if quiet(Command::new("notify-send").args(["-u", urgency, "-a", title, title, message])) {
        return;
    }
    let kind = if warning { "--warning" } else { "--info" };
    let _ = quiet(Command::new("zenity").args([kind, "--title", title, "--text", message]));
}
