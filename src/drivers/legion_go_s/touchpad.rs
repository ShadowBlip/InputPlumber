use std::{error::Error, fs, io};

use crate::udev::device::UdevDevice;

use super::{
    event::{
        AxisEvent, BinaryInput, ButtonEvent, Event, TouchAxisInput, TriggerEvent, TriggerInput,
    },
    hid_report::{TouchpadDataReport, XInputDataReport},
    PAD_FORCE_NORMAL, PAD_MOTION_MAX,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) enum TouchpadSource {
    /// Keep the native absolute report when mode detection is unavailable.
    #[default]
    Native,
    Gamepad,
}

impl TouchpadSource {
    /// The configuration interface is a sibling of the input interfaces, not
    /// an ancestor. Restrict discovery to this controller's USB device so a
    /// second connected controller cannot supply its configuration.
    pub(super) fn detect(device: &UdevDevice) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let device = device.get_device()?;
        let usb = device
            .parent_with_subsystem_devtype("usb", "usb_device")?
            .ok_or("Legion Go S USB parent not found")?;
        let mut enumerator = udev::Enumerator::new()?;
        enumerator.match_subsystem("hid")?;
        enumerator.match_parent(&usb)?;
        for sibling in enumerator.scan_devices()? {
            let path = sibling.syspath();
            if !path.join("os_mode").exists() {
                continue;
            }
            return Self::from_attributes(|attribute| fs::read_to_string(path.join(attribute)))
                .map_err(Into::into);
        }
        Err("Legion Go S mode attributes not found".into())
    }

    fn from_attributes(read: impl Fn(&str) -> io::Result<String>) -> io::Result<Self> {
        let os_mode = read("os_mode")?;
        let attribute = match os_mode.trim() {
            "linux" => "touchpad/linux_mode",
            "windows" => "touchpad/windows_mode",
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Unknown Legion Go S OS mode: {other}"),
                ));
            }
        };
        let mode = read(attribute)?;
        match mode.trim() {
            "relative" => {
                log::warn!(
                    "Legion Go S touchpad is in relative mode; using gamepad-report \
                     REL-to-ABS fallback with limited travel"
                );
                Ok(Self::Gamepad)
            }
            "absolute" => {
                // Older firmware does not support native absolute input:
                // SIPO needs v21 or newer, BetterLife needs v15 or newer.
                let manufacturer = read("touchpad/manufacturer").unwrap_or_default();
                let version = read("touchpad/version").unwrap_or_default();
                let minimum_version = match manufacturer.trim() {
                    "SIPO" => 21,
                    "BetterLife" => 15,
                    _ => return Ok(Self::Native),
                };
                let Ok(version) = version.trim().parse::<u8>() else {
                    return Ok(Self::Native);
                };
                if version < minimum_version {
                    log::warn!(
                        "Legion Go S {} touchpad firmware v{version} is out of date; \
                         update your touchpad firmware to v{minimum_version} or newer. \
                         Using gamepad-report REL-to-ABS fallback",
                        manufacturer.trim()
                    );
                    return Ok(Self::Gamepad);
                }
                Ok(Self::Native)
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Unknown Legion Go S touchpad mode: {other}"),
            )),
        }
    }
}

/// Interpret native absolute coordinates without synthesizing position.
pub(super) fn translate_absolute(
    state: &TouchpadDataReport,
    old_state: &TouchpadDataReport,
) -> Option<TouchAxisInput> {
    if !state.tip_switch && !old_state.tip_switch {
        return None;
    }
    if state.touch_x == old_state.touch_x
        && state.touch_y == old_state.touch_y
        && state.tip_switch == old_state.tip_switch
    {
        return None;
    }
    let mut pos = (state.touch_x, state.touch_y);
    if !state.tip_switch && pos == (0, 0) {
        pos = (old_state.touch_x, old_state.touch_y);
    }
    Some(TouchAxisInput {
        index: 0,
        is_touching: state.tip_switch,
        x: pos.0,
        y: pos.1,
    })
}

/// State is needed only for relative input: each report is a movement, not
/// a position. The bounded virtual pad is necessarily less precise than ABS.
#[derive(Default)]
pub(super) struct RelativeTouchpad {
    pos: (i32, i32),
}

