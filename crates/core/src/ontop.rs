//! Keep the overlay above ordinary windows on Windows. Port of `keybard_host/ontop.py`.
//!
//! Qt asks for an always-on-top window once, but Windows can still end up stacking it
//! below ordinary windows while it keeps the topmost style (seen with a maximized Chrome
//! window above it). The Host checks now and then and puts the overlay back on top when
//! an ordinary window is above it. Other always-on-top windows are left alone, so the
//! overlay doesn't fight the taskbar or other apps' floating windows for the top spot.
//!
//! The Win32 calls are behind `WindowApi` (window handles as `isize`, 0 for none); the real
//! one is `keybard_overlay_platform::windows::Win32WindowApi`.

pub const GW_HWNDPREV: u32 = 3;
pub const GWL_EXSTYLE: i32 = -20;
pub const WS_EX_TOPMOST: i32 = 0x0000_0008;
pub const HWND_TOPMOST: isize = -1;
pub const SWP_NOSIZE: u32 = 0x0001;
pub const SWP_NOMOVE: u32 = 0x0002;
pub const SWP_NOACTIVATE: u32 = 0x0010;
pub const SWP_NOOWNERZORDER: u32 = 0x0200;

/// The user32 calls `ontop` makes.
pub trait WindowApi {
    fn get_window(&self, hwnd: isize, cmd: u32) -> isize;
    fn get_window_long_w(&self, hwnd: isize, index: i32) -> i32;
    fn is_window_visible(&self, hwnd: isize) -> bool;
    fn set_window_pos(
        &self,
        hwnd: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> bool;
}

/// Whether a visible ordinary (not always-on-top) window is stacked above hwnd.
pub fn buried(hwnd: isize, api: &dyn WindowApi) -> bool {
    let mut above = api.get_window(hwnd, GW_HWNDPREV);
    while above != 0 {
        if api.is_window_visible(above)
            && api.get_window_long_w(above, GWL_EXSTYLE) & WS_EX_TOPMOST == 0
        {
            return true;
        }
        above = api.get_window(above, GW_HWNDPREV);
    }
    false
}

/// Whether other is stacked above hwnd.
pub fn above(hwnd: isize, other: isize, api: &dyn WindowApi) -> bool {
    let mut h = api.get_window(hwnd, GW_HWNDPREV);
    while h != 0 {
        if h == other {
            return true;
        }
        h = api.get_window(h, GW_HWNDPREV);
    }
    false
}

/// Put the windows back on top, in order (last ends up highest), if any is buried
/// under an ordinary window or they're out of order among themselves.
///
/// `windows` are the visible windows only (Python filters `isVisible()`), in order.
/// `platform` is Python's `sys.platform` name; anything but "win32" does nothing.
pub fn keep_on_top(windows: &[isize], platform: &str, api: &dyn WindowApi) -> bool {
    if platform != "win32" {
        return false;
    }
    let misordered = (0..windows.len()).any(|i| {
        windows[..i]
            .iter()
            .any(|&later| above(windows[i], later, api))
    });
    if !misordered && !windows.iter().any(|&h| buried(h, api)) {
        return false;
    }
    for &h in windows {
        api.set_window_pos(
            h,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A z-order, top first: (hwnd, visible, topmost).
    struct FakeUser32 {
        stack: Vec<(isize, bool, bool)>,
        raised: RefCell<Vec<(isize, isize, u32)>>,
    }

    impl FakeUser32 {
        fn new(stack: &[(isize, bool, bool)]) -> Self {
            FakeUser32 {
                stack: stack.to_vec(),
                raised: RefCell::default(),
            }
        }
        fn raised(&self) -> Vec<(isize, isize)> {
            self.raised
                .borrow()
                .iter()
                .map(|&(h, a, _)| (h, a))
                .collect()
        }
    }

    impl WindowApi for FakeUser32 {
        fn get_window(&self, hwnd: isize, _cmd: u32) -> isize {
            let i = self.stack.iter().position(|&(h, _, _)| h == hwnd).unwrap();
            if i > 0 { self.stack[i - 1].0 } else { 0 }
        }
        fn get_window_long_w(&self, hwnd: isize, _index: i32) -> i32 {
            let top = self.stack.iter().find(|&&(h, _, _)| h == hwnd).unwrap().2;
            if top { WS_EX_TOPMOST } else { 0 }
        }
        fn is_window_visible(&self, hwnd: isize) -> bool {
            self.stack.iter().find(|&&(h, _, _)| h == hwnd).unwrap().1
        }
        fn set_window_pos(
            &self,
            hwnd: isize,
            after: isize,
            _: i32,
            _: i32,
            _: i32,
            _: i32,
            flags: u32,
        ) -> bool {
            self.raised.borrow_mut().push((hwnd, after, flags));
            true
        }
    }

    #[test]
    fn test_ordinary_window_above_means_buried() {
        let api = FakeUser32::new(&[(1, true, true), (2, true, false), (10, true, true)]);
        assert!(buried(10, &api));
    }

    #[test]
    fn test_other_topmost_and_hidden_windows_do_not_count() {
        let api = FakeUser32::new(&[(1, true, true), (2, false, false), (10, true, true)]);
        assert!(!buried(10, &api));
    }

    #[test]
    fn test_raises_overlay_then_controls_only_when_buried() {
        let api = FakeUser32::new(&[(2, true, false), (10, true, true), (11, true, true)]);
        assert!(keep_on_top(&[10, 11], "win32", &api));
        assert_eq!(api.raised(), vec![(10, HWND_TOPMOST), (11, HWND_TOPMOST)]);
        assert!(api.raised.borrow().iter().all(|&(_, _, f)| f == 0x0213));
        let calm = FakeUser32::new(&[(11, true, true), (10, true, true), (2, true, false)]);
        assert!(!keep_on_top(&[10, 11], "win32", &calm));
        assert_eq!(calm.raised(), vec![]);
    }

    #[test]
    fn test_does_nothing_off_windows() {
        assert!(!keep_on_top(&[10], "darwin", &FakeUser32::new(&[])));
    }

    // StackingTest in tests/test_hardening.py

    #[test]
    fn test_controls_under_the_overlay_are_put_back_on_top() {
        // Both topmost and nothing ordinary above, but the overlay (10) sits over its controls (11).
        let api = FakeUser32::new(&[(10, true, true), (11, true, true), (2, true, false)]);
        assert!(keep_on_top(&[10, 11], "win32", &api));
        assert_eq!(
            api.raised().iter().map(|r| r.0).collect::<Vec<_>>(),
            vec![10, 11]
        );
    }

    #[test]
    fn above_walks_the_z_order() {
        let api = FakeUser32::new(&[(11, true, true), (10, true, true), (2, true, false)]);
        assert!(above(2, 11, &api));
        assert!(!above(11, 2, &api));
    }
}
