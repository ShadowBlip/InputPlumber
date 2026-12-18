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
#[path = "touchpad_test.rs"]
mod tests;
