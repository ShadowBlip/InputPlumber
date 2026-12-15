use std::collections::HashSet;

use crate::{
    drivers::acer_atlas::{
        driver::{Driver, DriverError},
        event::{AxisEvent, ButtonEvent, Event, TriggerEvent},
        hid_report::{STICK_MAX, TRIGGER_MAX},
        BUTTON_INTERFACE,
    },
    input::{
        capability::{Capability, Gamepad, GamepadAxis, GamepadButton, GamepadTrigger},
        event::{
            native::NativeEvent,
            value::{normalize_signed_value, normalize_unsigned_value, InputValue},
        },
        source::{EventCapability, InputError, SourceInputDevice, SourceOutputDevice},
    },
    udev::device::UdevDevice,
};

/// Acer Atlas source device for the vendor HID buttons. Standard controls and
/// rumble are handled by xpad.
#[derive(Debug)]
pub struct AcerAtlas {
    driver: Driver,
    interface: i32,
}

impl AcerAtlas {
    pub fn new(device_info: UdevDevice) -> Result<Self, DriverError> {
        let interface = device_info.interface_number();
        let driver = Driver::new(device_info)?;
        Ok(Self { driver, interface })
    }
}

impl From<DriverError> for InputError {
    fn from(error: DriverError) -> Self {
        Self::DeviceError(error.to_string())
    }
}

impl SourceInputDevice for AcerAtlas {
    fn poll(&mut self) -> Result<Vec<NativeEvent>, InputError> {
        let events = self.driver.poll()?;
        Ok(events.into_iter().filter_map(translate_event).collect())
    }

    fn get_capabilities(&self) -> Result<Vec<Capability>, InputError> {
        if self.interface == BUTTON_INTERFACE {
            return Ok(BUTTON_CAPABILITIES.into());
        }
        Ok(MENU_CAPABILITIES.into())
    }

    fn update_event_filter(&mut self, events: HashSet<Capability>) -> Result<(), InputError> {
        let filtered = events
            .iter()
            .filter_map(EventCapability::from_capability)
            .collect();
        self.driver.update_filtered_events(filtered);
        Ok(())
    }
}

impl SourceOutputDevice for AcerAtlas {}

fn translate_event(event: Event) -> Option<NativeEvent> {
    let value = event.to_value()?;
    Some(NativeEvent::new(event.to_capability(), value))
}

fn normalize_axis_value(event: &AxisEvent) -> InputValue {
    let (AxisEvent::LStick(value) | AxisEvent::RStick(value)) = event;
    let x = normalize_signed_value(value.x as f64, 0.0, STICK_MAX);
    let y = normalize_signed_value(value.y as f64, 0.0, STICK_MAX);
    InputValue::Vector2 {
        x: Some(x),
        y: Some(y),
    }
}

fn normalize_trigger_value(event: &TriggerEvent) -> InputValue {
    let (TriggerEvent::ATriggerL(value) | TriggerEvent::ATriggerR(value)) = event;
    InputValue::Float(normalize_unsigned_value(value.value as f64, TRIGGER_MAX))
}

impl EventCapability for Event {
    fn to_value(&self) -> Option<InputValue> {
        match self {
            Event::Axis(axis) => Some(normalize_axis_value(axis)),
            Event::Button(button) => Some(InputValue::Bool(button.pressed())),
            Event::Trigger(trigger) => Some(normalize_trigger_value(trigger)),
        }
    }

