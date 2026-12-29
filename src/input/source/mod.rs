use std::{
    collections::HashSet,
    env,
    error::Error,
    str::FromStr,
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

use ::evdev::FFEffectData;
use led::LedDevice;
use packed_struct::types::SizedInteger;
use thiserror::Error;
use tokio::sync::mpsc::{self, error::TryRecvError};

use crate::{
    config,
    drivers::steam_deck::hid_report::{
        CommandType, PackedTriggerHapticPulse, PackedTriggerRepeatedHapticPulse, TriggerSide,
    },
};

use self::{
    client::SourceDeviceClient, command::SourceCommand, evdev::EventDevice, hidraw::HidRawDevice,
    iio::IioDevice, tty::TtyDevice,
};

use super::{
    capability::Capability,
    composite_device::client::CompositeDeviceClient,
    event::{context::EventContext, native::NativeEvent, value::InputValue, Event},
    info::{DeviceInfo, DeviceInfoRef},
    output_capability::OutputCapability,
    output_event::OutputEvent,
};

pub mod client;
pub mod command;
pub mod evdev;
pub mod hidraw;
pub mod iio;
pub mod led;
pub mod tty;

/// Size of the [SourceCommand] buffer for receiving output events
const BUFFER_SIZE: usize = 2048;
/// Default poll rate (2.5ms/400Hz)
const POLL_RATE: Duration = Duration::from_micros(2500);

/// Possible errors for a source device client
#[derive(Error, Debug)]
pub enum InputError {
    #[error("InputError occurred running source device: {0}")]
    DeviceError(String),
}

impl From<&str> for InputError {
    fn from(value: &str) -> Self {
        InputError::DeviceError(value.to_string())
    }
}

impl From<String> for InputError {
    fn from(value: String) -> Self {
        InputError::DeviceError(value)
    }
}

impl From<Box<dyn Error>> for InputError {
    fn from(value: Box<dyn Error>) -> Self {
        InputError::DeviceError(value.to_string())
    }
}

impl From<Box<dyn Error + Send + Sync>> for InputError {
    fn from(value: Box<dyn Error + Send + Sync>) -> Self {
        InputError::DeviceError(value.to_string())
    }
}

/// Possible errors for a source device client
#[derive(Error, Debug)]
pub enum OutputError {
    #[allow(dead_code)]
    #[error("Output behavior is not implemented")]
    NotImplemented,
    #[error("OutputError occurred running source device: {0}")]
    DeviceError(String),
}

impl From<&str> for OutputError {
    fn from(value: &str) -> Self {
        OutputError::DeviceError(value.to_string())
    }
}

impl From<String> for OutputError {
    fn from(value: String) -> Self {
        OutputError::DeviceError(value)
    }
}

impl From<Box<dyn Error>> for OutputError {
    fn from(value: Box<dyn Error>) -> Self {
        OutputError::DeviceError(value.to_string())
    }
}

impl From<Box<dyn Error + Send + Sync>> for OutputError {
    fn from(value: Box<dyn Error + Send + Sync>) -> Self {
        OutputError::DeviceError(value.to_string())
    }
}

/// A [SourceInputDevice] is a device implementation that is capable of emitting
/// input events.
pub trait SourceInputDevice {
    /// Poll the given input device for input events
    fn poll(&mut self) -> Result<Vec<NativeEvent>, InputError>;

    /// Returns the possible input events this device is capable of emitting
    fn get_capabilities(&self) -> Result<Vec<Capability>, InputError>;

    /// Updates the list of events that will not propagate from the source device
    fn update_event_filter(&mut self, events: HashSet<Capability>) -> Result<(), InputError> {
        let _ = events;
        Ok(())
    }

    /// Gets the default filtered events list from the SourceDriver
    fn get_default_event_filter(&self) -> Result<HashSet<Capability>, InputError> {
        Ok(HashSet::new())
    }
}

/// A [SourceOutputDevice] is a device implementation that can handle output events
/// such as force feedback, etc.
pub trait SourceOutputDevice {
    /// Write the given output event to the source device. Output events are
    /// events that flow from an application (like a game) to the physical
    /// input device, such as force feedback events.
    fn write_event(&mut self, event: OutputEvent) -> Result<(), OutputError> {
        //log::trace!("Received output event: {event:?}");
        let _ = event;
        Ok(())
    }

    /// Returns the possible output events this device is capable of (e.g. force feedback, LED,
    /// etc.)
    fn get_output_capabilities(&self) -> Result<Vec<OutputCapability>, OutputError> {
        Ok(vec![])
    }

    /// Upload the given force feedback effect data to the source device. Returns
    /// a device-specific id of the uploaded effect if it is successful. Return
    /// -1 if this device does not support FF events.
    fn upload_effect(&mut self, effect: FFEffectData) -> Result<i16, OutputError> {
        //log::trace!("Received upload effect: {effect:?}");
        let _ = effect;
        Ok(-1)
    }

    /// Update the effect with the given id using the given effect data.
    fn update_effect(&mut self, effect_id: i16, effect: FFEffectData) -> Result<(), OutputError> {
        //log::trace!("Received update effect: {effect_id:?} {effect:?}");
        let _ = effect;
        let _ = effect_id;
        Ok(())
    }

    /// Erase the effect with the given id from the source device.
    fn erase_effect(&mut self, effect_id: i16) -> Result<(), OutputError> {
        //log::trace!("Received erase effect: {effect_id:?}");
        let _ = effect_id;
        Ok(())
    }

    /// Stop the source device.
    fn stop(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

/// Options for running a source device
#[derive(Debug)]
pub struct SourceDriverOptions {
    pub poll_rate: Duration,
    pub buffer_size: usize,
}

impl Default for SourceDriverOptions {
    fn default() -> Self {
        Self {
            poll_rate: POLL_RATE,
            buffer_size: BUFFER_SIZE,
        }
    }
}

/// A [SourceDriver] is any physical input device that emits input events
#[derive(Debug)]
pub struct SourceDriver<T: SourceInputDevice + SourceOutputDevice> {
    options: SourceDriverOptions,
    event_filter_enabled: bool,
    event_include_list: HashSet<Capability>,
    event_exclude_list: HashSet<Capability>,
    implementation: Arc<Mutex<T>>,
    device_info: DeviceInfo,
    composite_device: CompositeDeviceClient,
    tx: mpsc::Sender<SourceCommand>,
    rx: mpsc::Receiver<SourceCommand>,
}

impl<T: SourceInputDevice + SourceOutputDevice + Send + 'static> SourceDriver<T> {
    /// Create a new source device with the given implementation
    pub fn new(
        composite_device: CompositeDeviceClient,
        device: T,
        device_info: DeviceInfo,
        config: Option<config::SourceDevice>,
    ) -> Self {
        let options = SourceDriverOptions::default();
        Self::new_with_options(composite_device, device, device_info, options, config)
    }

    /// Create a new source device with the given implementation and options
    pub fn new_with_options(
        composite_device: CompositeDeviceClient,
        device: T,
        device_info: DeviceInfo,
        options: SourceDriverOptions,
        config: Option<config::SourceDevice>,
    ) -> Self {
        let (tx, rx) = mpsc::channel(options.buffer_size);

        // Check to see if the device configuration calls for event filtering
        let mut events_exclude_all = false;
        let mut events_exclude = HashSet::new();
        let mut events_include = HashSet::new();
        if let Some(conf) = config.as_ref() {
            let events_to_exclude = conf
                .events
                .clone()
                .and_then(|e| e.exclude)
                .unwrap_or_default();
            let events_to_include = conf
                .events
                .clone()
                .and_then(|e| e.include)
                .unwrap_or_default();

            // Look for any '*' patterns to exclude all input events
            events_exclude_all = events_to_exclude.iter().any(|v| v.as_str() == "*");

            // Convert the capability strings into capabilities
            events_exclude = events_to_exclude
                .iter()
                .filter_map(|cap| Capability::from_str(cap.as_str()).ok())
                .collect();
            events_include = events_to_include
                .iter()
                .filter_map(|cap| Capability::from_str(cap.as_str()).ok())
                .collect();
        }
        let event_filter_enabled =
            !events_exclude.is_empty() || !events_include.is_empty() || events_exclude_all;
        if event_filter_enabled {
            let devnode = device_info.path();
            if !events_include.is_empty() {
                log::debug!("Source device '{devnode}' filter includes events: {events_include:?}");
            }
            if !events_exclude.is_empty() {
                log::debug!("Source device '{devnode}' filter excludes events: {events_exclude:?}");
            }
        }

        Self {
            event_filter_enabled,
            event_include_list: events_include,
            event_exclude_list: events_exclude,
            options,
            implementation: Arc::new(Mutex::new(device)),
            device_info,
            composite_device,
            tx,
            rx,
        }
    }

    /// Returns true if the given event capability should be filtered out.
    fn should_filter(
        exclude_list: &HashSet<Capability>,
        include_list: &HashSet<Capability>,
        cap: &Capability,
    ) -> bool {
        // If the exclude list is empty, assume that all events should be filtered
        // EXCEPT for those in the include list.
        if exclude_list.is_empty() {
            // If the include list has the event, this event should not be filtered.
            if include_list.contains(cap) {
                return false;
            }
            return true;
        }

        // If the include list is empty, assume that all events should be included
        // EXCEPT for the ones in the exclude list.
        if include_list.is_empty() {
            if exclude_list.contains(cap) {
                return true;
            }
            return false;
        }

        if exclude_list.contains(cap) {
            return true;
        }
        if include_list.contains(cap) {
            return false;
        }

        false
    }

    /// Returns a unique identifier for the source device (e.g. "hidraw://hidraw0")
    pub fn get_id(&self) -> String {
        self.device_info.get_id()
    }

    /// Returns the possible input events this device is capable of emitting
    pub fn get_capabilities(&self) -> Result<Vec<Capability>, InputError> {
        let caps = { self.implementation.lock().unwrap().get_capabilities()? };

        if self.event_filter_enabled {
            return Ok(caps
                .into_iter()
                .filter(|cap| {
                    !Self::should_filter(&self.event_exclude_list, &self.event_include_list, cap)
                })
                .collect());
        }

        Ok(caps)
    }

    /// Returns the possible output events this device is capable of. (e.g. force feedback, LEDs,
    /// etc.)
    pub fn get_output_capabilities(&self) -> Result<Vec<OutputCapability>, OutputError> {
        self.implementation
            .lock()
            .unwrap()
            .get_output_capabilities()
    }

    /// Returns the path to the device (e.g. "/dev/input/event0")
    pub fn get_device_path(&self) -> String {
        self.device_info.path()
    }

    /// Returns a transmitter channel that can be used to send events to this device
    pub fn client(&self) -> SourceDeviceClient {
        self.tx.clone().into()
    }

    /// Returns udev device information about the device as a reference
    pub fn info_ref(&self) -> DeviceInfoRef<'_> {
        match &self.device_info {
            DeviceInfo::Udev(device) => device.into(),
        }
    }

    /// Run the source device, consuming the device.
    pub async fn run(self) -> Result<(), Box<dyn Error>> {
        let device_id = self.get_id();
        let metrics_enabled = match env::var("ENABLE_METRICS") {
            Ok(value) => value.as_str() == "1",
            Err(_) => false,
        };

        // Spawn a blocking task to run the source device.
        let task =
            tokio::task::spawn_blocking(move || -> Result<(), Box<dyn Error + Send + Sync>> {
                let mut rx = self.rx;
                let mut implementation = self.implementation.lock().unwrap();
                let mut event_filter = implementation
                    .get_default_event_filter()
                    .unwrap_or_default();
                if let Err(e) = implementation.update_event_filter(event_filter.clone()) {
                    log::error!("Failed to set default event filter for {device_id}: {e}");
                };
                loop {
                    let poll_time_start = Instant::now();

                    // Create a context with performance metrics for each event
                    let mut context = if metrics_enabled {
                        Some(EventContext::new())
                    } else {
                        None
                    };
                    if let Some(ref mut context) = context {
                        let root_span = context.metrics_mut().create_span("root");
                        root_span.start();
                    }

                    // Poll the implementation for events
                    if let Some(ref mut context) = context {
                        let poll_span = context
                            .metrics_mut()
                            .create_child_span("root", "source_poll");
                        poll_span.start();
                    }
                    let events = implementation.poll()?;
                    if let Some(ref mut context) = context {
                        let poll_span = context.metrics_mut().get_mut("source_poll").unwrap();
                        poll_span.finish();
                    }

                    // Process each event
                    for mut event in events.into_iter() {
                        if self.event_filter_enabled
                            && Self::should_filter(
                                &self.event_exclude_list,
                                &self.event_include_list,
                                &event.as_capability(),
                            )
                        {
                            continue;
                        }
                        if !event_filter.is_empty()
                            && Self::should_filter(
                                &event_filter,
                                &HashSet::new(),
                                &event.as_capability(),
                            )
                        {
                            continue;
                        }
                        if let Some(ref context) = context {
                            let mut context = context.clone();
                            let send_span = context
                                .metrics_mut()
                                .create_child_span("root", "source_send");
                            send_span.start();
                            event.set_context(context);
                        }
                        let event = Event::Native(event);
                        let result = self
                            .composite_device
                            .blocking_process_event(device_id.clone(), event);
                        if let Err(e) = result {
                            return Err(e.to_string().into());
                        }
                    }

                    // Receive commands/output events
                    if let Err(e) = SourceDriver::receive_commands(
                        &mut rx,
                        &mut implementation,
                        &mut event_filter,
                    ) {
                        log::debug!("Error receiving commands: {:?}", e);
                        break;
                    }

                    let poll_time = poll_time_start.elapsed();
                    // Sleep up to the configured duration after polling timeout
                    if let Some(remaining) = self.options.poll_rate.checked_sub(poll_time) {
                        log::trace!("{:?}: Sleep time remaining: {remaining:?}", device_id);
                        thread::sleep(remaining);
                    } else {
                        log::trace!("{:?}: Total poll time: {poll_time:?} ", device_id);
                    }
                }

                Ok(())
            });

        // Wait for the device to finish running.
        if let Err(e) = task.await? {
            return Err(e.to_string().into());
        }

        Ok(())
    }

    /// Read commands sent to this device from the channel until it is
    /// empty.
    fn receive_commands(
        rx: &mut mpsc::Receiver<SourceCommand>,
        implementation: &mut MutexGuard<'_, T>,
        event_filter: &mut HashSet<Capability>,
    ) -> Result<(), Box<dyn Error>> {
        const MAX_COMMANDS: u8 = 64;
        let mut commands_processed = 0;
        loop {
            match rx.try_recv() {
                Ok(cmd) => match cmd {
                    SourceCommand::UploadEffect(data, composite_dev) => {
                        let res = match implementation.upload_effect(data) {
                            Ok(id) => composite_dev.send(Ok(id)),
                            Err(e) => {
                                let err = format!("Failed to upload effect: {:?}", e);
                                composite_dev.send(Err(err.into()))
                            }
                        };
                        if let Err(err) = res {
                            log::error!("Failed to send upload result: {:?}", err);
                        }
                    }
                    SourceCommand::UpdateEffect(effect_id, data) => {
                        implementation.update_effect(effect_id, data)?;
                    }
                    SourceCommand::EraseEffect(id, composite_dev) => {
                        let res = match implementation.erase_effect(id) {
                            Ok(_) => composite_dev.send(Ok(())),
                            Err(e) => {
                                let err = format!("Failed to erase effect: {e:?}");
                                composite_dev.send(Err(err.into()))
                            }
                        };
                        if let Err(err) = res {
                            log::error!("Failed to send erase result: {:?}", err);
                        }
                    }
                    SourceCommand::WriteEvent(event) => {
                        log::trace!("Received output event: {:?}", event);
                        implementation.write_event(event)?;
                    }
                    SourceCommand::Stop => {
                        implementation.stop()?;
                        return Err("Device stopped".into());
                    }
                    SourceCommand::SetEventFilter(events) => {
                        let filter = HashSet::from_iter(events);
                        *event_filter = filter;
                        implementation.update_event_filter(event_filter.clone())?
                    }
                    SourceCommand::GetEventFilter(sender) => {
                        let events = event_filter.clone().into_iter().collect();
                        if let Err(e) = sender.send(events) {
                            log::error!("Failed to get filtered events: {e}");
                        };
                    }
                },
                Err(e) => match e {
                    TryRecvError::Empty => return Ok(()),
                    TryRecvError::Disconnected => {
                        log::debug!("Receive channel disconnected");
                        return Err("Receive channel disconnected".into());
                    }
                },
            };

            // Only process MAX_COMMANDS messages at a time
            commands_processed += 1;
            if commands_processed >= MAX_COMMANDS {
                return Ok(());
            }
        }
    }
}

#[whichever::dispatchable]
pub(crate) trait SourceDeviceCompatible {
    /// Returns a copy of the UdevDevice
    fn get_device_ref(&self) -> DeviceInfoRef<'_>;

    /// Returns a unique identifier for the source device.
    fn get_id(&self) -> String;

    /// Returns a persistent identifier to uniquely identify the source device
    fn get_serial(&self) -> Option<String> {
        match self.get_device_ref() {
            DeviceInfoRef::Udev(device) => {
                const PROPERTIES_TO_CHECK: &[&str] = &[
                    "ID_SERIAL",
                    "ID_USB_SERIAL",
                    "ID_SERIAL_SHORT",
                    "ID_USB_SERIAL_SHORT",
                ];

                for property in PROPERTIES_TO_CHECK {
                    let Some(serial) = device.get_property(property) else {
                        continue;
                    };
                    if serial.is_empty() || serial.as_str() == "noserial" {
                        continue;
                    }
                    return Some(serial);
                }

                for property in PROPERTIES_TO_CHECK {
                    let Some(serial) = device.get_property_from_tree(property) else {
                        continue;
                    };
                    if serial.is_empty() || serial.as_str() == "noserial" {
                        continue;
                    }
                    return Some(serial);
                }

                let serial = device.serial_number();
                if !serial.is_empty() && serial.as_str() != "noserial" {
                    return Some(serial);
                }

                let uniq = device.uniq();
                if !uniq.is_empty() {
                    return Some(uniq);
                }

                None
            }
        }
    }

    /// Returns a client channel that can be used to send events to this device
    fn client(&self) -> SourceDeviceClient;

    /// Run the source device
    async fn run(self) -> Result<(), Box<dyn Error>>;

    /// Returns the capabilities that this source device can fulfill.
    fn get_capabilities(&self) -> Result<Vec<Capability>, InputError>;

    /// Returns the output capabilities that this source device can fulfill.
    fn get_output_capabilities(&self) -> Result<Vec<OutputCapability>, OutputError>;

    /// Returns the full path to the device handler (e.g. /dev/input/event3, /dev/hidraw0)
    fn get_device_path(&self) -> String;
}

impl<T: SourceInputDevice + SourceOutputDevice + Send + 'static> SourceDeviceCompatible
    for SourceDriver<T>
{
    fn get_device_ref(&self) -> DeviceInfoRef<'_> {
        SourceDriver::info_ref(self)
    }

    fn get_id(&self) -> String {
        SourceDriver::get_id(self)
    }

    fn client(&self) -> SourceDeviceClient {
        SourceDriver::client(self)
    }

    async fn run(self) -> Result<(), Box<dyn Error>> {
        SourceDriver::run(self).await
    }

    fn get_capabilities(&self) -> Result<Vec<Capability>, InputError> {
        SourceDriver::get_capabilities(self)
    }

    fn get_output_capabilities(&self) -> Result<Vec<OutputCapability>, OutputError> {
        SourceDriver::get_output_capabilities(self)
    }

    fn get_device_path(&self) -> String {
        SourceDriver::get_device_path(self)
    }
}

