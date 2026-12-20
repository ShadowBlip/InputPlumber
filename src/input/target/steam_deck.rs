use packed_struct::{
    types::{Integer, SizedInteger},
    PackedStruct,
};
use std::{
    cmp::Ordering,
    error::Error,
    fmt::Debug,
    sync::mpsc::{channel, Receiver, TryRecvError},
    time::Duration,
};

use virtual_usb::{
    usb::{
        hid::{HidInterfaceBuilder, HidReportType, HidRequest, HidSubclass, InterfaceProtocol},
        ConfigurationBuilder, DeviceClass, Direction, EndpointBuilder, LangId, SynchronizationType,
        TransferType, Type, UsageType,
    },
    usbip::UsbIpDirection,
    vhci_hcd::load_vhci_hcd,
    virtual_usb::{Reply, VirtualUSBDevice, VirtualUSBDeviceBuilder, Xfer},
};

use crate::{
    drivers::steam_deck::{
        hid_report::{
            PackedInputDataReport, PackedTriggerHapticPulse, PackedTriggerRepeatedHapticPulse,
            PackedTriggerVibration, PackedTriggerVibrationExtended, ReportType, StringAttribute,
            PAD_FORCE_MAX, PAD_X_MAX, PAD_X_MIN, PAD_Y_MAX, PAD_Y_MIN, STICK_FORCE_MAX,
            STICK_X_MAX, STICK_X_MIN, STICK_Y_MAX, STICK_Y_MIN, TRIGG_MAX,
        },
        report_descriptor::{CONTROLLER_DESCRIPTOR, KEYBOARD_DESCRIPTOR, MOUSE_DESCRIPTOR},
        ProductId, DECK_MPS2_TO_ACCEL_RAW, DECK_RAD_S_TO_GYRO_RAW, VID,
    },
    input::{
        capability::{
            Capability, Gamepad, GamepadAxis, GamepadButton, GamepadTrigger, Source, Touch,
            TouchButton, Touchpad,
        },
        composite_device::client::CompositeDeviceClient,
        event::{
            native::{NativeEvent, ScheduledNativeEvent},
            value::{
                denormalize_accel_value_i16, denormalize_gyro_value_i16,
                denormalize_signed_value_i16, denormalize_unsigned_value_u16, scale_accel_vector,
                InputValue,
            },
        },
        output_capability::{Haptic, OutputCapability},
        output_event::OutputEvent,
        target::{generate_deck_board_serial, generate_deck_serial},
    },
};

use super::{InputError, OutputError, TargetInputDevice, TargetOutputDevice};

/// Configuration of the target SteamDeck device.
#[derive(Debug, Clone)]
pub struct SteamDeckConfig {
    pub vendor: String,
    pub name: String,
    pub product_id: ProductId,
}

impl Default for SteamDeckConfig {
    fn default() -> Self {
        Self {
            vendor: "InputPlumber".to_string(),
            name: "Generic Steam Controller".to_string(),
            product_id: ProductId::Generic,
        }
    }
}

// The minimum interval between button events must wait between
// each other for chords.
const MIN_CHORD_TIME: Duration = Duration::from_millis(80);

pub struct SteamDeckDevice {
    board_serial: String,
    chip_id: [u8; 15],
    config: SteamDeckConfig,
    config_rx: Option<Receiver<SteamDeckConfig>>,
    /// Steam will send 'SetReport' commands with a report type, so it can fetch
    /// a particular result with 'GetReport'
    current_report: ReportType,
    device: Option<VirtualUSBDevice>,
    lizard_mode_enabled: bool,
    output_event: Option<OutputEvent>,
    queued_events: Vec<ScheduledNativeEvent>,
    /// Which string attribute the last GetStringAttribute SetReport asked for.
    requested_string_attribute: StringAttribute,
    serial_number: String,
    state: PackedInputDataReport,
}

impl SteamDeckDevice {
    pub fn new(persistent_id: &str) -> Result<Self, Box<dyn Error>> {
        SteamDeckDevice::new_with_config(SteamDeckConfig::default(), persistent_id)
    }

    /// Create a new emulated Steam Deck device with the given configuration.
    pub fn new_with_config(
        config: SteamDeckConfig,
        persistent_id: &str,
    ) -> Result<Self, Box<dyn Error>> {
        // Ensure the vhci_hcd kernel module is loaded
        log::trace!("Ensuring vhci_hcd kernel module is loaded");
        if let Err(e) = load_vhci_hcd() {
            return Err(e.to_string().into());
        }

        let serial_number = generate_deck_serial(persistent_id);
        let board_serial = generate_deck_board_serial(persistent_id);
        Ok(Self {
            board_serial,
            chip_id: [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 1, 2, 3, 4],
            config,
            config_rx: None,
            current_report: ReportType::InputData,
            device: None,
            lizard_mode_enabled: false,
            output_event: None,
            queued_events: vec![],
            requested_string_attribute: StringAttribute::default(),
            serial_number,
            state: PackedInputDataReport::default(),
        })
    }

