pub mod hid_report;
#[cfg(test)]
mod hid_report_test;
pub mod report_descriptor;

pub const PS3_NAME: &str = "InputPlumber Legacy Guitar";
pub const PS3_VID: u16 = 0x12BA;
pub const PS3_PID: u16 = 0x0200;
pub const PS3_VERSION: u16 = 0x0200;

pub const STICK_MIN: f64 = u8::MIN as f64;
pub const STICK_MAX: f64 = u8::MAX as f64;
pub const WHAMMY_MAX: f64 = u8::MAX as f64;

/// Feature Report 0x00 reply expected by PS3 third-party gamepad hosts and SDL:
/// leading 0x00 report ID byte required by UHID_GET_REPORT_REPLY, followed by
/// magic 0x2621 LE, protocol version 1, flags = motion_sensors (0x02) | led (0x04).
pub const PS3_FEATURE_REPORT: [u8; 9] = [0x00, 0x21, 0x26, 0x01, 0x06, 0x00, 0x00, 0x00, 0x00];
