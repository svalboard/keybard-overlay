//! Read host modifier flags only; never capture keys or inject input.
//! Port of `keybard_host/modifiers.py`; the OS readers live in `keybard-overlay-platform`.
//!
//! Wayland has no portable global modifier query. Return None there so the
//! renderer retains static keycap legends instead of inventing a state.
//!
//! A reading is the JSON object `{shift, capsLock, altgr}` (all booleans).

use serde_json::{Value, json};

/// Shown when the shown board's firmware does not report held modifiers (it needs x4.5 or newer).
pub const MODIFIER_NOTE: &str =
    "Board firmware is older than x4.5: Shift/AltGr come from this computer";

pub const VK_SHIFT: i32 = 0x10;
pub const VK_CAPITAL: i32 = 0x14;
/// VK_RMENU: right Alt, which is AltGr.
pub const VK_RMENU: i32 = 0xA5;

/// Reads the computer's modifier state. `None` means unknown: keep static legends.
pub trait ModifierSource: Send {
    fn read(&mut self) -> Option<Value>;
    fn close(&mut self) {}
}

/// No query on this system (Wayland, or a failed API load): always `None`.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoModifiers;

impl ModifierSource for NoModifiers {
    fn read(&mut self) -> Option<Value> {
        None
    }
}

pub fn reading(shift: bool, caps_lock: bool, altgr: bool) -> Value {
    json!({"shift": shift, "capsLock": caps_lock, "altgr": altgr})
}

/// Windows: Shift and AltGr from the held bit (0x8000) of GetAsyncKeyState, Caps Lock from the
/// toggle bit (1) of GetKeyState. GetAsyncKeyState's low bit ("pressed since the last call") is
/// not "held", and GetKeyState's high bit (Caps held) is not the toggle.
pub fn windows_modifiers(
    get_async_key_state: impl Fn(i32) -> i16,
    get_key_state: impl Fn(i32) -> i16,
) -> Value {
    reading(
        get_async_key_state(VK_SHIFT) as u16 & 0x8000 != 0,
        get_key_state(VK_CAPITAL) & 1 != 0,
        get_async_key_state(VK_RMENU) as u16 & 0x8000 != 0,
    )
}

/// macOS: the combined session's flags from `CGEventSourceFlagsState(0)`.
pub fn mac_modifiers(flags: u64) -> Value {
    reading(flags & 0x20000 != 0, flags & 0x10000 != 0, false)
}

/// X11: from XkbGetState's mods and locked_mods. Mod5 (0x80) is the third-level chooser,
/// AltGr on layouts that have one.
pub fn x11_modifiers(mods: u8, locked_mods: u8) -> Value {
    reading(mods & 1 != 0, locked_mods & 2 != 0, mods & 0x80 != 0)
}

/// Whether X11 can be asked: a DISPLAY and no Wayland (XWayland only sees its own clients).
pub fn x11_usable(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    set("DISPLAY") && !set("WAYLAND_DISPLAY")
}

/// Linux: whether the app should set `GDK_BACKEND=x11` for itself at start. Wayland lets no
/// app keep its window above others or place it, which the overlay needs, so the window runs
/// under X11 (XWayland on a Wayland desktop), as the Python app does. Not when the user has
/// set `GDK_BACKEND`, and not without a `DISPLAY` (a Wayland desktop with no XWayland), where
/// the window would not open at all.
pub fn wants_x11_backend(env: &dyn Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| env(name).is_some_and(|v| !v.is_empty());
    !set("GDK_BACKEND") && set("DISPLAY")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn test_windows_reads_held_and_toggle_bits_separately() {
        let async_state = Cell::new(-32768i16);
        let key_state = Cell::new(1i16);
        let async_calls = RefCell::new(Vec::new());
        let key_calls = RefCell::new(Vec::new());
        let read = || {
            windows_modifiers(
                |vk| {
                    async_calls.borrow_mut().push(vk);
                    async_state.get()
                },
                |vk| {
                    key_calls.borrow_mut().push(vk);
                    key_state.get()
                },
            )
        };
        assert_eq!(read(), reading(true, true, true));
        async_state.set(1); // "pressed since last call" is NOT currently held
        key_state.set(-32768); // held Caps is NOT the toggle flag
        assert_eq!(read(), reading(false, false, false));
        assert_eq!(async_calls.borrow().last(), Some(&0xA5));
        assert_eq!(key_calls.borrow().last(), Some(&0x14));
    }

    #[test]
    fn test_mac_combined_session_flags() {
        assert_eq!(mac_modifiers(0x30000), reading(true, true, false));
        assert_eq!(mac_modifiers(0x10000), reading(false, true, false));
    }

    #[test]
    fn test_wayland_is_explicitly_unavailable_even_with_xwayland() {
        let env = |name: &str| match name {
            "DISPLAY" => Some(":0".to_string()),
            "WAYLAND_DISPLAY" => Some("wayland-0".to_string()),
            _ => None,
        };
        assert!(!x11_usable(&env));
        let mut source = NoModifiers;
        assert_eq!(source.read(), None);
        source.close();
    }

    #[test]
    fn x11_bits() {
        assert_eq!(x11_modifiers(0x81, 2), reading(true, true, true));
        assert_eq!(x11_modifiers(0, 0), reading(false, false, false));
        assert!(x11_usable(
            &|n: &str| (n == "DISPLAY").then(|| ":0".to_string())
        ));
    }
    #[test]
    fn x11_backend_by_default_unless_chosen_or_impossible() {
        let env = |vars: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(wants_x11_backend(&env(&[
            ("DISPLAY", ":0"),
            ("WAYLAND_DISPLAY", "wayland-0")
        ])));
        assert!(wants_x11_backend(&env(&[("DISPLAY", ":0")])));
        assert!(!wants_x11_backend(&env(&[
            ("DISPLAY", ":0"),
            ("GDK_BACKEND", "wayland")
        ])));
        assert!(!wants_x11_backend(&env(&[(
            "WAYLAND_DISPLAY",
            "wayland-0"
        )])));
        assert!(!wants_x11_backend(&env(&[("DISPLAY", "")])));
    }
}