    /// Create the virtual device to emulate
    fn create_virtual_device(
        config: &SteamDeckConfig,
        serial_number: &str,
    ) -> Result<VirtualUSBDevice, Box<dyn Error>> {
        // Configuration values can be obtained from a real device with "sudo lsusb -v"
        let virtual_device = VirtualUSBDeviceBuilder::new(VID, config.product_id.to_u16())
            .class(DeviceClass::UseInterface)
            .supported_langs(vec![LangId::EnglishUnitedStates])
            .manufacturer(config.vendor.as_ref())
            .product(config.name.as_ref())
            .serial(serial_number)
            .max_packet_size(64)
            .configuration(
                ConfigurationBuilder::new()
                    .max_power(500)
                    // Mouse (iface 0)
                    .interface(
                        HidInterfaceBuilder::new()
                            .country_code(0)
                            .protocol(InterfaceProtocol::Mouse)
                            .subclass(HidSubclass::None)
                            .report_descriptor(&MOUSE_DESCRIPTOR)
                            .endpoint_descriptor(
                                EndpointBuilder::new()
                                    .address_num(1)
                                    .direction(Direction::In)
                                    .transfer_type(TransferType::Interrupt)
                                    .sync_type(SynchronizationType::NoSynchronization)
                                    .usage_type(UsageType::Data)
                                    .max_packet_size(0x0008)
                                    .build(),
                            )
                            .build(),
                    )
                    // Keyboard (iface 1)
                    .interface(
                        HidInterfaceBuilder::new()
                            .country_code(33)
                            .protocol(InterfaceProtocol::Keyboard)
                            .subclass(HidSubclass::Boot)
                            .report_descriptor(&KEYBOARD_DESCRIPTOR)
                            .endpoint_descriptor(
                                EndpointBuilder::new()
                                    .address_num(2)
                                    .direction(Direction::In)
                                    .transfer_type(TransferType::Interrupt)
                                    .sync_type(SynchronizationType::NoSynchronization)
                                    .usage_type(UsageType::Data)
                                    .max_packet_size(0x0008)
                                    .build(),
                            )
                            .build(),
                    )
                    // Controller (iface 2)
                    .interface(
                        HidInterfaceBuilder::new()
                            .country_code(33)
                            .protocol(InterfaceProtocol::None)
                            .subclass(HidSubclass::None)
                            .report_descriptor(&CONTROLLER_DESCRIPTOR)
                            .endpoint_descriptor(
                                EndpointBuilder::new()
                                    .address_num(3)
                                    .direction(Direction::In)
                                    .transfer_type(TransferType::Interrupt)
                                    .sync_type(SynchronizationType::NoSynchronization)
                                    .usage_type(UsageType::Data)
                                    .max_packet_size(0x0040)
                                    .build(),
                            )
                            .build(),
                    )
                    // CDC
                    //.interface(HidInterfaceBuilder::new().build())
                    // CDC Data
                    //.interface(HidInterfaceBuilder::new().build())
                    .build(),
            )
            .build();

        Ok(virtual_device)
    }

    /// Handle any non-standard transfers
    fn handle_xfer(&mut self, xfer: Xfer) -> Option<Reply> {
        match xfer.direction() {
            UsbIpDirection::Out => {
                self.handle_xfer_out(xfer);
                None
            }
            UsbIpDirection::In => self.handle_xfer_in(xfer),
        }
    }

    /// Handle any non-standard IN transfers (device -> host) for the gamepad iface
    fn handle_xfer_in(&mut self, xfer: Xfer) -> Option<Reply> {
        // IN transfers do not have a setup request.
        let endpoint = xfer.ep;

        // If a setup header exists, we need to reply to it.
        if xfer.header().is_some() {
            return self.handle_xfer_in_request(xfer);
        };

        // Create a reply based on the endpoint
        let reply = match endpoint {
            // Gamepad
            3 => self.handle_xfer_in_gamepad(xfer),
            // All other endpoints, write empty data for now
            _ => Reply::from_xfer(xfer, &[]),
        };

        Some(reply)
    }

