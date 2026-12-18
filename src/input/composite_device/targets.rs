use std::{
    collections::{HashMap, HashSet},
    error::Error,
    time::Duration,
};

use tokio::{
    sync::mpsc::{self, Sender},
    task::JoinSet,
};
use zbus::Connection;

use crate::{
    dbus::interface::composite_device::CompositeDeviceInterface,
    input::{
        capability::Capability,
        event::native::NativeEvent,
        manager::ManagerCommand,
        target::{client::TargetDeviceClient, TargetDeviceTypeId},
    },
};

use super::client::CompositeDeviceClient;

/// Manages target devices for a composite device
#[derive(Debug)]
pub struct CompositeDeviceTargets {
    /// Connection to DBus
    _dbus: Connection,
    /// Composite device this is apart of
    device: CompositeDeviceClient,
    /// Channel for sending manager requests
    manager: Sender<ManagerCommand>,
    /// Path to the composite device on DBus
    path: String,
    /// Map of DBus paths to their respective transmitter channel.
    /// E.g. {"/org/shadowblip/InputPlumber/devices/target/gamepad0": <Sender>}
    target_devices: HashMap<String, TargetDeviceClient>,
    /// Map of device capabilities to a list of target devices that implements
    /// that capability. This list contains the DBus path for the target device
    /// so its transmitter channel can be looked up in `target_devices`.
    /// E.g. {Capability::Keyboard: ["/org/shadowblip/InputPlumber/devices/target/keyboard0"]}
    target_devices_by_capability: HashMap<Capability, HashSet<String>>,
    /// List of target devices waiting to be attached to this composite device.
    /// This is used to block/requeue multiple calls to set_target_devices().
    /// E.g. ["/org/shadowblip/InputPlumber/devices/target/gamepad0"]
    target_devices_queued: HashSet<String>,
    /// Whether target device creation is in progress.
    target_creation_in_progress: bool,
    /// Deferred set target devices request.
    pending_set_devices: Option<Vec<TargetDeviceTypeId>>,
    /// List of active target device types (e.g. "deck", "ds5", "xb360") that
    /// were active before system suspend.
    target_devices_suspended: Vec<TargetDeviceTypeId>,
    /// Map of DBusDevice DBus paths to their respective transmitter channel.
    /// E.g. {"/org/shadowblip/InputPlumber/devices/target/dbus0": <Sender>}
    target_dbus_devices: HashMap<String, TargetDeviceClient>,
}

impl CompositeDeviceTargets {
    /// Create a new instance of the state of target devices
    pub fn new(
        dbus: Connection,
        path: String,
        device: CompositeDeviceClient,
        manager: Sender<ManagerCommand>,
    ) -> Self {
        Self {
            _dbus: dbus,
            path,
            device,
            manager,
            target_devices: Default::default(),
            target_devices_by_capability: Default::default(),
            target_devices_queued: Default::default(),
            target_creation_in_progress: false,
            pending_set_devices: None,
            target_devices_suspended: Default::default(),
            target_dbus_devices: Default::default(),
        }
    }

    /// Return a list of DBus paths of attached target devices
    /// E.g. ["/org/shadowblip/InputPlumber/devices/target/gamepad0"]
    pub fn get_device_paths(&self) -> Vec<String> {
        self.target_devices.keys().cloned().collect()
    }

    /// Return a list of DBus paths of any attached target dbus devices.
    /// E.g. ["/org/shadowblip/InputPlumber/devices/target/dbus0"]
    pub fn get_dbus_device_paths(&self) -> Vec<String> {
        self.target_dbus_devices.keys().cloned().collect()
    }

    /// Returns the list of active target device types (e.g. "deck", "ds5", "xb360")
    /// that were active before system suspend.
    pub fn get_suspended_devices(&self) -> Vec<TargetDeviceTypeId> {
        self.target_devices_suspended.clone()
    }

    /// Sets the DBus target devices attached to a [CompositeDevice]
    pub fn set_dbus_devices(&mut self, devices: HashMap<String, TargetDeviceClient>) {
        // Notify the dbus device of the source device(s) capabilities
        for dbus_device in devices.values() {
            let device = self.device.clone();
            let target = dbus_device.clone();
            tokio::task::spawn(async move {
                let source_capabilities = device.get_capabilities().await.unwrap_or_default();
                let source_output_capabilities =
                    device.get_output_capabilities().await.unwrap_or_default();
                target
                    .set_composite_device(device)
                    .await
                    .unwrap_or_default();
                target
                    .notify_capabilities_changed(source_capabilities)
                    .await
                    .unwrap_or_default();
                target
                    .notify_output_capabilities_changed(source_output_capabilities)
                    .await
                    .unwrap_or_default();
            });
        }
        self.target_dbus_devices = devices;
    }

