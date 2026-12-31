//! Emulates a PlayStation Rock Band USB guitar controller using UHID.
use std::{fmt::Debug, fs::File, io};

use packed_struct::PackedStruct;
use thiserror::Error;
use uhid_virt::{Bus, CreateParams, ReportType, StreamError, UHIDDevice};

use crate::{
    drivers::ps_guitar::{
        hid_report::{Direction, Ps3PackedInputDataReport},
        report_descriptor::PS3_REPORT_DESCRIPTOR,
        PS3_FEATURE_REPORT, PS3_NAME, PS3_PID, PS3_VERSION, PS3_VID, STICK_MAX, STICK_MIN,
        WHAMMY_MAX,
    },
    input::{
        capability::{Capability, Gamepad, GamepadAxis, GamepadButton, GamepadTrigger},
        composite_device::client::CompositeDeviceClient,
        event::{
            native::{NativeEvent, ScheduledNativeEvent},
            value::{denormalize_signed_value_u8, denormalize_unsigned_value_u8, InputValue},
        },
        output_event::OutputEvent,
    },
};

use super::{hash_id, InputError, OutputError, TargetInputDevice, TargetOutputDevice};

#[derive(Error, Debug)]
pub enum PsGuitarError {
    #[error("UHID I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("Failed to pack HID input report: {0}")]
    Packing(#[from] packed_struct::PackingError),
}

impl From<PsGuitarError> for OutputError {
    fn from(err: PsGuitarError) -> Self {
        OutputError::DeviceError(err.to_string())
    }
}

/// Emulates a PlayStation Rock Band guitar controller as a virtual UHID device.
pub struct PsGuitarDevice {
    device: UHIDDevice<File>,
    state: Ps3PackedInputDataReport,
    dpad_up: bool,
    dpad_down: bool,
    dpad_left: bool,
    dpad_right: bool,
    is_open: bool,
    last_written: Option<[u8; 27]>,
    queued_events: Vec<ScheduledNativeEvent>,
}

impl PsGuitarDevice {
    pub fn new(persistent_id: &str) -> Result<Self, PsGuitarError> {
        let uniq = format!("{:016X}", hash_id(persistent_id.as_bytes()));
        let device = Self::create_virtual_device(&uniq)?;
        Ok(Self {
            device,
            state: Ps3PackedInputDataReport::default(),
            dpad_up: false,
            dpad_down: false,
            dpad_left: false,
            dpad_right: false,
            is_open: false,
            last_written: None,
            queued_events: Vec::new(),
        })
    }

    fn create_virtual_device(uniq: &str) -> Result<UHIDDevice<File>, PsGuitarError> {
        let device = UHIDDevice::create(CreateParams {
            name: String::from(PS3_NAME),
            phys: String::new(),
            uniq: uniq.to_string(),
            bus: Bus::USB,
            vendor: u32::from(PS3_VID),
            product: u32::from(PS3_PID),
            version: u32::from(PS3_VERSION),
            country: 0,
            rd_data: PS3_REPORT_DESCRIPTOR.to_vec(),
        })?;

        Ok(device)
    }

    fn write_state(&mut self) -> Result<(), PsGuitarError> {
        if !self.is_open {
            return Ok(());
        }

        let data = self.state.pack()?;
        if self.last_written == Some(data) {
            return Ok(());
        }

        self.device.write(&data)?;
        self.last_written = Some(data);
        Ok(())
    }

    fn sync_dpad(&mut self) {
        self.state.dpad = Direction::from_buttons(
            self.dpad_up,
            self.dpad_down,
            self.dpad_left,
            self.dpad_right,
        );
    }

    fn update_state(&mut self, event: NativeEvent) {
        let value = event.get_value();
        let Capability::Gamepad(gamepad) = event.as_capability() else {
            return;
        };

        match gamepad {
            Gamepad::Button(btn) => {
                match btn {
                    GamepadButton::South => self.state.green = event.pressed(),
                    GamepadButton::East => self.state.red = event.pressed(),
                    // InputPlumber West = Sony Triangle (Yellow), North = Sony Square (Blue).
                    GamepadButton::West => self.state.yellow = event.pressed(),
                    GamepadButton::North => self.state.blue = event.pressed(),
                    GamepadButton::LeftBumper => self.state.orange = event.pressed(),
                    GamepadButton::LeftTrigger => self.state.solo = event.pressed(),
                    GamepadButton::RightBumper => self.state.tilt = event.pressed(),
                    GamepadButton::RightTrigger => self.state.r2 = event.pressed(),
                    GamepadButton::DPadUp => self.dpad_up = event.pressed(),
                    GamepadButton::DPadDown => self.dpad_down = event.pressed(),
                    GamepadButton::DPadLeft => self.dpad_left = event.pressed(),
                    GamepadButton::DPadRight => self.dpad_right = event.pressed(),
                    GamepadButton::Start => self.state.start = event.pressed(),
                    GamepadButton::Select => self.state.select = event.pressed(),
                    GamepadButton::Guide => self.state.home = event.pressed(),
                    GamepadButton::LeftStick => self.state.l3 = event.pressed(),
                    GamepadButton::RightStick => self.state.r3 = event.pressed(),
                    _ => (),
                }
                self.sync_dpad();
            }
            Gamepad::Axis(axis) => {
                let InputValue::Vector2 { x, y } = value else {
                    return;
                };
                match axis {
                    GamepadAxis::Hat0 => {
                        if let Some(x) = x {
                            self.dpad_left = x < 0.0;
                            self.dpad_right = x > 0.0;
                        }
                        if let Some(y) = y {
                            self.dpad_up = y < 0.0;
                            self.dpad_down = y > 0.0;
                        }
                        self.sync_dpad();
                    }
                    GamepadAxis::LeftStick => {
                        if let Some(x) = x {
                            self.state.left_stick_x =
                                denormalize_signed_value_u8(x, STICK_MIN, STICK_MAX);
                        }
                        if let Some(y) = y {
                            self.state.left_stick_y =
                                denormalize_signed_value_u8(y, STICK_MIN, STICK_MAX);
                        }
                    }
                    GamepadAxis::RightStick => {
                        if let Some(y) = y {
                            self.state.pickup =
                                denormalize_signed_value_u8(y, STICK_MIN, STICK_MAX);
                        }
                    }
                    _ => (),
                }
            }
            Gamepad::Trigger(GamepadTrigger::LeftTrigger) => {
                if let InputValue::Float(normal_value) = value {
                    self.state.whammy = denormalize_unsigned_value_u8(normal_value, WHAMMY_MAX);
                }
            }
            _ => (),
        }
    }