    // Handle IN transfers (device -> host) for feature requests
    fn handle_xfer_in_request(&self, xfer: Xfer) -> Option<Reply> {
        let setup = xfer.header()?;

        // Only handle Class requests
        if setup.request_type() != Type::Class {
            log::warn!("Unknown request type");
            return Some(Reply::from_xfer(xfer, &[]));
        }

        // Interpret the setup request as an HID request
        let request = HidRequest::from(setup);

        let reply = match request {
            HidRequest::Unknown => {
                log::warn!("Unknown HID request!");
                Reply::from_xfer(xfer, &[])
            }
            HidRequest::GetReport(req) => {
                //log::trace!("GetReport: {req}");
                let _interface = req.interface.to_primitive();
                //log::trace!("Got GetReport data for iface {interface}");
                let report_type = req.report_type;

                // Handle GetReport
                match report_type {
                    HidReportType::Input => Reply::from_xfer(xfer, &[]),
                    HidReportType::Output => Reply::from_xfer(xfer, &[]),
                    HidReportType::Feature => {
                        // Reply based on the currently set report
                        match self.current_report {
                            ReportType::GetAttributesValues => {
                                log::trace!("Sending attribute data");
                                // No idea what these bytes mean, but this is
                                // what is sent from the real device.
                                let data = [
                                    ReportType::GetAttributesValues as u8,
                                    0x2d,
                                    0x01,
                                    0x05,
                                    0x12,
                                    0x00,
                                    0x00,
                                    0x02,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x0a,
                                    0x2b,
                                    0x12,
                                    0xa9,
                                    0x62,
                                    0x04,
                                    0xad,
                                    0xf1,
                                    0xe4,
                                    0x65,
                                    0x09,
                                    0x2e,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x0b,
                                    0xa0,
                                    0x0f,
                                    0x00,
                                    0x00,
                                    0x0d,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x0c,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x0e,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                    0x00,
                                ];
                                Reply::from_xfer(xfer, &data)
                            }
                            ReportType::GetStringAttribute => {
                                let attribute = self.requested_string_attribute;
                                let value = match attribute {
                                    StringAttribute::BoardSerial => &self.board_serial,
                                    _ => &self.serial_number,
                                };
                                log::trace!("Sending {attribute:?}: {value}");
                                let mut serial_data = value.as_bytes().to_vec();
                                let mut data = vec![
                                    ReportType::GetStringAttribute as u8,
                                    serial_data.len() as u8,
                                    attribute.as_byte(),
                                ];
                                data.append(&mut serial_data);
                                data.resize(64, 0);
                                Reply::from_xfer(xfer, data.as_slice())
                            }
                            ReportType::GetChipId => {
                                log::trace!("Sending Chip ID: {:?}", self.chip_id);
                                let mut data = vec![ReportType::GetChipId as u8, 0x11, 0x00];
                                let mut chip_id = self.chip_id.to_vec();
                                data.append(&mut chip_id);
                                data.resize(64, 0);
                                Reply::from_xfer(xfer, data.as_slice())
                            }
                            // Don't care about other types
                            _ => {
                                log::trace!(
                                    "Got GetReport for ReportType we aren't handling: {:?}",
                                    self.current_report
                                );
                                Reply::from_xfer(xfer, &[])
                            }
                        }
                    }
                }
            }
            // Ignore other types of requests
            _ => Reply::from_xfer(xfer, &[]),
        };

        Some(reply)
    }

    // Handle IN transfers (device -> host) for the gamepad interface
    fn handle_xfer_in_gamepad(&mut self, xfer: Xfer) -> Reply {
        // The frame advances once per report that reaches the host.
        let frame = self.state.frame.to_primitive();
        self.state.frame = Integer::from_primitive(frame.wrapping_add(1));

        // Pack the state
        let report_data = match self.state.pack() {
            Ok(data) => data,
            Err(e) => {
                log::error!("Failed to pack input data report: {e:?}");
                return Reply::from_xfer(xfer, &[]);
            }
        };

        Reply::from_xfer(xfer, &report_data)
    }