    /// Set the given target devices on the composite device. This will create
    /// new target devices, attach them to this device, and stop/remove any
    /// existing devices.
    pub async fn set_devices(
        &mut self,
        device_types: Vec<TargetDeviceTypeId>,
        persistent_id: &str,
        dpad_to_buttons: bool,
    ) -> Result<(), Box<dyn Error>> {
        let dbus_path = self.path.as_str();
        log::info!("[{dbus_path}] Setting target devices: {device_types:?}");

        // NOTE: If the device is suspended, we resume the device and use the new
        // targets, but we may want to prevent setting new targets alltogether.
        if !self.target_devices_suspended.is_empty() {
            log::warn!("[{dbus_path}] Device is suspended, but new target devices were set. Resuming device with new target devices.");
            self.target_devices_suspended.clear();
        }

        // Check to see if there are target device attachments pending. If so,
        // defer this request until that work is done.
        if self.target_creation_in_progress || !self.target_devices_queued.is_empty() {
            log::debug!(
                "[{dbus_path}] Target devices are being created or attached. Deferring set target devices.",
            );
            self.pending_set_devices = Some(device_types);
            return Ok(());
        }

        // Identify which target devices are new
        let mut device_types_to_start: Vec<TargetDeviceTypeId> = vec![];
        let device_types_map = self.target_kinds_running().await?;
        let device_types_running: Vec<TargetDeviceTypeId> =
            device_types_map.values().cloned().collect();
        for kind in device_types.iter() {
            if device_types_running.contains(kind) {
                log::debug!("[{dbus_path}] Target device {kind} already running, nothing to do.");
                continue;
            }

            device_types_to_start.push(*kind);
        }

        // Identify the targets that need to close
        let mut targets_to_stop: HashMap<String, TargetDeviceClient> = HashMap::new();
        for (path, target_type) in device_types_map {
            if device_types.contains(&target_type) {
                continue;
            }
            let Some(target) = self.target_devices.get(&path) else {
                continue;
            };
            log::debug!(
                "[{dbus_path}] Target device {path} not in new devices list. Adding to stop list."
            );
            targets_to_stop.insert(path, target.clone());
        }

        // Remove old targets from the routing maps; stop and create run in the background
        for path in targets_to_stop.keys() {
            self.target_devices.remove(path);
            for target_devices in self.target_devices_by_capability.values_mut() {
                target_devices.remove(path);
            }
        }

        self.target_creation_in_progress = true;

        let manager = self.manager.clone();
        let composite_path = self.path.clone();
        let device = self.device.clone();
        let persistent_id = persistent_id.to_string();
        tokio::task::spawn(async move {
            let dbus_path = composite_path.as_str();

            // Stop all old target devices that aren't going to persist
            for (path, target) in targets_to_stop {
                log::debug!("[{dbus_path}] Stopping old target device: {path}");
                if let Err(e) = target.stop().await {
                    log::error!("[{dbus_path}] Failed to stop old target device: {e}");
                }
            }

            // Create new target devices using the input manager. Spawn a task
            // for each create request so they can be performed simultaneously.
            let mut tasks: JoinSet<Result<String, Box<dyn Error + Send + Sync>>> = JoinSet::new();
            for kind in device_types_to_start {
                let dbus_path = dbus_path.to_owned();
                let manager = manager.clone();
                let composite_path = composite_path.clone();
                let persistent_id = Some(persistent_id.clone());

                // Spawn a task that requests creating a new target device.
                tasks.spawn(async move {
                // Ask the input manager to create a target device
                log::debug!("[{dbus_path}] Requesting to create device: {kind}");
                let (sender, mut receiver) = mpsc::channel(1);
                let create_cmd = ManagerCommand::CreateTargetDevice {
                    kind,
                    persistent_id,
                    dpad_to_buttons,
                    sender,
                };
                manager.send(create_cmd).await?;
                let Some(response) = receiver.recv().await else {
                    log::warn!("[{dbus_path}] Channel closed waiting for response from input manager");
                    return Err("Channel closed waiting for response from input manager".into());
                };
                let target_path = response?;

                // Ask the input manager to attach the target device to this composite
                // device. Note that this *must* be run in an async task to prevent
                // deadlocking.
                log::debug!("[{dbus_path}] Requesting to attach target device {target_path} to {composite_path}");
                let target_path_clone = target_path.clone();
                let composite_path_clone = composite_path.clone();
                let dbus_path = dbus_path.to_string();
                tokio::task::spawn(async move {
                    let (sender, mut receiver) = mpsc::channel(1);
                    let result = manager
                        .send(ManagerCommand::AttachTargetDevice {
                            target_path: target_path_clone,
                            composite_path: composite_path_clone,
                            sender,
                        })
                        .await;
                    if let Err(e) = result {
                        log::warn!("[{dbus_path}] Failed to send attach request to input manager: {e}");
                        return;
                    }
                    let Some(response) = receiver.recv().await else {
                        log::warn!(
                            "[{dbus_path}] Channel closed waiting for response from input manager"
                        );
                        return;
                    };
                    if let Err(e) = response {
                        log::error!("[{dbus_path}] Failed to attach target device: {e:?}");
                    }
                });

                Ok(target_path)
            });
            }

            let mut created_paths = vec![];
            for result in tasks.join_all().await {
                let target_path = match result {
                    Ok(path) => path,
                    Err(e) => {
                        log::error!("[{dbus_path}] Failed to create target device: {e}");
                        continue;
                    }
                };

                created_paths.push(target_path);
            }

            // Notify the composite device to clear the creation flag and
            // enqueue the created target devices
            if let Err(e) = device.target_devices_created(created_paths).await {
                log::error!("[{dbus_path}] Failed to notify target device creation: {e:?}");
            }
        });

        Ok(())
    }

