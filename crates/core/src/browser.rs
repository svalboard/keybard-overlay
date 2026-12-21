//! Open Keybard Paranoid in a contained Chromium profile. Port of `keybard_host/browser.py`.
//!
//! A page's Content Security Policy cannot stop navigations, prerendering or
//! downloads, so paranoid mode also runs the browser behind a dead proxy: every
//! non-loopback request fails, while Chromium still bypasses proxies for
//! 127.0.0.1, so the local Keybard Overlay keeps working. WebRTC is kept off the
//! network, and background services (sync, updates, safe-browsing pings) are off.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Keep in sync with scripts/Open-Paranoid.ps1.
pub const CONTAINMENT_FLAGS: &[&str] = &[
    "--proxy-server=http://127.0.0.1:9",
    "--webrtc-ip-handling-policy=disable_non_proxied_udp",
    "--disable-background-networking",
    "--disable-sync",
    "--disable-component-update",
    "--no-first-run",
    "--no-default-browser-check",
];

/// macOS app bundles, checked in /Applications and then ~/Applications.
pub const MAC_BROWSERS: &[&str] = &[
    "Google Chrome.app/Contents/MacOS/Google Chrome",
    "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
];

/// Linux commands, in order of preference.
pub const LINUX_BROWSERS: &[&str] = &[
    "google-chrome",
    "google-chrome-stable",
    "microsoft-edge",
    "microsoft-edge-stable",
    "chromium",
    "chromium-browser",
];

/// Windows installs, under %PROGRAMFILES%, %PROGRAMFILES(X86)% and %LOCALAPPDATA%.
pub const WINDOWS_BROWSERS: &[&str] = &[
    r"Google\Chrome\Application\chrome.exe",
    r"Microsoft\Edge\Application\msedge.exe",
];

/// What `find_chromium` asks of the system; tests pass fakes.
pub struct Lookup<'a> {
    /// Python's `sys.platform` name ("win32", "darwin", "linux...").
    pub platform: &'a str,
    pub env: &'a dyn Fn(&str) -> Option<String>,
    pub is_file: &'a dyn Fn(&Path) -> bool,
    /// `shutil.which`: a command's full path on PATH.
    pub which: &'a dyn Fn(&str) -> Option<PathBuf>,
    pub home: &'a dyn Fn() -> Option<PathBuf>,
}

/// `root` joined with a relative path written with either separator, one component at a time.
fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split(['/', '\\'])
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

pub fn find_chromium(lookup: &Lookup) -> Option<PathBuf> {
    let platform = lookup.platform;
    if platform.starts_with("linux") {
        return LINUX_BROWSERS.iter().find_map(|name| (lookup.which)(name));
    }
    if platform == "darwin" {
        let mut roots = vec![PathBuf::from("/Applications")];
        if let Some(home) = (lookup.home)() {
            roots.push(home.join("Applications"));
        }
        for root in roots {
            for rel in MAC_BROWSERS {
                let path = join(&root, rel);
                if (lookup.is_file)(&path) {
                    return Some(path);
                }
            }
        }
        return None;
    }
    for key in ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"] {
        let Some(root) = (lookup.env)(key).filter(|r| !r.is_empty()) else {
            continue;
        };
        for rel in WINDOWS_BROWSERS {
            let path = join(Path::new(&root), rel);
            if (lookup.is_file)(&path) {
                return Some(path);
            }
        }
    }
    None
}

/// `shutil.which` for a bare command name: the first PATH entry holding it as a file.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .map(str::to_string)
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// `find_chromium` on this computer.
pub fn find_chromium_here() -> Option<PathBuf> {
    let home =
        || std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    find_chromium(&Lookup {
        platform: crate::keyboard_layout::current_platform(),
        env: &|k| std::env::var(k).ok(),
        is_file: &|p| p.is_file(),
        which: &which,
        home: &home,
    })
}

pub fn contained_command(browser: &Path, profile: &Path, url: &str) -> Vec<String> {
    let mut command = vec![
        browser.to_string_lossy().into_owned(),
        format!("--user-data-dir={}", profile.to_string_lossy()),
    ];
    command.extend(CONTAINMENT_FLAGS.iter().map(|f| f.to_string()));
    command.push(format!("--app={url}"));
    command
}

