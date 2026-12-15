use std::{
    ffi::{CString, NulError},
    mem,
    path::PathBuf,
    time::{Duration, Instant},
};

use evdev::{AbsInfo, AbsoluteAxisCode, AttributeSet, KeyCode};
use hidapi::{HidApi, HidDevice, HidError};
use packed_struct::prelude::*;
use thiserror::Error;

use crate::udev::device::UdevDevice;

use super::{
    event::{AxisEvent, BinaryInput, ButtonEvent, Event, JoyAxisInput, TriggerEvent, TriggerInput},
    hid_report::{
        command_report, ButtonReport, KeyboardReport, StickReport, BUTTON_REPORT_ID,
        BUTTON_REPORT_SIZE, COMMAND_MODE_REPLY, COMMAND_READ_MODE, COMMAND_SET_MODE,
        GAMEPAD_MODE_XINPUT, GUIDE_TAP_REPORT, KEYBOARD_REPORT_ID, KEYBOARD_REPORT_SIZE, KEY_A,
        KEY_B, KEY_DPAD_DOWN, KEY_DPAD_LEFT, KEY_DPAD_RIGHT, KEY_DPAD_UP, KEY_F22, KEY_GUIDE,
        KEY_LB, KEY_MENU, KEY_QUICK_ACCESS, KEY_RB, KEY_TAB, KEY_THUMB_L, KEY_THUMB_R, KEY_VIEW,
        KEY_X, KEY_Y, QUICK_ACCESS_PRESS_REPORT, QUICK_ACCESS_RELEASE_REPORT,
        REAR_MODE_COMBINATION, REPLY_REPORT_ID, STICK_MAX, STICK_REPORT_ID, TRIGGER_MAX,
    },
    BUTTON_INTERFACE, HID_TIMEOUT, MENU_INTERFACE, PACKET_SIZE, PID, VID,
};

const GUIDE_PULSE: Duration = Duration::from_millis(80);
const MODE_REPLY_TIMEOUT: Duration = Duration::from_millis(500);

