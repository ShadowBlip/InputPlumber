use std::{error::Error, ffi::CString};

use hidapi::HidDevice;
use packed_struct::PackedStruct;

use crate::udev::device::UdevDevice;

use super::{
    event::{AxisEvent, BinaryInput, ButtonEvent, Event, TriggerEvent, TriggerInput},
    hid_report::TouchpadDataReport,
    touchpad::{translate_absolute, TouchpadSource},
    PAD_FORCE_NORMAL, PIDS, TOUCHPAD_TIMEOUT, TOUCH_PACKET_SIZE, TOUCH_REPORT_ID, TP_IID, VID,
};

pub struct TouchpadDriver {
    /// HIDRAW device instance
    device: HidDevice,
    /// State for the touchpad device
    touchpad_state: Option<TouchpadDataReport>,

    filtered_events: Vec<Event>,
    /// Suppress the native report when the gamepad owns touchpad input.
    enabled: bool,
}

impl TouchpadDriver {
    pub fn new(device_info: UdevDevice) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let path = device_info.devnode();
        let fmtpath = path.clone();
        let path = CString::new(path)?;
        let api = hidapi::HidApi::new()?;
        let device = api.open_path(&path)?;
        let info = device.get_device_info()?;

        if info.vendor_id() != VID
            || !PIDS.contains(&info.product_id())
            || info.interface_number() != TP_IID
        {
            return Err(format!("Device '{fmtpath}' is not a Legion Go S Controller").into());
        }
        let source = TouchpadSource::detect(&device_info).unwrap_or_default();
        Ok(Self {
            device,
            touchpad_state: None,
            filtered_events: vec![],
            enabled: source == TouchpadSource::Native,
        })
    }

    /// Poll the device and read input reports
    pub fn update_filtered_events(&mut self, events: Vec<Event>) {
        self.filtered_events = events;
    }

    pub fn touchpad_enabled(&self) -> bool {
        self.enabled
    }

    fn is_filtered(&self, event: &Event) -> bool {
        self.filtered_events.iter().any(|f| f.variant_eq(event))
    }

    fn emit(&mut self, events: &mut Vec<Event>, event: Event) {
        if !self.is_filtered(&event) {
            events.push(event);
        }
    }

    pub fn poll(&mut self) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        // Read data from the device into a buffer
        let mut events = vec![];
        let mut buf = [0; TOUCH_PACKET_SIZE];
        let bytes_read = self.device.read_timeout(&mut buf[..], TOUCHPAD_TIMEOUT)?;
        let report_id = buf[0];

        if self.enabled && bytes_read == TOUCH_PACKET_SIZE && report_id == TOUCH_REPORT_ID {
            events = match self.handle_touch_report(buf) {
                Ok(events) => events,
                Err(e) => {
                    log::error!("Got error processing TouchInputDataReport: {e:?}");
                    vec![]
                }
            };
        }

        Ok(events)
    }

    /* Touchpad */
    /// Unpacks the buffer into a [TouchInputDataReport] structure and updates
    /// the internal touch_state.
    fn handle_touch_report(
        &mut self,
        buf: [u8; TOUCH_PACKET_SIZE],
    ) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        let input_report = TouchpadDataReport::unpack(&buf)?;

        // Print input report for debugging
        //log::debug!("--- Input report ---");
        //log::debug!("{input_report}");
        //log::debug!(" ---- End Report ----");

        // Update the state
        let old_state = self.update_touchpad_state(input_report);

        // Translate the state into a stream of input events
        let events = self.translate_touch(old_state);

        Ok(events)
    }

    /// Update touchinput state
    fn update_touchpad_state(
        &mut self,
        input_report: TouchpadDataReport,
    ) -> Option<TouchpadDataReport> {
        let old_state = self.touchpad_state;
        self.touchpad_state = Some(input_report);
        old_state
    }

    /// Translate the state into individual events
    fn translate_touch(&mut self, old_state: Option<TouchpadDataReport>) -> Vec<Event> {
        let mut events = Vec::new();
        let Some(state) = self.touchpad_state else {
            return events;
        };

        // A first report may already contain a touch or click.
        let old_state = old_state.unwrap_or(TouchpadDataReport {
            tip_switch: false,
            touch_x: 0,
            touch_y: 0,
            pressed: false,
            ..state
        });

        // Binary events
        if state.pressed != old_state.pressed {
            self.emit(
                &mut events,
                Event::Button(ButtonEvent::RPadPress(BinaryInput {
                    pressed: state.pressed,
                })),
            );
            // The touchpad doesn't have a force sensor. TouchAxisInputhe deck target wont produce a "click"
            // event in desktop or lizard mode without a force value. Simulate a 1/4 press to work
            // around this.
            self.emit(
                &mut events,
                Event::Trigger(TriggerEvent::RpadForce(TriggerInput {
                    value: PAD_FORCE_NORMAL * state.pressed as u8,
                })),
            );
        }

        if let Some(input) = translate_absolute(&state, &old_state) {
            self.emit(&mut events, Event::Axis(AxisEvent::Touchpad(input)));
        }
        events
    }
}
