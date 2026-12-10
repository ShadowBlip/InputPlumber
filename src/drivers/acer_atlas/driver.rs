use std::{
    ffi::{CString, NulError},
    time::{Duration, Instant},
};

use hidapi::{HidApi, HidDevice, HidError};
use packed_struct::prelude::*;
use thiserror::Error;

use crate::udev::device::UdevDevice;

use super::{
    event::{BinaryInput, ButtonEvent, Event},
    hid_report::{
        ButtonReport, KeyboardReport, BUTTON_REPORT_ID, BUTTON_REPORT_SIZE, GUIDE_TAP_REPORT,
        KEYBOARD_REPORT_ID, KEYBOARD_REPORT_SIZE, KEY_F22, KEY_TAB, QUICK_ACCESS_PRESS_REPORT,
        QUICK_ACCESS_RELEASE_REPORT,
    },
    BUTTON_INTERFACE, HID_TIMEOUT, MENU_INTERFACE, PACKET_SIZE, PID, VID,
};

const GUIDE_PULSE: Duration = Duration::from_millis(80);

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
    interface: i32,
    m1: bool,
    m2: bool,
    quick_access: bool,
    quick_access_hold: bool,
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
        Ok(Self {
            device,
            filtered_events: Vec::new(),
            guide_hold: false,
            guide_release: None,
            interface,
            m1: false,
            m2: false,
            quick_access: false,
            quick_access_hold: false,
        })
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
        if report.len() != BUTTON_REPORT_SIZE || report[0] != BUTTON_REPORT_ID {
            return Ok(());
        }

        let report = ButtonReport::unpack_from_slice(report)?;
        update_button(&mut self.m1, report.m1, ButtonEvent::M1, events);
        update_button(&mut self.m2, report.m2, ButtonEvent::M2, events);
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