pub fn open_contained(url: &str, profile: &Path) -> bool {
    let Some(browser) = find_chromium_here() else {
        return false;
    };
    if std::fs::create_dir_all(profile).is_err() {
        return false;
    }
    let command = contained_command(&browser, profile, url);
    Command::new(&command[0])
        .args(&command[1..])
        .spawn()
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    // test_server.py: ServerTests.test_contained_browser_blocks_non_loopback_traffic

    #[test]
    fn test_contained_browser_blocks_non_loopback_traffic() {
        let command = contained_command(
            Path::new("chrome.exe"),
            Path::new("C:/profile dir"),
            "http://127.0.0.1:5178/",
        );
        assert!(command.contains(&"--proxy-server=http://127.0.0.1:9".to_string()));
        assert!(
            command.contains(&"--webrtc-ip-handling-policy=disable_non_proxied_udp".to_string())
        );
        // Chrome's switch is --webrtc-ip-handling-policy; a misspelt switch is silently ignored and leaks STUN.
        assert!(!CONTAINMENT_FLAGS.iter().any(|f| f.contains("force-webrtc")));
        assert!(command.contains(&"--user-data-dir=C:/profile dir".to_string()));
        // An explicit bypass list would drop Chromium's implicit loopback bypass and break the host.
        assert!(
            !CONTAINMENT_FLAGS
                .iter()
                .any(|f| f.starts_with("--proxy-bypass-list"))
        );
        assert_eq!(command.first().map(String::as_str), Some("chrome.exe"));
        assert_eq!(
            command.last().map(String::as_str),
            Some("--app=http://127.0.0.1:5178/")
        );
        assert_eq!(command.len(), 2 + CONTAINMENT_FLAGS.len() + 1);
    }

    // test_linux.py: FindChromiumOnLinux

    #[test]
    fn test_first_installed_browser_wins() {
        let which = |name: &str| match name {
            "chromium" => Some(PathBuf::from("/usr/bin/chromium")),
            "microsoft-edge" => Some(PathBuf::from("/usr/bin/microsoft-edge")),
            _ => None,
        };
        let lookup = Lookup {
            platform: "linux",
            env: &no_env,
            is_file: &|_| false,
            which: &which,
            home: &|| None,
        };
        assert_eq!(
            find_chromium(&lookup),
            Some(PathBuf::from("/usr/bin/microsoft-edge"))
        );
    }

    #[test]
    fn test_none_installed() {
        let lookup = Lookup {
            platform: "linux",
            env: &no_env,
            is_file: &|_| true,
            which: &|_| None,
            home: &|| None,
        };
        assert_eq!(find_chromium(&lookup), None);
    }

    // test_macos.py: BrowserTests

    #[test]
    fn test_mac_finds_chrome_or_edge_app_bundles() {
        let home = PathBuf::from("/Users/someone");
        let edge = join(
            &home,
            "Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        );
        let chrome = join(
            Path::new("/Applications"),
            "Google Chrome.app/Contents/MacOS/Google Chrome",
        );
        let home_fn = || Some(home.clone());
        let both = |p: &Path| p == edge || p == chrome;
        let lookup = Lookup {
            platform: "darwin",
            env: &no_env,
            is_file: &both,
            which: &|_| None,
            home: &home_fn,
        };
        assert_eq!(find_chromium(&lookup), Some(chrome.clone()));
        let only_edge = |p: &Path| p == edge;
        let lookup = Lookup {
            platform: "darwin",
            env: &no_env,
            is_file: &only_edge,
            which: &|_| None,
            home: &home_fn,
        };
        assert_eq!(find_chromium(&lookup), Some(edge.clone()));
        let lookup = Lookup {
            platform: "darwin",
            env: &no_env,
            is_file: &|_| false,
            which: &|_| None,
            home: &home_fn,
        };
        assert_eq!(find_chromium(&lookup), None);
    }

    #[test]
    fn test_windows_lookup_is_unchanged() {
        let root = std::env::temp_dir().join(format!("kbo-browser-test-{}", std::process::id()));
        let chrome = root
            .join("Google")
            .join("Chrome")
            .join("Application")
            .join("chrome.exe");
        std::fs::create_dir_all(chrome.parent().unwrap()).unwrap();
        std::fs::write(&chrome, b"").unwrap();
        let root_text = root.to_string_lossy().into_owned();
        let env = |k: &str| match k {
            "PROGRAMFILES" => Some(root_text.clone()),
            "PROGRAMFILES(X86)" | "LOCALAPPDATA" => Some(String::new()),
            _ => None,
        };
        let lookup = Lookup {
            platform: "win32",
            env: &env,
            is_file: &|p| p.is_file(),
            which: &|_| None,
            home: &|| None,
        };
        let found = find_chromium(&lookup);
        std::fs::remove_dir_all(&root).ok();
        assert_eq!(found, Some(chrome));
    }

    #[test]
    fn windows_prefers_chrome_then_edge_across_roots() {
        let env = |k: &str| match k {
            "PROGRAMFILES" => Some("P".to_string()),
            "LOCALAPPDATA" => Some("L".to_string()),
            _ => None,
        };
        let edge = join(Path::new("P"), WINDOWS_BROWSERS[1]);
        let local_chrome = join(Path::new("L"), WINDOWS_BROWSERS[0]);
        let is_file = |p: &Path| p == edge || p == local_chrome;
        let lookup = Lookup {
            platform: "win32",
            env: &env,
            is_file: &is_file,
            which: &|_| None,
            home: &|| None,
        };
        assert_eq!(find_chromium(&lookup), Some(edge)); // the first root wins
    }
}
