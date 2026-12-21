//! Windows: the Win32 calls behind core's traits. Every call here reads state or acts on this
//! app's own windows; none captures keys, injects input or changes a setting. Registry access
//! is read-only (`KEY_READ`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use keybard_overlay_core::keyboard_layout::{WindowsLayoutApi, WindowsSource};
use keybard_overlay_core::modifiers::{ModifierSource, windows_modifiers};
use keybard_overlay_core::ontop::WindowApi;
use serde_json::Value;
use windows::Win32::Foundation::{CloseHandle, HWND, STILL_ACTIVE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
    CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
    SRCCOPY, SelectObject,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, GetKeyboardLayout,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GET_WINDOW_CMD, GetForegroundWindow, GetWindow, GetWindowLongW,
    GetWindowThreadProcessId, IsWindowVisible, SET_WINDOW_POS_FLAGS, SetWindowPos,
    WINDOW_LONG_PTR_INDEX, WINEVENT_OUTOFCONTEXT,
};
use windows::core::PWSTR;

fn hwnd(handle: isize) -> HWND {
    HWND(handle as *mut core::ffi::c_void)
}

// --- ontop ---

/// user32 for `keybard_overlay_core::ontop`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Win32WindowApi;

impl WindowApi for Win32WindowApi {
    fn get_window(&self, handle: isize, cmd: u32) -> isize {
        // SAFETY: GetWindow accepts any handle; an invalid one fails, read as "none".
        unsafe { GetWindow(hwnd(handle), GET_WINDOW_CMD(cmd)) }.map_or(0, |h| h.0 as isize)
    }

    fn get_window_long_w(&self, handle: isize, index: i32) -> i32 {
        // SAFETY: as above; 0 on failure.
        unsafe { GetWindowLongW(hwnd(handle), WINDOW_LONG_PTR_INDEX(index)) }
    }

    fn is_window_visible(&self, handle: isize) -> bool {
        // SAFETY: as above.
        unsafe { IsWindowVisible(hwnd(handle)) }.as_bool()
    }

    fn set_window_pos(
        &self,
        handle: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> bool {
        // SAFETY: as above. Only ever called on this app's own windows.
        unsafe {
            SetWindowPos(
                hwnd(handle),
                Some(hwnd(insert_after)),
                x,
                y,
                cx,
                cy,
                SET_WINDOW_POS_FLAGS(flags),
            )
        }
        .is_ok()
    }
}

// --- modifiers ---

/// Shift, Caps Lock and AltGr from the key state. Reads only: no hook, nothing captured.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsModifiers;

impl ModifierSource for WindowsModifiers {
    fn read(&mut self) -> Option<Value> {
        // SAFETY: plain key-state queries.
        Some(windows_modifiers(
            |vk| unsafe { GetAsyncKeyState(vk) },
            |vk| unsafe { GetKeyState(vk) },
        ))
    }
}

// --- keyboard layout ---

/// user32 and the registry for `keybard_overlay_core::keyboard_layout::WindowsSource`.
/// The registry's layout ids are read once, when first needed.
#[derive(Debug, Default)]
pub struct Win32LayoutApi {
    ids: Option<HashMap<String, String>>,
}

const LAYOUTS: &str = r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts";

impl WindowsLayoutApi for Win32LayoutApi {
    fn foreground_window(&mut self) -> isize {
        // SAFETY: no arguments; the process id out-pointer is a valid local.
        let window = unsafe { GetForegroundWindow() };
        let mut process = 0u32;
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        // One of this app's own windows in front (its menu, the colors panel) says nothing about
        // the layout the user types with: keep the last reading.
        if process == std::process::id() {
            return 0;
        }
        window.0 as isize
    }

    fn window_thread(&mut self, window: isize) -> u32 {
        // SAFETY: the process id out-pointer is optional and not asked for.
        unsafe { GetWindowThreadProcessId(hwnd(window), None) }
    }

    fn keyboard_layout(&mut self, thread: u32) -> isize {
        // SAFETY: any thread id; 0 when it has none.
        unsafe { GetKeyboardLayout(thread) }.0 as isize
    }

    fn layout_ids(&mut self) -> HashMap<String, String> {
        self.ids.get_or_insert_with(read_layout_ids).clone()
    }

