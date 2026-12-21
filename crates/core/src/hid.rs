//! The HID interface the board reader needs. The real one (hidapi) lives in
//! `keybard-overlay-platform`; tests use fakes. Shared by every module: do not change
//! without telling the other owners.

/// One enumerated HID interface, as hidapi reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The OS path that opens this interface (bytes, as hidapi gives it).
    pub path: Vec<u8>,
    pub vendor_id: u16,
    pub product_id: u16,
    pub serial_number: Option<String>,
    pub product_string: Option<String>,
    pub usage_page: u16,
    pub usage: u16,
    pub interface_number: i32,
}

/// An open HID interface. Errors are the OS's message.
pub trait HidIo: Send {
    /// Writes one report; `data[0]` is the report ID (zero). Returns the bytes written,
    /// which on Windows is the device's report length even for a shorter request.
    fn write(&mut self, data: &[u8]) -> Result<usize, String>;
    /// Reads one input report into `buf`, waiting up to `timeout_ms`. Zero means none arrived.
    fn read_timeout(&mut self, buf: &mut [u8], timeout_ms: i32) -> Result<usize, String>;
    /// The interface's HID report descriptor, when the OS can give it.
    fn report_descriptor(&mut self) -> Option<Vec<u8>>;
}

/// Enumerates and opens HID interfaces.
pub trait HidBackend: Send + Sync {
    fn enumerate(&self) -> Result<Vec<DeviceInfo>, String>;
    fn open(&self, path: &[u8]) -> Result<Box<dyn HidIo>, String>;
    /// A name for reports (`hidapi`, `hidraw`).
    fn name(&self) -> &'static str {
        "hid"
    }
}
