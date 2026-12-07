use std::{error::Error, ffi::CString};

use hidapi::HidDevice;
use packed_struct::PackedStruct;

use crate::drivers::legion_go::{default_event_filter, hid_lenovo_go_filter};
use crate::udev::device::UdevDevice;

use super::{
    event::{
        AxisEvent, BinaryInput, Event, GamepadButtonEvent, ImuAxisInput, JoyAxisInput,
        MouseWheelInput, TriggerEvent, TriggerInput,
    },
    hid_report::{ConnectedState, GamepadMode, XInputDataReport},
    GO2_PIDS, GP_IID, TIMEOUT, VID, XINPUT_COMMAND_ID, XINPUT_DATA, XINPUT_PACKET_SIZE,
};

/// Size of a Legion Go 2 IMU glitch in raw units: the high byte of one axis is
/// off by one while the low byte is intact.
const IMU_SPIKE_OFFSET: i32 = 256;
/// How far a deviation may be from IMU_SPIKE_OFFSET and still count as a glitch.
const IMU_SPIKE_TOLERANCE: i32 = 96;

/// The Legion Go 2 handles occasionally report one IMU sample where a single
/// axis is off by +/-256 raw (e.g. -257 instead of -1). The next sample is
/// correct again. Hold the previous value for one sample when the deviation
/// from the value predicted by the last two samples is about +/-256. Never
/// hold two samples in a row, so a real change of that size is at most one
/// sample late.
#[derive(Debug, Default, Clone, Copy)]
struct ImuSpikeAxis {
    last: Option<i16>,
    prev: Option<i16>,
    held: bool,
}

impl ImuSpikeAxis {
    fn filter(&mut self, value: i16) -> i16 {
        if let (Some(last), Some(prev), false) = (self.last, self.prev, self.held) {
            let predicted = 2 * last as i32 - prev as i32;
            let deviation = (value as i32 - predicted).abs();
            if (deviation - IMU_SPIKE_OFFSET).abs() <= IMU_SPIKE_TOLERANCE {
                log::trace!("Dropping IMU glitch {value} (predicted {predicted})");
                self.held = true;
                return last;
            }
        }
        self.held = false;
        self.prev = self.last;
        self.last = Some(value);
        value
    }
}

/// Removes single-sample IMU glitches from the Legion Go 2 handles.
#[derive(Debug, Default, Clone, Copy)]
struct ImuSpikeFilter {
    axes: [ImuSpikeAxis; 12],
}

impl ImuSpikeFilter {
    fn apply(&mut self, gen: LegionGoGen, report: &mut XInputDataReport) {
        if gen != LegionGoGen::Gen2 {
            return;
        }
        let fields: [&mut i16; 12] = [
            &mut report.left_accel_x,
            &mut report.left_accel_y,
            &mut report.left_accel_z,
            &mut report.left_gyro_x,
            &mut report.left_gyro_y,
            &mut report.left_gyro_z,
            &mut report.right_accel_x,
            &mut report.right_accel_y,
            &mut report.right_accel_z,
            &mut report.right_gyro_x,
            &mut report.right_gyro_y,
            &mut report.right_gyro_z,
        ];
        for (axis, field) in self.axes.iter_mut().zip(fields) {
            *field = axis.filter(*field);
        }
    }
}

/// Legion Go hardware generation
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegionGoGen {
    Gen1,
    Gen2,
}

// Checks DMI to determine hardware generation. Self contained implementation
// avoids dependence on InputPlumber imports.
pub fn get_legion_go_gen() -> Result<LegionGoGen, Box<dyn Error + Send + Sync>> {
    let product_name = std::fs::read_to_string("/sys/class/dmi/id/product_name")
        .unwrap_or_default()
        .replace('\n', "");
    match product_name.as_str() {
        // Legion Go, see 50-legion_go.yaml.
        "83E1" => Ok(LegionGoGen::Gen1),
        // Legion Go 2, see 50-legion_go_2.yaml.
        "83N0" | "83N1" => Ok(LegionGoGen::Gen2),
        _ => Err(format!("unknown Legion Go DMI product name: {product_name}").into()),
    }
}

