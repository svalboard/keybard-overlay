//! The windows behind `keybard_overlay_core::host::Ui`: the overlay, its controls and the
//! colors panel, as Tauri webview windows.
//!
//! The host works in logical pixels of the overlay's screen. This maps them to the physical
//! pixels Tauri positions windows in, and keeps the last geometry it set, so the host never
//! waits on the UI thread to learn where its own windows are (a native menu blocks that
//! thread while it is open). The real positions are read back once a second, in
//! `keep_on_top`, which is where a move made by Windows itself gets noticed.

use crate::Msg;
use keybard_overlay_core::backdrop::Capture;
use keybard_overlay_core::browser;
use keybard_overlay_core::host::Ui;
use keybard_overlay_core::layout_math::{self, CONTROLS_SIZE, Point, Rect, Size};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder,
};

/// The colors panel's inner size, in logical pixels.
pub const COLORS_SIZE: Size = Size {
    width: 330,
    height: 304,
};

/// Where test runs park every window: beyond any monitor, so nothing shows or takes focus.
const OFFSCREEN: i32 = -32000;

#[derive(Clone, Copy, Debug)]
struct Screen {
    /// Physical pixels per logical pixel.
    scale: f64,
    /// The whole screen and its available area, in logical pixels.
    full: Rect,
    area: Rect,
    /// Added to physical positions: zero, or what moves the screen's corner off every monitor.
    shift: (i32, i32),
}

pub struct TauriUi {
    app: AppHandle,
    overlay: WebviewWindow,
    controls: WebviewWindow,
    tx: Sender<Msg>,
    offscreen: bool,
    profile: PathBuf,
    webview_data: Option<PathBuf>,
    screen: Option<Screen>,
    surface: Rect,
    controls_rect: Rect,
    surface_visible: bool,
    controls_visible: bool,
    /// Set when the menus may have changed; the app loop syncs them and clears it.
    pub menu_dirty: bool,
    /// Test runs only: where the controls page says the (synthetic) pointer is.
    page_pointer: Option<Point>,
}

fn to_logical(value: f64, scale: f64) -> i32 {
    (value / scale).round() as i32
}

impl TauriUi {
    pub fn new(
        app: AppHandle,
        overlay: WebviewWindow,
        controls: WebviewWindow,
        tx: Sender<Msg>,
        offscreen: bool,
        profile: PathBuf,
        webview_data: Option<PathBuf>,
    ) -> TauriUi {
        let mut ui = TauriUi {
            app,
            overlay,
            controls,
            tx,
            offscreen,
            profile,
            webview_data,
            screen: None,
            surface: Rect::new(0, 0, 1050, 330),
            controls_rect: Rect::new(0, 0, CONTROLS_SIZE.width, CONTROLS_SIZE.height),
            surface_visible: true,
            controls_visible: true,
            menu_dirty: true,
            page_pointer: None,
        };
        ui.read_screen();
        // Windows makes a new window at least its default minimum size (about 136 x 39), whatever
        // was asked: size the controls again now that their own minimum is known.
        ui.resize(&ui.controls, CONTROLS_SIZE);
        ui
    }

    /// The overlay's screen: the one it is on, or the primary one before it is placed and
    /// while windows are parked off-screen.
    fn read_screen(&mut self) {
        let monitor = if self.offscreen {
            None
        } else {
            self.overlay.current_monitor().ok().flatten()
        }
        .or_else(|| self.overlay.primary_monitor().ok().flatten())
        .or_else(|| self.overlay.available_monitors().ok()?.into_iter().next());
        let Some(m) = monitor else {
            self.screen = None;
            return;
        };
        let scale = m.scale_factor();
        let rect = |x: i32, y: i32, w: u32, h: u32| {
            Rect::new(
                to_logical(x as f64, scale),
                to_logical(y as f64, scale),
                (w as f64 / scale).floor() as i32,
                (h as f64 / scale).floor() as i32,
            )
        };
        let work = m.work_area();
        let shift = if self.offscreen {
            (OFFSCREEN - m.position().x, OFFSCREEN - m.position().y)
        } else {
            (0, 0)
        };
        self.screen = Some(Screen {
            scale,
            full: rect(
                m.position().x,
                m.position().y,
                m.size().width,
                m.size().height,
            ),
            area: rect(
                work.position.x,
                work.position.y,
                work.size.width,
                work.size.height,
            ),
            shift,
        });
    }

    fn physical(&self, point: Point) -> PhysicalPosition<i32> {
        let s = self.screen.map_or((1.0, (0, 0)), |s| (s.scale, s.shift));
        PhysicalPosition::new(
            (point.x as f64 * s.0).round() as i32 + s.1.0,
            (point.y as f64 * s.0).round() as i32 + s.1.1,
        )
    }

    fn physical_size(&self, size: Size) -> PhysicalSize<u32> {
        let scale = self.screen.map_or(1.0, |s| s.scale);
        PhysicalSize::new(
            (size.width as f64 * scale).round().max(1.0) as u32,
            (size.height as f64 * scale).round().max(1.0) as u32,
        )
    }