/// A [SourceDevice] is any physical input device that emits input events
#[derive(Debug)]
pub enum SourceDevice {
    Event(EventDevice),
    HidRaw(HidRawDevice),
    Iio(IioDevice),
    Led(LedDevice),
    Tty(TtyDevice),
}

impl SourceDevice {
    /// Returns a copy of the DeviceInfo
    pub fn get_device_ref(&self) -> DeviceInfoRef<'_> {
        match self {
            SourceDevice::Event(device) => device.get_device_ref(),
            SourceDevice::HidRaw(device) => device.get_device_ref(),
            SourceDevice::Iio(device) => device.get_device_ref(),
            SourceDevice::Led(device) => device.get_device_ref(),
            SourceDevice::Tty(device) => device.get_device_ref(),
        }
    }

    /// Returns a unique identifier for the source device.
    pub fn get_id(&self) -> String {
        match self {
            SourceDevice::Event(device) => device.get_id(),
            SourceDevice::HidRaw(device) => device.get_id(),
            SourceDevice::Iio(device) => device.get_id(),
            SourceDevice::Led(device) => device.get_id(),
            SourceDevice::Tty(device) => device.get_id(),
        }
    }

    /// Returns a persistent identifier to uniquely identify the source device
    pub fn get_persistent_id(&self) -> Option<String> {
        match self {
            SourceDevice::Event(device) => device.get_serial(),
            SourceDevice::HidRaw(device) => device.get_serial(),
            SourceDevice::Iio(_) => None,
            SourceDevice::Led(_) => None,
            SourceDevice::Tty(_) => None,
        }
    }

    /// Returns a client channel that can be used to send events to this device
    pub fn client(&self) -> SourceDeviceClient {
        match self {
            SourceDevice::Event(device) => device.client(),
            SourceDevice::HidRaw(device) => device.client(),
            SourceDevice::Iio(device) => device.client(),
            SourceDevice::Led(device) => device.client(),
            SourceDevice::Tty(device) => device.client(),
        }
    }

    /// Run the source device
    pub async fn run(self) -> Result<(), Box<dyn Error>> {
        match self {
            SourceDevice::Event(device) => device.run().await,
            SourceDevice::HidRaw(device) => device.run().await,
            SourceDevice::Iio(device) => device.run().await,
            SourceDevice::Led(device) => device.run().await,
            SourceDevice::Tty(device) => device.run().await,
        }
    }

    /// Returns the capabilities that this source device can fulfill.
    pub fn get_capabilities(&self) -> Result<Vec<Capability>, InputError> {
        match self {
            SourceDevice::Event(device) => device.get_capabilities(),
            SourceDevice::HidRaw(device) => device.get_capabilities(),
            SourceDevice::Iio(device) => device.get_capabilities(),
            SourceDevice::Led(device) => device.get_capabilities(),
            SourceDevice::Tty(device) => device.get_capabilities(),
        }
    }

    /// Returns the output capabilities that this source device can fulfill.
    pub fn get_output_capabilities(&self) -> Result<Vec<OutputCapability>, OutputError> {
        match self {
            SourceDevice::Event(device) => device.get_output_capabilities(),
            SourceDevice::HidRaw(device) => device.get_output_capabilities(),
            SourceDevice::Iio(device) => device.get_output_capabilities(),
            SourceDevice::Led(device) => device.get_output_capabilities(),
            SourceDevice::Tty(device) => device.get_output_capabilities(),
        }
    }

    /// Returns the full path to the device handler (e.g. /dev/input/event3, /dev/hidraw0)
    pub fn get_device_path(&self) -> String {
        match self {
            SourceDevice::Event(device) => device.get_device_path(),
            SourceDevice::HidRaw(device) => device.get_device_path(),
            SourceDevice::Iio(device) => device.get_device_path(),
            SourceDevice::Led(device) => device.get_device_path(),
            SourceDevice::Tty(device) => device.get_device_path(),
        }
    }
}

