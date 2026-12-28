use std::{
    collections::HashMap,
    env, io,
    os::fd::AsFd,
    path::Path,
    time::{Duration, Instant},
};

use evdev::{Device, EventType};
use nix::fcntl::{FcntlArg, OFlag};
use thiserror::Error;
use tokio::sync::mpsc;
use zbus::Connection;

use crate::{
    bluetooth::disconnect_device,
    input::{
        capability::Capability,
        event::{native::NativeEvent, value::InputValue},
    },
    udev::device::UdevDevice,
};

const ENV_BLUETOOTH_IDLE_TIMEOUT: &str = "BLUETOOTH_IDLE_TIMEOUT";
const TICK_INTERVAL: Duration = Duration::from_secs(1);
const DISCONNECT_RETRY_DELAY: Duration = Duration::from_secs(30);
pub const ACTIVITY_NOTIFY_INTERVAL: Duration = Duration::from_secs(1);

const EV_ABS: u16 = 0x03;
const EV_KEY: u16 = 0x01;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_GAS: u16 = 0x09;
const ABS_BRAKE: u16 = 0x0a;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT3Y: u16 = 0x17;

const DEADZONE_PERCENT: i64 = 10;

#[derive(Debug, Error)]
pub enum IdleError {
    #[error("failed to read input device: {0}")]
    Evdev(#[from] io::Error),
    #[error("failed to configure input device: {0}")]
    Nix(#[from] nix::errno::Errno),
}

/// Commands for the Bluetooth idle monitor
#[derive(Debug, Clone)]
pub enum IdleCommand {
    Activity {
        id: String,
    },
    DeviceAdded {
        id: String,
        name: String,
        address: String,
        devnode: String,
    },
    DeviceRemoved {
        id: String,
    },
}

/// Returns the configured Bluetooth idle timeout, if enabled
pub fn configured_timeout() -> Option<Duration> {
    let value = env::var(ENV_BLUETOOTH_IDLE_TIMEOUT).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    let seconds = match trimmed.parse::<u64>() {
        Ok(seconds) => seconds,
        Err(_) => {
            log::warn!(
                "Invalid {ENV_BLUETOOTH_IDLE_TIMEOUT} value '{value}'; expected a number of seconds"
            );
            return None;
        }
    };
    if seconds == 0 {
        return None;
    }
    Some(Duration::from_secs(seconds))
}

/// Returns true if the udev device is a Bluetooth gamepad
pub fn is_bluetooth_gamepad(device: &UdevDevice) -> bool {
    let properties = device.get_properties();
    if !properties.contains_key("ID_INPUT_JOYSTICK") {
        return false;
    }
    let is_bluetooth = properties
        .get("ID_BUS")
        .is_some_and(|bus| bus == "bluetooth")
        || device.id_bustype() == 0x0005;
    is_bluetooth && looks_like_mac(&device.uniq().to_lowercase())
}

fn looks_like_mac(value: &str) -> bool {
    let parts: Vec<&str> = value.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|part| part.len() == 2 && part.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Returns true if the source event counts as gamepad activity
pub fn is_source_event_activity(event: &NativeEvent) -> bool {
    if !matches!(event.as_capability(), Capability::Gamepad(_)) {
        return false;
    }
    match event.get_value() {
        InputValue::Bool(_) => true,
        InputValue::Float(value) => value > 0.1,
        InputValue::Vector2 { x, y } => {
            let x = x.unwrap_or_default();
            let y = y.unwrap_or_default();
            x * x + y * y > 0.1 * 0.1
        }
        _ => false,
    }
}

#[derive(Debug, Clone, Copy)]
struct AxisRange {
    min: i32,
    max: i32,
}

impl AxisRange {
    fn span(&self) -> i64 {
        (self.max as i64 - self.min as i64).max(0)
    }
}

#[derive(Debug)]
struct ActivityFilter {
    axes: HashMap<u16, AxisRange>,
}

impl ActivityFilter {
    fn new(device: &Device) -> io::Result<Self> {
        let mut axes = HashMap::new();
        for (axis, info) in device.get_absinfo()? {
            axes.insert(
                axis.0,
                AxisRange {
                    min: info.minimum(),
                    max: info.maximum(),
                },
            );
        }
        Ok(Self { axes })
    }

    fn is_meaningful(&self, event_type: EventType, code: u16, value: i32) -> bool {
        match event_type.0 {
            EV_KEY => true,
            EV_ABS => self.axis_is_meaningful(code, value),
            _ => false,
        }
    }

    fn is_axis_state_active(&self, code: u16, value: i32) -> bool {
        if (ABS_HAT0X..=ABS_HAT3Y).contains(&code) {
            return value != 0;
        }
        self.axis_is_meaningful(code, value)
    }

    fn axis_is_meaningful(&self, code: u16, value: i32) -> bool {
        if (ABS_HAT0X..=ABS_HAT3Y).contains(&code) {
            return true;
        }

        match code {
            ABS_X | ABS_Y | ABS_RX | ABS_RY => self.stick_is_moved(code, value),
            ABS_Z | ABS_RZ | ABS_GAS | ABS_BRAKE => self.trigger_is_pressed(code, value),
            _ => false,
        }
    }

    fn stick_is_moved(&self, code: u16, value: i32) -> bool {
        let Some(range) = self.axes.get(&code) else {
            return true;
        };
        let span = range.span();
        if span == 0 {
            return true;
        }
        let center = (range.min as i64 + range.max as i64) / 2;
        let threshold = span * DEADZONE_PERCENT / 100;
        (value as i64 - center).abs() > threshold
    }

    fn trigger_is_pressed(&self, code: u16, value: i32) -> bool {
        let Some(range) = self.axes.get(&code) else {
            return true;
        };
        let span = range.span();
        if span == 0 {
            return true;
        }
        let threshold = span * DEADZONE_PERCENT / 100;
        (value as i64 - range.min as i64) > threshold
    }
}

struct MonitoredGamepad {
    name: String,
    address: String,
    device: Device,
    filter: ActivityFilter,
    last_activity: Instant,
    retry_after: Option<Instant>,
    read_error_logged: bool,
}

impl MonitoredGamepad {
    fn open(id: &str, name: &str, address: &str, devnode: &str) -> Result<Self, IdleError> {
        let device = open_input_device(devnode)?;
        let fd = device.as_fd();
        nix::fcntl::fcntl(fd, FcntlArg::F_SETFL(OFlag::O_NONBLOCK))?;
        let filter = ActivityFilter::new(&device)?;

        log::debug!("Monitoring Bluetooth gamepad '{name}' ({address}) at {devnode} ({id})");
        Ok(Self {
            name: name.to_owned(),
            address: address.to_owned(),
            device,
            filter,
            last_activity: Instant::now(),
            retry_after: None,
            read_error_logged: false,
        })
    }

    fn poll_activity(&mut self) -> io::Result<bool> {
        let mut meaningful = false;

        loop {
            match self.device.fetch_events() {
                Ok(events) => {
                    let mut saw_any = false;
                    for event in events {
                        saw_any = true;
                        if self.filter.is_meaningful(
                            event.event_type(),
                            event.code(),
                            event.value(),
                        ) {
                            meaningful = true;
                        }
                    }
                    if !saw_any {
                        break;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }

        if self.has_held_input()? {
            meaningful = true;
        }
        Ok(meaningful)
    }

    fn has_held_input(&self) -> io::Result<bool> {
        let keys = self.device.get_key_state()?;
        if keys.iter().next().is_some() {
            return Ok(true);
        }

        for (code, info) in self.device.get_absinfo()? {
            if self.filter.is_axis_state_active(code.0, info.value()) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn open_input_device(devnode: &str) -> io::Result<Device> {
    match Device::open(devnode) {
        Ok(device) => Ok(device),
        Err(err) => {
            let Some(name) = Path::new(devnode).file_name() else {
                return Err(err);
            };
            let hidden_path = Path::new("/dev/inputplumber/sources").join(name);
            Device::open(hidden_path).or(Err(err))
        }
    }
}

/// Monitors Bluetooth gamepads and disconnects them after an idle timeout
pub struct IdleMonitor {
    conn: Connection,
    rx: mpsc::Receiver<IdleCommand>,
    timeout: Duration,
    devices: HashMap<String, MonitoredGamepad>,
}

impl IdleMonitor {
    /// Creates a new idle monitor
    pub fn new(conn: Connection, rx: mpsc::Receiver<IdleCommand>, timeout: Duration) -> Self {
        Self {
            conn,
            rx,
            timeout,
            devices: HashMap::new(),
        }
    }

    /// Runs the idle monitor
    pub async fn run(mut self) {
        let mut ticker = tokio::time::interval(TICK_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                command = self.rx.recv() => {
                    let Some(command) = command else {
                        break;
                    };
                    self.handle_command(command);
                }
                _ = ticker.tick() => {
                    self.check_idle().await;
                }
            }
        }
    }

    fn handle_command(&mut self, command: IdleCommand) {
        match command {
            IdleCommand::Activity { id } => {
                if let Some(gamepad) = self.devices.get_mut(&id) {
                    gamepad.last_activity = Instant::now();
                }
            }
            IdleCommand::DeviceAdded {
                id,
                name,
                address,
                devnode,
            } => match MonitoredGamepad::open(&id, &name, &address, &devnode) {
                Ok(gamepad) => {
                    self.devices.insert(id, gamepad);
                }
                Err(err) => {
                    log::warn!(
                            "Unable to monitor Bluetooth gamepad '{name}' ({address}) at {devnode}: {err}"
                        );
                }
            },
            IdleCommand::DeviceRemoved { id } => {
                self.devices.remove(&id);
            }
        }
    }

    async fn check_idle(&mut self) {
        let now = Instant::now();
        let mut candidates = Vec::new();

        for (id, gamepad) in self.devices.iter_mut() {
            match gamepad.poll_activity() {
                Ok(true) => {
                    gamepad.last_activity = now;
                    gamepad.read_error_logged = false;
                }
                Ok(false) => {
                    gamepad.read_error_logged = false;
                }
                Err(err) => {
                    if !gamepad.read_error_logged {
                        log::debug!(
                            "Failed to read Bluetooth gamepad '{}' ({}): {err}",
                            gamepad.name,
                            gamepad.address
                        );
                        gamepad.read_error_logged = true;
                    }
                }
            }

            if now.duration_since(gamepad.last_activity) < self.timeout {
                continue;
            }
            if gamepad
                .retry_after
                .is_some_and(|retry_after| now < retry_after)
            {
                continue;
            }
            candidates.push((id.clone(), gamepad.name.clone(), gamepad.address.clone()));
        }

        for (id, name, address) in candidates {
            log::info!(
                "Disconnecting idle Bluetooth gamepad '{name}' ({address}) after {}s",
                self.timeout.as_secs()
            );
            match disconnect_device(&self.conn, &address).await {
                Ok(()) => {
                    log::info!("Disconnected idle Bluetooth gamepad '{name}' ({address})");
                    self.devices.remove(&id);
                }
                Err(err) => {
                    log::warn!(
                        "Failed to disconnect idle Bluetooth gamepad '{name}' ({address}): {err}"
                    );
                    if let Some(gamepad) = self.devices.get_mut(&id) {
                        gamepad.retry_after = Some(Instant::now() + DISCONNECT_RETRY_DELAY);
                    }
                }
            }
        }
    }
}