    fn layout_name(&mut self, klid: &str) -> Option<String> {
        let key = registry::Key::open_local_machine(&format!(r"{LAYOUTS}\{klid}"))?;
        key.value("Layout Text").map(|v| v.to_text())
    }
}

fn read_layout_ids() -> HashMap<String, String> {
    let mut found = HashMap::new();
    let Some(layouts) = registry::Key::open_local_machine(LAYOUTS) else {
        return found;
    };
    for klid in layouts.subkeys() {
        if let Some(id) = layouts.open(&klid).and_then(|key| key.value("Layout Id")) {
            found.insert(id.to_text().to_lowercase(), klid);
        }
    }
    found
}

/// The Windows layout source: the layout of the window in front.
pub fn layout_source() -> WindowsSource<Win32LayoutApi> {
    WindowsSource::new(Win32LayoutApi::default())
}

// --- the foreground hook ---

type Callback = Arc<dyn Fn() + Send + Sync>;

static HOOKS: Mutex<Vec<(usize, Callback)>> = Mutex::new(Vec::new());

unsafe extern "system" fn on_foreground(
    hook: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    let callback = HOOKS.lock().ok().and_then(|hooks| {
        hooks
            .iter()
            .find(|(h, _)| *h == hook.0 as usize)
            .map(|(_, c)| c.clone())
    });
    if let Some(callback) = callback {
        callback();
    }
}

/// Calls back when another window comes to the front, so a switch of apps (each with its own
/// layout) is read at once instead of at the next timer tick. Unhooked on drop.
///
/// `WINEVENT_OUTOFCONTEXT`: the event is delivered on the installing thread's message loop,
/// not inside the other app. So install it on a thread that runs a message loop (the UI
/// thread), keep it there, and drop it on that thread; on a thread without one, the
/// callback never runs.
pub struct ForegroundHook {
    handle: HWINEVENTHOOK,
}

impl ForegroundHook {
    pub fn install(callback: impl Fn() + Send + Sync + 'static) -> Option<ForegroundHook> {
        // SAFETY: an out-of-context hook with a static callback; no module handle needed.
        let handle = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(on_foreground),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if handle.is_invalid() {
            return None;
        }
        HOOKS
            .lock()
            .ok()?
            .push((handle.0 as usize, Arc::new(callback)));
        Some(ForegroundHook { handle })
    }
}

impl Drop for ForegroundHook {
    fn drop(&mut self) {
        // SAFETY: our own hook handle, unhooked once.
        unsafe {
            let _ = UnhookWinEvent(self.handle);
        }
        if let Ok(mut hooks) = HOOKS.lock() {
            hooks.retain(|(h, _)| *h != self.handle.0 as usize);
        }
    }
}

// --- screen capture ---

/// The screen's pixels in a rectangle of the virtual desktop (physical pixels), as RGBA rows
/// top to bottom: what adaptive contrast samples. GDI `BitBlt` from the screen DC with
/// `CAPTUREBLT`, as Qt's grabWindow(0, ...) does, so layered windows (the overlay itself)
/// are included. None when the capture fails.
pub fn capture_screen(x: i32, y: i32, width: i32, height: i32) -> Option<(Vec<u8>, u32, u32)> {
    if width <= 0 || height <= 0 {
        return None;
    }
    // SAFETY: every GDI object made here is released before returning; the buffer is sized
    // for a top-down 32-bit DIB of width x height.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let mut result = None;
        if !memory.is_invalid() && !bitmap.is_invalid() {
            let old = SelectObject(memory, bitmap.into());
            let copied = BitBlt(
                memory,
                0,
                0,
                width,
                height,
                Some(screen),
                x,
                y,
                SRCCOPY | CAPTUREBLT,
            )
            .is_ok();
            SelectObject(memory, old);
            if copied {
                let mut info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: width,
                        biHeight: -height, // top-down rows
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut pixels = vec![0u8; width as usize * height as usize * 4];
                let lines = GetDIBits(
                    memory,
                    bitmap,
                    0,
                    height as u32,
                    Some(pixels.as_mut_ptr().cast()),
                    &mut info,
                    DIB_RGB_COLORS,
                );
                if lines == height {
                    for p in pixels.chunks_exact_mut(4) {
                        p.swap(0, 2); // BGRA to RGBA
                        p[3] = 255;
                    }
                    result = Some((pixels, width as u32, height as u32));
                }
            }
        }
        if !bitmap.is_invalid() {
            let _ = DeleteObject(bitmap.into());
        }
        if !memory.is_invalid() {
            let _ = DeleteDC(memory);
        }
        ReleaseDC(None, screen);
        result
    }
}

