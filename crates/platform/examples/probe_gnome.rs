//! GNOME on Wayland probe: Keybard Overlay's GNOME Shell extension, as the app sees it. Prints
//! app keys and window numbers, never a title.
//!
//!     cargo run -p keybard-overlay-platform --example probe_gnome status
//!     cargo run -p keybard-overlay-platform --example probe_gnome install
//!     cargo run -p keybard-overlay-platform --example probe_gnome update
//!     cargo run -p keybard-overlay-platform --example probe_gnome watch <seconds>
//!
//! `install` and `update` run `gnome-extensions` as the app does; the others change nothing.

#[cfg(target_os = "linux")]
fn main() {
    use keybard_overlay_core::app_rules::{AppSource, app_id};
    use keybard_overlay_platform::gnome;
    use keybard_overlay_platform::linux_apps::LinuxApps;
    let mode = std::env::args().nth(1).unwrap_or_else(|| "status".into());
    match mode.as_str() {
        "install" => println!("install -> {:?}", gnome::install(None)),
        "update" => println!("update -> {:?}", gnome::update_installed()),
        "status" => {
            let mut apps = LinuxApps::new();
            std::thread::sleep(std::time::Duration::from_millis(500));
            let info = gnome::shell_info();
            println!(
                "desktop {:?} | knows windows {} | status {:?} | shell {:?} state {:?} | sites {:?} | extra {:?}",
                apps.desktop(),
                apps.knows_windows(),
                apps.gnome_status(),
                info.version,
                info.state,
                apps.sites_status(),
                apps.snapshot_extra()
            );
        }
        "watch" => {
            let seconds: f64 = std::env::args()
                .nth(2)
                .and_then(|s| s.parse().ok())
                .unwrap_or(10.0);
            let mut apps = LinuxApps::new();
            let end = std::time::Instant::now() + std::time::Duration::from_secs_f64(seconds);
            let mut last = None;
            while std::time::Instant::now() < end {
                let (window, app, title) = apps.foreground_window();
                let now = (
                    apps.knows_windows(),
                    app.clone(),
                    window,
                    title.map(|t| t.len()),
                );
                if last.as_ref() != Some(&now) {
                    let id = app.as_ref().map_or(0, |(key, _)| app_id(key));
                    println!(
                        "ext={} app={:?} id={id:08X} window={:?} title_len={:?} running={:?}",
                        now.0,
                        now.1,
                        now.2,
                        now.3,
                        apps.running()
                    );
                    last = Some(now);
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
        other => eprintln!("unknown mode {other}"),
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("GNOME on Wayland is Linux only.");
}