/// Errors that can occur in the Acer Atlas driver
#[derive(Debug, Error)]
pub enum DriverError {
    #[error(transparent)]
    Hid(#[from] HidError),
    #[error(transparent)]
    InvalidPath(#[from] NulError),
    #[error(transparent)]
    Packing(#[from] PackingError),
    #[error("Device is not an Acer Atlas controller button interface")]
    UnsupportedDevice,
}

/// Driver for the Acer Atlas vendor button and menu interfaces
#[derive(Debug)]
pub struct Driver {
    device: HidDevice,
    filtered_events: Vec<Event>,
    guide_hold: bool,
    guide_release: Option<Instant>,
    held_keys: Vec<u16>,
    interface: i32,
    m1: bool,
    m2: bool,
    quick_access: bool,
    quick_access_hold: bool,
    restore_rear_mode: Option<u8>,
    stick_state: Option<StickReport>,
    xpad_path: Option<PathBuf>,
}

impl Driver {
    /// Open the given Acer Atlas button or menu interface
    pub fn new(device_info: UdevDevice) -> Result<Self, DriverError> {
        let interface = device_info.interface_number();
        if device_info.id_vendor() != VID
            || device_info.id_product() != PID
            || ![BUTTON_INTERFACE, MENU_INTERFACE].contains(&interface)
        {
            return Err(DriverError::UnsupportedDevice);
        }

        let path = CString::new(device_info.devnode())?;
        let device = HidApi::new()?.open_path(&path)?;
        let mut driver = Self {
            device,
            filtered_events: Vec::new(),
            guide_hold: false,
            guide_release: None,
            held_keys: Vec::new(),
            interface,
            m1: false,
            m2: false,
            quick_access: false,
            quick_access_hold: false,
            restore_rear_mode: None,
            stick_state: None,
            xpad_path: None,
        };
        if interface == BUTTON_INTERFACE {
            driver.xpad_path = find_xpad(&device_info);
            driver.select_rear_mode();
        }
        Ok(driver)
    }

    /// Select the rear button mode that reports M1 and M2 as buttons. The
    /// previous mode is restored when the driver is dropped.
    fn select_rear_mode(&mut self) {
        let (gamepad, rear) = match self.read_mode() {
            Ok(Some(mode)) => mode,
            Ok(None) => {
                log::warn!("No mode reply from the Acer Atlas controller");
                return;
            }
            Err(err) => {
                log::warn!("Failed to read the Acer Atlas controller mode: {err}");
                return;
            }
        };
        if gamepad != GAMEPAD_MODE_XINPUT || rear == REAR_MODE_COMBINATION {
            log::debug!("Acer Atlas controller mode: gamepad {gamepad}, rear buttons {rear}");
            return;
        }
        if let Err(err) = self.write_mode(REAR_MODE_COMBINATION) {
            log::warn!("Failed to select the Acer Atlas rear button mode: {err}");
            return;
        }
        self.restore_rear_mode = Some(rear);
        log::info!("Selected Acer Atlas rear button mode {REAR_MODE_COMBINATION} (was {rear})");
    }

    /// Read the gamepad and rear button modes. Reports that arrive before
    /// the reply are discarded.
    fn read_mode(&self) -> Result<Option<(u8, u8)>, DriverError> {
        self.device.write(&command_report(COMMAND_READ_MODE, &[]))?;
        let deadline = Instant::now() + MODE_REPLY_TIMEOUT;
        let mut buffer = [0u8; PACKET_SIZE];
        while Instant::now() < deadline {
            let size = self.device.read_timeout(&mut buffer, HID_TIMEOUT)?;
            if size == PACKET_SIZE
                && buffer[0] == REPLY_REPORT_ID
                && buffer[4] == COMMAND_MODE_REPLY
            {
                return Ok(Some((buffer[5], buffer[6])));
            }
        }
        Ok(None)
    }

    fn write_mode(&self, rear: u8) -> Result<(), DriverError> {
        let report = command_report(COMMAND_SET_MODE, &[GAMEPAD_MODE_XINPUT, rear]);
        self.device.write(&report)?;
        Ok(())
    }

    /// Set the events that should not be emitted
    pub fn update_filtered_events(&mut self, events: Vec<Event>) {
        self.filtered_events = events;
    }

    /// Poll the device and read input reports
    pub fn poll(&mut self) -> Result<Vec<Event>, DriverError> {
        let mut events = Vec::new();
        if self
            .guide_release
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.guide_release = None;
            events.push(button_event(ButtonEvent::Guide, false));
        }

        let mut buffer = [0u8; PACKET_SIZE];
        let size = self.device.read_timeout(&mut buffer, HID_TIMEOUT)?;
        let report = &buffer[..size];
        match self.interface {
            BUTTON_INTERFACE => self.handle_button_report(report, &mut events)?,
            MENU_INTERFACE => self.handle_menu_report(report, &mut events)?,
            _ => {}
        }

        events.retain(|event| !self.is_filtered(event));
        Ok(events)
    }

    fn is_filtered(&self, event: &Event) -> bool {
        self.filtered_events
            .iter()
            .any(|filtered| filtered.variant_eq(event))
    }

    fn handle_button_report(
        &mut self,
        report: &[u8],
        events: &mut Vec<Event>,
    ) -> Result<(), DriverError> {
        if report == GUIDE_TAP_REPORT {
            // Firmware sends a notification for each tap, without a release.
            // Ignore repeats during the pulse, without extending its deadline.
            if self.guide_release.is_none() {
                events.push(button_event(ButtonEvent::Guide, true));
                self.guide_release = Some(Instant::now() + GUIDE_PULSE);
            }
            return Ok(());
        }
        if report.len() != BUTTON_REPORT_SIZE {
            return Ok(());
        }
        match report[0] {
            BUTTON_REPORT_ID => self.handle_rear_report(report, events),
            STICK_REPORT_ID => self.handle_stick_report(report, events),
            _ => Ok(()),
        }
    }

    /// While a rear button is held the XInput reports stop, so the buttons
    /// named in this report are emitted here.
    fn handle_rear_report(
        &mut self,
        report: &[u8],
        events: &mut Vec<Event>,
    ) -> Result<(), DriverError> {
        let report = ButtonReport::unpack_from_slice(report)?;
        update_button(&mut self.m1, report.m1, ButtonEvent::M1, events);
        update_button(&mut self.m2, report.m2, ButtonEvent::M2, events);
        if !report.m1 && !report.m2 {
            self.end_hold(events);
            return Ok(());
        }

        let mut keys = Vec::new();
        for key in [report.key1.to_primitive(), report.key2.to_primitive()] {
            if key_button(key).is_some() && !keys.contains(&key) {
                keys.push(key);
            }
        }
        for key in self.held_keys.iter().filter(|key| !keys.contains(key)) {
            if let Some(button) = key_button(*key) {
                events.push(button_event(button, false));
            }
        }
        for key in keys.iter().filter(|key| !self.held_keys.contains(key)) {
            if let Some(button) = key_button(*key) {
                events.push(button_event(button, true));
            }
        }
        self.held_keys = keys;
        Ok(())
    }

    /// After a hold xpad only reports changes against its state from before
    /// the hold, so that state is emitted for everything the hold changed.
    /// Without the xpad device, buttons pressed during the hold are released.
    fn end_hold(&mut self, events: &mut Vec<Event>) {
        let keys = mem::take(&mut self.held_keys);
        let sticks = self.stick_state.take();
        if keys.is_empty() && sticks.is_none() {
            return;
        }

        let xpad = self
            .xpad_path
            .as_ref()
            .and_then(|path| evdev::Device::open(path).ok());
        let pressed = xpad.as_ref().and_then(|xpad| xpad.get_key_state().ok());
        let axes: Vec<(AbsoluteAxisCode, AbsInfo)> = xpad
            .as_ref()
            .and_then(|xpad| xpad.get_absinfo().ok())
            .map(|axes| axes.collect())
            .unwrap_or_default();

        for key in keys {
            if let Some(button) = key_button(key) {
                events.push(button_event(
                    button,
                    xpad_pressed(key, pressed.as_ref(), &axes),
                ));
            }
        }
        if sticks.is_none() {
            return;
        }

        let axis = |code: AbsoluteAxisCode, max: f64| {
            axes.iter()
                .find(|(axis, _)| *axis == code)
                .map(|(_, info)| scale_axis(info, max))
        };
        if let (Some(x), Some(y)) = (
            axis(AbsoluteAxisCode::ABS_X, STICK_MAX),
            axis(AbsoluteAxisCode::ABS_Y, STICK_MAX),
        ) {
            events.push(Event::Axis(AxisEvent::LStick(JoyAxisInput { x, y })));
        }
        if let (Some(x), Some(y)) = (
            axis(AbsoluteAxisCode::ABS_RX, STICK_MAX),
            axis(AbsoluteAxisCode::ABS_RY, STICK_MAX),
        ) {
            events.push(Event::Axis(AxisEvent::RStick(JoyAxisInput { x, y })));
        }
        if let Some(value) = axis(AbsoluteAxisCode::ABS_Z, TRIGGER_MAX) {
            events.push(Event::Trigger(TriggerEvent::ATriggerL(TriggerInput {
                value,
            })));
        }
        if let Some(value) = axis(AbsoluteAxisCode::ABS_RZ, TRIGGER_MAX) {
            events.push(Event::Trigger(TriggerEvent::ATriggerR(TriggerInput {
                value,
            })));
        }
    }

    /// Sticks and triggers while a rear button is held
    fn handle_stick_report(
        &mut self,
        report: &[u8],
        events: &mut Vec<Event>,
    ) -> Result<(), DriverError> {
        let report = StickReport::unpack_from_slice(report)?;
        // The report sent at the release reads neutral even with a stick
        // deflected, so only reports during a hold are used.
        if !report.m1 && !report.m2 {
            return Ok(());
        }

        let old = self.stick_state.replace(report);
        if old.is_none_or(|old| old.left_x != report.left_x || old.left_y != report.left_y) {
            events.push(Event::Axis(AxisEvent::LStick(JoyAxisInput {
                x: report.left_x.to_primitive(),
                y: report.left_y.to_primitive(),
            })));
        }
        if old.is_none_or(|old| old.right_x != report.right_x || old.right_y != report.right_y) {
            events.push(Event::Axis(AxisEvent::RStick(JoyAxisInput {
                x: report.right_x.to_primitive(),
                y: report.right_y.to_primitive(),
            })));
        }
        if old.is_none_or(|old| old.left_trigger != report.left_trigger) {
            events.push(Event::Trigger(TriggerEvent::ATriggerL(TriggerInput {
                value: report.left_trigger.to_primitive(),
            })));
        }
        if old.is_none_or(|old| old.right_trigger != report.right_trigger) {
            events.push(Event::Trigger(TriggerEvent::ATriggerR(TriggerInput {
                value: report.right_trigger.to_primitive(),
            })));
        }
        Ok(())
    }

    fn handle_menu_report(
        &mut self,
        report: &[u8],
        events: &mut Vec<Event>,
    ) -> Result<(), DriverError> {
        if report == QUICK_ACCESS_PRESS_REPORT || report == QUICK_ACCESS_RELEASE_REPORT {
            let pressed = report == QUICK_ACCESS_PRESS_REPORT;
            update_button(
                &mut self.quick_access,
                pressed,
                ButtonEvent::QuickAccess,
                events,
            );
            return Ok(());
        }
        if report.len() != KEYBOARD_REPORT_SIZE || report[0] != KEYBOARD_REPORT_ID {
            return Ok(());
        }

        let report = KeyboardReport::unpack_from_slice(report)?;
        let guide = report.left_meta && report.keys.contains(&KEY_TAB);
        update_button(&mut self.guide_hold, guide, ButtonEvent::Guide, events);
        let quick_access = report.keys.contains(&KEY_F22);
        update_button(
            &mut self.quick_access_hold,
            quick_access,
            ButtonEvent::QuickAccess2,
            events,
        );
        Ok(())
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let Some(rear) = self.restore_rear_mode else {
            return;
        };
        if let Err(err) = self.write_mode(rear) {
            log::debug!("Failed to restore the Acer Atlas rear button mode: {err}");
        }
    }
}

/// Find the event device of the controller's xpad interface (USB interface 0)
fn find_xpad(device_info: &UdevDevice) -> Option<PathBuf> {
    let device = device_info.get_device().ok()?;
    let usb = device
        .parent_with_subsystem_devtype("usb", "usb_device")
        .ok()??;
    let mut enumerator = ::udev::Enumerator::new().ok()?;
    enumerator.match_parent(&usb).ok()?;
    enumerator.match_subsystem("input").ok()?;
    enumerator.match_sysname("event*").ok()?;
    let xpad = enumerator.scan_devices().ok()?.find(|event| {
        event
            .parent_with_subsystem_devtype("usb", "usb_interface")
            .ok()
            .flatten()
            .is_some_and(|interface| {
                interface
                    .attribute_value("bInterfaceNumber")
                    .is_some_and(|number| number.to_str() == Some("00"))
            })
    })?;
    let path = xpad.devnode()?.to_path_buf();
    log::debug!("Found the Acer Atlas xpad device: {path:?}");
    Some(path)
}

/// Whether xpad reports the button for a code in [ButtonReport] as pressed
fn xpad_pressed(
    key: u16,
    pressed: Option<&AttributeSet<KeyCode>>,
    axes: &[(AbsoluteAxisCode, AbsInfo)],
) -> bool {
    let button = |code: KeyCode| pressed.is_some_and(|pressed| pressed.contains(code));
    let hat = |code: AbsoluteAxisCode, direction: i32| {
        axes.iter()
            .any(|(axis, info)| *axis == code && info.value().signum() == direction)
    };
    match key {
        KEY_A => button(KeyCode::BTN_SOUTH),
        KEY_B => button(KeyCode::BTN_EAST),
        KEY_DPAD_DOWN => hat(AbsoluteAxisCode::ABS_HAT0Y, 1),
        KEY_DPAD_LEFT => hat(AbsoluteAxisCode::ABS_HAT0X, -1),
        KEY_DPAD_RIGHT => hat(AbsoluteAxisCode::ABS_HAT0X, 1),
        KEY_DPAD_UP => hat(AbsoluteAxisCode::ABS_HAT0Y, -1),
        KEY_LB => button(KeyCode::BTN_TL),
        KEY_MENU => button(KeyCode::BTN_START),
        KEY_RB => button(KeyCode::BTN_TR),
        KEY_THUMB_L => button(KeyCode::BTN_THUMBL),
        KEY_THUMB_R => button(KeyCode::BTN_THUMBR),
        KEY_VIEW => button(KeyCode::BTN_SELECT),
        KEY_X => button(KeyCode::BTN_NORTH),
        KEY_Y => button(KeyCode::BTN_WEST),
        _ => false,
    }
}

/// Scale an xpad axis to the range of [StickReport]
fn scale_axis(info: &AbsInfo, max: f64) -> u16 {
    let range = info.maximum() - info.minimum();
    if range <= 0 {
        return 0;
    }
    let value = f64::from(info.value() - info.minimum()) / f64::from(range);
    (value * max).round() as u16
}

/// Button for a code in [ButtonReport]
fn key_button(key: u16) -> Option<fn(BinaryInput) -> ButtonEvent> {
    let button: fn(BinaryInput) -> ButtonEvent = match key {
        KEY_A => ButtonEvent::A,
        KEY_B => ButtonEvent::B,
        KEY_DPAD_DOWN => ButtonEvent::DPadDown,
        KEY_DPAD_LEFT => ButtonEvent::DPadLeft,
        KEY_DPAD_RIGHT => ButtonEvent::DPadRight,
        KEY_DPAD_UP => ButtonEvent::DPadUp,
        KEY_GUIDE => ButtonEvent::Guide,
        KEY_LB => ButtonEvent::LB,
        KEY_MENU => ButtonEvent::Menu,
        KEY_QUICK_ACCESS => ButtonEvent::QuickAccess,
        KEY_RB => ButtonEvent::RB,
        KEY_THUMB_L => ButtonEvent::ThumbL,
        KEY_THUMB_R => ButtonEvent::ThumbR,
        KEY_VIEW => ButtonEvent::View,
        KEY_X => ButtonEvent::X,
        KEY_Y => ButtonEvent::Y,
        _ => return None,
    };
    Some(button)
}

fn button_event(button: fn(BinaryInput) -> ButtonEvent, pressed: bool) -> Event {
    Event::Button(button(BinaryInput { pressed }))
}

fn update_button(
    state: &mut bool,
    pressed: bool,
    button: fn(BinaryInput) -> ButtonEvent,
    events: &mut Vec<Event>,
) {
    if *state == pressed {
        return;
    }
    *state = pressed;
    events.push(button_event(button, pressed));
}
