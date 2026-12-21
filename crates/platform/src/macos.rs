//! macOS: the computer's modifiers and keyboard layout. Written without a Mac and compiled
//! only on a build machine: treat it as untested until someone runs it.
//!
//! Neither read watches keystrokes or needs a privacy permission: one asks the system which
//! modifier keys are down now, the other which keyboard layout is selected in the menu bar.

use keybard_overlay_core::modifiers::{ModifierSource, mac_modifiers};
use serde_json::Value;
use std::ffi::{c_char, c_void};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceFlagsState(state_id: i32) -> u64;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(source: *const c_void, key: *const c_void) -> *const c_void;
    static kTISPropertyInputSourceID: *const c_void;
    static kTISPropertyLocalizedName: *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
    fn CFStringGetCString(
        string: *const c_void,
        buffer: *mut c_char,
        size: isize,
        encoding: u32,
    ) -> u8;
}

const UTF8: u32 = 0x0800_0100; // kCFStringEncodingUTF8
const COMBINED_SESSION_STATE: i32 = 0; // kCGEventSourceStateCombinedSessionState

/// Shift and Caps Lock as the system has them now, for boards whose firmware doesn't report
/// them. macOS has no AltGr: Option types the third level and isn't shown as AltGr.
pub struct MacModifiers;

impl ModifierSource for MacModifiers {
    fn read(&mut self) -> Option<Value> {
        // SAFETY: a plain query with a constant argument.
        Some(mac_modifiers(unsafe {
            CGEventSourceFlagsState(COMBINED_SESSION_STATE)
        }))
    }
}

fn text(string: *const c_void) -> Option<String> {
    if string.is_null() {
        return None;
    }
    let mut buffer = [0 as c_char; 512];
    // SAFETY: a valid CFString (checked non-null, owned by its input source) and a buffer
    // of the stated size; the call NUL-terminates what it writes.
    let ok =
        unsafe { CFStringGetCString(string, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) };
    if ok == 0 {
        return None;
    }
    // SAFETY: NUL-terminated by the call above.
    let text = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) };
    Some(text.to_string_lossy().into_owned())
}

/// The keyboard input source selected now: its ID (`com.apple.keylayout.German`) and the name
/// shown in the menu bar.
///
/// **Call it on the main thread only.** Text Input Sources asserts that, and a call from
/// another thread ends the app on recent macOS.
pub fn current_input_source() -> Option<(String, Option<String>)> {
    // SAFETY: the source is ours to release (Copy rule); the properties are borrowed from it
    // and read before it is released.
    unsafe {
        let source = TISCopyCurrentKeyboardInputSource();
        if source.is_null() {
            return None;
        }
        let id = text(TISGetInputSourceProperty(source, kTISPropertyInputSourceID));
        let name = text(TISGetInputSourceProperty(source, kTISPropertyLocalizedName));
        CFRelease(source);
        id.map(|id| (id, name))
    }
}

// NSWindowCollectionBehavior
const CAN_JOIN_ALL_SPACES: usize = 1 << 0; // on every Space, not only the one it opened on
const STATIONARY: usize = 1 << 4; // stays put during Mission Control
const IGNORES_CYCLE: usize = 1 << 6; // skipped by Cmd-` window cycling
const FULL_SCREEN_AUXILIARY: usize = 1 << 8; // may sit over another app's full-screen window
/// NSStatusWindowLevel: above ordinary and floating windows and above a full-screen app's
/// window, below menus.
const OVERLAY_LEVEL: isize = 25;

/// Makes an overlay window float: on every Space, over full-screen apps, and still shown
/// while another app is in front. `ns_window` is the window's NSWindow.
///
/// **Call it on the main thread only**, with a window that is still open. Untested on a Mac.
pub fn float_window(ns_window: *mut c_void) {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    if ns_window.is_null() {
        return;
    }
    let window = ns_window.cast::<AnyObject>();
    let behavior = CAN_JOIN_ALL_SPACES | STATIONARY | IGNORES_CYCLE | FULL_SCREEN_AUXILIARY;
    // SAFETY: a live NSWindow on the main thread; each message is a plain setter whose
    // argument has the type AppKit declares (NSUInteger, NSInteger, BOOL).
    unsafe {
        let _: () = msg_send![window, setCollectionBehavior: behavior];
        let _: () = msg_send![window, setLevel: OVERLAY_LEVEL];
        let _: () = msg_send![window, setHidesOnDeactivate: false];
    }
}

/// Tells macOS this app is doing something the user is watching, so App Nap never slows its
/// timers while its windows look idle (an overlay nobody clicks looks idle). The system may
/// still sleep. Kept for the life of the app. Untested on a Mac.
pub fn stay_awake() {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    // NSActivityUserInitiatedAllowingIdleSystemSleep
    const USER_INITIATED_ALLOWING_IDLE_SLEEP: u64 = 0x00FF_FFFF;
    // SAFETY: class methods and setters with the argument types Foundation declares; the
    // activity token is retained and never released, which is what keeps the activity going.
    unsafe {
        let info: *mut AnyObject = msg_send![class!(NSProcessInfo), processInfo];
        let reason: *mut AnyObject = msg_send![class!(NSString), stringWithUTF8String: c"Drawing the keyboard overlay".as_ptr()];
        if info.is_null() || reason.is_null() {
            return;
        }
        let token: *mut AnyObject = msg_send![info, beginActivityWithOptions: USER_INITIATED_ALLOWING_IDLE_SLEEP, reason: reason];
        if !token.is_null() {
            let _: *mut AnyObject = msg_send![token, retain];
        }
    }
}