    /// Called when the spawned target device creation task finishes. Clears
    /// the creation flag and enqueues the created target devices to wait for
    /// their attachment message.
    pub fn finish_target_creation(&mut self, paths: Vec<String>) {
        self.target_creation_in_progress = false;
        // avoid queuing devices that are already attached.
        let paths = paths
            .into_iter()
            .filter(|path| !self.target_devices.contains_key(path));
        self.target_devices_queued.extend(paths);
    }

    /// Take the deferred set target devices request, if any and if no target
    /// devices are being created or waiting for attachment.
    pub fn take_pending_set_devices(&mut self) -> Option<Vec<TargetDeviceTypeId>> {
        if self.target_creation_in_progress || !self.target_devices_queued.is_empty() {
            return None;
        }
        self.pending_set_devices.take()
    }

    /// Return a list of currently running target devices
    async fn target_kinds_running(
        &self,
    ) -> Result<HashMap<String, TargetDeviceTypeId>, Box<dyn Error>> {
        // Use a JoinSet to query all targets simultaneously
        let mut tasks = JoinSet::new();
        for (path, target) in self.target_devices.iter() {
            let path = path.clone();
            let target = target.clone();
            tasks.spawn(async move { (path, target.get_type().await) });
        }

        // Collect the results
        let mut kinds_running = HashMap::with_capacity(self.target_devices.len());
        let results = tasks.join_all().await;
        for (path, kind) in results {
            kinds_running.insert(path, kind?);
        }

        Ok(kinds_running)
    }

    /// Write the given event to all target devices that are capable of emitting
    /// this event.
    pub async fn write_event(&self, event: NativeEvent) {
        // Find all target devices capable of handling this event
        let cap = event.as_capability();
        let Some(target_paths) = self.target_devices_by_capability.get(&cap) else {
            log::trace!(
                "[{}] No target devices capable of handling this event: {cap}",
                self.path
            );
            return;
        };

        // Filter for capable target devices
        let target_devices: Vec<(&str, &TargetDeviceClient)> = target_paths
            .iter()
            .filter_map(|path| {
                let device = self.target_devices.get(path);
                device.map(|client| (path.as_str(), client))
            })
            .collect();

        // Only write the event to devices that are capable of handling it
        log::trace!("[{}] Emit passed event: {event:?}", self.path);
        for (name, target) in target_devices {
            let mut event = event.clone();
            if let Some(context) = event.get_context_mut() {
                context
                    .metrics_mut()
                    .get_mut("composite_device")
                    .unwrap()
                    .finish();
                context
                    .metrics_mut()
                    .create_child_span("root", "target_send")
                    .start();
            }
            if let Err(e) = target.write_event(event).await {
                log::error!("Failed to write event to: {name}: {e:?}");
            }
        }
    }

    /// Write the given input event to all target dbus devices
    pub async fn write_dbus_event(&self, event: NativeEvent) {
        log::trace!("[{}] Emit dbus event: {event:?}", self.path);
        for target in self.target_dbus_devices.values() {
            if let Err(e) = target.write_event(event.clone()).await {
                log::error!("[{}] Failed to write dbus event: {e}", self.path);
            }
        }
    }