/// Maps a driver's device events to and from native capabilities
pub trait EventCapability {
    /// The native capability this event represents
    fn to_capability(&self) -> Capability;

    /// The normalized value this event carries, if the event produces a
    /// native event
    fn to_value(&self) -> Option<InputValue>;

    /// A prototype event for the given capability, if the device has one
    fn from_capability(capability: &Capability) -> Option<Self>
    where
        Self: Sized;
}

/// Nominal percent played at 0 dB for deck haptic click, tick, and pulse levels
pub const HAPTIC_NOMINAL_PERCENT: f64 = 32.0;

/// Calculates the motor level for the given gain and nominal percent using a
/// power scale where 0 dB plays the nominal, returning a value on the 0-max
/// scale
pub fn haptic_gain(gain: i8, max: f64, nominal_percent: f64) -> f64 {
    let gain = gain.clamp(-24, 6);
    let haptic_gain = max * nominal_percent * 10f64.powf(gain as f64 / 10.0) / 100.0;
    log::trace!(
        "haptic_gain: gain={gain} max={max} nominal_percent={nominal_percent} -> {haptic_gain}"
    );
    haptic_gain
}

/// Duration that level-based motors should run for a one-shot trackpad haptic
pub fn haptic_duration(report: &PackedTriggerHapticPulse) -> Duration {
    let ms = match report.cmd_type {
        CommandType::Click => report.intensity.to_click(),
        CommandType::Tick | CommandType::Off => report.intensity.to_tick(),
    };
    Duration::from_millis(ms as u64)
}

