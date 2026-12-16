use packed_struct::PackedStruct;

use super::hid_report::{Direction, Ps3PackedInputDataReport};

#[test]
fn test_neutral_report_matches_hardware_wire_layout() {
    let report = Ps3PackedInputDataReport::default();
    let bytes = report.pack().unwrap();

    #[rustfmt::skip]
    let expected: [u8; 27] = [
        0x00, 0x00, // Buttons 1-13
        0x08,       // Hat neutral
        0x80, 0x80, // Left stick X, Y neutral
        0x00,       // Whammy at rest
        0x7F,       // Pickup switch at rest
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Pressure bytes 7-12
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Pressure bytes 13-18
        0x00, 0x02, // accel_x = 0x0200 LE
        0x00, 0x02, // accel_z = 0x0200 LE
        0x00, 0x02, // accel_y = 0x0200 LE
        0x00, 0x02, // gyro    = 0x0200 LE
    ];

    assert_eq!(bytes, expected);
    assert_eq!(Ps3PackedInputDataReport::unpack(&bytes).unwrap(), report);
}

#[test]
fn test_button_bit_positions() {
    // Byte 0: bit 0=Blue(Square), 1=Green(Cross), 2=Red(Circle), 3=Yellow(Triangle),
    //         4=Orange(L1), 5=Tilt(R1), 6=Solo(L2), 7=R2.
    let byte0_cases: &[(fn(&mut Ps3PackedInputDataReport), u8)] = &[
        (|r| r.green = true, 0x02),
        (|r| r.red = true, 0x04),
        (|r| r.yellow = true, 0x08),
        (|r| r.blue = true, 0x01),
        (|r| r.orange = true, 0x10),
        (|r| r.tilt = true, 0x20),
        (|r| r.solo = true, 0x40),
        (|r| r.r2 = true, 0x80),
    ];
    for &(set_button, mask) in byte0_cases {
        let mut report = Ps3PackedInputDataReport::default();
        set_button(&mut report);
        let bytes = report.pack().unwrap();
        assert_eq!(bytes[0], mask);
        assert_eq!(bytes[1], 0x00);
    }

    // Byte 1: bit 0=Select, 1=Start, 2=L3, 3=R3, 4=PS/Home.
    let byte1_cases: &[(fn(&mut Ps3PackedInputDataReport), u8)] = &[
        (|r| r.select = true, 0x01),
        (|r| r.start = true, 0x02),
        (|r| r.l3 = true, 0x04),
        (|r| r.r3 = true, 0x08),
        (|r| r.home = true, 0x10),
    ];
    for &(set_button, mask) in byte1_cases {
        let mut report = Ps3PackedInputDataReport::default();
        set_button(&mut report);
        let bytes = report.pack().unwrap();
        assert_eq!(bytes[0], 0x00);
        assert_eq!(bytes[1], mask);
    }
}

#[test]
fn test_direction_from_buttons_and_opposite_cancellation() {
    let cases = [
        ((false, false, false, false), Direction::None),
        ((true, false, false, false), Direction::Up),
        ((true, false, false, true), Direction::UpRight),
        ((false, false, false, true), Direction::Right),
        ((false, true, false, true), Direction::DownRight),
        ((false, true, false, false), Direction::Down),
        ((false, true, true, false), Direction::DownLeft),
        ((false, false, true, false), Direction::Left),
        ((true, false, true, false), Direction::UpLeft),
        // Opposing directions cancel each other out.
        ((true, true, false, false), Direction::None),
        ((false, false, true, true), Direction::None),
        ((true, true, true, false), Direction::Left),
        ((true, false, true, true), Direction::Up),
        ((true, true, true, true), Direction::None),
    ];
    for ((up, down, left, right), expected) in cases {
        assert_eq!(Direction::from_buttons(up, down, left, right), expected);
    }
}

#[test]
fn test_axis_and_hat_packing() {
    let report = Ps3PackedInputDataReport {
        dpad: Direction::Down,
        left_stick_x: 0x00,
        left_stick_y: 0xFF,
        whammy: 0xFF,
        pickup: 0x19,
        ..Default::default()
    };
    let bytes = report.pack().unwrap();
    assert_eq!(bytes[2], 0x04);
    assert_eq!(bytes[3], 0x00);
    assert_eq!(bytes[4], 0xFF);
    assert_eq!(bytes[5], 0xFF);
    assert_eq!(bytes[6], 0x19);
}