    /// Clear the state of all target devices to release any buttons that might
    /// be held, or joysticks that are in a certain direction, etc.
    pub async fn clear_state(&self) {
        for (path, target) in &self.target_devices {
            log::debug!("[{}] Clearing target device state: {path}", self.path);
            if let Err(e) = target.clear_state().await {
                log::error!(
                    "[{}] Failed to clear target device state {path}: {e}",
                    self.path
                );
            }
        }
    }

    /// Clear the state of all DBus target devices in order to release the
    /// buttons, stick directions, and triggers it still holds.
    pub async fn clear_dbus_state(&self) {
        for (path, target) in &self.target_dbus_devices {
            log::debug!("[{}] Clearing dbus device state: {path}", self.path);
            if let Err(e) = target.clear_state().await {
                log::error!(
                    "[{}] Failed to clear dbus device state {path}: {e}",
                    self.path
                );
            }
        }
    }

    /// Clear the state of all target devices that are gamepads in order to
    /// release any buttons, re-center any joysticks, etc.
    pub async fn clear_gamepad_state(&self) {
        for (path, target) in &self.target_devices {
            if !path.contains("gamepad") {
                continue;
            }
            log::debug!("[{}] Clearing target device state: {path}", self.path);
            if let Err(e) = target.clear_state().await {
                log::error!(
                    "[{}] Failed to clear target device state {path}: {e}",
                    self.path
                );
            }
        }
    }

    /// Spawn task(s) to clear the state of all target devices to release any
    /// buttons that might be held, re-center any joysticks, etc.
    pub fn schedule_clear_state(&self) {
        for (path, target) in self.target_devices.clone() {
            let dbus_path = self.path.clone();
            tokio::task::spawn(async move {
                log::debug!("[{dbus_path}] Clearing target device state: {path}");
                if let Err(e) = target.clear_state().await {
                    log::error!("[{dbus_path}] Failed to clear target device state {path}: {e}");
                }
            });
        }
    }

    /// Stop all target devices
    pub async fn stop(&self) {
        let dbus_path = self.path.as_str();
        for (path, target) in &self.target_devices {
            log::debug!("[{dbus_path}] Stopping target device: {path}");
            if let Err(e) = target.stop().await {
                log::error!("[{dbus_path}] Failed to stop target device {path}: {e}");
            }
        }
        for (path, target) in &self.target_dbus_devices {
            log::debug!("[{dbus_path}] Stopping target dbus device: {path}");
            if let Err(e) = target.stop().await {
                log::error!("[{dbus_path}] Failed to stop dbus device {path}: {e}");
            }
        }
    }

    /// Get the capabilities of all target devices and send the result to the
    /// given channel.
    pub fn send_capabilities(&self, sender: Sender<HashSet<Capability>>) {
        // Use a JoinSet to query all targets simultaneously
        let mut tasks = JoinSet::new();
        for target in self.target_devices.values() {
            let target = target.clone();
            tasks.spawn(async move { target.get_capabilities().await });
        }
        for target in self.target_dbus_devices.values() {
            let target = target.clone();
            tasks.spawn(async move { target.get_capabilities().await });
        }

        // Collect the results in a task and send them to the given channel
        tokio::task::spawn(async move {
            let mut target_caps = HashSet::new();
            let results = tasks.join_all().await;
            for result in results {
                let caps = match result {
                    Ok(caps) => caps,
                    Err(e) => {
                        log::warn!("Failed to get target capabilities: {e}");
                        continue;
                    }
                };
                for cap in caps {
                    target_caps.insert(cap);
                }
            }

            if let Err(e) = sender.send(target_caps).await {
                log::error!("Failed to send target capabilities: {e}");
            }
        });
    }

    /// Update the target capabilities of the given target device
    pub fn update_capabilities(&mut self, dbus_path: String, capabilities: HashSet<Capability>) {
        // Track the target device by capabilities it has
        for cap in capabilities.into_iter() {
            self.target_devices_by_capability
                .entry(cap)
                .and_modify(|devices| {
                    devices.insert(dbus_path.clone());
                })
                .or_insert_with(|| {
                    let mut devices = HashSet::new();
                    devices.insert(dbus_path.clone());
                    devices
                });
        }
    }

