use packed_struct::prelude::*;

const MOTION_NEUTRAL: u16 = 0x0200;

/// 4-bit HID Hat Switch direction (0-7 directional, 8 neutral).
#[derive(PrimitiveEnum_u8, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Direction {
    Up = 0,
    UpRight = 1,
    Right = 2,
    DownRight = 3,
    Down = 4,
    DownLeft = 5,
    Left = 6,
    UpLeft = 7,
    #[default]
    None = 8,
}

impl Direction {
    /// Computes the hat direction from digital D-pad / strum states, canceling
    /// opposing directions to neutral.
    pub fn from_buttons(up: bool, down: bool, left: bool, right: bool) -> Self {
        match (up && !down, down && !up, left && !right, right && !left) {
            (true, false, false, false) => Self::Up,
            (true, false, false, true) => Self::UpRight,
            (false, false, false, true) => Self::Right,
            (false, true, false, true) => Self::DownRight,
            (false, true, false, false) => Self::Down,
            (false, true, true, false) => Self::DownLeft,
            (false, false, true, false) => Self::Left,
            (true, false, true, false) => Self::UpLeft,
            _ => Self::None,
        }
    }
}

/// 27-byte unnumbered PS3 Rock Band guitar HID input report.
#[derive(PackedStruct, Debug, Copy, Clone, PartialEq)]
#[packed_struct(bit_numbering = "msb0", size_bytes = "27")]
pub struct Ps3PackedInputDataReport {
    // Byte 0: Buttons 1-8 (MSB = bit 7 .. LSB = bit 0)
    #[packed_field(bits = "0")]
    pub r2: bool,
    #[packed_field(bits = "1")]
    pub solo: bool,
    #[packed_field(bits = "2")]
    pub tilt: bool,
    #[packed_field(bits = "3")]
    pub orange: bool,
    #[packed_field(bits = "4")]
    pub yellow: bool,
    #[packed_field(bits = "5")]
    pub red: bool,
    #[packed_field(bits = "6")]
    pub green: bool,
    #[packed_field(bits = "7")]
    pub blue: bool,

    // Byte 1: Buttons 9-13 (bits 5-7 omitted padding = 0)
    #[packed_field(bits = "11")]
    pub home: bool,
    #[packed_field(bits = "12")]
    pub r3: bool,
    #[packed_field(bits = "13")]
    pub l3: bool,
    #[packed_field(bits = "14")]
    pub start: bool,
    #[packed_field(bits = "15")]
    pub select: bool,

    // Byte 2: Low nibble = Hat Switch (0..=8), high nibble = 0
    #[packed_field(bytes = "2", ty = "enum")]
    pub dpad: Direction,

    // Bytes 3-6: Axes
    #[packed_field(bytes = "3")]
    pub left_stick_x: u8,
    #[packed_field(bytes = "4")]
    pub left_stick_y: u8,
    #[packed_field(bytes = "5")]
    pub whammy: u8,
    #[packed_field(bytes = "6")]
    pub pickup: u8,

    // Bytes 7-18: Unused pressure channels
    #[packed_field(bytes = "7..=18")]
    pub pressure: [u8; 12],

    // Bytes 19-26: 10-bit motion channels centered at 0x0200 LE
    #[packed_field(bytes = "19..=20", endian = "lsb")]
    pub accel_x: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "21..=22", endian = "lsb")]
    pub accel_z: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "23..=24", endian = "lsb")]
    pub accel_y: Integer<u16, packed_bits::Bits<16>>,
    #[packed_field(bytes = "25..=26", endian = "lsb")]
    pub gyro: Integer<u16, packed_bits::Bits<16>>,
}

impl Default for Ps3PackedInputDataReport {
    fn default() -> Self {
        Self {
            r2: false,
            solo: false,
            tilt: false,
            orange: false,
            yellow: false,
            red: false,
            green: false,
            blue: false,
            home: false,
            r3: false,
            l3: false,
            start: false,
            select: false,
            dpad: Direction::None,
            left_stick_x: 0x80,
            left_stick_y: 0x80,
            whammy: 0x00,
            pickup: 0x7F,
            pressure: [0x00; 12],
            accel_x: MOTION_NEUTRAL.into(),
            accel_z: MOTION_NEUTRAL.into(),
            accel_y: MOTION_NEUTRAL.into(),
            gyro: MOTION_NEUTRAL.into(),
        }
    }
}
