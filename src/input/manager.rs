use core::panic;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    path::PathBuf,
    time::Duration,
};

use ::procfs::CpuInfo;
use ::udev::MonitorBuilder;
use mio::{Events, Interest, Poll, Token};
use thiserror::Error;
use tokio::{
    sync::{mpsc, oneshot},
    task::{self, JoinSet},
};
use zbus::{fdo::ManagedObjects, zvariant::ObjectPath, Connection};

use super::composite_device::client::CompositeDeviceClient;
use super::info::DeviceInfo;
use super::target::{client::TargetDeviceClient, TargetDeviceClass};
use crate::bluetooth::device1::Device1Proxy;
use crate::config::{
    capability_map::load_capability_mappings,
    path::{get_devices_paths, get_multidir_sorted_files},
    CompositeDeviceConfig, SourceDevice,
};
use crate::dbus::interface::{
    composite_device::CompositeDeviceInterface,
    source::{
        evdev::SourceEventDeviceInterface, hidraw::SourceHIDRawInterface,
        iio_imu::SourceIioImuInterface, led::SourceLedInterface, tty::SourceTtyInterface,
        udev::SourceUdevDeviceInterface,
    },
    DBusInterfaceManager,
};
use crate::dmi::{data::DMIData, get_cpu_info};
use crate::input::{
    source::{evdev, hidraw, iio, led, tty},
    target::{TargetDevice, TargetDeviceTypeId},
};
use crate::udev::{
    self,
    device::{AttributeGetter, UdevDevice},
    hide_device, unhide_device, HideFlag,
};
use crate::{
    constants::{BUS_PREFIX, BUS_SOURCES_PREFIX, BUS_TARGETS_PREFIX},
    dbus::interface::manager::ManagerInterface,
};
use crate::{dmi::get_dmi_data, input::composite_device::CompositeDevice};

const BUFFER_SIZE: usize = 20480;
const UDEV_INIT_RECHECK_INTERVAL: Duration = Duration::from_secs(1);
/// Max recheck attempts before an uninitialized device is dropped
const UDEV_INIT_MAX_RECHECKS: u32 = 30;
/// Sysnames prefixes that udev never initializes, dropped without recheck
const UDEVS_SKIP_RECHECK: &[&str] = &["trigger"];
const VIRT_DEVICE_WHITELIST: &[&str] = &[
    "Sunshine PS5 (virtual) pad",
    "Sunshine X-Box One (virtual) pad",
    "Sunshine gamepad (virtual) motion sensors",
    "Sunshine Nintendo (virtual) pad",
    "MSI WMI hotkeys",
];

#[derive(Error, Debug)]
pub enum ManagerError {
    #[error("failed to create composite device: {0}")]
    CompositeDeviceNotCreated(String),
    #[error("failed to create target device")]
    CreateTargetDeviceFailed(String),
    #[error("failed to attach target device")]
    AttachTargetDeviceFailed(String),
}

/// Manager commands define all the different ways to interact with [Manager]
/// over a channel. These commands are processed in an asyncronous thread and
/// dispatched as they come in.
#[derive(Debug, Clone)]
pub enum ManagerCommand {
    DeviceAdded {
        device: DeviceInfo,
    },
    DeviceRemoved {
        device: DeviceInfo,
    },
    CreateCompositeDevice {
        config: CompositeDeviceConfig,
        sender: mpsc::Sender<Result<String, ManagerError>>,
    },
    CreateTargetDevice {
        kind: TargetDeviceTypeId,
        persistent_id: Option<String>,
        sender: mpsc::Sender<Result<String, ManagerError>>,
    },
    StopTargetDevice {
        path: String,
    },
    AttachTargetDevice {
        target_path: String,
        composite_path: String,
        sender: mpsc::Sender<Result<(), ManagerError>>,
    },
    TargetDeviceStopped {
        path: String,
    },
    SourceDeviceStopped {
        composite_path: String,
        device_id: String,
    },
    RemoveFromGamepadOrder {
        device_path: String,
    },
    CompositeDeviceStopped(String),
    GetManageAllDevices {
        sender: mpsc::Sender<bool>,
    },
    SetManageAllDevices(bool),
    SystemSleep {
        sender: mpsc::Sender<()>,
    },
    SystemWake {
        sender: mpsc::Sender<()>,
    },
    SetGamepadOrder {
        dbus_paths: Vec<String>,
    },
    GamepadReorderingFinished,
    RecheckUninitializedUdevDevices,
}

/// Manages input devices
///
/// The [Manager] discovers input devices and interepts their input so
/// it can control what inputs should get passed on to the game and
/// what only an overlay should process. This works by grabbing exclusive
/// access to the physical gamepads and creating a virtual
/// gamepad that games can see.
///
/// SteamInput does this differently. It instead sets the 'SDL_GAMECONTROLLER_IGNORE_DEVICES'
/// environment variable whenever it launches a game to make the game ignore all
/// physical gamepads EXCEPT for Steam virtual gamepads.
/// https://github.com/godotengine/godot/pull/76045
pub struct Manager {
    /// Dbus interface
    dbus: DBusInterfaceManager,
    /// System DMI data
    dmi_data: DMIData,
    /// System CPU info
    cpu_info: CpuInfo,
    /// The transmit side of the [rx] channel used to send [Command] messages.
    /// This can be cloned to allow child objects to communicate up to the
    /// manager.
    tx: mpsc::Sender<ManagerCommand>,
    /// The receive side of the channel used to listen for [Command] messages
    /// from other objects.
    rx: mpsc::Receiver<ManagerCommand>,
    /// Mapping of source devices to their SourceDevice objects.
    /// E.g. {"evdev://event0": <SourceDevice>}
    source_devices: HashMap<String, SourceDevice>,
    /// Discovered devices eligible for management, including unclaimed sources.
    available_source_devices: BTreeMap<String, DeviceInfo>,
    /// Mapping of source devices to their [DBusInterfaceManager] that contains
    /// its dbus path and interfaces used.
    /// E.g. {"evdev://event0": <DBusInterfaceManager>}
    source_device_dbus_paths: HashMap<String, DBusInterfaceManager>,
    /// Map of source devices being used by a [CompositeDevice].
    /// E.g. {"evdev://event0": "/org/shadowblip/InputPlumber/CompositeDevice0"}
    source_devices_used: HashMap<String, String>,
    /// Enumeration ids of managed source devices, keyed by device id.
    source_enumeration_ids: HashMap<String, String>,
    /// Mapping of DBus path to its corresponding [CompositeDevice] handle
    /// E.g. {"/org/shadowblip/InputPlumber/CompositeDevice0": <Handle>}
    composite_devices: HashMap<String, CompositeDeviceClient>,
    /// Mapping of all source devices used by composite devices with the CompositeDevice path as
    /// the key for the hashmap. Each entry is a pair of the config entry and the id of the
    /// device consuming it.
    /// E.g. {"/org/shadowblip/InputPlumber/CompositeDevice0": Vec<(SourceDevice, "evdev://event3")>}
    composite_device_sources: HashMap<String, Vec<(SourceDevice, String)>>,
    /// Map of target devices being used by a [CompositeDevice].
    /// E.g. {"/org/shadowblip/InputPlumber/CompositeDevice0": Vec<"/org/shadowblip/InputPlumber/devices/target/dbus0">}
    composite_device_targets: HashMap<String, HashSet<String>>,
    /// Track all composite device tasks so they can be gracefully stopped
    composite_device_tasks: JoinSet<()>,
    /// Mapping of DBus path to its corresponding [CompositeDeviceConfig]
    /// E.g. {"/org/shadowblip/InputPlumber/CompositeDevice0": <CompositeDeviceConfig>}
    used_configs: HashMap<String, CompositeDeviceConfig>,
    /// Mapping of target devices to their respective handles
    /// E.g. {"/org/shadowblip/InputPlumber/devices/target/dbus0": <Handle>}
    target_devices: HashMap<String, TargetDeviceClient>,
    /// List of composite device dbus paths with gamepad devices in player order.
    /// E.g. ["/org/shadowblip/InputPlumber/CompositeDevice0"]
    target_gamepad_order: Vec<String>,
    /// Whether or not target gamepad reordering is changing.
    target_gamepad_order_changing: bool,
    /// Defines whether or not InputPlumber should try to automatically manage all
    /// input devices that have a [CompositeDeviceConfig] definition
    manage_all_devices: bool,
    /// Devices that udev has not finished initializing, keyed by
    /// (subsystem, sysname) with the recheck attempt count
    uninitialized_udev_devices: HashMap<(String, String), u32>,
}

fn max_source_devices(config: &CompositeDeviceConfig) -> i32 {
    config
        .maximum_sources
        .unwrap_or_else(|| i32::from(config.single_source.unwrap_or(false)))
}

/// Returns the hidraw driver type for a source device, if one matches.
fn get_hidraw_driver_type(
    config: &CompositeDeviceConfig,
    udev: &UdevDevice,
) -> Option<hidraw::DriverType> {
    if udev.subsystem() != "hidraw" {
        return None;
    }
    let matched = config.get_matching_device(&DeviceInfo::Udev(udev.clone()));
    hidraw::HidRawDevice::get_driver_type(udev, matched.as_ref())
}

