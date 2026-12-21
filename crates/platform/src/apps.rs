//! App rules on Windows: which program is in front, and the programs with windows.
//! Port of `_Windows` in `keybard_host/foreground.py`. Reads only: window handles, process
//! image names and the programs' version resources.

use std::collections::HashMap;
use std::path::Path;

use keybard_overlay_core::app_rules::AppSource;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GW_OWNER, GWL_EXSTYLE, GetForegroundWindow, GetWindow,
    GetWindowLongW, GetWindowThreadProcessId, InternalGetWindowText, IsWindowVisible,
    WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR};

/// A Store app's window belongs to this host; the app is the child of another process.
const FRAME_HOST: &str = "applicationframehost.exe";

#[derive(Default)]
pub struct WindowsApps {
    /// Program path -> its FileDescription ("Google Chrome"), or its name without `.exe`.
    descriptions: HashMap<String, String>,
}

fn pid_of(window: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: any handle is accepted; an invalid one leaves pid 0.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

fn path_of_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    // SAFETY: a query-only handle, closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buffer = [0u16; 1024];
    let mut size = buffer.len() as u32;
    // SAFETY: the buffer and its length match.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut size,
        )
    };
    // SAFETY: our own handle.
    unsafe {
        let _ = CloseHandle(process);
    }
    ok.ok()?;
    Some(String::from_utf16_lossy(&buffer[..size as usize]))
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn file_description(path: &str) -> Option<String> {
    let wide = HSTRING::from(path);
    // SAFETY: a valid path string; the size call reads only the file.
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(wide.as_ptr()), None) };
    if size == 0 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    // SAFETY: the buffer is `size` bytes.
    unsafe { GetFileVersionInfoW(PCWSTR(wide.as_ptr()), None, size, data.as_mut_ptr().cast()) }
        .ok()?;
    let query = |name: &str| -> Option<(*const u8, u32)> {
        let name = HSTRING::from(name);
        let mut pointer = std::ptr::null_mut();
        let mut length = 0u32;
        // SAFETY: the pointer returned points into `data`, which outlives its use below.
        let ok = unsafe {
            VerQueryValueW(
                data.as_ptr().cast(),
                PCWSTR(name.as_ptr()),
                &mut pointer,
                &mut length,
            )
        };
        (ok.as_bool() && !pointer.is_null()).then_some((pointer as *const u8, length))
    };
    let mut pages = Vec::new();
    if let Some((pointer, length)) = query("\\VarFileInfo\\Translation") {
        // SAFETY: `length` bytes of (language, code page) u16 pairs inside `data`.
        let words =
            unsafe { std::slice::from_raw_parts(pointer.cast::<u16>(), length as usize / 2) };
        pages.extend(words.chunks_exact(2).map(|w| (w[0], w[1])));
    }
    pages.extend([(0x0409, 0x04B0), (0x0409, 0x04E4)]);
    for (language, codepage) in pages {
        let name = format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\FileDescription");
        if let Some((pointer, length)) = query(&name)
            && length > 1
        {
            // SAFETY: `length` UTF-16 units (with the terminator) inside `data`.
            let text =
                unsafe { std::slice::from_raw_parts(pointer.cast::<u16>(), length as usize) };
            let text = String::from_utf16_lossy(text);
            let text = text.trim_end_matches('\0').trim();
            if !text.is_empty() {
                return Some(text.to_string());
            }
        }
    }
    None
}

unsafe extern "system" fn collect(window: HWND, list: LPARAM) -> BOOL {
    // SAFETY: `list` is the Vec passed by the caller, alive for the enumeration.
    let list = unsafe { &mut *(list.0 as *mut Vec<HWND>) };
    list.push(window);
    BOOL(1)
}

fn top_level_windows() -> Vec<HWND> {
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `list`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut list as *mut Vec<HWND> as isize));
    }
    list
}

fn child_windows(parent: HWND) -> Vec<HWND> {
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: as above.
    unsafe {
        let _ = EnumChildWindows(
            Some(parent),
            Some(collect),
            LPARAM(&mut list as *mut Vec<HWND> as isize),
        );
    }
    list
}

fn cloaked(window: HWND) -> bool {
    let mut value = 0i32;
    // SAFETY: a 4-byte attribute into a 4-byte value.
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&mut value as *mut i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    }
    .is_ok()
        && value != 0
}

