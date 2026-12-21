//! App rules on macOS: which app is in front (its bundle ID), the apps with a Dock icon, and the
//! address in the browser in front for site rules. Port of `_MacOS` in
//! `keybard_host/foreground.py`. Written without a Mac and built on a build machine: treat it as
//! untested until someone runs it.
//!
//! The app in front is NSWorkspace's `frontmostApplication`: a value AppKit keeps current on the
//! main thread's run loop, so reading it is cheap and needs no permission.
//!
//! Site rules ask the browser itself for its front tab's address through Apple Events
//! (`osascript`), on the site-rules thread, and only while a board has a website rule and that
//! browser is in front. macOS asks the person once per browser ("Keybard Overlay wants to control
//! Safari"). If they say no, that browser counts as its program from then on; nothing is asked
//! again until the Overlay restarts. Only the host name leaves this module; nothing logs it.

use std::collections::HashSet;
use std::ffi::{CStr, c_char};
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use keybard_overlay_core::app_rules::{AppSource, app_key};
use keybard_overlay_core::site_rules::{Address, AddressReader, MAC_SAFARI, host_of_address};
use objc2::msg_send;
use objc2::rc::autoreleasepool;
use objc2::runtime::{AnyClass, AnyObject};

// NSWorkspace lives in AppKit. The app links it through the window library; this makes sure the
// test binaries do too.
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {}

/// NSApplicationActivationPolicyRegular: apps with a Dock icon.
const REGULAR: isize = 0;

pub struct MacApps;

impl MacApps {
    pub fn new() -> Self {
        MacApps
    }
}

impl Default for MacApps {
    fn default() -> Self {
        Self::new()
    }
}

/// An NSString's text, or None.
///
/// SAFETY: `string` is null or a live NSString inside the caller's autorelease pool.
unsafe fn text(string: *mut AnyObject) -> Option<String> {
    if string.is_null() {
        return None;
    }
    // SAFETY: UTF8String returns a pointer valid for the pool's life, or null.
    let raw: *const c_char = unsafe { msg_send![string, UTF8String] };
    if raw.is_null() {
        return None;
    }
    // SAFETY: NUL-terminated, as UTF8String returns it.
    Some(
        unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// (bundle ID, name) of an NSRunningApplication; None for one with no bundle ID.
///
/// SAFETY: `app` is null or a live NSRunningApplication inside the caller's pool.
unsafe fn app_of(app: *mut AnyObject) -> Option<(String, String)> {
    if app.is_null() {
        return None;
    }
    // SAFETY: plain NSRunningApplication getters returning NSString.
    let key = unsafe { text(msg_send![app, bundleIdentifier]) }?;
    let name = unsafe { text(msg_send![app, localizedName]) }.unwrap_or_else(|| key.clone());
    Some((key, name))
}

fn workspace() -> *mut AnyObject {
    let Some(class) = AnyClass::get(c"NSWorkspace") else {
        return std::ptr::null_mut();
    };
    // SAFETY: a class method that returns the shared object.
    unsafe { msg_send![class, sharedWorkspace] }
}

impl AppSource for MacApps {
    fn foreground(&mut self) -> Option<(String, String)> {
        self.foreground_window().1
    }

    /// The app's process ID stands for its window: macOS gives no window title without the
    /// Accessibility permission, so site rules read the address again every second instead of on
    /// a title change.
    fn foreground_window(&mut self) -> (Option<u64>, Option<(String, String)>, Option<String>) {
        autoreleasepool(|_| {
            let workspace = workspace();
            if workspace.is_null() {
                return (None, None, None);
            }
            // SAFETY: NSWorkspace getters on the shared object.
            unsafe {
                let app: *mut AnyObject = msg_send![workspace, frontmostApplication];
                if app.is_null() {
                    return (None, None, None);
                }
                let pid: i32 = msg_send![app, processIdentifier];
                let window = u64::try_from(pid).ok().filter(|p| *p > 0);
                (window, app_of(app), None)
            }
        })
    }

    fn running(&mut self) -> Vec<(String, String)> {
        autoreleasepool(|_| {
            let workspace = workspace();
            if workspace.is_null() {
                return Vec::new();
            }
            let mut out = Vec::new();
            // SAFETY: NSWorkspace and NSArray getters; indexes stay below the count.
            unsafe {
                let apps: *mut AnyObject = msg_send![workspace, runningApplications];
                if apps.is_null() {
                    return out;
                }
                let count: usize = msg_send![apps, count];
                for i in 0..count {
                    let app: *mut AnyObject = msg_send![apps, objectAtIndex: i];
                    let policy: isize = msg_send![app, activationPolicy];
                    if policy == REGULAR
                        && let Some(found) = app_of(app)
                    {
                        out.push(found);
                    }
                }
            }
            out
        })
    }
}

// ---------------------------------------------------------------- site rules

/// The longest one Apple Events question may take; a browser that's busy longer counts as its
/// program for this read.
const ASK_TIMEOUT: Duration = Duration::from_millis(1500);
/// osascript's error when the person said no (errAEEventNotPermitted).
const NOT_PERMITTED: &str = "-1743";

/// The AppleScript that asks a browser for its front tab's address. The browser is named by
/// bundle ID, which is already in front (a `tell` never starts one that isn't running).
pub fn front_tab_script(bundle_id: &str) -> Option<String> {
    let key = app_key(bundle_id);
    if !bundle_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return None;
    }
    let tab = if MAC_SAFARI.contains(&key.as_str()) {
        "current tab"
    } else {
        "active tab"
    };
    Some(format!(
        "tell application id \"{bundle_id}\" to return URL of {tab} of front window"
    ))
}

/// What one osascript run said.
#[derive(Debug, PartialEq, Eq)]
pub enum Asked {
    Address(String),
    /// The person said no to Apple Events for this browser.
    Denied,
    Failed,
}

fn ask(script: &str) -> Asked {
    let Ok(mut child) = Command::new("/usr/bin/osascript")
        .args(["-e", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return Asked::Failed;
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < ASK_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Asked::Failed;
            }
        }
    };
    let mut out = String::new();
    let mut err = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut out);
    }
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut err);
    }
    if status.success() {
        Asked::Address(out.trim().to_string())
    } else if err.contains(NOT_PERMITTED) {
        Asked::Denied
    } else {
        Asked::Failed
    }
}