    fn to_capability(&self) -> Capability {
        match self {
            Event::Axis(axis) => {
                let axis = match axis {
                    AxisEvent::LStick(_) => GamepadAxis::LeftStick,
                    AxisEvent::RStick(_) => GamepadAxis::RightStick,
                };
                Capability::Gamepad(Gamepad::Axis(axis))
            }
            Event::Button(button) => {
                // X and Y follow xpad, which reports them as North and West
                let button = match button {
                    ButtonEvent::A(_) => GamepadButton::South,
                    ButtonEvent::B(_) => GamepadButton::East,
                    ButtonEvent::DPadDown(_) => GamepadButton::DPadDown,
                    ButtonEvent::DPadLeft(_) => GamepadButton::DPadLeft,
                    ButtonEvent::DPadRight(_) => GamepadButton::DPadRight,
                    ButtonEvent::DPadUp(_) => GamepadButton::DPadUp,
                    ButtonEvent::Guide(_) => GamepadButton::Guide,
                    ButtonEvent::LB(_) => GamepadButton::LeftBumper,
                    ButtonEvent::M1(_) => GamepadButton::RightPaddle1,
                    ButtonEvent::M2(_) => GamepadButton::LeftPaddle1,
                    ButtonEvent::Menu(_) => GamepadButton::Start,
                    ButtonEvent::QuickAccess(_) => GamepadButton::QuickAccess,
                    ButtonEvent::QuickAccess2(_) => GamepadButton::QuickAccess2,
                    ButtonEvent::RB(_) => GamepadButton::RightBumper,
                    ButtonEvent::ThumbL(_) => GamepadButton::LeftStick,
                    ButtonEvent::ThumbR(_) => GamepadButton::RightStick,
                    ButtonEvent::View(_) => GamepadButton::Select,
                    ButtonEvent::X(_) => GamepadButton::North,
                    ButtonEvent::Y(_) => GamepadButton::West,
                };
                Capability::Gamepad(Gamepad::Button(button))
            }
            Event::Trigger(trigger) => {
                let trigger = match trigger {
                    TriggerEvent::ATriggerL(_) => GamepadTrigger::LeftTrigger,
                    TriggerEvent::ATriggerR(_) => GamepadTrigger::RightTrigger,
                };
                Capability::Gamepad(Gamepad::Trigger(trigger))
            }
        }
    }

    fn from_capability(capability: &Capability) -> Option<Self> {
        let Capability::Gamepad(gamepad) = capability else {
            return None;
        };
        let event = match gamepad {
            Gamepad::Axis(GamepadAxis::LeftStick) => {
                Event::Axis(AxisEvent::LStick(Default::default()))
            }
            Gamepad::Axis(GamepadAxis::RightStick) => {
                Event::Axis(AxisEvent::RStick(Default::default()))
            }
            Gamepad::Button(button) => Event::Button(match button {
                GamepadButton::DPadDown => ButtonEvent::DPadDown(Default::default()),
                GamepadButton::DPadLeft => ButtonEvent::DPadLeft(Default::default()),
                GamepadButton::DPadRight => ButtonEvent::DPadRight(Default::default()),
                GamepadButton::DPadUp => ButtonEvent::DPadUp(Default::default()),
                GamepadButton::East => ButtonEvent::B(Default::default()),
                GamepadButton::Guide => ButtonEvent::Guide(Default::default()),
                GamepadButton::LeftBumper => ButtonEvent::LB(Default::default()),
                GamepadButton::LeftPaddle1 => ButtonEvent::M2(Default::default()),
                GamepadButton::LeftStick => ButtonEvent::ThumbL(Default::default()),
                GamepadButton::North => ButtonEvent::X(Default::default()),
                GamepadButton::QuickAccess => ButtonEvent::QuickAccess(Default::default()),
                GamepadButton::QuickAccess2 => ButtonEvent::QuickAccess2(Default::default()),
                GamepadButton::RightBumper => ButtonEvent::RB(Default::default()),
                GamepadButton::RightPaddle1 => ButtonEvent::M1(Default::default()),
                GamepadButton::RightStick => ButtonEvent::ThumbR(Default::default()),
                GamepadButton::Select => ButtonEvent::View(Default::default()),
                GamepadButton::South => ButtonEvent::A(Default::default()),
                GamepadButton::Start => ButtonEvent::Menu(Default::default()),
                GamepadButton::West => ButtonEvent::Y(Default::default()),
                _ => return None,
            }),
            Gamepad::Trigger(GamepadTrigger::LeftTrigger) => {
                Event::Trigger(TriggerEvent::ATriggerL(Default::default()))
            }
            Gamepad::Trigger(GamepadTrigger::RightTrigger) => {
                Event::Trigger(TriggerEvent::ATriggerR(Default::default()))
            }
            _ => return None,
        };
        Some(event)
    }
}

/// Capabilities of the button interface. Standard controls are reported here
/// only while a rear button is held.
pub const BUTTON_CAPABILITIES: &[Capability] = &[
    Capability::Gamepad(Gamepad::Axis(GamepadAxis::LeftStick)),
    Capability::Gamepad(Gamepad::Axis(GamepadAxis::RightStick)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::DPadDown)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::DPadLeft)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::DPadRight)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::DPadUp)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::East)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::LeftBumper)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::LeftPaddle1)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::LeftStick)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::North)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::RightBumper)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::RightPaddle1)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::RightStick)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::Select)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::South)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::Start)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::West)),
    Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::LeftTrigger)),
    Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::RightTrigger)),
];

/// Capabilities of the menu interface
pub const MENU_CAPABILITIES: &[Capability] = &[
    Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess2)),
];