    /// Handle any non-standard OUT transfers (host -> device) for the gamepad iface.
    /// Out transfers do not have any replies.
    fn handle_xfer_out(&mut self, xfer: Xfer) {
        // OUT transfers (host -> device) are generally always to ep 0
        //log::trace!("Got OUT transfer for endpoint: {}", xfer.ep);

        let Some(setup) = xfer.header() else {
            log::warn!("No setup request in OUT xfer {xfer:?}");
            return;
        };

        // Only handle Class requests
        if setup.request_type() != Type::Class {
            log::warn!("Unknown request type {xfer:?}");
            return;
        }

        // Interpret the setup request as an HID request
        let request = HidRequest::from(setup);

        match request {
            HidRequest::Unknown => {
                log::warn!("Unknown HID request!");
            }
            HidRequest::SetIdle(_req) => {
                //log::trace!("SetIdle: {req}");
            }
            // The host wants to set the given report on the device
            HidRequest::SetReport(req) => {
                //log::trace!("SetReport: {req}");
                let _interface = req.interface.to_primitive();
                let data = xfer.data;
                //log::trace!("Got SetReport data for iface {interface}: {data:?}");

                // The first byte contains the report type
                let Some(first_byte) = data.first() else {
                    log::warn!("Unable to determine report type from empty report");
                    return;
                };

                let Ok(report_type) = ReportType::try_from(*first_byte) else {
                    log::warn!("Invalid report type: {first_byte}");
                    return;
                };

                // https://github.com/libsdl-org/SDL/blob/f0363a0466f72655a1081fb96a90e1b9602ee571/src/joystick/hidapi/SDL_hidapi_steamdeck.c
                match report_type {
                    // ClearDigitalMappings gets called to take the controller out of lizard
                    // mode so that Steam can control it directly.
                    ReportType::ClearDigitalMappings => {
                        log::trace!("Disabling lizard mode");
                        self.lizard_mode_enabled = false;
                    }
                    ReportType::GetAttributesValues => {
                        log::trace!("Attribute requested");
                        self.current_report = ReportType::GetAttributesValues;
                    }
                    // SetDefaultDigitalMappings sets the device in lizard mode, so it can run
                    // without Steam.
                    ReportType::SetDefaultDigitalMappings => {
                        log::trace!("Setting lizard mode enabled");
                        self.lizard_mode_enabled = true;
                    }
                    // Configure the next GET_REPORT call to return the
                    // requested string attribute (board or unit serial).
                    ReportType::GetStringAttribute => {
                        let attribute = data
                            .get(2)
                            .map(|byte| StringAttribute::from(*byte))
                            .unwrap_or_default();
                        log::trace!("String attribute requested: {attribute:?}");
                        self.requested_string_attribute = attribute;
                        self.current_report = ReportType::GetStringAttribute;
                    }
                    // Configure the next GET_REPORT call to return the serial
                    // number.
                    ReportType::GetChipId => {
                        log::trace!("Chip ID requested");
                        self.current_report = ReportType::GetChipId;
                    }
                    ReportType::TriggerHapticPulse => {
                        self.current_report = ReportType::TriggerHapticPulse;

                        let buf = match data.as_slice().try_into() {
                            Ok(buffer) => buffer,
                            Err(e) => {
                                log::error!("Failed to process Haptic Command: {e}");
                                return;
                            }
                        };

                        let packed_trigger_haptic_pulse =
                            match PackedTriggerHapticPulse::unpack(buf) {
                                Ok(report) => report,
                                Err(e) => {
                                    log::error!("Failed to process Haptic Command: {e}");
                                    return;
                                }
                            };
                        log::trace!(
                            "Got PackedTriggerHapticPulse: {packed_trigger_haptic_pulse:?}"
                        );
                        let event = OutputEvent::TriggerHapticPulse(packed_trigger_haptic_pulse);
                        self.output_event = Some(event);
                    }
                    ReportType::TriggerRepeatedHapticPulse => {
                        self.current_report = ReportType::TriggerRepeatedHapticPulse;

                        let Some(slice) = data.get(..10) else {
                            log::error!("Buffer too short for Haptic Pulse");
                            return;
                        };

                        let buf: &[u8; 10] = match slice.try_into() {
                            Ok(buffer) => buffer,
                            Err(e) => {
                                log::error!("Failed to process Haptic Pulse: {e}");
                                return;
                            }
                        };

                        let packed_trigger_repeated_haptic_pulse =
                            match PackedTriggerRepeatedHapticPulse::unpack(buf) {
                                Ok(report) => report,
                                Err(e) => {
                                    log::error!("Failed to process Haptic Pulse: {e}");
                                    return;
                                }
                            };
                        log::trace!(
                            "Got PackedTriggerRepeatedHapticPulse: {packed_trigger_repeated_haptic_pulse:?}"
                        );
                        let event = OutputEvent::TriggerRepeatedHapticPulse(
                            packed_trigger_repeated_haptic_pulse,
                        );
                        self.output_event = Some(event);
                    }
                    ReportType::TriggerVibration => {
                        self.current_report = ReportType::TriggerVibration;

                        let buf = match data.as_slice().try_into() {
                            Ok(buffer) => buffer,
                            Err(e) => {
                                log::error!("Failed to process Rumble Command: {e}");
                                return;
                            }
                        };

                        let packed_trigger_vibration = match PackedTriggerVibration::unpack(buf) {
                            Ok(report) => report,
                            Err(e) => {
                                log::error!("Failed to process Rumble Command: {e}");
                                return;
                            }
                        };
                        log::trace!("Got PackedTriggerVibration: {packed_trigger_vibration:?}");
                        let event = OutputEvent::TriggerVibration(packed_trigger_vibration);
                        self.output_event = Some(event);
                    }
                    ReportType::TriggerVibrationExtended => {
                        self.current_report = ReportType::TriggerVibrationExtended;

                        let Some(slice) = data.get(..12) else {
                            log::error!("Buffer too short for Trigger Vibration Extended");
                            return;
                        };

                        let buf: &[u8; 12] = match slice.try_into() {
                            Ok(buffer) => buffer,
                            Err(e) => {
                                log::error!("Failed to process Trigger Vibration Extended: {e}");
                                return;
                            }
                        };

                        let packed_trigger_vibration_extended =
                            match PackedTriggerVibrationExtended::unpack(buf) {
                                Ok(report) => report,
                                Err(e) => {
                                    log::error!(
                                        "Failed to process Trigger Vibration Extended: {e}"
                                    );
                                    return;
                                }
                            };
                        log::trace!(
                            "Got PackedTriggerVibrationExtended: {packed_trigger_vibration_extended:?}"
                        );
                        let event = OutputEvent::TriggerVibrationExtended(
                            packed_trigger_vibration_extended,
                        );
                        self.output_event = Some(event);
                    }
                    _ => {
                        log::trace!(
                            "Got SetReport for ReportType we aren't handling: {:?}",
                            report_type
                        );
                    }
                }
            }
            // Ignore other types of requests
            _ => {}
        }
    }

