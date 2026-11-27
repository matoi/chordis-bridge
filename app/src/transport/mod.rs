use chordis_bridge_core::{DeviceId, DeviceInfo};
use chordis_bridge_protocol::REPORT_SIZE;

#[cfg(target_os = "macos")]
pub mod macos;

/// Events delivered from the OS HID transport layer to the bridge runtime.
#[derive(Debug, Clone)]
pub enum HidEvent {
    Attached(DeviceInfo),
    Detached(DeviceId),
    Report {
        device_id: DeviceId,
        data: Vec<u8>,
    },
}

/// Platform HID transport abstraction (macOS: `IOKit.hid`; future: `hidapi` on Windows/Linux).
pub trait HidTransport {
    fn send_report(&self, device_id: DeviceId, report: &[u8; REPORT_SIZE]) -> Result<(), String>;
}