    /// Puts a window at a point of the host's logical space.
    ///
    /// Windows and Linux position windows in device pixels, so the point is scaled by the
    /// overlay's screen. macOS positions them in points, one space across every display, and
    /// the window library turns device pixels into points with the scale of the display *that
    /// window* is on: two windows on displays of different scale given the same device pixels
    /// land in different places. That is how the controls stayed behind when the overlay was
    /// dragged to a second display. There the point is given in points as it is.
    fn place(&self, window: &WebviewWindow, point: Point) {
        #[cfg(target_os = "macos")]
        let _ = window.set_position(tauri::LogicalPosition::new(point.x as f64, point.y as f64));
        #[cfg(not(target_os = "macos"))]
        let _ = window.set_position(self.physical(point));
    }

    fn resize(&self, window: &WebviewWindow, size: Size) {
        #[cfg(target_os = "macos")]
        let _ = window.set_size(tauri::LogicalSize::new(
            size.width as f64,
            size.height as f64,
        ));
        #[cfg(not(target_os = "macos"))]
        let _ = window.set_size(self.physical_size(size));
    }

    fn logical_rect(&self, window: &WebviewWindow) -> Option<Rect> {
        let s = self.screen?;
        let pos = window.outer_position().ok()?;
        let size = window.inner_size().ok()?;
        // macOS: by the scale of the display the window itself is on (see `place`).
        let scale = if cfg!(target_os = "macos") {
            window.scale_factor().ok()?
        } else {
            s.scale
        };
        Some(Rect::new(
            to_logical((pos.x - s.shift.0) as f64, scale),
            to_logical((pos.y - s.shift.1) as f64, scale),
            to_logical(size.width as f64, scale),
            to_logical(size.height as f64, scale),
        ))
    }

    fn colors(&self) -> Option<WebviewWindow> {
        self.app.get_webview_window("colors")
    }

    /// Where the controls page saw the pointer, in device pixels. Kept only in test runs: a
    /// test drives the grips with synthetic pointer events and must never move the real pointer,
    /// which is what the app follows otherwise. Always false, so it can sit in a match guard.
    pub fn pointer_from_page(&mut self, at: Option<(f64, f64)>) -> bool {
        if self.offscreen
            && let (Some((x, y)), Some(screen)) = (at, self.screen)
        {
            self.page_pointer = Some(Point {
                x: to_logical(x, screen.scale),
                y: to_logical(y, screen.scale),
            });
        }
        false
    }

    /// Loads the overlay page again, for a web view whose page has stopped answering.
    pub fn reload_overlay(&self) {
        let _ = self.overlay.reload();
    }

    /// What `--diagnose` and the logs say about the windows.
    pub fn describe(&self) -> String {
        format!(
            "overlay {:?} controls {:?} screen {:?}",
            self.surface,
            self.controls_rect,
            self.screen.map(|s| (s.scale, s.area))
        )
    }
}

impl Ui for TauriUi {
    fn eval(&mut self, script: &str) {
        let _ = self.overlay.eval(script);
    }

    fn set_surface_visible(&mut self, visible: bool) {
        self.surface_visible = visible;
        let _ = if visible {
            self.overlay.show()
        } else {
            self.overlay.hide()
        };
        tool_window(&self.overlay);
    }

    fn set_controls_visible(&mut self, visible: bool) {
        self.controls_visible = visible;
        let _ = if visible {
            self.controls.show()
        } else {
            self.controls.hide()
        };
        tool_window(&self.controls);
    }

    fn surface_rect(&self) -> Rect {
        self.surface
    }

    fn set_surface_rect(&mut self, rect: Rect) {
        if rect.size() != self.surface.size() {
            self.resize(&self.overlay, rect.size());
        }
        self.place(&self.overlay, rect.pos());
        self.surface = rect;
    }

    fn controls_rect(&self) -> Rect {
        self.controls_rect
    }

    fn move_controls(&mut self, pos: Point) {
        self.place(&self.controls, pos);
        self.controls_rect.x = pos.x;
        self.controls_rect.y = pos.y;
    }

    fn area(&self) -> Option<Rect> {
        self.screen.map(|s| s.area)
    }

    fn screen(&self) -> Option<Rect> {
        self.screen.map(|s| s.full)
    }

    fn cursor(&self) -> Option<Point> {
        if self.offscreen {
            return self.page_pointer;
        }
        let scale = self.screen?.scale;
        let pos = self.app.cursor_position().ok()?;
        Some(Point {
            x: to_logical(pos.x, scale),
            y: to_logical(pos.y, scale),
        })
    }

    fn capture(&mut self, rect: Rect) -> Option<Capture> {
        // Parked off-screen there is nothing under the overlay to sample.
        if self.offscreen {
            return None;
        }
        let (pos, size) = (self.physical(rect.pos()), self.physical_size(rect.size()));
        capture_screen(pos.x, pos.y, size.width as i32, size.height as i32)
    }

