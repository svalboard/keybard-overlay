//! The tray menu and the overlay's ⋯ menu as plain Win32 popup menus on a thread of their own.
//!
//! Why not the window library's menus: it shows a popup menu from inside its event handler,
//! and holds back every other event until the menu closes. The overlay page then gets no
//! state and no heartbeat, decides the connection is stale after 1.2 s and blanks itself: the
//! overlay vanished while a menu was open. A menu shown from here never touches the UI thread.

use keybard_overlay_core::menus::Entry;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Sender, TryRecvError};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DestroyMenu, DispatchMessageW, GetCursorPos,
    GetMessageW, HMENU, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, PM_REMOVE,
    PeekMessageW, PostMessageW, PostThreadMessageW, SetForegroundWindow, TPM_BOTTOMALIGN,
    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP,
    WM_NULL, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{HSTRING, w};

/// Posted to the menu thread when a menu is asked for.
const WAKE: u32 = WM_APP + 1;

/// A native menu built from entries. Chosen items are numbered from 1 in `ids`.
pub struct Built {
    pub menu: HMENU,
    pub ids: Vec<String>,
}

impl Drop for Built {
    fn drop(&mut self) {
        // SAFETY: our own menu handle, destroyed once (submenus go with it).
        unsafe {
            let _ = DestroyMenu(self.menu);
        }
    }
}

fn fill(menu: HMENU, entries: &[Entry], ids: &mut Vec<String>) -> windows::core::Result<()> {
    for entry in entries {
        // SAFETY: a valid menu handle and NUL-terminated strings that outlive each call.
        unsafe {
            match entry {
                Entry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, None)?,
                Entry::Item { id, label, enabled } => {
                    ids.push(id.clone());
                    let flags = if *enabled {
                        MF_STRING
                    } else {
                        MF_STRING | MF_GRAYED
                    };
                    AppendMenuW(menu, flags, ids.len(), &HSTRING::from(label.as_str()))?
                }
                Entry::Check {
                    id,
                    label,
                    checked,
                    enabled,
                } => {
                    ids.push(id.clone());
                    let mut flags = MF_STRING;
                    if *checked {
                        flags |= MF_CHECKED;
                    }
                    if !*enabled {
                        flags |= MF_GRAYED;
                    }
                    AppendMenuW(menu, flags, ids.len(), &HSTRING::from(label.as_str()))?
                }
                Entry::Submenu { label, items, .. } => {
                    let sub = CreatePopupMenu()?;
                    fill(sub, items, ids)?;
                    AppendMenuW(
                        menu,
                        MF_POPUP,
                        sub.0 as usize,
                        &HSTRING::from(label.as_str()),
                    )?
                }
            }
        }
    }
    Ok(())
}

/// Builds the native menu for these entries, without showing it.
pub fn build(entries: &[Entry]) -> Option<Built> {
    // SAFETY: creates a menu this function owns; `Built` destroys it.
    let menu = unsafe { CreatePopupMenu() }.ok()?;
    let mut built = Built {
        menu,
        ids: Vec::new(),
    };
    fill(menu, entries, &mut built.ids).ok()?;
    Some(built)
}

/// Shows menus at the mouse pointer, one at a time, and reports the entry chosen.
///
/// Between menus the thread reads its messages. Its hidden owner window is often left in front
/// after a choice, and other threads ask the window in front for its title: a thread that owned
/// a window but only waited on a channel never answered, and held the asker for good.
#[derive(Clone)]
pub struct MenuThread {
    requests: Sender<Vec<Entry>>,
    /// The menu thread's id once its message queue exists, 0 until then.
    thread: Arc<AtomicU32>,
    owner: Arc<AtomicIsize>,
}