/// Reads the front tab's host name through Apple Events. One per site-rules thread.
#[derive(Default)]
pub struct AppleEventsAddressBar {
    /// Browsers the person said no to, by bundle ID (lowered): never asked again this run.
    denied: HashSet<String>,
}

impl AppleEventsAddressBar {
    pub fn new() -> Self {
        Self::default()
    }
}

impl AddressReader for AppleEventsAddressBar {
    fn host(&mut self, _window: u64, browser: &str, _title: u64) -> Address {
        let key = app_key(browser);
        if self.denied.contains(&key) {
            return Address::Host(None);
        }
        let Some(script) = front_tab_script(browser) else {
            return Address::Host(None);
        };
        match ask(&script) {
            Asked::Address(address) => Address::Host(host_of_address(&address)),
            Asked::Denied => {
                self.denied.insert(key);
                Address::Host(None)
            }
            Asked::Failed => Address::Host(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_name_the_browser_by_bundle_id() {
        assert_eq!(
            front_tab_script("com.apple.Safari").unwrap(),
            "tell application id \"com.apple.Safari\" to return URL of current tab of front window"
        );
        assert!(
            front_tab_script("com.google.Chrome")
                .unwrap()
                .contains("URL of active tab of front window")
        );
        assert!(front_tab_script("bad\" & do shell script \"x").is_none());
    }

    #[test]
    fn reads_this_desktop_without_failing() {
        let mut apps = MacApps::new();
        if let (_, Some((key, name)), _) = apps.foreground_window() {
            assert!(!key.is_empty() && !name.is_empty());
        }
        for (key, _) in apps.running() {
            assert!(!key.is_empty());
        }
    }
}
