pub mod driver;
pub mod event;
pub mod hid_report;

pub const VID: u16 = 0x0502;
pub const PID: u16 = 0xf901;

/// USB interface that reports the rear buttons and Guide taps
pub const BUTTON_INTERFACE: i32 = 1;
/// USB interface that reports the Quick Access button and button holds
pub const MENU_INTERFACE: i32 = 2;

const PACKET_SIZE: usize = 64;

// HID buffer read timeout
const HID_TIMEOUT: i32 = 10;