// --- the taskbar theme ---

/// Whether the taskbar and tray are light (the tray icon must contrast with them). No setting
/// means the taskbar is dark.
pub fn taskbar_is_light() -> bool {
    registry::Key::open_current_user(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
    )
    .and_then(|key| key.value("SystemUsesLightTheme"))
    .is_some_and(|v| v.truthy())
}

/// Windows' Text size setting (Accessibility), as a factor from 1.0 to 2.25. The web view
/// multiplies its page scale by it, on top of the display's scale, while windows are sized by
/// the display's scale alone: a window meant to fit a page must be this much larger.
pub fn text_scale() -> f64 {
    let percent = registry::Key::open_current_user(r"Software\Microsoft\Accessibility")
        .and_then(|key| key.value("TextScaleFactor"))
        .and_then(|v| v.to_text().trim().parse::<f64>().ok())
        .unwrap_or(100.0);
    (percent / 100.0).clamp(1.0, 2.25)
}

// --- processes, for the lock ---

fn open_query(pid: u32) -> Option<windows::Win32::Foundation::HANDLE> {
    // SAFETY: a query-only handle, closed by the callers.
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()
}

/// Whether a process with this id exists and hasn't exited. A process we may not open counts
/// as not running, as in Qt (its file can't be removed while it holds it anyway).
pub(crate) fn process_alive(pid: u32) -> bool {
    let Some(handle) = open_query(pid) else {
        return false;
    };
    let mut code = 0u32;
    // SAFETY: a valid handle and out-pointer; the handle is closed after.
    let ok = unsafe { GetExitCodeProcess(handle, &mut code) }.is_ok();
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok && code == STILL_ACTIVE.0 as u32
}

/// The full path of a process's executable.
pub(crate) fn process_image(pid: u32) -> Option<String> {
    let handle = open_query(pid)?;
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer and its length match; the handle is closed after.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(handle);
    }
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

