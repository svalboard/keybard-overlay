//! App Layers probe: prints which app is in front and the apps with windows, as the Overlay sees
//! them, with each one's app ID. Changes nothing and sends nothing to a board.
//!
//!     cargo run -p keybard-overlay-platform --example probe_apps [seconds]
//!
//! With seconds, it prints the app in front once a second for that long (switch apps meanwhile).
//! On macOS, `--scripts` prints the Apple Events scripts the website rules use, one per line,
//! for a syntax check with osacompile (no browser is asked anything).

use keybard_overlay_core::app_rules::{app_id, platform_name, running_apps};

fn main() {
    let arg = std::env::args().nth(1);
    #[cfg(target_os = "macos")]
    if arg.as_deref() == Some("--scripts") {
        for browser in keybard_overlay_core::site_rules::MAC_SAFARI
            .iter()
            .chain(keybard_overlay_core::site_rules::MAC_CHROMIUM)
        {
            if let Some(script) = keybard_overlay_platform::mac_apps::front_tab_script(browser) {
                println!("{browser}\t{script}");
            }
        }
        return;
    }
    let seconds: u64 = arg.and_then(|a| a.parse().ok()).unwrap_or(0);
    #[cfg(target_os = "linux")]
    println!(
        "desktop: {:?}",
        keybard_overlay_platform::linux_apps::LinuxApps::new().desktop()
    );
    let mut source = keybard_overlay_platform::app_source();
    println!("platform: {}", platform_name());
    let front = source.foreground();
    println!(
        "in front: {}",
        front.map_or("none".into(), |(key, name)| format!(
            "{key} ({name}) id {:08x}",
            app_id(&key)
        ))
    );
    for (key, name) in running_apps(source.as_mut()) {
        println!("  running: {key} ({name}) id {:08x}", app_id(&key));
    }
    for _ in 0..seconds {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let front = source.foreground();
        println!(
            "in front: {}",
            front.map_or("none".into(), |(key, _)| format!(
                "{key} id {:08x}",
                app_id(&key)
            ))
        );
    }
}
