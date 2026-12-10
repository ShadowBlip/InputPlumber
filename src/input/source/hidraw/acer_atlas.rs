use std::collections::HashSet;

use crate::{
    drivers::acer_atlas::{
        driver::{Driver, DriverError},
        event::{ButtonEvent, Event},
        BUTTON_INTERFACE,
    },
    input::{
        capability::{Capability, Gamepad, GamepadButton},
        event::{native::NativeEvent, value::InputValue},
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

impl EventCapability for Event {
    fn to_value(&self) -> Option<InputValue> {
        match self {
            Event::Button(button) => Some(InputValue::Bool(button.pressed())),
        }
    }

    fn to_capability(&self) -> Capability {
        let button = match self {
            Event::Button(button) => match button {
                ButtonEvent::Guide(_) => GamepadButton::Guide,
                ButtonEvent::M1(_) => GamepadButton::RightPaddle1,
                ButtonEvent::M2(_) => GamepadButton::LeftPaddle1,
                ButtonEvent::QuickAccess(_) => GamepadButton::QuickAccess,
                ButtonEvent::QuickAccess2(_) => GamepadButton::QuickAccess2,
            },
        };
        Capability::Gamepad(Gamepad::Button(button))
    }

    fn from_capability(capability: &Capability) -> Option<Self> {
        let Capability::Gamepad(Gamepad::Button(button)) = capability else {
            return None;
        };
        let event = match button {
            GamepadButton::Guide => ButtonEvent::Guide(Default::default()),
            GamepadButton::LeftPaddle1 => ButtonEvent::M2(Default::default()),
            GamepadButton::QuickAccess => ButtonEvent::QuickAccess(Default::default()),
            GamepadButton::QuickAccess2 => ButtonEvent::QuickAccess2(Default::default()),
            GamepadButton::RightPaddle1 => ButtonEvent::M1(Default::default()),
            _ => return None,
        };
        Some(Event::Button(event))
    }
}

/// Capabilities of the button interface
pub const BUTTON_CAPABILITIES: &[Capability] = &[
    Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::LeftPaddle1)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::RightPaddle1)),
];

/// Capabilities of the menu interface
pub const MENU_CAPABILITIES: &[Capability] = &[
    Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess)),
    Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess2)),
];