    /// Update the internal controller state when events are emitted.
    fn update_state(&mut self, event: NativeEvent) {
        let value = event.get_value();
        let capability = event.as_capability();
        match capability {
            Capability::Gamepad(gamepad) => match gamepad {
                Gamepad::Button(btn) => match btn {
                    GamepadButton::South => self.state.a = event.pressed(),
                    GamepadButton::East => self.state.b = event.pressed(),
                    GamepadButton::North => self.state.x = event.pressed(),
                    GamepadButton::West => self.state.y = event.pressed(),
                    GamepadButton::Start => self.state.menu = event.pressed(),
                    GamepadButton::Select => self.state.options = event.pressed(),
                    GamepadButton::Guide => self.state.steam = event.pressed(),
                    GamepadButton::QuickAccess => self.state.quick_access = event.pressed(),
                    GamepadButton::DPadUp => self.state.up = event.pressed(),
                    GamepadButton::DPadDown => self.state.down = event.pressed(),
                    GamepadButton::DPadLeft => self.state.left = event.pressed(),
                    GamepadButton::DPadRight => self.state.right = event.pressed(),
                    GamepadButton::LeftBumper => self.state.l1 = event.pressed(),
                    GamepadButton::LeftTrigger => self.state.l2 = event.pressed(),
                    GamepadButton::LeftPaddle1 => self.state.l4 = event.pressed(),
                    GamepadButton::LeftPaddle2 => self.state.l5 = event.pressed(),
                    GamepadButton::LeftStick => self.state.l3 = event.pressed(),
                    GamepadButton::LeftStickTouch => self.state.l_stick_touch = event.pressed(),
                    GamepadButton::RightBumper => self.state.r1 = event.pressed(),
                    GamepadButton::RightTrigger => self.state.r2 = event.pressed(),
                    GamepadButton::RightPaddle1 => self.state.r4 = event.pressed(),
                    GamepadButton::RightPaddle2 => self.state.r5 = event.pressed(),
                    GamepadButton::RightStick => self.state.r3 = event.pressed(),
                    GamepadButton::RightStickTouch => self.state.r_stick_touch = event.pressed(),
                    // TODO: Remove this once we add target device profiles
                    GamepadButton::Screenshot => {
                        let pressed = event.pressed();
                        let guide = NativeEvent::new(
                            Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
                            event.get_value(),
                        );
                        let bumper = NativeEvent::new(
                            Capability::Gamepad(Gamepad::Button(GamepadButton::RightBumper)),
                            event.get_value(),
                        );

                        let (guide, bumper) = if pressed {
                            let guide = ScheduledNativeEvent::new(guide, Duration::from_millis(0));
                            let bumper = ScheduledNativeEvent::new(bumper, MIN_CHORD_TIME);
                            (guide, bumper)
                        } else {
                            let guide = ScheduledNativeEvent::new(guide, MIN_CHORD_TIME * 3);
                            let bumper = ScheduledNativeEvent::new(bumper, MIN_CHORD_TIME * 2);
                            (guide, bumper)
                        };

                        self.queued_events.push(guide);
                        self.queued_events.push(bumper);
                    }
                    GamepadButton::Keyboard => {
                        let pressed = event.pressed();
                        let guide = NativeEvent::new(
                            Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
                            event.get_value(),
                        );
                        let north = NativeEvent::new(
                            Capability::Gamepad(Gamepad::Button(GamepadButton::North)),
                            event.get_value(),
                        );

                        let (guide, north) = if pressed {
                            let guide = ScheduledNativeEvent::new(guide, Duration::from_millis(0));
                            let north = ScheduledNativeEvent::new(north, MIN_CHORD_TIME);
                            (guide, north)
                        } else {
                            let guide = ScheduledNativeEvent::new(guide, MIN_CHORD_TIME * 3);
                            let north = ScheduledNativeEvent::new(north, MIN_CHORD_TIME * 2);
                            (guide, north)
                        };

                        self.queued_events.push(guide);
                        self.queued_events.push(north);
                    }
                    _ => (),
                },
                Gamepad::Axis(axis) => match axis {
                    GamepadAxis::LeftStick => {
                        if let InputValue::Vector2 { x, y } = value {
                            if let Some(x) = x {
                                let value =
                                    denormalize_signed_value_i16(x, STICK_X_MIN, STICK_X_MAX);
                                self.state.l_stick_x = Integer::from_primitive(value);
                            }
                            if let Some(y) = y {
                                let value =
                                    denormalize_signed_value_i16(y, STICK_Y_MIN, STICK_Y_MAX);
                                self.state.l_stick_y = Integer::from_primitive(value);
                            }
                        }
                    }
                    GamepadAxis::RightStick => {
                        if let InputValue::Vector2 { x, y } = value {
                            if let Some(x) = x {
                                let value =
                                    denormalize_signed_value_i16(x, STICK_X_MIN, STICK_X_MAX);
                                self.state.r_stick_x = Integer::from_primitive(value);
                            }
                            if let Some(y) = y {
                                let value =
                                    denormalize_signed_value_i16(y, STICK_Y_MIN, STICK_Y_MAX);
                                self.state.r_stick_y = Integer::from_primitive(value);
                            }
                        }
                    }
                    GamepadAxis::Hat0 => {
                        if let InputValue::Vector2 { x, y } = value {
                            if let Some(x) = x {
                                let value = denormalize_signed_value_i16(x, -1.0, 1.0);
                                match value.cmp(&0) {
                                    Ordering::Less => {
                                        self.state.left = true;
                                        self.state.right = false;
                                    }
                                    Ordering::Equal => {
                                        self.state.left = false;
                                        self.state.right = false;
                                    }
                                    Ordering::Greater => {
                                        self.state.right = true;
                                        self.state.left = false;
                                    }
                                }
                            }
                            if let Some(y) = y {
                                let value = denormalize_signed_value_i16(y, -1.0, 1.0);
                                match value.cmp(&0) {
                                    Ordering::Less => {
                                        self.state.up = true;
                                        self.state.down = false;
                                    }
                                    Ordering::Equal => {
                                        self.state.down = false;
                                        self.state.up = false;
                                    }
                                    Ordering::Greater => {
                                        self.state.down = true;
                                        self.state.up = false;
                                    }
                                }
                            }
                        }
                    }
                    _ => (),
                },
                Gamepad::Trigger(trigger) => match trigger {
                    GamepadTrigger::LeftTrigger => {
                        if let InputValue::Float(value) = value {
                            self.state.l2 = value > 0.8;
                            let value = denormalize_unsigned_value_u16(value, TRIGG_MAX);
                            self.state.l_trigg = Integer::from_primitive(value);
                        }
                    }
                    GamepadTrigger::LeftTouchpadForce => {
                        if let InputValue::Float(value) = value {
                            let value = denormalize_unsigned_value_u16(value, PAD_FORCE_MAX);
                            self.state.l_pad_force = Integer::from_primitive(value);
                        }
                    }
                    GamepadTrigger::LeftStickForce => {
                        if let InputValue::Float(value) = value {
                            let value = denormalize_unsigned_value_u16(value, STICK_FORCE_MAX);
                            self.state.l_stick_force = Integer::from_primitive(value);
                        }
                    }
                    GamepadTrigger::RightTrigger => {
                        if let InputValue::Float(value) = value {
                            self.state.r2 = value > 0.8;
                            let value = denormalize_unsigned_value_u16(value, TRIGG_MAX);
                            self.state.r_trigg = Integer::from_primitive(value);
                        }
                    }
                    GamepadTrigger::RightTouchpadForce => {
                        if let InputValue::Float(value) = value {
                            let value = denormalize_unsigned_value_u16(value, PAD_FORCE_MAX);
                            self.state.r_pad_force = Integer::from_primitive(value);
                        }
                    }
                    GamepadTrigger::RightStickForce => {
                        if let InputValue::Float(value) = value {
                            let value = denormalize_unsigned_value_u16(value, STICK_FORCE_MAX);
                            self.state.r_stick_force = Integer::from_primitive(value);
                        }
                    }
                },
                _ => (),
            },
            Capability::Touchpad(touch) => match touch {
                Touchpad::LeftPad(touch_event) => match touch_event {
                    Touch::Motion => {
                        if let InputValue::Touch {
                            index: _,
                            is_touching,
                            pressure: _,
                            x,
                            y,
                        } = value
                        {
                            self.state.l_pad_touch = is_touching;
                            if let Some(x) = x {
                                let value =
                                    denormalize_unsigned_to_signed_value(x, PAD_X_MIN, PAD_X_MAX);
                                self.state.l_pad_x = Integer::from_primitive(value);
                            };
                            if let Some(y) = y {
                                let value =
                                    denormalize_unsigned_to_signed_value(y, PAD_Y_MIN, PAD_Y_MAX);
                                self.state.l_pad_y = Integer::from_primitive(value);
                            };
                        }
                    }
                    Touch::Button(button) => match button {
                        TouchButton::Touch => self.state.l_pad_touch = event.pressed(),
                        TouchButton::Press => self.state.l_pad_press = event.pressed(),
                    },
                },
                //TODO:: Remove CenterPad after we implement Target Profiles
                Touchpad::RightPad(touch_event) | Touchpad::CenterPad(touch_event) => {
                    match touch_event {
                        Touch::Motion => {
                            if let InputValue::Touch {
                                index: _,
                                is_touching,
                                pressure: _,
                                x,
                                y,
                            } = value
                            {
                                self.state.r_pad_touch = is_touching;
                                if let Some(x) = x {
                                    let value = denormalize_unsigned_to_signed_value(
                                        x, PAD_X_MIN, PAD_X_MAX,
                                    );
                                    self.state.r_pad_x = Integer::from_primitive(value);
                                };
                                if let Some(y) = y {
                                    let value = denormalize_unsigned_to_signed_value(
                                        y, PAD_Y_MIN, PAD_Y_MAX,
                                    );
                                    self.state.r_pad_y = Integer::from_primitive(value);
                                };
                            }
                        }
                        Touch::Button(button) => match button {
                            TouchButton::Touch => self.state.r_pad_touch = event.pressed(),
                            TouchButton::Press => self.state.r_pad_press = event.pressed(),
                        },
                    }
                }
            },
            Capability::Gyroscope(_) => {
                if let InputValue::Vector3 { x, y, z } = value {
                    if let Some(x) = x {
                        self.state.pitch = Integer::from_primitive(denormalize_gyro_value_i16(
                            x,
                            DECK_RAD_S_TO_GYRO_RAW,
                        ));
                    }
                    if let Some(y) = y {
                        self.state.yaw = Integer::from_primitive(denormalize_gyro_value_i16(
                            -y,
                            DECK_RAD_S_TO_GYRO_RAW,
                        ));
                    }
                    if let Some(z) = z {
                        self.state.roll = Integer::from_primitive(denormalize_gyro_value_i16(
                            z,
                            DECK_RAD_S_TO_GYRO_RAW,
                        ));
                    }
                }
            }
            Capability::Accelerometer(_) => {
                if let InputValue::Vector3 { x, y, z } = value {
                    let (x, y, z) = scale_accel_vector(x, y, z, DECK_MPS2_TO_ACCEL_RAW);
                    if let Some(x) = x {
                        self.state.accel_x = Integer::from_primitive(denormalize_accel_value_i16(
                            x,
                            DECK_MPS2_TO_ACCEL_RAW,
                        ));
                    }
                    if let Some(y) = y {
                        self.state.accel_y = Integer::from_primitive(denormalize_accel_value_i16(
                            -y,
                            DECK_MPS2_TO_ACCEL_RAW,
                        ));
                    }
                    if let Some(z) = z {
                        self.state.accel_z = Integer::from_primitive(denormalize_accel_value_i16(
                            z,
                            DECK_MPS2_TO_ACCEL_RAW,
                        ));
                    }
                }
            }
            _ => (),
        };
    }
}