    fn keep_on_top(&mut self) {
        // Once a second: where the windows really are (Windows moves them when displays
        // change), and which screen that is.
        self.read_screen();
        // Parked off-screen, Windows has no screen for the windows and reports positions
        // scaled for whichever is nearest: what was set stays the truth there.
        if !self.offscreen {
            if let Some(rect) = self.logical_rect(&self.overlay) {
                self.surface = rect;
            }
            if let Some(rect) = self.logical_rect(&self.controls) {
                self.controls_rect.x = rect.x;
                self.controls_rect.y = rect.y;
            }
        }
        #[cfg(windows)]
        {
            use keybard_overlay_core::ontop;
            let mut handles = Vec::new();
            for (window, visible) in [
                (&self.overlay, self.surface_visible),
                (&self.controls, self.controls_visible),
            ] {
                if let (true, Ok(hwnd)) = (visible, window.hwnd()) {
                    handles.push(hwnd.0 as isize);
                }
            }
            ontop::keep_on_top(
                &handles,
                "win32",
                &keybard_overlay_platform::windows::Win32WindowApi,
            );
        }
    }

    fn open_url(&mut self, url: &str) {
        if self.offscreen {
            eprintln!("[open] {url} (not opened: test run)");
        } else if let Err(e) = open::that_detached(url) {
            eprintln!("[open] {url} failed: {e}");
        }
    }

    fn open_paranoid(&mut self, url: &str) {
        if self.offscreen {
            eprintln!("[open-paranoid] {url} (not opened: test run)");
        } else if !browser::open_contained(url, &self.profile) {
            crate::refuse(
                "Keybard Paranoid needs Google Chrome or Microsoft Edge, which were not found. Nothing was opened.",
                "Keybard Overlay",
                false,
            );
        }
    }

    fn controls_collapsed(&mut self, collapsed: bool) {
        let _ = self.controls.eval(format!(
            "window.setCollapsed && window.setCollapsed({collapsed})"
        ));
    }

    fn sync_menus(&mut self) {
        self.menu_dirty = true;
    }

    fn show_colors(&mut self) {
        let Some(screen) = self.screen else { return };
        // The panel's page is drawn larger by Windows' Text size setting; its window must be too.
        let text = keybard_overlay_platform::text_scale();
        let size = Size {
            width: (COLORS_SIZE.width as f64 * text).ceil() as i32,
            height: (COLORS_SIZE.height as f64 * text).ceil() as i32,
        };
        let pos = layout_math::colors_panel_pos(self.controls_rect, size, screen.area);
        if let Some(window) = self.colors() {
            self.place(&window, pos);
            let _ = window.show();
            if !self.offscreen {
                let _ = window.set_focus();
            }
            return;
        }
        let mut builder = WebviewWindowBuilder::new(
            &self.app,
            "colors",
            WebviewUrl::App("ui/colors.html".into()),
        )
        .title("Overlay colors")
        .inner_size(size.width as f64, size.height as f64)
        .resizable(false)
        .maximizable(false)
        .minimizable(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .focused(!self.offscreen)
        .visible(false);
        if let Some(dir) = &self.webview_data {
            builder = builder.data_directory(dir.clone());
        }
        match builder.build() {
            Ok(window) => {
                self.place(&window, pos);
                let _ = window.show();
            }
            Err(e) => eprintln!("[colors] could not open the panel: {e}"),
        }
    }

    fn refresh_colors(&mut self, appearance: &Value) {
        if let Some(window) = self.colors() {
            let _ = window.eval(format!(
                "window.showAppearance && window.showAppearance({appearance})"
            ));
        }
    }

    fn quit_after(&mut self, secs: f64) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(secs));
            let _ = tx.send(Msg::Quit);
        });
    }
}

#[cfg(windows)]
fn capture_screen(x: i32, y: i32, w: i32, h: i32) -> Option<Capture> {
    keybard_overlay_platform::windows::capture_screen(x, y, w, h)
}

#[cfg(not(windows))]
fn capture_screen(x: i32, y: i32, w: i32, h: i32) -> Option<Capture> {
    keybard_overlay_platform::unix::capture_screen(x, y, w, h)
}

/// Keeps a window out of Alt+Tab, as Qt's tool windows are. Set again after each show,
/// because the window library rewrites the style when it shows a window.
pub fn tool_window(window: &WebviewWindow) {
    #[cfg(windows)]
    if let Ok(hwnd) = window.hwnd() {
        keybard_overlay_platform::windows::set_tool_window(hwnd.0 as isize);
    }
    // macOS: on every Space and over full-screen apps. Set again after each show, as the
    // Python app does (the native window can be made anew).
    #[cfg(target_os = "macos")]
    if let Ok(ns_window) = window.ns_window() {
        let address = ns_window as usize;
        let _ = window.run_on_main_thread(move || {
            keybard_overlay_platform::macos::float_window(address as *mut std::ffi::c_void);
        });
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let _ = window;
}
