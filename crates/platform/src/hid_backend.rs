//! hidapi behind `keybard_overlay_core::hid`.
//!
//! * Linux uses hidapi's hidraw backend, never libusb: the crate is built with
//!   `default-features = false, features = ["linux-static-hidraw"]` (see Cargo.toml). libusb
//!   can't report usage pages, which is how the Sval collection is found, and detaches the
//!   kernel driver from the board.
//! * macOS opens devices shared rather than exclusive, so a browser using the board over
//!   WebHID keeps working: the `macos-shared-device` feature, turned on for
//!   `cfg(target_os = "macos")` only, makes `HidApi::new` call
//!   `hid_darwin_set_open_exclusive(0)` before any device is opened.
//!
//! The hidapi context is made on first use (enumerate or open), never at construction, so
//! building a backend touches no device.

use std::ffi::CString;
use std::sync::Mutex;

use hidapi::{HidApi, HidDevice, MAX_REPORT_DESCRIPTOR_SIZE};
use keybard_overlay_core::hid::{DeviceInfo, HidBackend, HidIo};

/// hidapi as a `HidBackend`.
#[derive(Default)]
pub struct HidapiBackend {
    api: Mutex<Option<HidApi>>,
}

impl HidapiBackend {
    pub fn new() -> HidapiBackend {
        HidapiBackend::default()
    }

    fn with_api<T>(
        &self,
        f: impl FnOnce(&mut HidApi, bool) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut guard = self
            .api
            .lock()
            .map_err(|_| "hidapi lock poisoned".to_string())?;
        let fresh = guard.is_none();
        if fresh {
            // HidApi::new enumerates once; enumerate() below doesn't need to again.
            *guard = Some(HidApi::new().map_err(|e| e.to_string())?);
        }
        f(guard.as_mut().expect("made above"), fresh)
    }
}

fn device_info(d: &hidapi::DeviceInfo) -> DeviceInfo {
    DeviceInfo {
        path: d.path().to_bytes().to_vec(),
        vendor_id: d.vendor_id(),
        product_id: d.product_id(),
        serial_number: d.serial_number().map(str::to_string),
        product_string: d.product_string().map(str::to_string),
        usage_page: d.usage_page(),
        usage: d.usage(),
        interface_number: d.interface_number(),
    }
}

impl HidBackend for HidapiBackend {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>, String> {
        self.with_api(|api, fresh| {
            if !fresh {
                api.refresh_devices().map_err(|e| e.to_string())?;
            }
            Ok(api.device_list().map(device_info).collect())
        })
    }

    fn open(&self, path: &[u8]) -> Result<Box<dyn HidIo>, String> {
        let path = CString::new(path).map_err(|e| e.to_string())?;
        self.with_api(|api, _| {
            let device = api.open_path(&path).map_err(|e| e.to_string())?;
            Ok(Box::new(HidapiIo { device }) as Box<dyn HidIo>)
        })
    }

    fn name(&self) -> &'static str {
        if cfg!(target_os = "linux") {
            "hidraw"
        } else {
            "hidapi"
        }
    }
}

/// One open interface.
pub struct HidapiIo {
    device: HidDevice,
}

impl HidIo for HidapiIo {
    fn write(&mut self, data: &[u8]) -> Result<usize, String> {
        self.device.write(data).map_err(|e| e.to_string())
    }

    fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: i32) -> Result<usize, String> {
        self.device
            .read_timeout(buf, timeout_ms)
            .map_err(|e| e.to_string())
    }

    fn report_descriptor(&mut self) -> Option<Vec<u8>> {
        let mut buf = vec![0u8; MAX_REPORT_DESCRIPTOR_SIZE];
        let n = self.device.get_report_descriptor(&mut buf).ok()?;
        buf.truncate(n);
        Some(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Never enumerates or opens a device: only what needs no hidapi context.

    #[test]
    fn making_a_backend_touches_no_device() {
        let backend = HidapiBackend::new();
        assert!(backend.api.lock().unwrap().is_none());
        assert_eq!(
            backend.name(),
            if cfg!(target_os = "linux") {
                "hidraw"
            } else {
                "hidapi"
            }
        );
    }

    #[test]
    fn a_path_with_a_nul_is_refused_before_hidapi() {
        let backend = HidapiBackend::new();
        assert!(backend.open(b"bad\0path").is_err());
        assert!(backend.api.lock().unwrap().is_none());
    }
}