/// Returns the HID enumeration id currently bound to a device id's node.
fn live_enumeration_id(id: &str) -> String {
    let Some((kind, name)) = id.split_once("://") else {
        return String::new();
    };
    let class = match kind {
        "evdev" => "input",
        "hidraw" => "hidraw",
        _ => return String::new(),
    };
    let Ok(target) = std::fs::read_link(format!("/sys/class/{class}/{name}/device")) else {
        return String::new();
    };
    let Some(name) = target.file_name() else {
        return String::new();
    };
    let name = name.to_string_lossy().into_owned();
    let p = name.as_bytes();
    if p.len() == 19 && p[4] == b':' && p[9] == b':' && p[14] == b'.' {
        return name;
    }
    String::new()
}

/// Hide the node before its driver opens it. Hiding a node that is already open leaves the
/// driver reading a node that no longer exists.
async fn hide_source_device(config: &CompositeDeviceConfig, device: &DeviceInfo) -> bool {
    let matched = config.get_matching_device(device);
    let passthru = matched
        .as_ref()
        .and_then(|c| c.passthrough)
        .unwrap_or(false);
    if passthru {
        return false;
    }

    let DeviceInfo::Udev(device) = device;
    let subsystem = device.subsystem();
    if subsystem == "iio" || subsystem == "tty" {
        return false;
    }

    // The device should be hidden if either the udev device has the appropriate property set
    // OR if inputplumber was run with the appropriate environment variable.
    let hide_from_root = match std::env::var("HIDE_DEVICES_FROM_ROOT") {
        Ok(value) => value == "1" || value == "true",
        Err(_) => device
            .get_property("HIDE_DEVICES_FROM_ROOT")
            .map(|value| value == "1" || value == "true")
            .unwrap_or(false),
    };
    let flags: &[HideFlag] = if hide_from_root {
        &[HideFlag::ChangePermissions, HideFlag::MoveSourceDevice]
    } else {
        &[HideFlag::ChangePermissions]
    };

    let source_path = device.devnode();
    log::debug!("Hiding device: {source_path}");
    if let Err(e) = hide_device(source_path.as_str(), flags).await {
        log::warn!("Failed to hide device '{source_path}': {e:?}");
        return false;
    }
    log::debug!("Finished hiding device: {source_path}");
    true
}

impl Manager {
    /// Returns a new instance of Gamepad Manager
    pub fn new(conn: Connection) -> Manager {
        let path = format!("{BUS_PREFIX}/Manager");
        let dbus = DBusInterfaceManager::new(conn, path).expect("Manager path should be valid");

        log::debug!("Loading DMI data");
        let dmi_data = get_dmi_data();
        log::debug!("Got DMI data: {:?}", dmi_data);

        log::debug!("Loading CPU info");
        let cpu_info = match get_cpu_info() {
            Ok(info) => info,
            Err(e) => {
                log::error!("Failed to get CPU info: {e:?}");
                panic!("Unable to determine CPU info!");
            }
        };
        log::debug!("Got CPU info: {cpu_info:?}");

        Self::with_system_info(dbus, dmi_data, cpu_info)
    }

    fn with_system_info(dbus: DBusInterfaceManager, dmi_data: DMIData, cpu_info: CpuInfo) -> Self {
        let (tx, rx) = mpsc::channel(BUFFER_SIZE);
        Self {
            dbus,
            dmi_data,
            cpu_info,
            rx,
            tx,
            composite_devices: HashMap::new(),
            source_devices: HashMap::new(),
            available_source_devices: BTreeMap::new(),
            source_device_dbus_paths: HashMap::new(),
            source_devices_used: HashMap::new(),
            source_enumeration_ids: HashMap::new(),
            target_devices: HashMap::new(),
            used_configs: HashMap::new(),
            composite_device_sources: HashMap::new(),
            composite_device_targets: HashMap::new(),
            composite_device_tasks: Default::default(),
            manage_all_devices: false,
            target_gamepad_order: vec![],
            target_gamepad_order_changing: false,
            uninitialized_udev_devices: HashMap::new(),
        }
    }

    /// Starts listening for [Command] messages to be sent from clients and
    /// dispatch those events.
    pub async fn run(&mut self) -> Result<(), Box<dyn Error + Send + Sync>> {
        let cmd_tx_all_devices = self.tx.clone();

        log::debug!("Starting input manager task...");

        self.listen_on_dbus();
        let _ = tokio::join!(
            Self::discover_all_devices(&cmd_tx_all_devices),
            Self::watch_udev_devices(self.tx.clone()),
            self.events_loop()
        );

        Ok(())
    }