/// Calculates a motor level on the device's 0-max output scale from a raw
/// speed on the 0-u16::MAX scale and a power scale dB gain offset
pub fn magnitude(speed: u16, gain: i8, max: f64) -> f64 {
    let gain = gain.clamp(-24, 6);
    let magnitude = max * speed as f64 * 10f64.powf(gain as f64 / 10.0) / u16::MAX as f64;
    log::trace!("magnitude: speed={speed} gain={gain} max={max} -> {magnitude}");
    magnitude
}

/// Active haptic state for level-based motors: a pulse series or a one-shot
/// with a scheduled stop
pub enum HapticState {
    Start(HapticPulseSeries),
    Stop(Instant),
}

/// Emulates a Steam Deck trigger haptic pulse (0x8F) on level-based motors,
/// advanced from the source poll loop
pub struct HapticPulseSeries {
    weak: u8,
    strong: u8,
    pulse: Duration,
    interval: Duration,
    remaining: u16,
    next_at: Instant,
    is_on: bool,
    finished: bool,
}

impl HapticPulseSeries {
    /// The first pulse is immediate, so write the on magnitudes after
    /// starting the series
    pub fn new(report: &PackedTriggerRepeatedHapticPulse, max: u8) -> Self {
        let magnitude = haptic_gain(report.gain, f64::from(max), HAPTIC_NOMINAL_PERCENT) as u8;
        let (weak, strong) = match report.side {
            TriggerSide::Left => (0, magnitude),
            TriggerSide::Right => (magnitude, 0),
            TriggerSide::Both => (magnitude, magnitude),
        };
        let duration_us = report.duration_us.to_primitive();
        // A zero duration is a stop, not a pulse
        if duration_us == 0 {
            return Self {
                weak: 0,
                strong: 0,
                pulse: Duration::ZERO,
                interval: Duration::ZERO,
                remaining: 0,
                next_at: Instant::now(),
                is_on: false,
                finished: true,
            };
        }
        let pulse = Duration::from_micros(duration_us as u64).max(Duration::from_millis(1));
        let interval = Duration::from_micros(report.interval_us.to_primitive() as u64);
        let remaining = report.repeat_count.to_primitive();

        Self {
            weak,
            strong,
            pulse,
            interval,
            remaining,
            next_at: Instant::now() + pulse,
            is_on: true,
            finished: false,
        }
    }

    /// The on magnitudes, (weak, strong)
    pub fn magnitudes(&self) -> (u8, u8) {
        (self.weak, self.strong)
    }

    /// Advance to the given time, returning the motor values to write,
    /// (weak, strong), if a transition is due
    pub fn advance(&mut self, now: Instant) -> Option<(u8, u8)> {
        if self.finished || now < self.next_at {
            return None;
        }

        if self.is_on {
            self.is_on = false;
            self.next_at += self.interval;
            if self.remaining == 0 {
                self.finished = true;
            }
            return Some((0, 0));
        }

        if self.remaining == 0 {
            return None;
        }

        self.remaining -= 1;
        self.is_on = true;
        self.next_at += self.pulse;
        Some((self.weak, self.strong))
    }

    /// Whether all pulses have completed
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}