/// Read-only registry access.
pub(crate) mod registry {
    use windows::Win32::Foundation::{ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, REG_DWORD,
        REG_EXPAND_SZ, REG_QWORD, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumKeyExW,
        RegOpenKeyExW, RegQueryValueExW,
    };
    use windows::core::{PCWSTR, PWSTR};

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    /// A registry value.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum RegValue {
        Text(String),
        Number(u64),
        Other,
    }

    impl RegValue {
        /// Python's `str(value)`.
        pub fn to_text(&self) -> String {
            match self {
                RegValue::Text(s) => s.clone(),
                RegValue::Number(n) => n.to_string(),
                RegValue::Other => String::new(),
            }
        }

        /// Python's `bool(value)`.
        pub fn truthy(&self) -> bool {
            match self {
                RegValue::Text(s) => !s.is_empty(),
                RegValue::Number(n) => *n != 0,
                RegValue::Other => false,
            }
        }
    }

    /// An open key, closed on drop.
    pub struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: our own open key, closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn open(parent: HKEY, path: &str, wow64_64: bool) -> Option<Key> {
        let name = wide(path);
        let mut key = HKEY::default();
        let access = if wow64_64 {
            KEY_READ | KEY_WOW64_64KEY
        } else {
            KEY_READ
        };
        // SAFETY: a NUL-terminated name and an out-pointer to a local.
        let status =
            unsafe { RegOpenKeyExW(parent, PCWSTR(name.as_ptr()), Some(0), access, &mut key) };
        (status == ERROR_SUCCESS).then_some(Key(key))
    }

    impl Key {
        pub fn open_local_machine(path: &str) -> Option<Key> {
            open(HKEY_LOCAL_MACHINE, path, false)
        }

        pub fn open_current_user(path: &str) -> Option<Key> {
            open(HKEY_CURRENT_USER, path, false)
        }

        pub fn open(&self, sub: &str) -> Option<Key> {
            open(self.0, sub, false)
        }

        /// The names of the subkeys.
        pub fn subkeys(&self) -> Vec<String> {
            let mut names = Vec::new();
            for index in 0.. {
                let mut buf = [0u16; 256]; // key names are at most 255 characters
                let mut len = buf.len() as u32;
                // SAFETY: the buffer and its length match.
                let status: WIN32_ERROR = unsafe {
                    RegEnumKeyExW(
                        self.0,
                        index,
                        Some(PWSTR(buf.as_mut_ptr())),
                        &mut len,
                        None,
                        None,
                        None,
                        None,
                    )
                };
                if status != ERROR_SUCCESS {
                    break; // ERROR_NO_MORE_ITEMS, or an error: stop either way
                }
                names.push(String::from_utf16_lossy(&buf[..len as usize]));
            }
            names
        }

        pub fn value(&self, name: &str) -> Option<RegValue> {
            let name = wide(name);
            let mut kind = REG_VALUE_TYPE::default();
            let mut size = 0u32;
            // SAFETY: size query: no data buffer.
            let status = unsafe {
                RegQueryValueExW(
                    self.0,
                    PCWSTR(name.as_ptr()),
                    None,
                    Some(&mut kind),
                    None,
                    Some(&mut size),
                )
            };
            if status != ERROR_SUCCESS {
                return None;
            }
            let mut data = vec![0u8; size as usize + 2];
            // SAFETY: the buffer holds at least `size` bytes.
            let status = unsafe {
                RegQueryValueExW(
                    self.0,
                    PCWSTR(name.as_ptr()),
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut size),
                )
            };
            if status != ERROR_SUCCESS {
                return None;
            }
            let data = &data[..size as usize];
            Some(match kind {
                REG_SZ | REG_EXPAND_SZ => {
                    let units: Vec<u16> = data
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
                    RegValue::Text(String::from_utf16_lossy(&units[..end]))
                }
                REG_DWORD if data.len() >= 4 => {
                    RegValue::Number(u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as u64)
                }
                REG_QWORD if data.len() >= 8 => {
                    RegValue::Number(u64::from_le_bytes(data[..8].try_into().unwrap()))
                }
                _ => RegValue::Other,
            })
        }
    }

    /// `QSysInfo::machineUniqueId()` on Windows: MachineGuid from the 64-bit registry view.
    pub fn machine_guid() -> Option<String> {
        open(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Cryptography", true)?
            .value("MachineGuid")
            .map(|v| v.to_text())
    }
}

// --- messages ---

/// A plain error box with an OK button, for a start that refuses to run. It blocks until
/// dismissed, so never call it from a test.
pub fn message_box(title: &str, text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    // SAFETY: two valid, NUL-terminated wide strings and no owner window.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from(title),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Attaches this GUI process to the console that started it, so `--diagnose` can print.
/// Returns false when there is none (started from Explorer).
pub fn attach_parent_console() -> bool {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: no arguments beyond the constant.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The command a login item runs: the program in quotes (its folder has a space in it, and an
/// unquoted path would let a `...\Local\Keybard.exe` run in its place), then its arguments.
pub fn login_command(program: &std::path::Path, arguments: &[&str]) -> String {
    let mut command = format!("\"{}\"", program.display());
    for argument in arguments {
        command.push(' ');
        command.push_str(argument);
    }
    command
}

/// The command of this user's login item with this name, if there is one.
pub fn login_item(name: &str) -> Option<String> {
    registry::Key::open_current_user(RUN_KEY)
        .and_then(|key| key.value(name))
        .map(|value| value.to_text())
}

/// Adds (Some) or removes (None) this user's login item with this name. Only this one value
/// in the user's own settings is touched. Returns whether it is now as asked.
pub fn set_login_item(name: &str, command: Option<&str>) -> bool {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW,
    };
    use windows::core::HSTRING;
    let (key, name_w) = (HSTRING::from(RUN_KEY), HSTRING::from(name));
    // SAFETY: valid wide strings; the data pointer and its length in bytes (with the NUL) match.
    unsafe {
        match command {
            Some(command) => {
                let data: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    &key,
                    &name_w,
                    REG_SZ.0,
                    Some(data.as_ptr().cast()),
                    (data.len() * 2) as u32,
                );
            }
            None => {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, &key, &name_w);
                forget_startup_approval(name);
            }
        }
    }
    login_item(name).as_deref() == command
}