impl TargetInputDevice for SteamDeckDevice {
    /// Start the driver when attached to a composite device.
    fn on_composite_device_attached(
        &mut self,
        _composite_device: CompositeDeviceClient,
    ) -> Result<(), InputError> {
        let (tx, rx) = channel();
        let mut device_config = self.config.clone();

        // For the Deck target, always emulate a real Steam Deck
        device_config.vendor = "Valve Corporation".to_string();
        device_config.name = "Steam Controller".to_string();
        device_config.product_id = ProductId::SteamDeck;

        if let Err(e) = tx.send(device_config) {
            log::error!("Failed to send device config to target device. Got error: {e:?}");
        };

        self.config_rx = Some(rx);
        Ok(())
    }

    /// Update device state with input events
    fn write_event(&mut self, event: NativeEvent) -> Result<(), InputError> {
        log::trace!("Received event: {event:?}");
        self.update_state(event);

        Ok(())
    }

    fn get_capabilities(&self) -> Result<Vec<Capability>, InputError> {
        Ok(vec![
            Capability::Accelerometer(Source::Center),
            Capability::Gamepad(Gamepad::Axis(GamepadAxis::LeftStick)),
            Capability::Gamepad(Gamepad::Axis(GamepadAxis::RightStick)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadDown)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadLeft)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadRight)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::DPadUp)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::East)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Guide)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Keyboard)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftBumper)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftPaddle1)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftPaddle2)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftStick)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftStickTouch)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::LeftTrigger)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::North)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::QuickAccess)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightBumper)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightPaddle1)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightPaddle2)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightStick)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightStickTouch)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::RightTrigger)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Screenshot)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Select)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::South)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::Start)),
            Capability::Gamepad(Gamepad::Button(GamepadButton::West)),
            Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::LeftStickForce)),
            Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::LeftTouchpadForce)),
            Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::LeftTrigger)),
            Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::RightStickForce)),
            Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::RightTouchpadForce)),
            Capability::Gamepad(Gamepad::Trigger(GamepadTrigger::RightTrigger)),
            Capability::Gyroscope(Source::Center),
            Capability::Touchpad(Touchpad::LeftPad(Touch::Button(TouchButton::Press))),
            Capability::Touchpad(Touchpad::LeftPad(Touch::Button(TouchButton::Touch))),
            Capability::Touchpad(Touchpad::LeftPad(Touch::Motion)),
            Capability::Touchpad(Touchpad::RightPad(Touch::Button(TouchButton::Press))),
            Capability::Touchpad(Touchpad::RightPad(Touch::Button(TouchButton::Touch))),
            Capability::Touchpad(Touchpad::RightPad(Touch::Motion)),
        ])
    }

    /// Returns any events in the queue up to the [TargetDriver]
    fn scheduled_events(&mut self) -> Option<Vec<ScheduledNativeEvent>> {
        if self.queued_events.is_empty() {
            return None;
        }
        let (ready, pending): (Vec<_>, Vec<_>) =
            self.queued_events.drain(..).partition(|e| e.is_ready());
        self.queued_events = pending;
        if ready.is_empty() {
            return None;
        }
        Some(ready)
    }

    /// Stop the virtual USB read/write threads
    fn stop(&mut self) -> Result<(), InputError> {
        log::trace!("Stopping virtual Deck controller");
        let xfer = {
            let Some(device) = self.device.as_mut() else {
                return Ok(());
            };
            device.stop();
            device.blocking_read()?
        };

        // Handle any non-standard transfers
        if let Some(xfer) = xfer {
            let reply = self.handle_xfer(xfer);

            let Some(device) = self.device.as_mut() else {
                return Ok(());
            };
            // Write to the device if a reply is necessary
            if let Some(reply) = reply {
                device.write(reply)?;
            }
        }

        log::trace!("Finished stopping");
        Ok(())
    }

    /// Clear any local state on the target device.
    fn clear_state(&mut self) {
        self.state = Default::default();
    }
}

