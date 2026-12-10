use packed_struct::prelude::*;

/// Report ID of the rear button report on the button interface
pub const BUTTON_REPORT_ID: u8 = 0x9a;
/// Size of the reports on the button interface
pub const BUTTON_REPORT_SIZE: usize = 16;
/// Notification sent on the button interface for each Guide tap
pub const GUIDE_TAP_REPORT: [u8; BUTTON_REPORT_SIZE] =
    [0x9e, 0, 0, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// Report ID of the keyboard report on the menu interface
pub const KEYBOARD_REPORT_ID: u8 = 0x03;
/// Size of the keyboard report on the menu interface
pub const KEYBOARD_REPORT_SIZE: usize = 9;
/// HID usage of the F22 key, sent while Quick Access is held
pub const KEY_F22: u8 = 0x71;
/// HID usage of the Tab key, sent with Meta while Guide is held
pub const KEY_TAB: u8 = 0x2b;

/// Report sent on the menu interface when Quick Access is pressed
pub const QUICK_ACCESS_PRESS_REPORT: [u8; 3] = [0x37, 0x81, 0xff];
/// Report sent on the menu interface when Quick Access is released
pub const QUICK_ACCESS_RELEASE_REPORT: [u8; 3] = [0x37, 0, 0];

/// Rear button report from the button interface
#[derive(PackedStruct, Debug, Copy, Clone, PartialEq)]
#[packed_struct(bit_numbering = "msb0", size_bytes = "16")]
pub struct ButtonReport {
    #[packed_field(bytes = "0")]
    pub report_id: u8,
    #[packed_field(bits = "13")]
    pub m2: bool,
    #[packed_field(bits = "14")]
    pub m1: bool,
}

/// Boot keyboard report from the menu interface
#[derive(PackedStruct, Debug, Copy, Clone, PartialEq)]
#[packed_struct(bit_numbering = "msb0", size_bytes = "9")]
pub struct KeyboardReport {
    #[packed_field(bytes = "0")]
    pub report_id: u8,
    #[packed_field(bits = "12")]
    pub left_meta: bool,
    #[packed_field(bytes = "3..=8")]
    pub keys: [u8; 6],
}
