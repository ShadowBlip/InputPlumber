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

/// Report ID of the stick and trigger report sent while a rear button is held
pub const STICK_REPORT_ID: u8 = 0x9b;

/// Report ID of commands sent to the button interface
pub const COMMAND_REPORT_ID: u8 = 0x0f;
/// Report ID of command replies from the button interface
pub const REPLY_REPORT_ID: u8 = 0x10;
/// Command that reads the gamepad and rear button modes
pub const COMMAND_READ_MODE: u8 = 0x26;
/// Reply to [COMMAND_READ_MODE]
pub const COMMAND_MODE_REPLY: u8 = 0x27;
/// Command that selects the gamepad and rear button modes
pub const COMMAND_SET_MODE: u8 = 0x24;
/// Gamepad mode in which the controller enumerates as an XInput pad
pub const GAMEPAD_MODE_XINPUT: u8 = 1;
/// Rear button mode that reports the rear buttons in [BUTTON_REPORT_ID]
/// ("System Hotkeys" in Predator Sense). Mode 0 sends their macro mapping
/// instead, mode 2 disables them.
pub const REAR_MODE_COMBINATION: u8 = 1;

/// Button codes in [ButtonReport] while a rear button is held
pub const KEY_A: u16 = 0x01;
pub const KEY_B: u16 = 0x02;
pub const KEY_X: u16 = 0x03;
pub const KEY_Y: u16 = 0x04;
pub const KEY_LB: u16 = 0x05;
pub const KEY_RB: u16 = 0x06;
pub const KEY_VIEW: u16 = 0x07;
pub const KEY_MENU: u16 = 0x08;
pub const KEY_THUMB_L: u16 = 0x09;
pub const KEY_THUMB_R: u16 = 0x0a;
pub const KEY_DPAD_UP: u16 = 0x90;
pub const KEY_DPAD_DOWN: u16 = 0x91;
pub const KEY_DPAD_LEFT: u16 = 0x92;
pub const KEY_DPAD_RIGHT: u16 = 0x93;
pub const KEY_QUICK_ACCESS: u16 = 0xa0;
pub const KEY_GUIDE: u16 = 0xa1;

/// Build a command report for the button interface
pub fn command_report(command: u8, args: &[u8]) -> [u8; super::PACKET_SIZE] {
    let mut report = [0u8; super::PACKET_SIZE];
    report[0] = COMMAND_REPORT_ID;
    report[3] = 0x3c;
    report[4] = command;
    report[5..5 + args.len()].copy_from_slice(args);
    report
}

/// Rear button report from the button interface. While a rear button is held,
/// the controller stops its XInput reports and names up to two other held
/// buttons here instead.
#[derive(PackedStruct, Debug, Copy, Clone, PartialEq)]
#[packed_struct(bit_numbering = "msb0", size_bytes = "16")]
pub struct ButtonReport {
    #[packed_field(bytes = "0")]
    pub report_id: u8,
    #[packed_field(bits = "13")]
    pub m2: bool,
    #[packed_field(bits = "14")]
    pub m1: bool,
    #[packed_field(bytes = "3..=4", endian = "lsb")]
    pub key1: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "5..=6", endian = "lsb")]
    pub key2: Integer<u16, packed_bits::Bits<16>>,
}

/// Stick and trigger report sent while a rear button is held. Stick axes are
/// unsigned with up and left low; triggers range from 0 to [TRIGGER_MAX].
#[derive(PackedStruct, Debug, Copy, Clone, PartialEq)]
#[packed_struct(bit_numbering = "msb0", size_bytes = "16")]
pub struct StickReport {
    #[packed_field(bytes = "0")]
    pub report_id: u8,
    #[packed_field(bits = "13")]
    pub m2: bool,
    #[packed_field(bits = "14")]
    pub m1: bool,
    #[packed_field(bytes = "3..=4", endian = "lsb")]
    pub left_x: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "5..=6", endian = "lsb")]
    pub left_y: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "7..=8", endian = "lsb")]
    pub right_x: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "9..=10", endian = "lsb")]
    pub right_y: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "11..=12", endian = "lsb")]
    pub left_trigger: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "13..=14", endian = "lsb")]
    pub right_trigger: Integer<u16, packed_bits::Bits<16>>,
}

/// Maximum value of the triggers in [StickReport]
pub const TRIGGER_MAX: f64 = 1023.0;
/// Maximum value of the stick axes in [StickReport]
pub const STICK_MAX: f64 = 65535.0;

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
