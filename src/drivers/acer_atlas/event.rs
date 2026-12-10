use std::mem;

/// Events that can be emitted by the Acer Atlas driver
#[derive(Clone, Debug)]
pub enum Event {
    Button(ButtonEvent),
}

impl Event {
    /// Whether two events are the same type, ignoring payload data
    pub fn variant_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Event::Button(a), Event::Button(b)) => a.variant_eq(b),
        }
    }
}

/// Binary input contains either pressed or unpressed
#[derive(Clone, Debug, Default)]
pub struct BinaryInput {
    pub pressed: bool,
}

/// Button events from the vendor HID interfaces. Standard gamepad buttons
/// come through the xpad evdev device.
#[derive(Clone, Debug)]
pub enum ButtonEvent {
    /// Guide button
    Guide(BinaryInput),
    /// M1 rear button
    M1(BinaryInput),
    /// M2 rear button
    M2(BinaryInput),
    /// Quick Access button
    QuickAccess(BinaryInput),
    /// Quick Access button hold
    QuickAccess2(BinaryInput),
}

impl ButtonEvent {
    /// Whether the button is pressed
    pub fn pressed(&self) -> bool {
        match self {
            Self::Guide(input)
            | Self::M1(input)
            | Self::M2(input)
            | Self::QuickAccess(input)
            | Self::QuickAccess2(input) => input.pressed,
        }
    }

    /// Whether two events are the same type, ignoring payload data
    pub fn variant_eq(&self, other: &Self) -> bool {
        mem::discriminant(self) == mem::discriminant(other)
    }
}