impl MenuThread {
    /// `chosen` is called on the menu thread with the id of the entry picked.
    pub fn spawn(chosen: impl Fn(String) + Send + 'static) -> MenuThread {
        let (requests, queue) = mpsc::channel::<Vec<Entry>>();
        let thread = Arc::new(AtomicU32::new(0));
        let owner_slot = Arc::new(AtomicIsize::new(0));
        let (thread_id, owner_out) = (thread.clone(), owner_slot.clone());
        let _ = std::thread::Builder::new()
            .name("keybard-menu".into())
            .spawn(move || {
                // A hidden window to own the menus: a menu needs an owner in the foreground to
                // close when the user clicks elsewhere.
                // SAFETY: a plain hidden window of a system class, owned by this thread for its life.
                let owner = unsafe {
                    CreateWindowExW(
                        WS_EX_TOOLWINDOW,
                        w!("STATIC"),
                        w!("Keybard Overlay menu"),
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
                };
                let Ok(owner) = owner else { return };
                owner_out.store(owner.0 as isize, Ordering::SeqCst);
                // The window made this thread's message queue: requests may wake it from now on.
                // SAFETY: no arguments.
                thread_id.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
                loop {
                    // Clicks made while a menu was open: only the newest request matters.
                    let mut latest = None;
                    loop {
                        match queue.try_recv() {
                            Ok(entries) => latest = Some(entries),
                            Err(TryRecvError::Empty) => break,
                            Err(TryRecvError::Disconnected) => return,
                        }
                    }
                    if let Some(entries) = latest {
                        if let Some(id) = show(owner, &entries) {
                            chosen(id);
                        }
                        continue;
                    }
                    let mut message = MSG::default();
                    // SAFETY: a valid MSG; every window of this thread is ours.
                    let got = unsafe { GetMessageW(&mut message, None, 0, 0) };
                    if got.0 <= 0 {
                        return;
                    }
                    if message.hwnd.0.is_null() && message.message == WAKE {
                        continue;
                    }
                    // SAFETY: a message just read from this thread's queue.
                    unsafe {
                        let _ = TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            });
        MenuThread {
            requests,
            thread,
            owner: owner_slot,
        }
    }

    pub fn show(&self, entries: Vec<Entry>) {
        let _ = self.requests.send(entries);
        // A thread not yet reading its queue takes the request when it starts.
        let thread = self.thread.load(Ordering::SeqCst);
        if thread != 0 {
            // SAFETY: a thread message with no pointers in it.
            let _ = unsafe { PostThreadMessageW(thread, WAKE, WPARAM(0), LPARAM(0)) };
        }
    }

    /// The hidden window that owns the menus, once the thread has made it.
    pub fn owner_window(&self) -> Option<isize> {
        Some(self.owner.load(Ordering::SeqCst)).filter(|w| *w != 0)
    }
}

fn show(owner: HWND, entries: &[Entry]) -> Option<String> {
    let built = build(entries)?;
    let mut at = POINT::default();
    // SAFETY: valid handles made above; the menu blocks this thread only, until it closes.
    let chosen = unsafe {
        GetCursorPos(&mut at).ok()?;
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenu(
            built.menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            at.x,
            at.y,
            None,
            owner,
            None,
        );
        // The documented nudge that lets the menu close properly next time.
        let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        let mut message = MSG::default();
        while PeekMessageW(&mut message, Some(owner), 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
        chosen.0 as usize
    };
    built.ids.get(chosen.checked_sub(1)?).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuState, GetMenuStringW, GetSubMenu, MF_BYPOSITION,
    };

    fn text(menu: HMENU, position: u32) -> String {
        let mut buffer = [0u16; 128];
        // SAFETY: a valid menu and a buffer of the stated length.
        let n = unsafe { GetMenuStringW(menu, position, Some(&mut buffer), MF_BYPOSITION) };
        String::from_utf16_lossy(&buffer[..n as usize])
    }

    fn state(menu: HMENU, position: u32) -> u32 {
        // SAFETY: a valid menu handle.
        unsafe { GetMenuState(menu, position, MF_BYPOSITION) }
    }

    fn count(menu: HMENU) -> i32 {
        // SAFETY: a valid menu handle.
        unsafe { GetMenuItemCount(Some(menu)) }
    }

    #[test]
    fn a_native_menu_has_every_entry_with_its_mark_and_reports_ids() {
        let entries = vec![
            Entry::note("status", "Waiting for a Svalboard"),
            Entry::Separator,
            Entry::item("open", "Open Keybard"),
            Entry::check("show", "Show overlay", true),
            Entry::submenu(
                "hands",
                "Hands",
                vec![
                    Entry::check("hands:Both", "Both", false),
                    Entry::check("hands:Left", "Left", true),
                ],
            ),
            Entry::check("capitals", "Capital letters", false),
        ];
        let built = build(&entries).unwrap();
        assert_eq!(count(built.menu), 6);
        assert_eq!(text(built.menu, 0), "Waiting for a Svalboard");
        assert_ne!(
            state(built.menu, 0) & MF_GRAYED.0,
            0,
            "a note is not a choice"
        );
        assert_ne!(state(built.menu, 1) & MF_SEPARATOR.0, 0);
        assert_eq!(text(built.menu, 2), "Open Keybard");
        assert_eq!(state(built.menu, 2) & (MF_GRAYED.0 | MF_CHECKED.0), 0);
        assert_ne!(state(built.menu, 3) & MF_CHECKED.0, 0);
        assert_eq!(text(built.menu, 4), "Hands");
        // SAFETY: a valid menu handle and position.
        let hands = unsafe { GetSubMenu(built.menu, 4) };
        assert_eq!(count(hands), 2);
        assert_eq!(state(hands, 0) & MF_CHECKED.0, 0);
        assert_ne!(state(hands, 1) & MF_CHECKED.0, 0);
        assert_eq!(text(hands, 1), "Left");
        assert_eq!(state(built.menu, 5) & MF_CHECKED.0, 0);
        // Command n is the n-th entry that can be chosen, submenu items included, in order.
        assert_eq!(
            built.ids,
            [
                "status",
                "open",
                "show",
                "hands:Both",
                "hands:Left",
                "capitals"
            ]
        );
    }

    #[test]
    fn between_menus_the_menu_window_answers_messages() {
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW};
        let menus = MenuThread::spawn(|_| {});
        let started = Instant::now();
        let owner = loop {
            if let Some(owner) = menus.owner_window() {
                break owner;
            }
            assert!(started.elapsed() < Duration::from_secs(5), "no menu window");
            std::thread::sleep(Duration::from_millis(10));
        };
        // Idle for a while, as between two tray clicks.
        std::thread::sleep(Duration::from_millis(200));
        let mut result = 0usize;
        // SAFETY: a window of this process; WM_NULL carries nothing.
        let answered = unsafe {
            SendMessageTimeoutW(
                HWND(owner as *mut _),
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                2000,
                Some(&mut result),
            )
        };
        assert_ne!(answered.0, 0, "the menu thread doesn't read its messages");
        assert_eq!(
            crate::apps::window_title(HWND(owner as *mut _)),
            "Keybard Overlay menu"
        );
    }

    #[test]
    fn the_whole_tray_menu_builds() {
        use keybard_overlay_core::menus::{Extras, MenuView, tray_menu};
        use keybard_overlay_core::state::defaults;
        let view = MenuView {
            config: defaults(),
            devices: serde_json::json!([{"id": "a", "name": "Svalboard", "serial": "sval:1"}]),
            pinned: None,
            selected: serde_json::Value::Null,
            has_boards: true,
            status: "Connected".into(),
            modifiers_reported: Some(false),
            visible: true,
            balls: vec![("right", "silver".into())],
            adaptive_supported: true,
            gnome: false,
        };
        let entries = tray_menu(&view, &Extras::default());
        let built = build(&entries).unwrap();
        assert_eq!(count(built.menu) as usize, entries.len());
        assert!(built.ids.contains(&"quit".to_string()));
        assert!(built.ids.contains(&"ball:right:silver".to_string()));
    }
}
