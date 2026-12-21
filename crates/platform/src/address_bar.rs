//! Site rules on Windows: the host name in a browser window's address bar, through UI
//! Automation (the accessibility interface screen readers use), so no browser extension is
//! needed. Port of `WindowsAddressBar` in `keybard_host/address_bar.py`.
//!
//! Only the host name ("cad.onshape.com") leaves this module, never the address, and nothing
//! here logs or keeps it. Each [`UiaAddressBar`] belongs to the thread that made it (COM), so
//! it is built on the `TimedReader`'s own thread.

use std::collections::{HashMap, VecDeque};

use keybard_overlay_core::site_rules::{Address, AddressReader, host_of_address, is_firefox};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCondition,
    IUIAutomationElement, IUIAutomationValuePattern, TreeScope_Descendants,
    UIA_AutomationIdPropertyId, UIA_ControlTypePropertyId, UIA_EditControlTypeId,
    UIA_ValuePatternId,
};
use windows::core::Interface;

/// UI Automation's own limit on one call: a hung browser can't hold the thread long.
const TIMEOUT_MS: u32 = 400;
/// Windows whose address bar element is kept.
const KEPT: usize = 32;

pub struct UiaAddressBar {
    uia: IUIAutomation,
    chromium: Option<IUIAutomationCondition>,
    firefox: Option<IUIAutomationCondition>,
    elements: HashMap<u64, IUIAutomationElement>,
    order: VecDeque<u64>,
}

impl UiaAddressBar {
    /// On the calling thread: COM (multithreaded, as UI Automation clients should be) and the
    /// automation object, with its timeouts where Windows has them (8 and later).
    pub fn new() -> windows::core::Result<Self> {
        // SAFETY: plain COM set-up on this thread; an already-initialized thread is fine.
        let uia: IUIAutomation = unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            match CoCreateInstance::<_, IUIAutomation2>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
            {
                Ok(uia2) => {
                    let _ = uia2.SetConnectionTimeout(TIMEOUT_MS);
                    let _ = uia2.SetTransactionTimeout(TIMEOUT_MS);
                    uia2.cast()?
                }
                Err(_) => CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)?,
            }
        };
        Ok(UiaAddressBar {
            uia,
            chromium: None,
            firefox: None,
            elements: HashMap::new(),
            order: VecDeque::new(),
        })
    }

    /// Chromium-based browsers: the first edit box (the address bar comes before the page).
    /// Firefox: the edit box with the automation ID `urlbar-input`.
    fn condition(&mut self, firefox: bool) -> windows::core::Result<IUIAutomationCondition> {
        let slot = if firefox {
            &mut self.firefox
        } else {
            &mut self.chromium
        };
        if let Some(condition) = slot {
            return Ok(condition.clone());
        }
        // SAFETY: COM calls on this thread's automation object with valid VARIANTs.
        let condition = unsafe {
            let edit = self.uia.CreatePropertyCondition(
                UIA_ControlTypePropertyId,
                &VARIANT::from(UIA_EditControlTypeId.0),
            )?;
            if firefox {
                let ident = self.uia.CreatePropertyCondition(
                    UIA_AutomationIdPropertyId,
                    &VARIANT::from("urlbar-input"),
                )?;
                self.uia.CreateAndCondition(&edit, &ident)?
            } else {
                edit
            }
        };
        *slot = Some(condition.clone());
        Ok(condition)
    }

    fn find(&mut self, window: u64, firefox: bool) -> windows::core::Result<IUIAutomationElement> {
        let condition = self.condition(firefox)?;
        // SAFETY: a window handle from GetForegroundWindow; a closed one fails the call.
        unsafe {
            let root = self
                .uia
                .ElementFromHandle(HWND(window as usize as *mut _))?;
            root.FindFirst(TreeScope_Descendants, &condition)
        }
    }

    fn read(element: &IUIAutomationElement) -> windows::core::Result<Address> {
        // SAFETY: COM calls on an element from this thread's automation object.
        unsafe {
            if element.CurrentHasKeyboardFocus()?.as_bool() {
                return Ok(Address::Keep);
            }
            let value: IUIAutomationValuePattern =
                element.GetCurrentPatternAs(UIA_ValuePatternId)?;
            let text = value.CurrentValue()?;
            Ok(Address::Host(host_of_address(&text.to_string())))
        }
    }
}

impl AddressReader for UiaAddressBar {
    /// The host name in this browser window's address bar, Keep while the person types in it,
    /// or no host (not found, not a web page, or UI Automation failed).
    fn host(&mut self, window: u64, browser: &str, _title: u64) -> Address {
        if window == 0 {
            return Address::Host(None);
        }
        let firefox = is_firefox(browser);
        for attempt in 0..2 {
            let element = match self.elements.get(&window) {
                Some(element) => element.clone(),
                None => match self.find(window, firefox) {
                    Ok(element) => {
                        if self.elements.len() >= KEPT
                            && let Some(oldest) = self.order.pop_front()
                        {
                            self.elements.remove(&oldest);
                        }
                        self.elements.insert(window, element.clone());
                        self.order.push_back(window);
                        element
                    }
                    Err(_) => return Address::Host(None),
                },
            };
            match Self::read(&element) {
                Ok(found) => return found,
                // The browser rebuilt its toolbar: find the box again, once.
                Err(_) if attempt == 0 => self.forget(window),
                Err(_) => break,
            }
        }
        Address::Host(None)
    }

    fn forget(&mut self, window: u64) {
        self.elements.remove(&window);
        self.order.retain(|w| *w != window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_an_automation_object_and_reads_nothing_from_no_window() {
        let mut bar = UiaAddressBar::new().expect("UI Automation is on every Windows");
        assert_eq!(bar.host(0, "chrome.exe", 0), Address::Host(None));
    }
}