    /// Attach the given target devices to the composite device
    pub async fn attach_devices(
        &mut self,
        targets: HashMap<String, TargetDeviceClient>,
    ) -> Result<(), Box<dyn Error>> {
        let dbus_path = self.path.clone();

        // Keep track of all target devices
        for (path, target) in targets.into_iter() {
            // Query the target device for its capabilities
            let caps = match target.get_capabilities().await {
                Ok(caps) => caps,
                Err(e) => {
                    return Err(format!("Failed to get target capabilities: {e:?}").into());
                }
            };

            log::debug!("[{dbus_path}] Attaching target device: {path}");
            if let Err(e) = target.set_composite_device(self.device.clone()).await {
                return Err(
                    format!("Failed to set composite device for target device: {:?}", e).into(),
                );
            }
            log::debug!("[{dbus_path}] Attached device {path}");

            // Notify the target device of the supported source capabilities
            let device = self.device.clone();
            let target_clone = target.clone();
            tokio::task::spawn(async move {
                let source_capabilities = device.get_capabilities().await.unwrap_or_default();
                let source_output_capabilities =
                    device.get_output_capabilities().await.unwrap_or_default();
                target_clone
                    .notify_capabilities_changed(source_capabilities)
                    .await
                    .unwrap_or_default();
                target_clone
                    .notify_output_capabilities_changed(source_output_capabilities)
                    .await
                    .unwrap_or_default();
            });

            // Track the target device by capabilities it has
            for cap in caps {
                self.target_devices_by_capability
                    .entry(cap)
                    .and_modify(|devices| {
                        devices.insert(path.clone());
                    })
                    .or_insert_with(|| {
                        let mut devices = HashSet::new();
                        devices.insert(path.clone());
                        devices
                    });
            }

            // Add the target device
            self.target_devices_queued.remove(&path);
            self.target_devices.insert(path.clone(), target);
        }

        // TODO: check this
        //self.signal_targets_changed().await;

        Ok(())
    }

    /// Called when notified by the input manager that system suspend is about
    /// to happen.
    pub async fn handle_suspend(&mut self) {
        let dbus_path = self.path.as_str();
        log::info!("[{dbus_path}] Suspending target devices");

        if !self.target_devices_suspended.is_empty() {
            log::warn!(
                "[{dbus_path}] Tried suspending device, but device is already suspended. Skipping."
            );
            return;
        }

        // Record what target devices are currently used so they can be restored
        // when the system is resumed.
        for (path, target) in self.target_devices.clone().into_iter() {
            let target_type = match target.get_type().await {
                Ok(kind) => kind,
                Err(err) => {
                    log::error!("[{dbus_path}] Failed to get target device type: {err:?}");
                    continue;
                }
            };

            self.target_devices_suspended.push(target_type);
            self.target_devices.remove(&path);
            for target_devices in self.target_devices_by_capability.values_mut() {
                target_devices.remove(&path);
            }
            if let Err(e) = target.stop().await {
                log::error!("[{dbus_path}] Failed to stop old target device: {e:?}");
            }

            // Wait a few beats to ensure that the target device is really gone
            tokio::time::sleep(Duration::from_millis(200)).await;
        }

        log::info!(
            "[{dbus_path}] Target devices before suspend: {:?}",
            self.target_devices_suspended
        );
    }

    /// Called when notified by the input manager that system resume is about
    /// to happen.
    pub async fn handle_resume(&mut self, persistent_id: &str, dpad_to_buttons: bool) {
        let dbus_path = self.path.as_str();
        log::info!(
            "[{dbus_path}] Restoring target devices: {:?}",
            self.target_devices_suspended
        );

        // Set the target devices back to the ones used before suspend
        let target_devices = self.target_devices_suspended.clone();
        self.target_devices_suspended.clear();
        if let Err(err) = self
            .set_devices(target_devices, persistent_id, dpad_to_buttons)
            .await
        {
            log::error!("Failed to set restore target devices: {err:?}");
        }
    }

    /// Emit a DBus signal when target devices change
    async fn _signal_targets_changed(&self) {
        let dbus_path = self.path.clone();
        let conn = self._dbus.clone();

        tokio::task::spawn(async move {
            // Get the object instance at the given path so we can send DBus signal
            // updates
            let iface_ref = match conn
                .object_server()
                .interface::<_, CompositeDeviceInterface>(dbus_path.clone())
                .await
            {
                Ok(iface) => iface,
                Err(e) => {
                    log::error!(
                        "[{dbus_path}] Failed to get DBus interface for composite device to signal: {e}"
                    );
                    return;
                }
            };
            // Emit the target devices changed signal
            let iface = iface_ref.get().await;
            if let Err(e) = iface
                .target_devices_changed(iface_ref.signal_emitter())
                .await
            {
                log::error!("[{dbus_path}] Failed to send target devices changed signal: {e}");
            }
        });
    }
}
