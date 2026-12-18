use packed_struct::PackedStruct;

use super::*;

fn source(os: &str, mode: &str, manufacturer: &str, version: &str) -> io::Result<TouchpadSource> {
    TouchpadSource::from_attributes(|attribute| {
        let value = match attribute {
            "os_mode" => os,
            "touchpad/linux_mode" if os.trim() == "linux" => mode,
            "touchpad/windows_mode" if os.trim() == "windows" => mode,
            "touchpad/manufacturer" => manufacturer,
            "touchpad/version" => version,
            _ => return Err(io::ErrorKind::NotFound.into()),
        };
        Ok(value.to_string())
    })
}

#[test]
fn selects_source_by_active_mode_and_firmware() {
    use TouchpadSource::{Gamepad, Native};

    for (os, mode, manufacturer, version, expected) in [
        ("linux\n", "absolute\n", "SIPO\n", "20\n", Gamepad),
        ("linux", "absolute", "SIPO", "21", Native),
        ("windows", "absolute", "BetterLife", "14", Gamepad),
        ("windows", "absolute", "BetterLife", "15", Native),
        ("linux", "relative", "SIPO", "21", Gamepad),
        ("windows", "relative", "BetterLife", "15", Gamepad),
        ("linux", "absolute", "Unknown", "1", Native),
        ("linux", "absolute", "SIPO", "invalid", Native),
        ("linux", "absolute", "SIPO", "", Native),
    ] {
        assert_eq!(
            source(os, mode, manufacturer, version).unwrap(),
            expected,
            "{os} {mode} {manufacturer} {version}"
        );
    }
}

#[test]
fn missing_or_unknown_modes_do_not_guess_relative() {
    assert!(source("other", "relative", "SIPO", "12").is_err());
    assert!(source("linux", "other", "SIPO", "12").is_err());
    assert!(TouchpadSource::from_attributes(|_| Err(io::ErrorKind::NotFound.into())).is_err());
    assert_eq!(TouchpadSource::default(), TouchpadSource::Native);
}

fn absolute(touching: bool, x: u16, y: u16) -> TouchpadDataReport {
    let mut report = TouchpadDataReport::unpack(&[0; 10]).unwrap();
    report.tip_switch = touching;
    report.touch_x = x;
    report.touch_y = y;
    report
}

#[test]
fn absolute_touch_preserves_coordinates_through_release() {
    let idle = absolute(false, 0, 0);
    for (x, y) in [(390, 25), (0, 0)] {
        let down = absolute(true, x, y);
        let event = translate_absolute(&down, &idle).unwrap();
        assert_eq!((event.x, event.y, event.is_touching), (x, y, true));
        let up = translate_absolute(&idle, &down).unwrap();
        assert_eq!((up.x, up.y, up.is_touching), (x, y, false));
        assert!(translate_absolute(&down, &down).is_none());
    }
    assert!(translate_absolute(&idle, &idle).is_none());
    // The known frozen frame must not cause phantom motion.
    assert!(translate_absolute(&absolute(false, 400, 256), &idle).is_none());
}

fn gamepad(touching: bool, tap: bool, dx: i8, dy: i8) -> XInputDataReport {
    let mut buf = [0; 32];
    buf[8] = u8::from(touching);
    buf[9] = u8::from(tap);
    buf[10] = dx as u8;
    buf[11] = dy as u8;
    XInputDataReport::unpack(&buf).unwrap()
}

fn motion(events: &[Event]) -> (u16, u16, bool) {
    events
        .iter()
        .find_map(|event| match event {
            Event::Axis(AxisEvent::Touchpad(input)) => Some((input.x, input.y, input.is_touching)),
            _ => None,
        })
        .expect("touch motion event")
}

#[test]
fn relative_touch_accumulates_repeated_deltas_and_retains_release_position() {
    let mut pad = RelativeTouchpad::default();
    let idle = gamepad(false, false, 0, 0);
    let down = gamepad(true, false, 0, 0);
    let moving = gamepad(true, false, 5, -3);

    assert_eq!(motion(&pad.translate(&down, &idle)), (200, 200, true));
    assert!(pad.translate(&down, &down).is_empty());
    assert_eq!(motion(&pad.translate(&moving, &down)), (205, 197, true));
    assert_eq!(motion(&pad.translate(&moving, &moving)), (210, 194, true));
    assert_eq!(motion(&pad.translate(&idle, &moving)), (210, 194, false));
    assert!(pad.translate(&idle, &idle).is_empty());
}

#[test]
fn relative_motion_clamps_and_new_contact_recenters() {
    let mut pad = RelativeTouchpad::default();
    let idle = gamepad(false, false, 0, 0);
    let moving = gamepad(true, false, 127, -128);
    pad.translate(&moving, &idle);
    assert_eq!(motion(&pad.translate(&moving, &moving)), (400, 0, true));
    assert!(pad.translate(&moving, &moving).is_empty());
    pad.translate(&idle, &moving);
    let down = gamepad(true, false, 0, 0);
    assert_eq!(motion(&pad.translate(&down, &idle)), (200, 200, true));
}

#[test]
fn relative_click_and_force_work_without_motion() {
    let mut pad = RelativeTouchpad::default();
    let idle = gamepad(false, false, 0, 0);
    let click = gamepad(false, true, 0, 0);
    for (state, old, pressed, force) in [
        (&click, &idle, true, PAD_FORCE_NORMAL),
        (&idle, &click, false, 0),
    ] {
        let events = pad.translate(state, old);
        assert!(
            matches!(&events[..], [Event::Button(ButtonEvent::RPadPress(input)), Event::Trigger(TriggerEvent::RpadForce(trigger))] if input.pressed == pressed && trigger.value == force)
        );
    }
}