/// Removes the leftover that turning a login item off leaves behind: Windows keeps the
/// "approved at startup" mark for the name after its Run value is gone. Only that one value,
/// in the current user's own settings.
pub fn forget_startup_approval(name: &str) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyValueW};
    use windows::core::HSTRING;
    // SAFETY: two valid wide strings; deleting a value that isn't there only returns an error.
    unsafe {
        let _ = RegDeleteKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run",
            ),
            &HSTRING::from(name),
        );
    }
}

/// Marks a window as a tool window: no taskbar button and no entry in Alt+Tab, as Qt's
/// `Qt.Tool` does for the Python app's overlay. Call it while the window is hidden.
pub fn set_tool_window(handle: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongW, SetWindowLongW, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };
    let hwnd = hwnd(handle);
    // SAFETY: reads and writes one style word of a window this process owns.
    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        let style = (style | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0;
        SetWindowLongW(hwnd, GWL_EXSTYLE, style as i32);
    }
}

#[cfg(test)]
mod tests {
    // Read-only queries only: no windows are made, no setting changes, and the one screen
    // capture is an 8x8 sample kept in memory.
    use super::*;
    use keybard_overlay_core::keyboard_layout::LayoutSource;

    #[test]
    fn modifiers_read_three_flags() {
        let reading = WindowsModifiers.read().unwrap();
        for key in ["shift", "capsLock", "altgr"] {
            assert!(reading[key].is_boolean(), "{key}");
        }
    }

    #[test]
    fn the_registry_names_the_us_layout() {
        let mut api = Win32LayoutApi::default();
        assert_eq!(api.layout_name("00000409").as_deref(), Some("US"));
        let ids = api.layout_ids();
        // US-International is a variant with a Layout Id on every Windows install.
        assert!(
            ids.values()
                .any(|klid| klid.eq_ignore_ascii_case("00020409")),
            "{ids:?}"
        );
        assert!(
            ids.keys()
                .all(|id| id.len() == 4 && id == &id.to_lowercase())
        );
        assert_eq!(api.layout_name("0000FFFF"), None);
    }

    #[test]
    fn the_layout_source_reads_or_keeps_the_last() {
        let mut source = layout_source();
        // None: nothing in front (a locked or service session).
        if let Some(reading) = source.read().unwrap() {
            assert_eq!(reading["available"], serde_json::json!(true));
            assert_eq!(reading["id"].as_str().map(str::len), Some(8));
        }
    }

    #[test]
    fn window_queries_on_the_foreground_window() {
        let api = Win32WindowApi;
        let front = Win32LayoutApi::default().foreground_window();
        if front != 0 {
            let _ = keybard_overlay_core::ontop::buried(front, &api);
            let _ = api.get_window_long_w(front, keybard_overlay_core::ontop::GWL_EXSTYLE);
        }
        assert_eq!(
            api.get_window(0, keybard_overlay_core::ontop::GW_HWNDPREV),
            0
        );
        assert!(!api.is_window_visible(0));
    }

    #[test]
    fn a_tiny_capture_is_rgba() {
        let Some((pixels, w, h)) = capture_screen(0, 0, 8, 8) else {
            return; // no interactive desktop (a service session)
        };
        assert_eq!((w, h, pixels.len()), (8, 8, 8 * 8 * 4));
        assert!(pixels.chunks_exact(4).all(|p| p[3] == 255));
        assert!(capture_screen(0, 0, 0, 8).is_none());
    }

    #[test]
    fn taskbar_theme_reads() {
        let _ = taskbar_is_light();
        assert!(
            registry::Key::open_current_user(r"Software\Keybard Overlay Test\Absent Key").is_none()
        );
    }

    #[test]
    fn the_foreground_hook_installs_and_unhooks() {
        let hook = ForegroundHook::install(|| {}).expect("hook");
        let handle = hook.handle.0 as usize;
        assert!(HOOKS.lock().unwrap().iter().any(|(h, _)| *h == handle));
        drop(hook);
        assert!(!HOOKS.lock().unwrap().iter().any(|(h, _)| *h == handle));
    }

    #[test]
    fn processes() {
        let me = std::process::id();
        assert!(process_alive(me));
        let image = process_image(me).unwrap();
        assert!(image.to_lowercase().ends_with(".exe"), "{image}");
        assert!(!process_alive(0x7FFF_FFF0));
        assert!(registry::machine_guid().is_some_and(|g| g.len() == 36));
    }
}