    fn poll_uhid(&mut self) -> Result<(), PsGuitarError> {
        match self.device.read() {
            Ok(uhid_virt::OutputEvent::Start { .. }) => log::debug!("Start event received"),
            Ok(uhid_virt::OutputEvent::Stop) => log::debug!("Stop event received"),
            Ok(uhid_virt::OutputEvent::Open) => {
                log::debug!("Open event received");
                self.is_open = true;
            }
            Ok(uhid_virt::OutputEvent::Close) => {
                log::debug!("Close event received");
                self.is_open = false;
                self.last_written = None;
            }
            Ok(uhid_virt::OutputEvent::Output { data }) => {
                log::trace!("Got output data: {data:?}");
            }
            Ok(uhid_virt::OutputEvent::GetReport {
                id,
                report_number,
                report_type,
            }) => {
                log::trace!(
                    "Received GetReport event: id: {id}, num: {report_number}, type: {report_type:?}"
                );
                let (err, data) = match (report_number, report_type) {
                    (0, ReportType::Feature) => (0, PS3_FEATURE_REPORT.to_vec()),
                    (0, ReportType::Input) => (0, [&[0x00][..], &self.state.pack()?].concat()),
                    _ => (1, vec![]),
                };
                self.device.write_get_report_reply(id, err, data)?;
            }
            Ok(uhid_virt::OutputEvent::SetReport {
                id,
                report_number,
                report_type,
                data,
            }) => {
                log::trace!(
                    "Received SetReport event: id: {id}, num: {report_number}, type: {report_type:?}, data: {data:?}"
                );
                self.device.write_set_report_reply(id, 0)?;
            }
            Err(StreamError::Io(_)) => (),
            Err(StreamError::UnknownEventType(e)) => {
                log::debug!("Unknown UHID event type: {e:?}");
            }
        }

        self.write_state()
    }
}

impl TargetInputDevice for PsGuitarDevice {
    fn write_event(&mut self, event: NativeEvent) -> Result<(), InputError> {
        log::trace!("Received event: {event:?}");
        let cap = event.as_capability();
        if cap == Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess)) {
            self.queued_events
                .extend(ScheduledNativeEvent::quick_access_chord(&event));
            return Ok(());
        }
        self.update_state(event);
        Ok(())
    }

    fn get_capabilities(&self) -> Result<Vec<Capability>, InputError> {
        Ok(vec![
            Capability::Gamepad(Gamepad::Axis(GamepadAxis::Hat0)),
            Capability::Gamepad(Gamepad::Axis(GamepadAxis::LeftStick)),
            Capability::Gamepad(Gamepad::Axis(GamepadAxis::RightStick)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadDown)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadLeft)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadRight)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadUp)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::East)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftBumper)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftStick)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftTrigger)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::North)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightBumper)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightStick)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightTrigger)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Select)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::South)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Start)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::West)),
            Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::LeftTrigger)),
        ])
    }

    fn scheduled_events(&mut self) -> Option<Vec<ScheduledNativeEvent>> {
        Some(std::mem::take(&mut self.queued_events))
    }

    fn stop(&mut self) -> Result<(), InputError> {
        let _ = self.device.destroy();
        Ok(())
    }

    fn clear_state(&mut self) {
        self.state = Ps3PackedInputDataReport::default();
        self.dpad_up = false;
        self.dpad_down = false;
        self.dpad_left = false;
        self.dpad_right = false;
    }
}

impl TargetOutputDevice for PsGuitarDevice {
    fn poll(&mut self, _: &Option<CompositeDeviceClient>) -> Result<Vec<OutputEvent>, OutputError> {
        self.poll_uhid()?;
        Ok(vec![])
    }
}

impl Debug for PsGuitarDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PsGuitarDevice")
            .field("state", &self.state)
            .finish()
    }
}