/// A window's title, read from the system's copy: never a message to the window.
///
/// `GetWindowTextW` sends WM_GETTEXT to a window of this process and waits for its thread to
/// answer. A thread that owns a window but isn't reading messages (the menu thread between
/// menus, a busy UI thread) then holds the caller forever: the host thread hung this way when
/// the hidden owner of the tray menu was left in front after a choice.
pub fn window_title(window: HWND) -> String {
    let mut buffer = [0u16; 1024];
    // SAFETY: the buffer and its length match; a closed window reads as empty.
    let length = unsafe { InternalGetWindowText(window, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.clamp(0, buffer.len() as i32) as usize])
}

/// On the taskbar: visible, unowned, titled, not a tool window, not cloaked.
fn on_taskbar(window: HWND) -> bool {
    // SAFETY: plain queries on a handle from EnumWindows; a closed one reads as none.
    let shown = unsafe {
        IsWindowVisible(window).as_bool()
            && GetWindow(window, GW_OWNER).map_or(true, |owner| owner.0.is_null())
            && (GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) == 0
    };
    shown && !window_title(window).is_empty() && !cloaked(window)
}

impl WindowsApps {
    pub fn new() -> Self {
        Self::default()
    }

    fn description(&mut self, path: &str) -> String {
        if let Some(name) = self.descriptions.get(path) {
            return name.clone();
        }
        let name = file_description(path).unwrap_or_else(|| {
            Path::new(path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        if self.descriptions.len() > 512 {
            self.descriptions.clear();
        }
        self.descriptions.insert(path.to_string(), name.clone());
        name
    }

    fn app_of_window(&mut self, window: HWND) -> Option<(String, String)> {
        let pid = pid_of(window);
        let mut path = path_of_pid(pid)?;
        if file_name(&path).eq_ignore_ascii_case(FRAME_HOST)
            && let Some(other) = child_windows(window)
                .into_iter()
                .map(pid_of)
                .find(|other| *other != 0 && *other != pid)
            && let Some(app) = path_of_pid(other)
        {
            path = app;
        }
        let name = self.description(&path);
        Some((file_name(&path), name))
    }
}

impl AppSource for WindowsApps {
    fn foreground(&mut self) -> Option<(String, String)> {
        // SAFETY: no arguments; a null result means no window is in front.
        let window = unsafe { GetForegroundWindow() };
        if window.0.is_null() {
            return None;
        }
        self.app_of_window(window)
    }

    /// For site rules: the window handle, and its title (kept by the caller only as a hash).
    fn foreground_window(&mut self) -> (Option<u64>, Option<(String, String)>, Option<String>) {
        // SAFETY: no arguments; a null result means no window is in front.
        let window = unsafe { GetForegroundWindow() };
        if window.0.is_null() {
            return (None, None, None);
        }
        let title = window_title(window);
        (
            Some(window.0 as usize as u64),
            self.app_of_window(window),
            Some(title),
        )
    }

    fn running(&mut self) -> Vec<(String, String)> {
        top_level_windows()
            .into_iter()
            .filter(|w| on_taskbar(*w))
            .filter_map(|w| self.app_of_window(w))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window of this process whose thread reads no messages, as the menu thread's was
    /// between menus: reading its title must not wait for that thread.
    #[test]
    fn a_title_read_never_waits_on_a_thread_of_this_process() {
        use std::sync::mpsc;
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP};
        use windows::core::w;
        let (made, window) = mpsc::channel::<isize>();
        let (release, parked) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            // SAFETY: a hidden window of a system class, owned by this thread.
            let owner = unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("Keybard title test"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .unwrap();
            made.send(owner.0 as isize).unwrap();
            let _ = parked.recv(); // owns the window and reads no messages
        });
        let owner = window.recv().unwrap();
        let (done, read) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(window_title(HWND(owner as *mut _)));
        });
        let title = read
            .recv_timeout(Duration::from_secs(3))
            .expect("the title read waited on a thread that reads no messages");
        assert_eq!(title, "Keybard title test");
        drop(release);
    }

    #[test]
    fn reads_this_desktop_without_failing() {
        let mut apps = WindowsApps::new();
        // A test runner may have no window in front; when there is one it has a program name.
        if let Some((key, name)) = apps.foreground() {
            assert!(!key.is_empty() && !name.is_empty());
        }
        for (key, _) in apps.running() {
            assert!(key.to_ascii_lowercase().ends_with(".exe"), "{key}");
        }
    }
}