pub struct Driver {
    /// HIDRAW device instance
    hid_device: HidDevice,
    /// Udev device instance
    udev_device: UdevDevice,
    /// List of events that should not be generated
    filtered_events: Vec<Event>,
    /// State for the internal gamepad controller
    state: Option<XInputDataReport>,
    /// Hardware generation of this device
    gen: LegionGoGen,
    /// IMU glitch filter, only applied on the Legion Go 2
    imu_filter: ImuSpikeFilter,
}

impl Driver {
    pub fn new(udev_device: UdevDevice) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let fmtpath = udev_device.devnode().clone();
        let path = CString::new(fmtpath.clone())?;
        let api = hidapi::HidApi::new()?;
        let hid_device = api.open_path(&path)?;
        let info = hid_device.get_device_info()?;

        if info.vendor_id() != VID
            || !GO2_PIDS.contains(&info.product_id())
            || info.interface_number() != GP_IID
        {
            return Err(format!("Device '{fmtpath}' is not a Legion Go S Controller").into());
        }

        Ok(Self {
            udev_device,
            hid_device,
            filtered_events: Default::default(),
            gen: get_legion_go_gen()?,
            state: None,
            imu_filter: ImuSpikeFilter::default(),
        })
    }

    pub fn update_filtered_events(&mut self, events: Vec<Event>) {
        self.filtered_events = events;
    }

    fn is_filtered(&self, event: &Event) -> bool {
        self.filtered_events.iter().any(|f| f.variant_eq(event))
    }

    fn emit(&mut self, events: &mut Vec<Event>, event: Event) {
        if !self.is_filtered(&event) {
            events.push(event);
        }
    }

    pub fn gen(&self) -> LegionGoGen {
        self.gen
    }

    pub fn get_default_event_filter(&self) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        let device = self.udev_device.get_device()?;
        let Some(parent) = device.parent() else {
            return Ok(default_event_filter());
        };

        let Some(driver) = parent.driver() else {
            return Ok(default_event_filter());
        };

        let Some(driver) = driver.to_str() else {
            return Ok(default_event_filter());
        };

        let filtered_events = match driver {
            "hid-lenovo-go" => hid_lenovo_go_filter(),
            _ => default_event_filter(),
        };

        Ok(filtered_events)
    }

    /// Poll the device and read input reports
    pub fn poll(&mut self) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        // Read data from the device into a buffer
        let mut buf = [0; XINPUT_PACKET_SIZE];
        let bytes_read = self.hid_device.read_timeout(&mut buf[..], TIMEOUT)?;

        if bytes_read > XINPUT_PACKET_SIZE {
            return Err("Invalid packet size for X-Input Data.".into());
        }

        let report_id = buf[0];
        let command_id = buf[2];

        // Configuration event responses happen on the same endpoint. If this data packet isn't
        // specifically xinput data it can crash the driver, so block it.
        if command_id != XINPUT_COMMAND_ID {
            //log::trace!("Got event that isn't xinput data, skipping");
            return Ok(vec![]);
        }
        let slice = &buf[..bytes_read];
        //log::trace!("Got Report ID: {report_id}");
        //log::trace!("Got Report Size: {bytes_read}");
        //log::trace!("Raw Data: {:02x?}", buf);

        let events = match report_id {
            XINPUT_DATA => {
                if bytes_read != XINPUT_PACKET_SIZE {
                    return Err("Invalid packet size for X-Input Data.".into());
                }
                // Handle the incoming input report
                let sized_buf = slice.try_into()?;

                self.handle_xinput_report(sized_buf)?
            }
            _ => {
                //log::trace!("Invalid Report ID.");
                let events = vec![];
                events
            }
        };

        Ok(events)
    }

    /// Unpacks the buffer into a [XinputDataReport] structure and updates
    /// the internal xinput_state
    fn handle_xinput_report(
        &mut self,
        buf: [u8; XINPUT_PACKET_SIZE],
    ) -> Result<Vec<Event>, Box<dyn Error + Send + Sync>> {
        let mut input_report = XInputDataReport::unpack(&buf)?;
        self.imu_filter.apply(self.gen, &mut input_report);

        // Print input report for debugging
        //log::debug!("--- Input report ---");
        //log::debug!("{input_report}");
        //log::debug!(" ---- End Report ----");

        // Update the state
        let old_state = self.update_xinput_state(input_report);

        // Translate the state into a stream of input events
        let events = self.translate_xinput(old_state);

        Ok(events)
    }

    /// Update gamepad state
    fn update_xinput_state(&mut self, input_report: XInputDataReport) -> Option<XInputDataReport> {
        let old_state = self.state;
        self.state = Some(input_report);
        old_state
    }

    /// One handle's raw accelerometer axes, sign-corrected so both handles agree.
    fn get_accel_raw(&self, state: &XInputDataReport, right: bool) -> (i32, i32, i32) {
        let (x, y, z) = if right {
            (
                state.right_accel_x,
                state.right_accel_y,
                state.right_accel_z,
            )
        } else {
            (state.left_accel_x, state.left_accel_y, state.left_accel_z)
        };
        let z: i32 = if right { i32::from(z) } else { -i32::from(z) };

        (-i32::from(x), -i32::from(y), z)
    }

    /// One handle's raw gyroscope axes, sign-corrected so both handles agree.
    fn get_gyro_raw(&self, state: &XInputDataReport, right: bool) -> (i32, i32, i32) {
        let (x, y, z) = if right {
            (state.right_gyro_x, state.right_gyro_y, state.right_gyro_z)
        } else {
            (state.left_gyro_x, state.left_gyro_y, state.left_gyro_z)
        };
        let z_sign: i32 = match (self.gen, right) {
            (LegionGoGen::Gen2, _) => -1,
            (LegionGoGen::Gen1, true) => -1,
            (LegionGoGen::Gen1, false) => 1,
        };

        (-i32::from(x), -i32::from(y), z_sign * i32::from(z))
    }

    /// Map accelerometer axes onto the pitch, roll and yaw of the report.
    fn get_accel_corrected(axes: (i32, i32, i32)) -> ImuAxisInput {
        let (x, y, z) = axes;
        let (pitch, roll, yaw) = (x, -z, y);

        ImuAxisInput {
            pitch: pitch as i16,
            roll: roll as i16,
            yaw: yaw as i16,
        }
    }

    /// Map gyroscope axes onto the pitch, roll and yaw of the report.
    fn get_gyro_corrected(axes: (i32, i32, i32)) -> ImuAxisInput {
        let (x, y, z) = axes;

        ImuAxisInput {
            pitch: x as i16,
            roll: z as i16,
            yaw: y as i16,
        }
    }

    /// Average the handles that report attached, so a detached half cannot halve it.
    fn average_attached(handles: &[(i32, i32, i32)]) -> Option<(i32, i32, i32)> {
        if handles.is_empty() {
            return None;
        }

        let count = handles.len() as i32;
        let x = handles.iter().map(|handle| handle.0).sum::<i32>() / count;
        let y = handles.iter().map(|handle| handle.1).sum::<i32>() / count;
        let z = handles.iter().map(|handle| handle.2).sum::<i32>() / count;

        Some((x, y, z))
    }

    /// Translate the state into individual events
    fn translate_xinput(&mut self, old_state: Option<XInputDataReport>) -> Vec<Event> {
        let mut events = Vec::new();
        let Some(state) = self.state else {
            return events;
        };

        // Translate state changes into events if they have changed
        if let Some(old_state) = old_state {
            if state.gamepad_mode != old_state.gamepad_mode {
                log::debug!(
                    "Gamepad mode changed from {} to {}",
                    old_state.gamepad_mode,
                    state.gamepad_mode
                );
            }

            if state.gamepad_mode == GamepadMode::Fps {
                //log::debug!("In FPS Mode, rejecting gamepad input.");
                if state.legion != old_state.legion {
                    self.emit(
                        &mut events,
                        Event::GamepadButton(GamepadButtonEvent::Legion(BinaryInput {
                            pressed: state.legion,
                        })),
                    );
                }
                if state.quick_access != old_state.quick_access {
                    self.emit(
                        &mut events,
                        Event::GamepadButton(GamepadButtonEvent::QuickAccess(BinaryInput {
                            pressed: state.quick_access,
                        })),
                    );
                }
                return events;
            }

            // Binary Events
            if state.a != old_state.a {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::A(BinaryInput { pressed: state.a })),
                );
            }
            if state.b != old_state.b {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::B(BinaryInput { pressed: state.b })),
                );
            }
            if state.x != old_state.x {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::X(BinaryInput { pressed: state.x })),
                );
            }
            if state.y != old_state.y {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::Y(BinaryInput { pressed: state.y })),
                );
            }
            if state.menu != old_state.menu {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::Menu(BinaryInput {
                        pressed: state.menu,
                    })),
                );
            }
            if state.view != old_state.view {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::View(BinaryInput {
                        pressed: state.view,
                    })),
                );
            }
            if state.legion != old_state.legion {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::Legion(BinaryInput {
                        pressed: state.legion,
                    })),
                );
            }
            if state.quick_access != old_state.quick_access {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::QuickAccess(BinaryInput {
                        pressed: state.quick_access,
                    })),
                );
            }
            if state.down != old_state.down {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::DPadDown(BinaryInput {
                        pressed: state.down,
                    })),
                );
            }
            if state.up != old_state.up {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::DPadUp(BinaryInput {
                        pressed: state.up,
                    })),
                );
            }
            if state.left != old_state.left {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::DPadLeft(BinaryInput {
                        pressed: state.left,
                    })),
                );
            }
            if state.right != old_state.right {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::DPadRight(BinaryInput {
                        pressed: state.right,
                    })),
                );
            }
            if state.lb != old_state.lb {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::LB(BinaryInput { pressed: state.lb })),
                );
            }
            if state.rb != old_state.rb {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::RB(BinaryInput { pressed: state.rb })),
                );
            }
            if state.d_trigger_l != old_state.d_trigger_l {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::DTriggerL(BinaryInput {
                        pressed: state.d_trigger_l,
                    })),
                );
            }
            if state.d_trigger_r != old_state.d_trigger_r {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::DTriggerR(BinaryInput {
                        pressed: state.d_trigger_r,
                    })),
                );
            }
            if state.m1 != old_state.m1 {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::M1(BinaryInput { pressed: state.m1 })),
                );
            }
            if state.m2 != old_state.m2 {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::M2(BinaryInput { pressed: state.m2 })),
                );
            }
            if state.m3 != old_state.m3 {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::M3(BinaryInput { pressed: state.m3 })),
                );
            }
            if state.y1 != old_state.y1 {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::Y1(BinaryInput { pressed: state.y1 })),
                );
            }
            if state.y2 != old_state.y2 {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::Y2(BinaryInput { pressed: state.y2 })),
                );
            }
            if state.y3 != old_state.y3 {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::Y3(BinaryInput { pressed: state.y3 })),
                );
            }
            if state.mouse_click != old_state.mouse_click {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::MouseClick(BinaryInput {
                        pressed: state.mouse_click,
                    })),
                );
            }
            if state.show_desktop != old_state.show_desktop {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::ShowDesktop(BinaryInput {
                        pressed: state.show_desktop,
                    })),
                );
            }
            if state.alt_tab != old_state.alt_tab {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::AltTab(BinaryInput {
                        pressed: state.alt_tab,
                    })),
                );
            }
            if state.thumb_l != old_state.thumb_l {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::ThumbL(BinaryInput {
                        pressed: state.thumb_l,
                    })),
                );
            }
            if state.thumb_r != old_state.thumb_r {
                self.emit(
                    &mut events,
                    Event::GamepadButton(GamepadButtonEvent::ThumbR(BinaryInput {
                        pressed: state.thumb_r,
                    })),
                );
            }

            // Axis events
            if state.l_stick_x != old_state.l_stick_x || state.l_stick_y != old_state.l_stick_y {
                self.emit(
                    &mut events,
                    Event::Axis(AxisEvent::LStick(JoyAxisInput {
                        x: state.l_stick_x,
                        y: state.l_stick_y,
                    })),
                );
            }
            if state.r_stick_x != old_state.r_stick_x || state.r_stick_y != old_state.r_stick_y {
                self.emit(
                    &mut events,
                    Event::Axis(AxisEvent::RStick(JoyAxisInput {
                        x: state.r_stick_x,
                        y: state.r_stick_y,
                    })),
                );
            }

            if state.a_trigger_l != old_state.a_trigger_l {
                self.emit(
                    &mut events,
                    Event::Trigger(TriggerEvent::ATriggerL(TriggerInput {
                        value: state.a_trigger_l,
                    })),
                );
            }
            if state.a_trigger_r != old_state.a_trigger_r {
                self.emit(
                    &mut events,
                    Event::Trigger(TriggerEvent::ATriggerR(TriggerInput {
                        value: state.a_trigger_r,
                    })),
                );
            }
            if state.mouse_z != old_state.mouse_z {
                log::trace!(
                    "Raw scroll wheel value: {:b}, {}",
                    state.mouse_z,
                    !state.mouse_z
                );
                let value = state.mouse_z.wrapping_sub(128) as i8;
                let value = match value {
                    64..=127 => value - 127 - 1,
                    v => v,
                };

                log::trace!("Normalized scroll wheel value: {value}");
                self.emit(
                    &mut events,
                    Event::Trigger(TriggerEvent::MouseWheel(MouseWheelInput { value })),
                );
            }

            // IMU Events
            if state.l_con_state != old_state.l_con_state
                || state.r_con_state != old_state.r_con_state
            {
                log::trace!("Left controller connected state: {:?}", state.l_con_state);
                log::trace!("Right controller connected state: {:?}", state.r_con_state);
            }
            let left_attached = state.l_con_state == ConnectedState::Attached;
            let right_attached = state.r_con_state == ConnectedState::Attached;

            if state.left_accel_x != old_state.left_accel_x
                || state.left_accel_y != old_state.left_accel_y
                || state.left_accel_z != old_state.left_accel_z
            {
                let value = Self::get_accel_corrected(self.get_accel_raw(&state, false));
                self.emit(&mut events, Event::Axis(AxisEvent::LeftAccel(value)));
            }

            if state.right_accel_x != old_state.right_accel_x
                || state.right_accel_y != old_state.right_accel_y
                || state.right_accel_z != old_state.right_accel_z
            {
                let value = Self::get_accel_corrected(self.get_accel_raw(&state, true));
                self.emit(&mut events, Event::Axis(AxisEvent::RightAccel(value)));
            }

            if state.left_accel_x != old_state.left_accel_x
                || state.left_accel_y != old_state.left_accel_y
                || state.left_accel_z != old_state.left_accel_z
                || state.right_accel_x != old_state.right_accel_x
                || state.right_accel_y != old_state.right_accel_y
                || state.right_accel_z != old_state.right_accel_z
            {
                let mut handles = Vec::new();
                if left_attached {
                    handles.push(self.get_accel_raw(&state, false));
                }
                if right_attached {
                    handles.push(self.get_accel_raw(&state, true));
                }

                if let Some(axes) = Self::average_attached(&handles) {
                    let value = Self::get_accel_corrected(axes);
                    self.emit(&mut events, Event::Axis(AxisEvent::MultiAccel(value)));
                }
            }

            if state.left_gyro_x != old_state.left_gyro_x
                || state.left_gyro_y != old_state.left_gyro_y
                || state.left_gyro_z != old_state.left_gyro_z
            {
                let value = Self::get_gyro_corrected(self.get_gyro_raw(&state, false));
                self.emit(&mut events, Event::Axis(AxisEvent::LeftGyro(value)));
            }

            if state.right_gyro_x != old_state.right_gyro_x
                || state.right_gyro_y != old_state.right_gyro_y
                || state.right_gyro_z != old_state.right_gyro_z
            {
                let value = Self::get_gyro_corrected(self.get_gyro_raw(&state, true));
                self.emit(&mut events, Event::Axis(AxisEvent::RightGyro(value)));
            }

            if state.left_gyro_x != old_state.left_gyro_x
                || state.left_gyro_y != old_state.left_gyro_y
                || state.left_gyro_z != old_state.left_gyro_z
                || state.right_gyro_x != old_state.right_gyro_x
                || state.right_gyro_y != old_state.right_gyro_y
                || state.right_gyro_z != old_state.right_gyro_z
            {
                let mut handles = Vec::new();
                if left_attached {
                    handles.push(self.get_gyro_raw(&state, false));
                }
                if right_attached {
                    handles.push(self.get_gyro_raw(&state, true));
                }

                if let Some(axes) = Self::average_attached(&handles) {
                    let value = Self::get_gyro_corrected(axes);
                    self.emit(&mut events, Event::Axis(AxisEvent::MultiGyro(value)));
                }
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use packed_struct::PackedStruct;

    use super::{ImuSpikeAxis, ImuSpikeFilter, LegionGoGen, XInputDataReport, XINPUT_PACKET_SIZE};

    fn run(values: &[i16]) -> Vec<i16> {
        let mut axis = ImuSpikeAxis::default();
        values.iter().map(|v| axis.filter(*v)).collect()
    }

    fn run_left_gyro_x(gen: LegionGoGen, values: &[i16]) -> Vec<i16> {
        let mut filter = ImuSpikeFilter::default();
        let mut report = XInputDataReport::unpack(&[0; XINPUT_PACKET_SIZE]).unwrap();
        values
            .iter()
            .map(|v| {
                report.left_gyro_x = *v;
                filter.apply(gen, &mut report);
                report.left_gyro_x
            })
            .collect()
    }

    #[test]
    fn holds_single_sample_glitches_only() {
        // Glitches seen on a Legion Go 2 left handle at rest
        assert_eq!(run(&[0, -2, -1, -257, -1]), vec![0, -2, -1, -1, -1]);
        assert_eq!(run(&[-1, -2, 254, -1, -2]), vec![-1, -2, -2, -1, -2]);
        assert_eq!(run(&[-1, 0, -256, 0, -2]), vec![-1, 0, 0, 0, -2]);
        assert_eq!(run(&[3492, 3499, 3242, 3498]), vec![3492, 3499, 3499, 3498]);

        let noise = [3, -2, 5, 0, -4, 2, 1, -3];
        assert_eq!(run(&noise), noise.to_vec());
        let ramp: Vec<i16> = (0..20).map(|i| i * 300).collect();
        assert_eq!(run(&ramp), ramp);
        let jumps = [0, 0, 2000, -2000, 0];
        assert_eq!(run(&jumps), jumps.to_vec());

        // A real step is at most one sample late
        assert_eq!(run(&[0, 0, 256, 256, 256]), vec![0, 0, 0, 256, 256]);
    }

    #[test]
    fn filters_gen2_reports_only() {
        let values = [0, -2, -1, -257, -1];
        assert_eq!(
            run_left_gyro_x(LegionGoGen::Gen2, &values),
            vec![0, -2, -1, -1, -1]
        );
        assert_eq!(run_left_gyro_x(LegionGoGen::Gen1, &values), values.to_vec());
    }
}