impl TargetOutputDevice for SteamDeckDevice {
    /// Update the virtual device with its current state, and read unhandled
    /// USB transfers.
    fn poll(&mut self, _: &Option<CompositeDeviceClient>) -> Result<Vec<OutputEvent>, OutputError> {
        // Create and start the device if needed
        if let Some(rx) = self.config_rx.as_ref() {
            let config = match rx.try_recv() {
                Ok(config) => config,
                Err(e) => match e {
                    TryRecvError::Empty => {
                        // If the queue is empty, we're still waiting for a response from
                        // the composite device.
                        return Ok(vec![]);
                    }
                    TryRecvError::Disconnected => self.config.clone(),
                },
            };
            let mut device =
                SteamDeckDevice::create_virtual_device(&config, self.serial_number.as_ref())?;
            device.start()?;
            self.device = Some(device);
            self.config = config;
            self.config_rx = None;
        }

        // Read from the device
        let xfer = {
            let Some(device) = self.device.as_mut() else {
                return Ok(vec![]);
            };
            device.blocking_read()?
        };
        // Handle any non-standard transfers
        if let Some(xfer) = xfer {
            let reply = self.handle_xfer(xfer);

            let Some(device) = self.device.as_mut() else {
                return Ok(vec![]);
            };

            // Write to the device if a reply is necessary
            if let Some(reply) = reply {
                device.write(reply)?;
            }
        }

        // Handle [OutputEvent] if it was created
        let event = self.output_event.take();
        if let Some(event) = event {
            return Ok(vec![event]);
        }

        Ok(vec![])
    }

    /// Returns the possible output events this device is capable of emitting
    fn get_output_capabilities(&self) -> Result<Vec<OutputCapability>, OutputError> {
        Ok(vec![
            OutputCapability::ForceFeedback,
            OutputCapability::Haptics(Haptic::TrackpadLeft),
            OutputCapability::Haptics(Haptic::TrackpadRight),
        ])
    }
}

impl Debug for SteamDeckDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SteamDeckDevice")
            .field("device", &self.device)
            .field("state", &self.state)
            .field("lizard_mode_enabled", &self.lizard_mode_enabled)
            .field("serial_number", &self.serial_number)
            .field("queued_events", &self.queued_events)
            .finish()
    }
}

/// Convert the given normalized unsigned value to the real value based on the given
/// minimum and maximum axis range.
pub fn denormalize_unsigned_to_signed_value(normal_value: f64, min: f64, max: f64) -> i16 {
    let normal_value = (normal_value * 2.0) - 1.0;
    denormalize_signed_value_i16(normal_value, min, max)
}
