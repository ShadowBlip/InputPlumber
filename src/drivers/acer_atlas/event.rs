use std::mem;

/// Events that can be emitted by the Acer Atlas driver
#[derive(Clone, Debug)]
pub enum Event {
    Axis(AxisEvent),
    Button(ButtonEvent),
    Trigger(TriggerEvent),
}

impl Event {
    /// Whether two events are the same type, ignoring payload data
    pub fn variant_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Event::Axis(a), Event::Axis(b)) => a.variant_eq(b),
            (Event::Button(a), Event::Button(b)) => a.variant_eq(b),
            (Event::Trigger(a), Event::Trigger(b)) => a.variant_eq(b),
            _ => false,
        }
    }
}

/// Binary input contains either pressed or unpressed
#[derive(Clone, Debug, Default)]
pub struct BinaryInput {
    pub pressed: bool,
}

/// Button events from the vendor HID interfaces. Standard gamepad buttons
/// come through the xpad evdev device, except while a rear button is held.
#[derive(Clone, Debug)]
pub enum ButtonEvent {
    /// A button
    A(BinaryInput),
    /// B button
    B(BinaryInput),
    /// D-pad down
    DPadDown(BinaryInput),
    /// D-pad left
    DPadLeft(BinaryInput),
    /// D-pad right
    DPadRight(BinaryInput),
    /// D-pad up
    DPadUp(BinaryInput),
    /// Guide button
    Guide(BinaryInput),
    /// Left bumper
    LB(BinaryInput),
    /// M1 rear button
    M1(BinaryInput),
    /// M2 rear button
    M2(BinaryInput),
    /// Menu button
    Menu(BinaryInput),
    /// Quick Access button
    QuickAccess(BinaryInput),
    /// Quick Access button hold
    QuickAccess2(BinaryInput),
    /// Right bumper
    RB(BinaryInput),
    /// Left stick click
    ThumbL(BinaryInput),
    /// Right stick click
    ThumbR(BinaryInput),
    /// View button
    View(BinaryInput),
    /// X button
    X(BinaryInput),
    /// Y button
    Y(BinaryInput),
}

impl ButtonEvent {
    /// Whether the button is pressed
    pub fn pressed(&self) -> bool {
        match self {
            Self::A(input)
            | Self::B(input)
            | Self::DPadDown(input)
            | Self::DPadLeft(input)
            | Self::DPadRight(input)
            | Self::DPadUp(input)
            | Self::Guide(input)
            | Self::LB(input)
            | Self::M1(input)
            | Self::M2(input)
            | Self::Menu(input)
            | Self::QuickAccess(input)
            | Self::QuickAccess2(input)
            | Self::RB(input)
            | Self::ThumbL(input)
            | Self::ThumbR(input)
            | Self::View(input)
            | Self::X(input)
            | Self::Y(input) => input.pressed,
        }
    }

    /// Whether two events are the same type, ignoring payload data
    pub fn variant_eq(&self, other: &Self) -> bool {
        mem::discriminant(self) == mem::discriminant(other)
    }
}

/// Axis input contains (x, y) coordinates
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JoyAxisInput {
    pub x: u16,
    pub y: u16,
}

/// Axis events are events that have (x, y) values
#[derive(Clone, Debug)]
pub enum AxisEvent {
    LStick(JoyAxisInput),
    RStick(JoyAxisInput),
}

impl AxisEvent {
    /// Whether two events are the same type, ignoring payload data
    pub fn variant_eq(&self, other: &Self) -> bool {
        mem::discriminant(self) == mem::discriminant(other)
    }
}

/// Trigger input contains non-negative integers
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TriggerInput {
    pub value: u16,
}

/// Trigger events contain values indicating how far a trigger is pulled
#[derive(Clone, Debug)]
pub enum TriggerEvent {
    ATriggerL(TriggerInput),
    ATriggerR(TriggerInput),
}

impl TriggerEvent {
    /// Whether two events are the same type, ignoring payload data
    pub fn variant_eq(&self, other: &Self) -> bool {
        mem::discriminant(self) == mem::discriminant(other)
    }
}