    /// Sends [ManagerCommand::RecheckUninitializedUdevDevices] after
    /// [UDEV_INIT_RECHECK_INTERVAL] so devices that were reported before udev
    /// finished initializing them are added once udev is done with them
    fn schedule_recheck_initialized(&self) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(UDEV_INIT_RECHECK_INTERVAL).await;
            let _ = tx
                .send(ManagerCommand::RecheckUninitializedUdevDevices)
                .await;
        });
    }

    /// Perform a graceful shutdown of all [CompositeDevice]s
    pub async fn shutdown(&mut self) {
        log::info!("Shutting down input manager");

        for (path, device) in self.composite_devices.iter() {
            if let Err(e) = device.stop().await {
                log::debug!("Failed to send stop command to composite device {path}: {e:?}");
            }
        }

        let drained = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(res) = self.composite_device_tasks.join_next().await {
                if let Err(e) = res {
                    log::warn!("Composite device task panicked during shutdown: {e:?}");
                }
            }
        })
        .await;

        if drained.is_err() {
            log::warn!("Timed out waiting for composite devices, cancelling remaining tasks");
            self.composite_device_tasks.shutdown().await;
        }

        log::info!("Input manager shutdown complete");
    }

    /// Manage events generated by various components
    async fn events_loop(&mut self) -> Result<(), Box<dyn Error>> {
        // Loop and listen for command events
        while let Some(cmd) = self.rx.recv().await {
            log::debug!("Received command: {:?}", cmd);
            match cmd {
                ManagerCommand::CreateCompositeDevice { config, sender } => {
                    let result = match self.create_composite_device(config).await {
                        Ok(path) => Ok(path),
                        Err(e) => Err(ManagerError::CompositeDeviceNotCreated(e.to_string())),
                    };
                    if let Err(e) = sender.send(result).await {
                        log::debug!("Failed to send composite device response: {e:?}");
                    }
                }
                ManagerCommand::CompositeDeviceStopped(path) => {
                    if let Err(e) = self.on_composite_device_stopped(path).await {
                        log::error!("Error handling stopped composite device: {:?}", e);
                    }
                }
                ManagerCommand::CreateTargetDevice {
                    kind,
                    persistent_id,
                    sender,
                } => {
                    // Create the target device
                    log::debug!("Got request to create target device: {kind}");
                    let device = match self
                        .create_and_start_target_device(kind.as_str(), persistent_id.as_deref())
                        .await
                    {
                        Ok(device) => device,
                        Err(err) => {
                            if let Err(e) = sender.send(Err(err)).await {
                                log::error!("Failed to send response: {e:?}");
                            }
                            continue;
                        }
                    };
                    log::debug!("Created target device: {kind}");

                    // Get the DBus path to the target device
                    let path = device.keys().next().cloned();
                    let response = match path {
                        Some(path) => Ok(path),
                        _ => Err(ManagerError::CreateTargetDeviceFailed(
                            "Unable to find device path".to_string(),
                        )),
                    };

                    if let Err(e) = sender.send(response).await {
                        log::error!("Failed to send response: {e:?}");
                    }
                    log::debug!("Finished creating target device: {kind}");
                }
                ManagerCommand::AttachTargetDevice {
                    target_path,
                    composite_path,
                    sender,
                } => {
                    log::debug!("Got request to attach target device {target_path} to device: {composite_path}");
                    if let Err(err) = self
                        .attach_target_device(target_path.as_str(), composite_path.as_str())
                        .await
                    {
                        log::error!("Failed to attach {target_path} to {composite_path}: {err:?}");
                        if let Err(e) = sender.send(Err(err)).await {
                            log::error!("Failed to send response: {e:?}");
                        }
                        continue;
                    }
                    if let Err(e) = sender.send(Ok(())).await {
                        log::error!("Failed to send response: {e:?}");
                    }
                }
                ManagerCommand::StopTargetDevice { path } => {
                    log::debug!("Got request to stop target device: {path}");
                    let Some(target) = self.target_devices.get(&path) else {
                        log::error!("Failed to find target device: {path}");
                        continue;
                    };
                    if let Err(e) = target.stop().await {
                        log::error!("Failed to send stop command to target device {path}: {e:?}");
                    }
                    log::debug!("Finished handling stop target device request for {path}");
                }
                ManagerCommand::TargetDeviceStopped { path } => {
                    log::debug!("Target device stopped: {path}");
                    self.target_devices.remove(&path);

                    // Lookup the compoiste device and see if it is suspended?
                    // TODO: Use a different hashmap to map target device to composite device
                    let mut device_path = None;
                    for (composite_path, target_device_paths) in
                        self.composite_device_targets.iter()
                    {
                        if target_device_paths.contains(&path) {
                            device_path = Some(composite_path.clone());
                            break;
                        }
                    }
                    let Some(device_path) = device_path else {
                        continue;
                    };

                    log::debug!("Found composite device for target device: {device_path}");
                    let Some(device) = self.composite_devices.get(&device_path) else {
                        continue;
                    };

                    self.composite_device_targets
                        .entry(device_path.clone())
                        .and_modify(|paths| {
                            paths.remove(&path);
                        });
                    log::debug!("Used target devices: {:?}", self.composite_device_targets);

                    // Spawn a new task to query the composite device for its
                    // suspended state in order to prevent deadlocks.
                    let tx = self.tx.clone();
                    let device = device.clone();
                    tokio::task::spawn(async move {
                        let is_suspended = match device.is_suspended().await {
                            Ok(suspended) => suspended,
                            Err(e) => {
                                log::debug!("Failed to check if device is suspended: {e:?}");
                                return;
                            }
                        };

                        // If the composite device is suspended, do not remove the
                        // target device from the gamepad ordering.
                        if is_suspended {
                            return;
                        }

                        // Notify the Manager to remove the gamepad from
                        // the gamepad order.
                        if let Err(e) = tx
                            .send(ManagerCommand::RemoveFromGamepadOrder { device_path })
                            .await
                        {
                            log::debug!("Failed to notify input manager to remove device from gamepad order: {e}");
                        }
                    });
                }
                ManagerCommand::SourceDeviceStopped {
                    composite_path,
                    device_id,
                } => {
                    log::debug!(
                        "Source device {device_id} stopped in composite device {composite_path}"
                    );
                    self.remove_stopped_source_device(&composite_path, &device_id);
                }
                ManagerCommand::RemoveFromGamepadOrder { device_path } => {
                    // A gamepad target may have been re-attached while this
                    // request was in flight (e.g. during a profile switch).
                    // If so, the device should keep its place in the order.
                    if self.has_gamepad_target_attached(&device_path).await {
                        log::debug!("Device {device_path} still has a gamepad target attached, skipping removal from gamepad order");
                        continue;
                    }

                    let new_order = self
                        .target_gamepad_order
                        .drain(..)
                        .filter(|paf| paf.as_str() != device_path.as_str())
                        .collect();

                    // Update gamepad order in dbus interface
                    self.update_and_emit_gamepad_order(new_order);

                    log::info!("Gamepad order: {:?}", self.target_gamepad_order);
                }
                ManagerCommand::DeviceAdded { device } => match device {
                    DeviceInfo::Udev(device) => {
                        let dev_name = device.name();
                        let dev_sysname = device.sysname();

                        // Park devices that udev has not finished initializing
                        // so they are not matched with a minimal property set
                        if !device.is_initialized() {
                            if UDEVS_SKIP_RECHECK
                                .iter()
                                .any(|p| dev_sysname.starts_with(p))
                            {
                                log::debug!(
                                    "Device {dev_name} ({dev_sysname}) is not initialized by udev and matches a known never-initialized pattern, dropping"
                                );
                                continue;
                            }
                            log::debug!(
                                "Device {dev_name} ({dev_sysname}) is not yet initialized by udev, parking for recheck"
                            );
                            let was_empty = self.uninitialized_udev_devices.is_empty();
                            self.uninitialized_udev_devices
                                .insert((device.subsystem(), dev_sysname.clone()), 0);
                            if was_empty {
                                self.schedule_recheck_initialized();
                            }
                            continue;
                        }

                        if let Err(e) = self.on_udev_device_added(device).await {
                            log::error!("Error adding device '{dev_name} ({dev_sysname})': {e}");
                        }
                    }
                },
                ManagerCommand::DeviceRemoved { device } => match device {
                    DeviceInfo::Udev(device) => {
                        // Drop the device from the uninitialized list if it was
                        // parked there waiting for udev initialization
                        self.uninitialized_udev_devices
                            .remove(&(device.subsystem(), device.sysname()));
                        if let Err(e) = self.on_udev_device_removed(device).await {
                            log::error!("Error removing device: {e}");
                        }
                    }
                },
                ManagerCommand::SetManageAllDevices(manage_all_devices) => {
                    log::debug!("Setting management of all devices to: {manage_all_devices}");
                    if self.manage_all_devices == manage_all_devices {
                        continue;
                    }
                    self.manage_all_devices = manage_all_devices;

                    // If management of all devices was enabled, trigger device discovery
                    if manage_all_devices {
                        let cmd_tx = self.tx.clone();
                        tokio::task::spawn(async move {
                            if let Err(e) = Manager::discover_all_devices(&cmd_tx).await {
                                log::error!("Failed to trigger device discovery: {e:?}");
                            }
                        });
                        continue;
                    }

                    // If management was disabled, stop any composite devices that
                    // are not auto-managed.
                    for (dbus_path, config) in self.used_configs.iter() {
                        if let Some(options) = config.options.as_ref() {
                            let auto_managed = options.auto_manage.unwrap_or(false);
                            if auto_managed {
                                continue;
                            }
                        }

                        log::debug!("Found composite device that should not be managed anymore: {dbus_path}");
                        let Some(device) = self.composite_devices.get(dbus_path) else {
                            continue;
                        };
                        if let Err(e) = device.stop().await {
                            log::error!("Failed to stop composite device: {e:?}");
                        }
                    }
                }
                ManagerCommand::GetManageAllDevices { sender } => {
                    if let Err(e) = sender.send(self.manage_all_devices).await {
                        log::error!("Failed to send response: {e:?}");
                    }
                }
                ManagerCommand::SystemSleep { sender } => {
                    log::info!("Preparing to suspend all target devices");

                    // Call the suspend handler on each composite device and wait
                    // for a response.
                    let composite_devices = self.composite_devices.clone();
                    tokio::task::spawn(async move {
                        for device in composite_devices.values() {
                            if let Err(e) = device.suspend().await {
                                log::error!("Failed to call suspend handler on device: {e:?}");
                            }
                        }

                        // Respond to the sender to inform them that suspend tasks
                        // have completed.
                        if let Err(e) = sender.send(()).await {
                            log::error!("Failed to send response: {e:?}");
                        }

                        log::info!("Finished preparing suspending all target devices");
                    });
                }
                ManagerCommand::SystemWake { sender } => {
                    log::info!("Preparing to resume all target devices");

                    // Call the resume handler on each composite device and wait
                    // for a response.
                    let composite_devices = self.composite_devices.clone();
                    let gamepad_order = self.target_gamepad_order.clone();
                    tokio::task::spawn(async move {
                        // Resume any composite devices in gamepad order first
                        for path in gamepad_order {
                            let Some(device) = composite_devices.get(&path) else {
                                continue;
                            };
                            log::info!("Resuming device: {path}");
                            if let Err(e) = device.resume().await {
                                log::error!("Failed to call resume handler on device: {e:?}");
                            }
                        }

                        // Resume any remaining composite devices
                        for (path, device) in composite_devices.iter() {
                            log::info!("Resuming device: {path}");
                            let is_suspended = match device.is_suspended().await {
                                Ok(suspended) => suspended,
                                Err(e) => {
                                    log::error!("Failed to check if device is suspended: {e:?}");
                                    continue;
                                }
                            };
                            if !is_suspended {
                                log::info!("Device `{path}` is not suspended. No need to resume.");
                                continue;
                            }
                            if let Err(e) = device.resume().await {
                                log::error!("Failed to call resume handler on device: {e:?}");
                            }
                        }

                        // Respond to the sender to inform them that resume tasks
                        // have completed.
                        if let Err(e) = sender.send(()).await {
                            log::error!("Failed to send response: {e:?}");
                        }

                        log::info!("Finished preparing resuming all target devices");
                    });
                }
                ManagerCommand::SetGamepadOrder { dbus_paths } => {
                    self.set_gamepad_order(dbus_paths).await;
                }
                ManagerCommand::GamepadReorderingFinished => {
                    log::info!("Finished reordering target devices");
                    self.target_gamepad_order_changing = false;
                }
                ManagerCommand::RecheckUninitializedUdevDevices => {
                    self.recheck_uninitialized_devices().await;
                }
            }
        }

        log::info!("Stopped input manager");

        Ok(())
    }

    /// Rechecks devices that were reported before udev finished initializing
    /// them. Adds any that are now initialized and drops any that have been
    /// removed in the meantime.
    async fn recheck_uninitialized_devices(&mut self) {
        if self.uninitialized_udev_devices.is_empty() {
            return;
        }

        let uninitialized: Vec<(String, String)> =
            self.uninitialized_udev_devices.keys().cloned().collect();
        for (subsystem, sysname) in uninitialized {
            let key = (subsystem.clone(), sysname.clone());
            let Ok(device) =
                ::udev::Device::from_subsystem_sysname(subsystem.clone(), sysname.clone())
            else {
                log::debug!("Device {subsystem}/{sysname} is no longer present, dropping from uninitialized list");
                self.uninitialized_udev_devices.remove(&key);
                continue;
            };

            if device.is_initialized() {
                log::debug!("Device {subsystem}/{sysname} is now initialized, adding");
                self.uninitialized_udev_devices.remove(&key);
                let device = UdevDevice::from(device);
                if let Err(e) = self.on_udev_device_added(device).await {
                    log::error!("Error adding device '{subsystem}/{sysname}': {e}");
                }
                continue;
            }

            // Count recheck attempts, drop the device at the limit
            let count = self
                .uninitialized_udev_devices
                .get(&key)
                .copied()
                .unwrap_or(0)
                + 1;
            if count >= UDEV_INIT_MAX_RECHECKS {
                log::warn!(
                    "Device {subsystem}/{sysname} is still not initialized by udev after {count} rechecks, dropping from uninitialized list"
                );
                self.uninitialized_udev_devices.remove(&key);
            } else {
                // Update recheck count
                self.uninitialized_udev_devices.insert(key, count);
            }
        }

        if !self.uninitialized_udev_devices.is_empty() {
            self.schedule_recheck_initialized();
        }
    }

    /// Create a new [CompositeDevice] from an explicit request.
    async fn create_composite_device(
        &mut self,
        config: CompositeDeviceConfig,
    ) -> Result<String, Box<dyn Error>> {
        if config.version != 1 || config.kind != "CompositeDevice" || config.name.trim().is_empty()
        {
            return Err("Expected a version 1 CompositeDevice configuration with a name".into());
        }
        if !config.has_valid_matches(&self.dmi_data, &self.cpu_info) {
            return Err("Composite device configuration does not match this system".into());
        }

        let mut sources: Vec<(DeviceInfo, SourceDevice, Option<hidraw::DriverType>)> = Vec::new();
        let max_sources = max_source_devices(&config);
        for (id, device) in &self.available_source_devices {
            if max_sources > 0 && sources.len() >= max_sources as usize {
                break;
            }
            if self.source_devices_used.contains_key(id) {
                continue;
            }
            let Some(source) = config.get_matching_device(device) else {
                continue;
            };
            if source.ignore.unwrap_or(false)
                || (source.unique.unwrap_or(true)
                    && sources.iter().any(|(_, existing, _)| existing == &source))
            {
                continue;
            }
            let DeviceInfo::Udev(udev) = device;
            let driver = get_hidraw_driver_type(&config, udev);
            if device.kind() == "hidraw" && driver.is_none() {
                continue;
            }
            sources.push((device.clone(), source, driver));
        }

        let persist = config.options.as_ref().and_then(|options| options.persist);
        if sources.is_empty() && !config.source_devices.is_empty() && !persist.unwrap_or(false) {
            return Err("No unused source devices match the composite device configuration".into());
        }

        self.create_composite_device_from_config(config, sources)
            .await
    }

    /// Construct and start the same composite used for automatic source discovery.
    async fn create_composite_device_from_config(
        &mut self,
        config: CompositeDeviceConfig,
        sources: Vec<(DeviceInfo, SourceDevice, Option<hidraw::DriverType>)>,
    ) -> Result<String, Box<dyn Error>> {
        let mut target_types = Vec::new();
        for kind in config.target_devices.iter().flatten() {
            let Ok(target) = TargetDeviceTypeId::try_from(kind.as_str()) else {
                return Err(format!("Invalid target device ID: {kind}").into());
            };
            target_types.push(target);
        }
        let capability_map = config
            .capability_map_id
            .as_ref()
            .and_then(|id| load_capability_mappings().remove(id));
        let mut device = CompositeDevice::new(
            self.dbus.connection().clone(),
            self.tx.clone(),
            config.clone(),
            self.next_composite_dbus_path()?,
            capability_map,
        )?;

        let dbus_target = self.create_target_device("dbus", None).await?;
        let dbus = DBusInterfaceManager::new(self.dbus.connection().clone(), device.dbus_path())?;
        let mut hidden = Vec::new();
        let mut source_configs = Vec::with_capacity(sources.len());
        for (source, source_config, driver) in sources {
            let id = source.get_id();
            let path = source.path();
            if hide_source_device(&config, &source).await {
                hidden.push(path);
            }
            if let Err(e) = device.add_source_device(source, driver) {
                drop(device);
                for path in hidden {
                    if let Err(e) = unhide_device(path.clone()).await {
                        log::warn!("Failed to restore source device '{path}': {e}");
                    }
                }
                return Err(e);
            }
            source_configs.push((source_config, id));
        }

        self.start_composite_device(
            device,
            config,
            target_types,
            source_configs,
            dbus_target,
            dbus,
        )
        .await
    }

    /// Create target input device to emulate based on the given device type.
    /// Returns the DBus path for the device and the device itself.
    async fn create_target_device(
        &self,
        kind: &str,
        persistent_id: Option<&str>,
    ) -> Result<(String, TargetDevice), Box<dyn Error>> {
        log::trace!("Creating target device: {kind}");
        let Ok(target_id) = TargetDeviceTypeId::try_from(kind) else {
            return Err("Invalid target device ID".to_string().into());
        };

        // Create the target device to emulate based on the kind
        let path = self.next_target_path(target_id.device_class())?;
        let dbus = DBusInterfaceManager::new(self.dbus.connection().clone(), path.clone())?;
        let id = persistent_id.unwrap_or(&path);
        let device = TargetDevice::from_type_id(target_id, dbus, id)?;

        Ok((path, device))
    }

    /// Start and run the given target devices. Returns a HashMap of transmitters
    /// to send events to the given targets.
    async fn start_target_devices(
        &mut self,
        targets: Vec<(String, TargetDevice)>,
    ) -> Result<HashMap<String, TargetDeviceClient>, Box<dyn Error>> {
        let mut target_devices = HashMap::new();
        for (path, target) in targets {
            // Get a client reference to communicate with the target device
            let Some(client) = target.client() else {
                log::trace!("No client implemented for target device");
                continue;
            };
            target_devices.insert(path.clone(), client.clone());
            self.target_devices.insert(path.clone(), client.clone());

            // Run the target device
            tokio::spawn(async move {
                if let Err(e) = target.run().await {
                    log::error!("Failed to run target device {path}: {e:?}");
                }
                log::debug!("Target device closed at: {path}");
            });
        }

        // Spawn tasks to cleanup target devices
        for (path, target) in target_devices.iter() {
            let tx = self.tx.clone();
            let path = path.clone();
            let target = target.clone();
            task::spawn(async move {
                target.closed().await;
                if let Err(e) = tx.send(ManagerCommand::TargetDeviceStopped { path }).await {
                    log::error!("Failed to target device stopped: {e:?}");
                }
            });
        }

        Ok(target_devices)
    }

    /// Attach the given target device to the given composite device
    async fn attach_target_device(
        &mut self,
        target_path: &str,
        composite_path: &str,
    ) -> Result<(), ManagerError> {
        // Check to see if the target device is a gamepad
        let is_gamepad = {
            let Some(target) = self.target_devices.get(target_path) else {
                let err =
                    ManagerError::AttachTargetDeviceFailed("Failed to find target device".into());
                return Err(err);
            };

            // Check the target device type
            let target_type = match target.get_type().await {
                Ok(kind) => kind,
                Err(e) => {
                    let err = ManagerError::AttachTargetDeviceFailed(format!(
                        "Failed to get target device type: {e:?}"
                    ));
                    return Err(err);
                }
            };
            let Some(target_type) = TargetDeviceTypeId::try_from(target_type.as_str()).ok() else {
                let err = ManagerError::AttachTargetDeviceFailed(
                    "Target device returned an invalid device type!".into(),
                );
                return Err(err);
            };

            target_type.is_gamepad()
        };

        // If the target device is a gamepad, maintain the order in which it
        // was connected.
        if is_gamepad
            && !self
                .target_gamepad_order
                .contains(&composite_path.to_owned())
        {
            let mut new_order = self.target_gamepad_order.clone();
            new_order.push(composite_path.to_string());

            // Update gamepad order in dbus interface
            self.update_and_emit_gamepad_order(new_order);

            log::info!("Gamepad order: {:?}", self.target_gamepad_order);
        }

        let Some(target) = self.target_devices.get(target_path) else {
            let err = ManagerError::AttachTargetDeviceFailed("Failed to find target device".into());
            return Err(err);
        };

        let Some(device) = self.composite_devices.get(composite_path) else {
            let err =
                ManagerError::AttachTargetDeviceFailed("Failed to find composite device".into());
            return Err(err);
        };

        // Send the attach command to the composite device
        let mut targets = HashMap::new();
        targets.insert(target_path.to_string(), target.clone());
        if let Err(e) = device.attach_target_devices(targets).await {
            let err = ManagerError::AttachTargetDeviceFailed(format!(
                "Failed to send attach command: {e:?}"
            ));
            return Err(err);
        }

        // Track the composite device and target device
        self.composite_device_targets
            .entry(composite_path.to_string())
            .and_modify(|paths| {
                paths.insert(target_path.to_string());
            })
            .or_insert({
                let mut paths = HashSet::new();
                paths.insert(target_path.to_string());
                paths
            });
        log::debug!("Used target devices: {:?}", self.composite_device_targets);

        log::debug!("Finished handling attach request for: {target_path}");

        Ok(())
    }

    /// Returns true if the given composite device currently has at least one
    /// gamepad target device attached.
    async fn has_gamepad_target_attached(&self, composite_path: &str) -> bool {
        let Some(target_paths) = self.composite_device_targets.get(composite_path) else {
            return false;
        };
        for target_path in target_paths {
            let Some(target) = self.target_devices.get(target_path) else {
                continue;
            };
            let Ok(kind) = target.get_type().await else {
                continue;
            };
            let Ok(target_type) = TargetDeviceTypeId::try_from(kind.as_str()) else {
                continue;
            };
            if target_type.is_gamepad() {
                return true;
            }
        }
        false
    }

    /// Create and start the given type of target device and return a mapping
    /// of the dbus path to the target device and sender to send messages to the
    /// device.
    async fn create_and_start_target_device(
        &mut self,
        kind: &str,
        persistent_id: Option<&str>,
    ) -> Result<HashMap<String, TargetDeviceClient>, ManagerError> {
        // Create the target device
        let device = match self.create_target_device(kind, persistent_id).await {
            Ok(device) => device,
            Err(e) => {
                let err = format!("Error creating target device: {e:?}");
                log::error!("{err}");
                return Err(ManagerError::CreateTargetDeviceFailed(err));
            }
        };

        // Start the target device
        let paths = match self.start_target_devices(vec![device]).await {
            Ok(paths) => paths,
            Err(e) => {
                let err = format!("Error starting target device: {e:?}");
                log::error!("{err}");
                return Err(ManagerError::CreateTargetDeviceFailed(err));
            }
        };

        Ok(paths)
    }

    /// Starts the given [CompositeDevice]
    async fn start_composite_device(
        &mut self,
        mut device: CompositeDevice,
        config: CompositeDeviceConfig,
        target_types: Vec<TargetDeviceTypeId>,
        sources: Vec<(SourceDevice, String)>,
        dbus_target: (String, TargetDevice),
        mut dbus: DBusInterfaceManager,
    ) -> Result<String, Box<dyn Error>> {
        let composite_path = String::from(device.dbus_path());
        let client = device.client();
        let iface = device.dbus_interface();
        let dbus_devices = self.start_target_devices(vec![dbus_target]).await?;
        device.set_dbus_devices(dbus_devices);

        let (ready, registered) = oneshot::channel();
        let stopped_path = composite_path.clone();
        let tx = self.tx.clone();
        let task_client = client.clone();
        self.composite_device_tasks.spawn(async move {
            // ObjectManager reads properties through the composite command loop during registration.
            let register = async {
                if let Err(e) = dbus.register_and_wait(iface).await {
                    let _ = task_client.stop().await;
                    return Err((ready, e));
                }
                let _ = ready.send(Ok(()));
                Ok(())
            };
            let run = async {
                if let Err(e) = device.run().await {
                    log::error!("Error running {stopped_path}: {e}");
                }
            };
            let (registration, ()) = tokio::join!(register, run);
            drop(device);
            if let Err((ready, e)) = registration {
                let _ = ready.send(Err(e));
                return;
            }
            if let Err(e) = dbus.unregister_and_wait::<CompositeDeviceInterface>().await {
                log::warn!("Failed to unregister {stopped_path}: {e}");
            }
            if let Err(e) = tx
                .send(ManagerCommand::CompositeDeviceStopped(stopped_path))
                .await
            {
                log::error!("Failed to notify manager that the composite stopped: {e}");
            }
        });
        registered.await??;

        // Add the device to our maps
        for (source_config, id) in &sources {
            let enumeration = live_enumeration_id(id);
            if !enumeration.is_empty() {
                self.source_enumeration_ids.insert(id.clone(), enumeration);
            }
            self.source_devices_used
                .insert(id.clone(), composite_path.clone());
            self.source_devices
                .insert(id.clone(), source_config.clone());
        }
        self.composite_device_sources
            .insert(composite_path.clone(), sources);
        self.composite_devices
            .insert(composite_path.clone(), client.clone());
        log::trace!("Managed source devices: {:?}", self.source_devices_used);
        self.used_configs.insert(composite_path.clone(), config);
        log::trace!("Used configs: {:?}", self.used_configs);
        self.composite_device_targets
            .insert(composite_path.clone(), HashSet::new());

        client.set_target_devices(target_types).await?;
        Ok(composite_path)
    }

    /// Called when a composite device stops running
    async fn on_composite_device_stopped(&mut self, path: String) -> Result<(), Box<dyn Error>> {
        log::debug!("Removing composite device: {}", path);

        // Remove any finished task entries from the join set
        while let Ok(Some(res)) =
            tokio::time::timeout(Duration::ZERO, self.composite_device_tasks.join_next()).await
        {
            if let Err(e) = res {
                log::warn!("Composite device task panicked: {e:?}");
            }
        }

        // Find any source devices that were in use by the composite device
        let mut to_remove = Vec::new();
        for (id, composite_dbus_path) in self.source_devices_used.iter() {
            if composite_dbus_path.clone() != path {
                continue;
            }
            to_remove.push(id.clone());
        }
        for id in to_remove {
            self.source_enumeration_ids.remove(&id);
            self.source_devices_used.remove::<String>(&id);
            self.source_devices.remove(&id);
        }

        // Find any target devices that were in use by the composite device
        if let Some(target_device_paths) = self.composite_device_targets.get(&path) {
            for target_device_path in target_device_paths {
                let Some(client) = self.target_devices.remove(target_device_path) else {
                    log::error!(
                        "Failed to remove target device {target_device_path} from target devices."
                    );
                    continue;
                };
                if let Err(e) = client.stop().await {
                    log::warn!("Failed to stop target device {target_device_path}: {e:?}");
                }
            }
        }

        // Remove the device from gamepad order
        let new_order = self
            .target_gamepad_order
            .drain(..)
            .filter(|paf| paf.as_str() != path.as_str())
            .collect();

        // Update gamepad order in dbus interface
        self.update_and_emit_gamepad_order(new_order);

        log::info!("Gamepad order: {:?}", self.target_gamepad_order);

        // Remove the composite device from our list
        self.composite_devices.remove::<String>(&path);
        log::debug!("Composite device removed: {}", path);
        self.used_configs.remove::<String>(&path);
        log::debug!("Used config removed: {}", path);
        self.composite_device_targets.remove(&path);
        log::debug!("Used target devices: {:?}", self.composite_device_targets);
        self.composite_device_sources.remove(&path);
        log::debug!("Used source devices removed: {}", path);

        Ok(())
    }

    /// Called when any source device is added. This method will load all
    /// device configurations to check and see if any configuration matches
    /// the input devices on the system. If a match is found, a [CompositeDevice]
    /// will be created and started.
    async fn on_source_device_added(
        &mut self,
        id: String,
        device: DeviceInfo,
    ) -> Result<(), Box<dyn Error>> {
        // The node was reused by a newer enumeration, so the entry is stale.
        let enumeration = live_enumeration_id(&id);
        if let Some(device_path) = self.source_devices_used.get(&id).cloned() {
            let stale = self
                .source_enumeration_ids
                .get(&id)
                .is_some_and(|cached| !enumeration.is_empty() && *cached != enumeration);
            if !stale {
                log::debug!("Source device {id} already in use by {device_path}. Skipping.");
                if !enumeration.is_empty() {
                    self.source_enumeration_ids.insert(id, enumeration);
                }
                return Ok(());
            }
            log::debug!("Source device {id} was re-enumerated as {enumeration}, removing stale entry from {device_path}");
            self.source_device_dbus_paths.remove(&id);
            if let Err(err) = self
                .on_source_device_removed(device.clone(), id.clone())
                .await
            {
                log::warn!("Failed to remove stale source device {id}: {err}");
                self.remove_stopped_source_device(&device_path, &id);
            }
        }
        if !enumeration.is_empty() {
            self.source_enumeration_ids.insert(id.clone(), enumeration);
        }

        self.available_source_devices
            .insert(id.clone(), device.clone());

        // Check all existing composite devices to see if this device is part of
        // their config
        'start: for composite_device in self.composite_devices.keys() {
            let Some(config) = self.used_configs.get(composite_device) else {
                continue;
            };
            log::debug!("Checking if existing composite device {composite_device:?} with config {:?} is missing device: {id:?}", config.name);

            log::trace!(
                "Composite device has {} source devices defined",
                config.source_devices.len()
            );

            let max_sources = max_source_devices(config);

            // If the CompositeDevice only allows a maximum number of source devices,
            // check to see if that limit has been reached. If that limit is reached,
            // then a new CompositeDevice will be created for the source device.
            // If maximum_sources is less than 1 (e.g. 0, -1) then consider
            // the maximum to be 'unlimited'.
            if max_sources > 0 {
                // Check to see how many source devices this composite device is
                // currently managing.
                if self
                    .composite_device_sources
                    .get(composite_device)
                    .is_some_and(|sources| (sources.len() as i32) >= max_sources)
                {
                    log::trace!(
                        "{composite_device:?} maximum source devices reached: {max_sources}. Skipping."
                    );
                    continue;
                }
            }

            // Check if this device matches any source udev configs of the running
            // CompositeDevice.
            let Some(source_device) = config.get_matching_device(&device) else {
                log::debug!(
                    "Device {id} does not match existing device: {:?}",
                    config.name
                );

                continue;
            };

            // Check if the device has already been used in this config or not,
            // stop here if the device must be unique.
            if let Some(sources) = self.composite_device_sources.get(composite_device) {
                for (source, _) in sources {
                    if *source != source_device {
                        continue;
                    }

                    if source_device.ignore.is_some_and(|ignored| ignored) {
                        log::debug!(
                            "Ignoring device {:?}, not adding to composite device: {composite_device}",
                            source_device
                        );
                        break 'start;
                    }

                    // Check if the composite device has to be unique (default to being unique)
                    if source_device.unique.unwrap_or(true) {
                        log::trace!(
                            "Found unique device {:?}, not adding to composite device {composite_device}",
                            source_device
                        );
                        break 'start;
                    }
                }
            }

            log::info!("Found missing {} device, adding source device {id} to existing composite device: {composite_device:?}", device.kind());
            let Some(client) = self.composite_devices.get(composite_device.as_str()) else {
                log::error!("No existing composite device found for key {composite_device:?}");
                continue;
            };

            let DeviceInfo::Udev(udev) = &device;
            let driver_type = get_hidraw_driver_type(config, udev);
            if device.kind() == "hidraw" && driver_type.is_none() {
                log::warn!("No driver for hidraw interface {id}");
                continue;
            }

            self.add_device_to_composite_device(config, device, client, driver_type)
                .await?;
            self.source_devices_used
                .insert(id.clone(), composite_device.clone());
            let composite_id = composite_device.clone();
            if !self.composite_device_sources.contains_key(&composite_id) {
                self.composite_device_sources
                    .insert(composite_id.clone(), Vec::new());
            }
            let sources = self
                .composite_device_sources
                .get_mut(&composite_id)
                .unwrap();
            sources.push((source_device.clone(), id.clone()));
            self.source_devices.insert(id, source_device.clone());

            return Ok(());
        }

        log::debug!("No existing composite device matches device {id}.");

        // Check all CompositeDevice configs to see if this device creates
        // a match that will automatically create a CompositeDevice.
        let configs = self.load_device_configs().await;
        log::debug!("Checking unused configs");
        for (path, config) in configs {
            log::trace!("Checking if config {path:?} matches device",);

            // Check to see if 'auto_manage' is enabled for this config.
            let auto_manage = config
                .options
                .as_ref()
                .map(|options| options.auto_manage.unwrap_or(false))
                .unwrap_or(false);
            if !self.manage_all_devices && !auto_manage {
                log::trace!(
                    "Config {path:?} does not have 'auto_manage' option enabled. Skipping.",
                );
                continue;
            }

            // Check to see if this configuration matches the system
            if !config.has_valid_matches(&self.dmi_data, &self.cpu_info) {
                log::trace!("Configuration {path:?} does not match system");
                continue;
            }

            // Check if this device matches any source configs
            if let Some(source_device) = config.get_matching_device(&device) {
                if let Some(ignored) = source_device.ignore {
                    if ignored {
                        log::trace!("Event device configured to ignore: {:?}", device);
                        return Ok(());
                    }
                }
                log::info!(
                    "Found a matching {} device {id} in config {path:?}, creating CompositeDevice",
                    device.kind()
                );
                let DeviceInfo::Udev(udev) = &device;
                let driver_type = get_hidraw_driver_type(&config, udev);
                if device.kind() == "hidraw" && driver_type.is_none() {
                    log::warn!("No driver for hidraw interface {id}");
                    return Ok(());
                }
                self.create_composite_device_from_config(
                    config,
                    vec![(device, source_device, driver_type)],
                )
                .await?;

                return Ok(());
            }

            log::trace!("Device does not match config: {:?}", config.name);
        }
        log::debug!("No unused configs found for device.");

        Ok(())
    }

    /// Called when any source device is removed
    async fn on_source_device_removed(
        &mut self,
        device: DeviceInfo,
        id: String,
    ) -> Result<(), Box<dyn Error>> {
        let dev_name = device.name();
        log::debug!("Source device removed: {dev_name}");
        self.available_source_devices.remove(&id);
        let Some(composite_device_path) = self.source_devices_used.get(&id) else {
            log::debug!("Source device not being managed by a composite device");
            return Ok(());
        };

        let Some(client) = self.composite_devices.get(composite_device_path) else {
            return Err(format!("CompostiteDevice {} not found", composite_device_path).into());
        };

        client.remove_source_device(device).await?;

        if !self.source_devices.contains_key(&id) {
            return Err(format!("Device {} not found in source devices", id).into());
        }

        let Some(sources) = self.composite_device_sources.get_mut(composite_device_path) else {
            return Err(format!("CompostiteDevice {} not found", composite_device_path).into());
        };

        let idx = sources.iter().position(|(_, source_id)| source_id == &id);
        if idx.is_none() {
            self.source_devices.remove(&id);
            return Err(format!("Device {} not found in composite device sources", id).into());
        }
        sources.remove(idx.unwrap());
        self.source_enumeration_ids.remove(&id);
        self.source_devices.remove(&id);
        self.source_devices_used.remove(&id);

        Ok(())
    }

    /// Removes bookkeeping for a source device that stopped inside a
    /// composite device. This is idempotent since the device may have
    /// already been cleaned up by a udev removal event.
    fn remove_stopped_source_device(&mut self, composite_path: &str, device_id: &str) {
        self.source_enumeration_ids.remove(device_id);
        self.source_devices_used.remove(device_id);
        self.source_devices.remove(device_id);
        if let Some(sources) = self.composite_device_sources.get_mut(composite_path) {
            sources.retain(|(_, id)| id != device_id);
        }
    }

    /// Called when a new device is detected by udev
    async fn on_udev_device_added(&mut self, device: UdevDevice) -> Result<(), Box<dyn Error>> {
        let dev_path = device.devpath();
        let dev_name = device.name();
        let dev_sysname = device.sysname();
        let sys_name = device.sysname();
        if sys_name.is_empty() {
            log::debug!("Device discarded for missing sysname: {dev_name} at {dev_path}");
            return Ok(());
        }
        let dev = device.clone();

        log::debug!("Device added: {dev_name} ({dev_sysname}): {dev_path}");

        // Get the device subsystem
        let subsystem = device.subsystem();

        // Get the device id
        let id = device.get_id();

        // Create a DBus interface manager for the source device if one does not exist
        if !self.source_device_dbus_paths.contains_key(&id) {
            // Get the DBus path based on the device subsystem
            let path = match subsystem.as_str() {
                "input" => evdev::get_dbus_path(sys_name),
                "hidraw" => hidraw::get_dbus_path(sys_name),
                "iio" => iio::get_dbus_path(sys_name),
                "leds" => led::get_dbus_path(sys_name),
                "tty" => tty::get_dbus_path(sys_name),
                _ => return Err(format!("Device subsystem not supported: {subsystem:?}").into()),
            };
            let conn = self.dbus.connection().clone();
            let mut dbus = DBusInterfaceManager::new(conn, path)?;

            // Register subsystem-specific DBus interfaces
            match subsystem.as_str() {
                "input" => {
                    let evdev_iface = SourceEventDeviceInterface::new(dev);
                    dbus.register(evdev_iface);
                }
                "hidraw" => {
                    let hidraw_iface = SourceHIDRawInterface::new(dev);
                    dbus.register(hidraw_iface);
                }
                "iio" => {
                    let iio_iface = SourceIioImuInterface::new(dev);
                    dbus.register(iio_iface);
                }
                "leds" => {
                    let led_iface = SourceLedInterface::new(dev);
                    dbus.register(led_iface);
                }
                "tty" => {
                    let tty_iface = SourceTtyInterface::new(dev);
                    dbus.register(tty_iface);
                }
                _ => (),
            }

            // Register the generic udev dbus interface for the device. The
            // [DBusInterfaceManager] will unregister all interfaces automatically
            // if it goes out of scope.
            let udev_iface = SourceUdevDeviceInterface::new(device.clone());
            dbus.register(udev_iface);

            // Track the lifetime of the source device to keep the dbus interface(s) up
            self.source_device_dbus_paths.insert(id.clone(), dbus);
        }

        // Check to see if the device should be managed by inputplumber or not.
        let mut notify_device_added = true;
        match subsystem.as_str() {
            "input" => {
                if device.devnode().is_empty() {
                    log::debug!("Event device discarded for missing devnode: {dev_name} ({dev_sysname}) at {dev_path}");
                    return Ok(());
                }

                log::debug!("event device added: {dev_name} ({dev_sysname})");

                // Check to see if the device should be managed or not
                'check_manage: {
                    if !device.is_virtual() {
                        log::trace!("{dev_name} ({dev_sysname}) is a real device - {dev_path}");
                        break 'check_manage;
                    }

                    // Look up the connected device using udev
                    let device_info = udev::get_device(dev_path.clone()).await?;

                    // Check if the virtual device is using the bluetooth bus
                    let bus_id = device.get_attribute_from_tree("id/bustype");
                    let id_bus = device_info.properties.get("ID_BUS");

                    log::debug!("Bus ID for {dev_path}: udev: {id_bus:?}, UdevDevice: {bus_id:?}");
                    let is_bluetooth = {
                        if let Some(bus) = id_bus {
                            bus == "bluetooth"
                        } else if let Some(bus) = bus_id {
                            bus == "0005"
                        } else {
                            false
                        }
                    };

                    // Some virtual gamepads we DO want to manage
                    let device_name = device.get_attribute_from_tree("name").unwrap_or_default();
                    let is_whitelisted = VIRT_DEVICE_WHITELIST.contains(&device_name.as_str());

                    if !is_bluetooth && !is_whitelisted {
                        log::debug!("{dev_name} ({dev_sysname}) is virtual, skipping consideration for {dev_path}");
                        notify_device_added = false;
                    }
                    if is_bluetooth {
                        log::debug!("{dev_name} ({dev_sysname}) is a virtual device node for a bluetooth device. Treating as real - {dev_path}");
                    }
                    if is_whitelisted {
                        log::debug!("{dev_name} ({dev_sysname}) is a virtual device node for a whitelisted device. Treating as real - {dev_path}")
                    }
                }
            }

            "hidraw" => {
                if device.devnode().is_empty() {
                    log::debug!("hidraw device discarded for missing devnode: {dev_name} ({dev_sysname}) at {dev_path}");
                    return Ok(());
                }

                log::debug!("hidraw device added: {dev_name} ({dev_sysname})");

                // Check to see if the device should be managed or not
                'check_manage: {
                    if !device.is_virtual() {
                        log::trace!("{dev_name} ({dev_sysname})  is a real device -{dev_path}");
                        break 'check_manage;
                    }

                    // Check to see if this virtual device is a bluetooth device
                    let uniq = device.uniq();
                    if uniq.is_empty() {
                        log::debug!("{dev_name} ({dev_sysname}) is virtual, skipping consideration for {dev_path}.");
                        notify_device_added = false;
                        break 'check_manage;
                    };

                    // Check bluez to see if that uniq is a bluetooth device
                    let object_manager =
                        zbus::fdo::ObjectManagerProxy::builder(self.dbus.connection())
                            .destination("org.bluez")?
                            .path("/")?
                            .build()
                            .await?;
                    let objects: ManagedObjects = object_manager.get_managed_objects().await?;

                    // Check each dbus object for a connected device
                    let mut matches_bluetooth = false;
                    for (path, obj) in objects.iter() {
                        // Only consider device objects
                        if !obj.contains_key("org.bluez.Device1") {
                            log::trace!("{path} does not have org.bluez.Device1 interface");
                            continue;
                        }

                        // Get a reference to the device
                        let bt_device = Device1Proxy::builder(self.dbus.connection())
                            .destination("org.bluez")?
                            .path(path)?
                            .build()
                            .await?;

                        // Only consider connected bluetooth devices
                        if !bt_device.connected().await? {
                            continue;
                        }

                        // Check to see if the 'uniq' field matches the bluetooth addr
                        let address = bt_device.address().await?;
                        log::debug!(
                            "Checking if virtual device {uniq} is bluetooth device: {address}"
                        );
                        if uniq.to_lowercase() == address.to_lowercase() {
                            matches_bluetooth = true;
                            break;
                        }
                    }

                    if !matches_bluetooth {
                        log::debug!("{dev_name} ({dev_sysname}) is virtual, skipping consideration for {dev_path}.");
                        notify_device_added = false;
                        break 'check_manage;
                    }
                    log::debug!("{dev_name} ({dev_sysname}) is a virtual device node for a bluetooth device. Treating as real - {dev_path}");
                }
            }

            "iio" => {
                if device.devnode().is_empty() {
                    log::warn!("iio device discarded for missing devnode: {dev_name} ({dev_sysname}) at {dev_path}");
                    return Ok(());
                }

                log::debug!("iio device added: {} ({})", device.name(), device.sysname());

                // Check to see if the device is virtual
                if device.is_virtual() {
                    log::debug!("{dev_name} ({dev_sysname}) is virtual, skipping consideration for {dev_path}");
                    notify_device_added = false;
                } else {
                    log::trace!("Device {dev_name} ({dev_sysname}) is real - {dev_path}");
                }
            }

            "leds" => {
                log::debug!("LED device added: {} ({})", device.name(), device.sysname());

                // Check to see if the device is virtual
                if device.is_virtual() {
                    log::debug!("{dev_name} ({dev_sysname}) is virtual, skipping consideration for {dev_path}");
                    notify_device_added = false;
                } else {
                    log::trace!("Device {dev_name} ({dev_sysname}) is real - {dev_path}");
                }
            }

            "tty" => {
                log::debug!("TTY device added: {} ({})", device.name(), device.sysname());

                // Check to see if the device is virtual
                if device.is_virtual() {
                    log::debug!("{dev_name} ({dev_sysname}) is virtual, skipping consideration for {dev_path}");
                    notify_device_added = false;
                } else {
                    log::trace!("Device {dev_name} ({dev_sysname}) is real - {dev_path}");
                }
            }

            _ => {
                return Err(format!("Device subsystem not supported: {subsystem:?}").into());
            }
        };

        // Signal that a source device was added
        if notify_device_added {
            log::debug!("Spawning task to add source device: {id}");
            self.on_source_device_added(id.clone(), device.into())
                .await?;
            log::debug!("Finished adding {id}");
        }

        Ok(())
    }

    async fn on_udev_device_removed(&mut self, device: UdevDevice) -> Result<(), Box<dyn Error>> {
        let dev_name = device.name();
        let sys_name = device.sysname();
        log::debug!("Device removed: {dev_name} ({sys_name})");

        // udev reports a remove when another driver takes the interface, then re-adds it.
        // The old source still holds the node, so the re-add cannot open it.
        let syspath = PathBuf::from(device.syspath());
        let devnode = device.devnode();
        let devnode_gone = !devnode.is_empty() && !PathBuf::from(&devnode).exists();
        if syspath.exists() && !devnode_gone {
            log::debug!(
                "Ignoring remove uevent for {dev_name} ({sys_name}): device is still present"
            );
            return Ok(());
        }

        let path = ObjectPath::from_string_unchecked(format!("{BUS_SOURCES_PREFIX}/{sys_name}"));
        log::debug!("Device dbus path: {path}");

        let id = device.get_id();

        if id.is_empty() {
            log::warn!("Removed device had an empty id: {device:?}");
            return Ok(());
        }
        log::debug!("Device ID: {id}");

        // The remove refers to an enumeration older than one already in use.
        let enumeration = device.enumeration_id();
        if !enumeration.is_empty()
            && self
                .source_enumeration_ids
                .get(&id)
                .is_some_and(|cached| *cached != enumeration)
        {
            log::debug!(
                "Ignoring remove uevent for {dev_name} ({sys_name}): superseded by a newer enumeration"
            );
            return Ok(());
        }

        // Signal that a source device was removed
        self.source_device_dbus_paths.remove(&id);
        self.on_source_device_removed(device.into(), id).await?;

        Ok(())
    }

    /// Returns the next available target device dbus path
    fn next_target_path(&self, kind: TargetDeviceClass) -> Result<String, Box<dyn Error>> {
        let max = 2048;
        let mut i = 0;
        loop {
            if i > max {
                return Err("Devices exceeded maximum of 2048".into());
            }
            let path = format!("{BUS_TARGETS_PREFIX}/{kind}{i}");
            if self.target_devices.contains_key(&path) {
                i += 1;
                continue;
            }
            return Ok(path);
        }
    }

    /// Returns the next available composite device dbus path
    fn next_composite_dbus_path(&self) -> Result<String, Box<dyn Error>> {
        for i in 0u64.. {
            let path = format!("{}/CompositeDevice{}", BUS_PREFIX, i);
            if !self.composite_devices.contains_key(&path) {
                return Ok(path);
            }
        }

        Err(Box::from("No available dbus path left"))
    }

    /// Watch for udev add/remove events for monitored subsystems.
    fn watch_udev_devices(
        cmd_tx: mpsc::Sender<ManagerCommand>,
    ) -> tokio::task::JoinHandle<Result<(), Box<dyn Error + std::marker::Send + Sync>>> {
        task::spawn_blocking(move || {
            let mut monitor = MonitorBuilder::new()?
                .match_subsystem("hidraw")?
                .match_subsystem("iio")?
                .match_subsystem("input")?
                .listen()?;

            let mut poll = Poll::new()?;
            let mut events = Events::with_capacity(1024);
            poll.registry()
                .register(&mut monitor, Token(0), Interest::READABLE)?;

            loop {
                if poll.poll(&mut events, None).is_err() {
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                for event in monitor.iter() {
                    let action = event.action().unwrap_or_default();
                    let device = event.device();
                    let dev_name = device.name();
                    let dev_sysname = device.sysname().to_string_lossy();
                    let subsystem = device
                        .subsystem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();

                    match action.to_string_lossy().trim() {
                        "add" => {
                            log::debug!(
                                "Got udev add action for {subsystem} device {dev_name} ({dev_sysname})"
                            );
                            cmd_tx.blocking_send(ManagerCommand::DeviceAdded {
                                device: device.into(),
                            })?;
                        }
                        "remove" => {
                            log::debug!(
                                "Got udev remove action for {subsystem} device {dev_name} ({dev_sysname})"
                            );
                            cmd_tx.blocking_send(ManagerCommand::DeviceRemoved {
                                device: device.into(),
                            })?;
                        }
                        unhandled_action => {
                            log::trace!(
                                "Unhandled udev action for {subsystem} device {dev_name} ({dev_sysname}): {unhandled_action}"
                            );
                        }
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    }

    /// Performs initial input device discovery of all supported subsystems
    async fn discover_all_devices(
        cmd_tx: &mpsc::Sender<ManagerCommand>,
    ) -> Result<(), Box<dyn Error>> {
        let hidraw_devices = udev::discover_devices("hidraw")?;
        let hidraw_devices = hidraw_devices.into_iter().map(|dev| dev.into()).collect();
        Manager::discover_devices(cmd_tx, hidraw_devices).await?;
        let event_devices = udev::discover_devices("input")?;
        let event_devices = event_devices.into_iter().map(|dev| dev.into()).collect();
        Manager::discover_devices(cmd_tx, event_devices).await?;
        let iio_devices = udev::discover_devices("iio")?;
        let iio_devices = iio_devices.into_iter().map(|dev| dev.into()).collect();
        Manager::discover_devices(cmd_tx, iio_devices).await?;
        let led_devices = udev::discover_devices("leds")?;
        let led_devices = led_devices.into_iter().map(|dev| dev.into()).collect();
        Manager::discover_devices(cmd_tx, led_devices).await?;
        let tty_devices = udev::discover_devices("tty")?;
        let tty_devices = tty_devices.into_iter().map(|dev| dev.into()).collect();
        Manager::discover_devices(cmd_tx, tty_devices).await?;

        Ok(())
    }

    async fn discover_devices(
        manager_tx: &mpsc::Sender<ManagerCommand>,
        devices: Vec<UdevDevice>,
    ) -> Result<(), Box<dyn Error>> {
        for device in devices {
            manager_tx
                .send(ManagerCommand::DeviceAdded {
                    device: device.into(),
                })
                .await?;
        }

        Ok(())
    }

    /// Looks in all default locations for [CompositeDeviceConfig] definitions and
    /// load/parse them. Returns an array of these configs which can be used
    /// to automatically create a [CompositeDevice].
    pub async fn load_device_configs(&self) -> Vec<(PathBuf, CompositeDeviceConfig)> {
        let task = task::spawn_blocking(move || {
            log::trace!("Loading device configurations");
            let mut devices: Vec<(PathBuf, CompositeDeviceConfig)> = Vec::new();
            let paths = get_devices_paths();
            let files = get_multidir_sorted_files(paths.as_slice(), |entry| {
                entry.path().extension().unwrap_or_default() == "yaml"
            });

            // Look at each file in the directory and try to load them
            for file in files {
                // Try to load the composite device profile
                log::trace!("Found file: {}", file.display());
                let device = CompositeDeviceConfig::from_yaml_file(file.display().to_string());
                let device = match device {
                    Ok(dev) => dev,
                    Err(e) => {
                        log::warn!(
                            "Failed to parse composite device config '{}': {e}",
                            file.display()
                        );
                        continue;
                    }
                };
                devices.push((file, device));
            }

            devices
        });

        let result = task.await;
        if let Err(ref e) = result {
            log::error!("Failed to run task to list device configs: {:?}", e);
        }

        result.unwrap_or_default()
    }

    /// Creates a DBus object and return the (active) handle to the listener
    fn listen_on_dbus(&mut self) {
        let iface = ManagerInterface::new(self.tx.clone());
        self.dbus.register(iface);
    }

    async fn add_device_to_composite_device(
        &self,
        config: &CompositeDeviceConfig,
        device: DeviceInfo,
        client: &CompositeDeviceClient,
        driver_type: Option<hidraw::DriverType>,
    ) -> Result<(), Box<dyn Error>> {
        hide_source_device(config, &device).await;
        client.add_source_device(device, driver_type).await?;
        Ok(())
    }

    /// Update the gamepad order and emit dbus signal about order change
    fn update_and_emit_gamepad_order(&mut self, order: Vec<String>) {
        // Set the new order
        self.target_gamepad_order = order.clone();

        // Update the gamepad order on the dbus interface
        let conn = self.dbus.connection().clone();
        tokio::task::spawn(async move {
            if let Err(e) = ManagerInterface::update_target_gamepad_order(&conn, order).await {
                log::warn!("Failed to emit gamepad order changed signal: {e}");
            }
        });
    }

    /// Set the player order of the given composite device paths. Each device
    /// will be suspended and resumed in player order.
    async fn set_gamepad_order(&mut self, order: Vec<String>) {
        // If gamepad reordering is already in progress, requeue the request
        let tx = self.tx.clone();
        if self.target_gamepad_order_changing {
            log::debug!("Gamepad reordering in progress. Requeuing reordering request.");
            tokio::task::spawn(async move {
                let _ = tx
                    .send(ManagerCommand::SetGamepadOrder { dbus_paths: order })
                    .await;
            });
            return;
        }
        log::info!("Setting player order to: {order:?}");

        // Ensure the given paths are valid composite device paths
        let new_order: Vec<String> = order
            .into_iter()
            .filter(|path| {
                let is_valid = self.composite_devices.contains_key(path);
                if !is_valid {
                    log::error!("Invalid composite device path to set gamepad order: {path}");
                }
                is_valid
            })
            .collect();

        // Get each device to resume
        let devices: Vec<CompositeDeviceClient> = new_order
            .into_iter()
            .map(|path| self.composite_devices.get(&path).unwrap().clone())
            .collect();

        self.target_gamepad_order_changing = true;

        tokio::task::spawn(async move {
            // Suspend all composite devices
            for device in devices.iter() {
                if let Err(e) = device.suspend().await {
                    log::warn!("Failed to suspend device: {e}");
                }
            }

            // Sleep a little bit before resuming target devices
            tokio::time::sleep(Duration::from_millis(100)).await;

            // Resume all composite devices in order
            for device in devices.iter() {
                if let Err(e) = device.resume().await {
                    log::warn!("Failed to resume device: {e}");
                    continue;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }

            // Notify the manager that gamepad reordering has completed
            if let Err(e) = tx.send(ManagerCommand::GamepadReorderingFinished).await {
                log::error!("Failed to signal gamepad reordering finished. This is bad: {e:?}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CompositeDeviceConfig, CompositeDeviceInterface, DBusInterfaceManager, Manager,
        ManagerCommand, ManagerError, BUS_PREFIX,
    };
    use crate::dmi::data::DMIData;
    use procfs::CpuInfo;
    use std::{collections::HashMap, time::Duration};
    use tokio::sync::mpsc;
    use zbus::{
        connection::{socket::Channel, Builder},
        fdo::ObjectManager,
        Guid,
    };

    async fn test_manager() -> (Manager, Channel) {
        let (server, peer) = Channel::pair();
        let conn = Builder::authenticated_socket(server, Guid::generate())
            .unwrap()
            .p2p()
            .build()
            .await
            .unwrap();
        conn.object_server()
            .at(BUS_PREFIX, ObjectManager)
            .await
            .unwrap();
        let dbus = DBusInterfaceManager::new(conn, format!("{BUS_PREFIX}/Manager")).unwrap();
        let cpu_info = CpuInfo {
            fields: HashMap::new(),
            cpus: Vec::new(),
        };
        (
            Manager::with_system_info(dbus, DMIData::default(), cpu_info),
            peer,
        )
    }

    fn test_config() -> CompositeDeviceConfig {
        CompositeDeviceConfig::from_yaml(
            "version: 1
kind: CompositeDevice
name: In-memory controller
matches: []
source_devices: []
options: {persist: true}"
                .to_string(),
        )
        .unwrap()
    }

    async fn request_composite(
        manager: &mut Manager,
        config: CompositeDeviceConfig,
    ) -> Result<String, ManagerError> {
        let (sender, mut receiver) = mpsc::channel(1);
        manager
            .tx
            .send(ManagerCommand::CreateCompositeDevice { config, sender })
            .await
            .unwrap();
        tokio::select! {
            response = tokio::time::timeout(Duration::from_secs(5), receiver.recv()) => {
                response.expect("manager response timed out").unwrap()
            }
            result = manager.events_loop() => panic!("manager stopped: {result:?}"),
        }
    }

    #[tokio::test]
    async fn create_composite_device_registers_persistent_device() {
        let (mut manager, _peer) = test_manager().await;
        let path = request_composite(&mut manager, test_config())
            .await
            .unwrap();
        let second_path = request_composite(&mut manager, test_config())
            .await
            .unwrap();

        assert_eq!(path, format!("{BUS_PREFIX}/CompositeDevice0"));
        assert_eq!(second_path, format!("{BUS_PREFIX}/CompositeDevice1"));
        assert_eq!(manager.composite_devices.len(), 2);
        assert!(manager.composite_device_sources[&path].is_empty());
        assert_eq!(manager.used_configs[&path].name, "In-memory controller");

        let conn = manager.dbus.connection().clone();
        let server = conn.object_server();
        assert!(server
            .interface::<_, CompositeDeviceInterface>(path.as_str())
            .await
            .is_ok());
        manager.composite_devices[&path].stop().await.unwrap();
        let stopped = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let ManagerCommand::CompositeDeviceStopped(stopped) =
                    manager.rx.recv().await.unwrap()
                {
                    break stopped;
                }
            }
        })
        .await
        .expect("composite stop timed out");
        assert_eq!(stopped, path);
        manager.on_composite_device_stopped(stopped).await.unwrap();
        assert!(!manager.composite_devices.contains_key(&path));
        assert!(!manager.used_configs.contains_key(&path));
        assert!(matches!(
            server
                .interface::<_, CompositeDeviceInterface>(path.as_str())
                .await,
            Err(zbus::Error::InterfaceNotFound)
        ));

        let reused_path = request_composite(&mut manager, test_config())
            .await
            .unwrap();
        assert_eq!(reused_path, path);
    }

    #[tokio::test]
    async fn create_composite_device_rejects_invalid_target() {
        let (mut manager, _peer) = test_manager().await;
        let mut config = test_config();
        config.target_devices = Some(vec!["invalid-target".into()]);

        let error = request_composite(&mut manager, config).await.unwrap_err();
        assert!(error
            .to_string()
            .contains("Invalid target device ID: invalid-target"));
        assert!(manager.composite_devices.is_empty());
        assert!(manager.target_devices.is_empty());
    }

    #[tokio::test]
    async fn create_composite_device_requires_a_source_for_nonpersistent_config() {
        let (mut manager, _peer) = test_manager().await;
        let config = CompositeDeviceConfig::from_yaml(
            "version: 1
kind: CompositeDevice
name: Controller
matches: []
source_devices: [{group: gamepad, evdev: {name: Controller}}]"
                .to_string(),
        )
        .unwrap();

        let error = request_composite(&mut manager, config).await.unwrap_err();
        assert!(error.to_string().contains("No unused source devices match"));
        assert!(manager.composite_devices.is_empty());
        assert!(manager.target_devices.is_empty());
    }
}