impl RelativeTouchpad {
    pub(super) fn translate(
        &mut self,
        state: &XInputDataReport,
        old_state: &XInputDataReport,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        let old_pos = self.pos;
        if state.rpad_touching {
            if !old_state.rpad_touching {
                // Relative input has no initial position. Centering gives
                // the new contact room to move in either direction.
                self.pos = (PAD_MOTION_MAX as i32 / 2, PAD_MOTION_MAX as i32 / 2);
            }
            self.pos.0 = (self.pos.0 + i32::from(state.touch_x)).clamp(0, PAD_MOTION_MAX as i32);
            self.pos.1 = (self.pos.1 + i32::from(state.touch_y)).clamp(0, PAD_MOTION_MAX as i32);
        }
        if state.rpad_touching != old_state.rpad_touching
            || (state.rpad_touching && self.pos != old_pos)
        {
            events.push(Event::Axis(AxisEvent::Touchpad(TouchAxisInput {
                index: 0,
                is_touching: state.rpad_touching,
                x: self.pos.0 as u16,
                y: self.pos.1 as u16,
            })));
        }
        if state.rpad_tap != old_state.rpad_tap {
            events.push(Event::Button(ButtonEvent::RPadPress(BinaryInput {
                pressed: state.rpad_tap,
            })));
            // The deck target needs simulated force to produce a click.
            events.push(Event::Trigger(TriggerEvent::RpadForce(TriggerInput {
                value: PAD_FORCE_NORMAL * u8::from(state.rpad_tap),
            })));
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use packed_struct::PackedStruct;

    use super::*;

    fn source(
        os: &str,
        mode: &str,
        manufacturer: &str,
        version: &str,
    ) -> io::Result<TouchpadSource> {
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
    fn selects_active_os_mode() {
        for os in ["linux\n", "windows\n"] {
            assert_eq!(
                source(os, "absolute\n", "BetterLife", "15").unwrap(),
                TouchpadSource::Native
            );
            assert_eq!(
                source(os, "relative\n", "BetterLife", "15").unwrap(),
                TouchpadSource::Gamepad
            );
        }
    }

    #[test]
    fn outdated_firmware_uses_relative_fallback_in_absolute_mode() {
        for os in ["linux", "windows"] {
            for (manufacturer, version) in [
                ("SIPO", "0"),
                ("SIPO", "9"),
                ("SIPO\n", "12\n"),
                ("SIPO", "20"),
                ("BetterLife", "0"),
                ("BetterLife", "12"),
                ("BetterLife\n", "14\n"),
            ] {
                assert_eq!(
                    source(os, "absolute", manufacturer, version).unwrap(),
                    TouchpadSource::Gamepad,
                    "{os} {manufacturer} {version}"
                );
            }
        }
    }

    #[test]
    fn supported_firmware_keeps_native_absolute_input() {
        for os in ["linux", "windows"] {
            for (manufacturer, version) in [
                ("SIPO", "21"),
                ("SIPO", "22"),
                ("SIPO", "255"),
                ("BetterLife", "15"),
                ("BetterLife", "16"),
                ("BetterLife", "255"),
            ] {
                assert_eq!(
                    source(os, "absolute", manufacturer, version).unwrap(),
                    TouchpadSource::Native,
                    "{os} {manufacturer} {version}"
                );
                assert_eq!(
                    source(os, "relative", manufacturer, version).unwrap(),
                    TouchpadSource::Gamepad
                );
            }
        }
    }

    #[test]
    fn unknown_firmware_does_not_guess_relative() {
        for (manufacturer, version) in [
            ("Unknown", "1"),
            ("", ""),
            ("SIPO", ""),
            ("BetterLife", "invalid"),
            ("SIPO", "256"),
            ("BetterLife", "-1"),
        ] {
            assert_eq!(
                source("linux", "absolute", manufacturer, version).unwrap(),
                TouchpadSource::Native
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
    fn absolute_input_preserves_coordinates_and_release_position() {
        let idle = absolute(false, 0, 0);
        let down = absolute(true, 390, 25);
        let event = translate_absolute(&down, &idle).unwrap();
        assert_eq!((event.x, event.y, event.is_touching), (390, 25, true));
        let up = translate_absolute(&idle, &down).unwrap();
        assert_eq!((up.x, up.y, up.is_touching), (390, 25, false));
        assert!(translate_absolute(&down, &down).is_none());
        assert!(translate_absolute(&idle, &idle).is_none());
    }

    #[test]
    fn absolute_origin_is_a_valid_touch() {
        let down = absolute(true, 0, 0);
        let idle = absolute(false, 0, 0);
        assert!(translate_absolute(&down, &idle).unwrap().is_touching);
        assert!(!translate_absolute(&idle, &down).unwrap().is_touching);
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

    fn motion(events: &[Event]) -> &TouchAxisInput {
        events
            .iter()
            .find_map(|event| match event {
                Event::Axis(AxisEvent::Touchpad(input)) => Some(input),
                _ => None,
            })
            .expect("touch motion event")
    }

    #[test]
    fn relative_repeated_deltas_move_and_release_retains_position() {
        let mut pad = RelativeTouchpad::default();
        let idle = gamepad(false, false, 0, 0);
        let moving = gamepad(true, false, 5, -3);
        let events = pad.translate(&moving, &idle);
        let first = motion(&events);
        assert_eq!((first.x, first.y), (205, 197));
        let events = pad.translate(&moving, &moving);
        let second = motion(&events);
        assert_eq!((second.x, second.y), (210, 194));
        let events = pad.translate(&idle, &moving);
        let up = motion(&events);
        assert_eq!((up.x, up.y, up.is_touching), (210, 194, false));
        assert!(pad.translate(&idle, &idle).is_empty());
    }

    #[test]
    fn relative_stationary_touch_and_lift_are_not_lost() {
        let mut pad = RelativeTouchpad::default();
        let idle = gamepad(false, false, 0, 0);
        let down = gamepad(true, false, 0, 0);
        assert!(motion(&pad.translate(&down, &idle)).is_touching);
        assert!(pad.translate(&down, &down).is_empty());
        assert!(!motion(&pad.translate(&idle, &down)).is_touching);
    }

    #[test]
    fn relative_motion_clamps_and_new_contact_recenters() {
        let mut pad = RelativeTouchpad::default();
        let idle = gamepad(false, false, 0, 0);
        let moving = gamepad(true, false, 127, -128);
        pad.translate(&moving, &idle);
        pad.translate(&moving, &moving);
        let events = pad.translate(&moving, &moving);
        assert!(events.is_empty());
        assert_eq!(pad.pos, (400, 0));
        pad.translate(&idle, &moving);
        let down = gamepad(true, false, 0, 0);
        let events = pad.translate(&down, &idle);
        let event = motion(&events);
        assert_eq!((event.x, event.y), (200, 200));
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
}
