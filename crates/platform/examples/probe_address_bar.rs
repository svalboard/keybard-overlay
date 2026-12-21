//! Read-only check that site rules can read the browser's address bar on this computer.
//! Windows: the browser window nearest the top, through UI Automation; Linux: the window in
//! front, through AT-SPI. Prints only the host name and how long the read took. Never the address,
//! never the title; changes no focus, sends nothing.
//!
//!     cargo run -p keybard-overlay-platform --example probe_address_bar

#[cfg(windows)]
fn main() {
    use keybard_overlay_core::site_rules::{Address, AddressReader, is_browser};
    use keybard_overlay_platform::address_bar::UiaAddressBar;
    use std::time::Instant;
    use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextLengthW, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::{BOOL, PWSTR};

    unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` is the Vec below, alive for the enumeration.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(window) };
        BOOL(1)
    }
    fn program(window: HWND) -> Option<String> {
        let mut pid = 0u32;
        // SAFETY: plain queries; the process handle is closed below.
        unsafe {
            GetWindowThreadProcessId(window, Some(&mut pid));
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buffer = [0u16; 1024];
            let mut size = buffer.len() as u32;
            let ok = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut size,
            );
            let _ = CloseHandle(process);
            ok.ok()?;
            let path = String::from_utf16_lossy(&buffer[..size as usize]);
            Some(path.rsplit('\\').next()?.to_ascii_lowercase())
        }
    }

    let mut windows: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `windows`.
    unsafe {
        let _ = EnumWindows(
            Some(collect),
            LPARAM(&mut windows as *mut Vec<HWND> as isize),
        );
    }
    // EnumWindows lists in Z order: the first visible titled browser window is nearest the top.
    let found = windows.into_iter().find_map(|w| {
        // SAFETY: plain queries on handles from EnumWindows.
        let shown = unsafe { IsWindowVisible(w).as_bool() && GetWindowTextLengthW(w) > 0 };
        let name = program(w)?;
        (shown && is_browser(&name)).then_some((w, name))
    });
    let Some((window, browser)) = found else {
        println!("No browser window found");
        return;
    };
    let mut bar = UiaAddressBar::new().expect("UI Automation");
    for label in ["first read (finds the address bar)", "second read (cached)"] {
        let start = Instant::now();
        let shown = match bar.host(window.0 as usize as u64, &browser, 0) {
            Address::Keep => "address bar has the keyboard (kept the last host)".to_string(),
            Address::Host(Some(host)) => host,
            Address::Host(None) => "none (not a web page, or not found)".to_string(),
        };
        println!(
            "{browser}: host = {shown} · {label}: {:.0} ms",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}

/// Linux: the window in front (X11, sway, Hyprland, KDE) and, if it is a browser, its address
/// bar's host through AT-SPI, read twice. `--watch <seconds>` reads every half second.
#[cfg(target_os = "linux")]
fn main() {
    use keybard_overlay_core::app_rules::AppSource;
    use keybard_overlay_core::site_rules::{Address, AddressReader, is_browser, title_hash};
    use keybard_overlay_platform::atspi::AtspiAddressBar;
    use keybard_overlay_platform::linux_apps::LinuxApps;
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().collect();
    let watch = args
        .iter()
        .position(|a| a == "--watch")
        .and_then(|i| args.get(i + 1)?.parse::<f64>().ok());
    let mut apps = LinuxApps::new();
    let mut bar = AtspiAddressBar::new();
    let until = Instant::now() + Duration::from_secs_f64(watch.unwrap_or(0.0));
    loop {
        let (window, front, title) = apps.foreground_window();
        let title = title_hash(title.as_deref().unwrap_or(""));
        let Some((program, _)) = front else {
            println!("no window in front ({:?})", apps.desktop());
            return;
        };
        if !is_browser(&program) {
            println!("{program}: not a browser");
        } else {
            for label in ["read", "again (kept)"] {
                let start = Instant::now();
                let shown = match bar.host(window.unwrap_or(0), &program, title) {
                    Address::Keep => {
                        "address bar has the keyboard (kept the last host)".to_string()
                    }
                    Address::Host(Some(host)) => host,
                    Address::Host(None) => {
                        "none (not a web page, accessibility off, or not found)".to_string()
                    }
                };
                println!(
                    "{program}: host = {shown} · {label}: {:.1} ms",
                    start.elapsed().as_secs_f64() * 1000.0
                );
                if watch.is_some() {
                    break;
                }
            }
        }
        if watch.is_none() || Instant::now() >= until {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
fn main() {
    println!("Windows and Linux only");
}
