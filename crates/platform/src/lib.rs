//! The OS pieces behind `keybard-overlay-core`'s traits. Windows is implemented;
//! Linux and macOS have stubs that say where their work goes.
//!
//! * `hid_backend`: hidapi behind `core::hid::HidBackend` (every platform).
//! * `lock`: the single-instance lock, compatible with Qt's `QLockFile` (every platform).
//! * `windows`: window stacking, modifier and layout reads, the foreground hook, screen
//!   capture and the taskbar theme (Windows only).
//! * `mac_apps`, `linux_apps`: app rules (the app in front) on macOS and Linux.
//! * `unix`: notes for the Linux and macOS work, with stand-ins that report unavailable.

#[cfg(windows)]
pub mod address_bar;
#[cfg(windows)]
pub mod apps;
#[cfg(target_os = "linux")]
pub mod atspi;
#[cfg(target_os = "linux")]
pub mod gnome;
pub mod hid_backend;
#[cfg(target_os = "linux")]
pub mod linux_apps;
pub mod lock;
#[cfg(target_os = "macos")]
pub mod mac_apps;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(windows)]
pub mod popup_menu;
pub mod stacks;
#[cfg(not(windows))]
pub mod unix;
#[cfg(windows)]
pub mod windows;

use keybard_overlay_core::keyboard_layout::LayoutReader;
use keybard_overlay_core::modifiers::ModifierSource;

/// The keyboard layout reader for this computer.
pub fn layout_reader() -> LayoutReader {
    let env = |name: &str| std::env::var(name).ok();
    LayoutReader::for_platform(
        keybard_overlay_core::keyboard_layout::current_platform(),
        &env,
        |kind| {
            #[cfg(windows)]
            if kind == keybard_overlay_core::keyboard_layout::SourceKind::Windows {
                return Ok(Box::new(windows::layout_source()));
            }
            Err(format!("no {kind:?} layout source on this platform"))
        },
    )
}

/// The modifier reader for this computer: Windows reads Shift, Caps Lock and AltGr;
/// elsewhere it reports unknown (None) until the platform work is done.
pub fn modifier_source() -> Box<dyn ModifierSource> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsModifiers)
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacModifiers)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Box::new(keybard_overlay_core::modifiers::NoModifiers)
    }
}

/// App rules: which app is in front, and the apps with windows. Windows: the program's file
/// name; macOS: the bundle ID; Linux: the X11 class or the Wayland app_id, on X11, sway,
/// Hyprland and KDE Plasma (with kdotool). Elsewhere (GNOME on Wayland) none.
pub fn app_source() -> Box<dyn keybard_overlay_core::app_rules::AppSource> {
    #[cfg(windows)]
    {
        Box::new(apps::WindowsApps::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(mac_apps::MacApps::new())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux_apps::LinuxApps::new())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Box::new(keybard_overlay_core::app_rules::NoApps)
    }
}

/// Site rules: the host name in the browser in front, read on a thread of its own. Windows reads
/// the address bar through UI Automation; macOS asks Safari and the Chromium-based browsers
/// through Apple Events (once allowed); Linux reads it through AT-SPI, with accessibility turned
/// on only while a board has a website rule.
pub fn site_watcher() -> keybard_overlay_core::site_rules::SiteWatcher {
    use keybard_overlay_core::site_rules::{AddressReader, NoAddressBar, SiteWatcher, TimedReader};
    let watcher = SiteWatcher::new(|done| {
        Box::new(TimedReader::new(
            || -> Box<dyn AddressReader> {
                #[cfg(windows)]
                if let Ok(bar) = address_bar::UiaAddressBar::new() {
                    return Box::new(bar);
                }
                #[cfg(target_os = "macos")]
                return Box::new(mac_apps::AppleEventsAddressBar::new());
                #[cfg(target_os = "linux")]
                return Box::new(atspi::AtspiAddressBar::new());
                #[allow(unreachable_code)]
                Box::new(NoAddressBar)
            },
            done,
        ))
    });
    #[cfg(target_os = "linux")]
    let watcher = {
        let mut accessibility = atspi::Accessibility::new();
        watcher.with_wanted_hook(move |on| accessibility.want(on))
    };
    if cfg!(target_os = "macos") {
        // An Apple Events question takes longer than a UI Automation read, and macOS gives no tab
        // title to notice a tab change: wait up to 0.6 s, and ask again every second.
        watcher.with_timing(0.6, 1.0)
    } else {
        watcher
    }
}

/// Whether the taskbar/tray (Windows) is light. Elsewhere false until the platform work is done
/// (Python asks Qt's color scheme there).
pub fn taskbar_is_light() -> bool {
    #[cfg(windows)]
    {
        windows::taskbar_is_light()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// How much larger than the display's scale the web view draws pages (Windows' Text size
/// setting); 1.0 elsewhere.
pub fn text_scale() -> f64 {
    #[cfg(windows)]
    {
        windows::text_scale()
    }
    #[cfg(not(windows))]
    {
        1.0
    }
}
