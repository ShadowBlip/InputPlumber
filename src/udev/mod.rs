//! Based on the pattern developed by the hhd project:
//! https://github.com/hhd-dev/hhd/blob/master/src/hhd/controller/lib/hide.py

#[cfg(test)]
pub mod device_test;

pub mod device;

use std::{
    collections::{HashMap, HashSet},
    error::Error,
    ffi::CString,
    fs, io,
    os::unix::fs::{chown, FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use tokio::process::Command;
use udev::Enumerator;

use self::device::Device;

const RULE_HIDE_DEVICE_EARLY_PRIORITY: &str = "50";
const RULE_HIDE_DEVICE_LATE_PRIORITY: &str = "96";
const RULES_PREFIX: &str = "/run/udev/rules.d";

/// Node attributes saved before a device is hidden so they can be restored on unhide.
#[derive(Debug, Clone, Copy)]
struct NodeAttributes {
    mode: u32,
    uid: u32,
    gid: u32,
}

static SAVED_PERMISSIONS: LazyLock<Mutex<HashMap<String, NodeAttributes>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Where InputPlumber keeps what it needs to undo a hide after the process is gone.
const HIDDEN_DIR: &str = "/dev/inputplumber/by-hidden";

/// Where a node is moved to when hiding it by permissions is not enough.
const SOURCES_DIR: &str = "/dev/inputplumber/sources";

/// Where a node lives once it is no longer hidden.
fn restored_node_path(name: &str) -> String {
    if name.starts_with("event") || name.starts_with("js") {
        format!("/dev/input/{name}")
    } else {
        format!("/dev/{name}")
    }
}

/// Path of the attrs record for a hidden node.
fn hidden_record_path(name: &str) -> String {
    format!("{HIDDEN_DIR}/{name}.attrs")
}

/// Record a hidden node and the attributes needed to restore it.
fn record_hidden_node(name: &str, path: &str, attrs: NodeAttributes) {
    if let Err(e) = fs::create_dir_all(HIDDEN_DIR) {
        log::warn!("Failed to create {HIDDEN_DIR}: {e}");
        return;
    }
    let record = format!("{path} {:o} {} {}\n", attrs.mode, attrs.uid, attrs.gid);
    if let Err(e) = fs::write(hidden_record_path(name), record) {
        log::warn!("Failed to save attributes of hidden node {path}: {e}");
    }
}

/// Read the attributes an earlier run saved for a hidden node.
fn read_hidden_record(name: &str) -> Option<(String, NodeAttributes)> {
    let record = fs::read_to_string(hidden_record_path(name)).ok()?;
    let mut fields = record.split_whitespace();
    let path = fields.next()?.to_string();
    let mode = u32::from_str_radix(fields.next()?, 8).ok()?;
    let uid = fields.next()?.parse().ok()?;
    let gid = fields.next()?.parse().ok()?;
    Some((path, NodeAttributes { mode, uid, gid }))
}

/// Drop the record of a hidden node.
fn forget_hidden_node(name: &str) {
    let _ = fs::remove_file(hidden_record_path(name));
    let _ = fs::remove_file(format!("{HIDDEN_DIR}/{name}"));
}

/// Whether the device behind the node named `name` (e.g. "hidraw5") is gone. The kernel
/// takes it out of sysfs, and devtmpfs removes the node it made, before udev reports the
/// removal.
fn device_gone(name: &str) -> bool {
    let class = if name.starts_with("hidraw") {
        "hidraw"
    } else if name.starts_with("event") || name.starts_with("js") {
        "input"
    } else {
        return false;
    };
    !Path::new(&format!("/sys/class/{class}/{name}")).exists()
}

/// Remove the nodes left of the device named `name`, which is gone. devtmpfs only removes
/// the nodes it made, so the node made in hiding the device, or moved aside, outlives it,
/// and the next device given its name would get it, still hidden.
fn remove_orphaned_nodes(name: &str, path: &str) {
    for node in [path.to_string(), format!("{SOURCES_DIR}/{name}")] {
        let is_node = fs::symlink_metadata(&node).is_ok_and(|m| m.file_type().is_char_device());
        if !is_node {
            continue;
        }
        log::debug!("Removing device node '{node}', its device is gone");
        if let Err(e) = fs::remove_file(&node) {
            log::warn!("Failed to remove device node {node}: {e}");
        }
    }
}

/// Drop what hiding the device named `name` (e.g. "hidraw5") left once it is gone: its
/// rules, its node and its record, so that the next device given its name starts clean.
/// Nothing is done while a device of that name is there.
pub fn forget_removed_device(name: &str) {
    if !device_gone(name) {
        return;
    }
    remove_hide_rules(name);
    restore_hidden_node(name, None);
}

/// Give a hidden node back its path and its attributes. `extra_key` is a path the caller
/// knew the device by, which may differ from the node path. A node whose device is gone
/// is removed instead.
fn restore_hidden_node(name: &str, extra_key: Option<&str>) {
    let record = read_hidden_record(name);
    let dst_path = record
        .as_ref()
        .map(|(path, _)| path.clone())
        .unwrap_or_else(|| restored_node_path(name));

    if device_gone(name) {
        remove_orphaned_nodes(name, &dst_path);
        if let Ok(mut saved) = SAVED_PERMISSIONS.lock() {
            saved.remove(&dst_path);
            if let Some(key) = extra_key {
                saved.remove(key);
            }
        }
        forget_hidden_node(name);
        return;
    }

    // Move the device back before touching attributes, as they apply to the restored node.
    let src_path = format!("{SOURCES_DIR}/{name}");
    if Path::new(&src_path).exists() {
        log::debug!("Restoring device node path '{src_path}' to '{dst_path}'");
        if let Err(e) = fs::rename(&src_path, &dst_path) {
            log::warn!("Failed to move device node from {src_path} to {dst_path}: {e}");
        }
    }

    // Prefer what this run saved, then the record an earlier run left behind.
    let attrs = SAVED_PERMISSIONS
        .lock()
        .ok()
        .and_then(|mut saved| {
            saved
                .remove(&dst_path)
                .or_else(|| extra_key.and_then(|key| saved.remove(key)))
        })
        .or_else(|| record.map(|(_, attrs)| attrs));
    if let Some(attrs) = attrs {
        restore_node_attributes(Path::new(&dst_path), attrs);
    }

    forget_hidden_node(name);
}

/// Restore the saved mode and ownership of a device node if it exists.
fn restore_node_attributes(path: &Path, attrs: NodeAttributes) {
    if let Ok(metadata) = fs::metadata(path) {
        let mut permissions = metadata.permissions();
        permissions.set_mode(attrs.mode);
        let _ = fs::set_permissions(path, permissions);
    }
    let _ = chown(path, Some(attrs.uid), Some(attrs.gid));
}

/// HideFlags can be used to change the behavior of how devices are hidden.
#[derive(Debug, PartialEq, Eq)]
pub enum HideFlag {
    ChangePermissions,
    MoveSourceDevice,
}

/// Hide the given input device from regular users.
pub async fn hide_device(path: &str, flags: &[HideFlag]) -> Result<(), Box<dyn Error>> {
    // Get the device to hide
    let device = get_device(path.to_string()).await?;
    let name = device.name.clone();
    let Some(parent) = device.get_parent() else {
        return Err("Unable to determine parent for device".into());
    };
    let subsystem = device.subsystem.clone();
    let Some(match_rule) = device.get_match_rule() else {
        return Err("Unable to create match rule for device".into());
    };

    let dst_path = if name.starts_with("event") || name.starts_with("js") {
        format!("/dev/input/{name}")
    } else {
        format!("/dev/{name}")
    };

    // Only the first hide of a node has attributes worth restoring. A node we already
    // hid reads back as mode 0.
    let hidden_by_us = SAVED_PERMISSIONS
        .lock()
        .map(|saved| saved.contains_key(&dst_path))
        .unwrap_or(false);
    let attrs = fs::metadata(&dst_path)
        .or_else(|_| fs::metadata(path))
        .map(|metadata| NodeAttributes {
            mode: metadata.permissions().mode() & 0o7777,
            uid: metadata.uid(),
            gid: metadata.gid(),
        })
        .ok();
    let hidden = hidden_by_us || attrs.map(|attrs| attrs.mode == 0).unwrap_or(false);

    if let Some(attrs) = attrs.filter(|_| !hidden) {
        if let Ok(mut saved) = SAVED_PERMISSIONS.lock() {
            saved.insert(dst_path.clone(), attrs);
            if path != dst_path {
                saved.insert(path.to_string(), attrs);
            }
        }
    }

    // Create the udev rule content to update permissions on the source node.
    let mut chmod_early_rule = String::new();
    let mut chmod_late_rule = String::new();
    if flags.contains(&HideFlag::ChangePermissions) {
        // Find the chmod command to use for hiding
        let Some(chmod_cmd) = find_executable("chmod") else {
            return Err("Unable to determine chmod command location".into());
        };
        let chmod_cmd = chmod_cmd.to_string_lossy().to_string();
        // Find the setfacl command to clear any facls as we are overwriting using chmod
        let Some(setfacl_cmd) = find_executable("setfacl") else {
            return Err("Unable to determine setfacl command location".into());
        };
        let setfacl_cmd = setfacl_cmd.to_string_lossy().to_string();

        // Build the rule content
        chmod_early_rule = format!(
            r#"KERNEL=="js[0-9]*|event[0-9]*", SUBSYSTEM=="{subsystem}", MODE:="0000", GROUP:="root", RUN+="{chmod_cmd} 000 /dev/input/%k", RUN+="{setfacl_cmd} -b /dev/input/%k", SYMLINK+="inputplumber/by-hidden/%k"
KERNEL=="hidraw[0-9]*", SUBSYSTEM=="{subsystem}", MODE:="0000", GROUP:="root", RUN+="{chmod_cmd} 000 /dev/%k", RUN+="{setfacl_cmd} -b /dev/%k", SYMLINK+="inputplumber/by-hidden/%k"
"#
        );
        chmod_late_rule = format!(
            r#"KERNEL=="js[0-9]*|event[0-9]*", SUBSYSTEM=="{subsystem}", MODE="000", GROUP="root", TAG-="uaccess", RUN+="{chmod_cmd} 000 /dev/input/%k", RUN+="{setfacl_cmd} -b /dev/input/%k"
KERNEL=="hidraw[0-9]*", SUBSYSTEM=="{subsystem}", MODE="000", GROUP="root", TAG-="uaccess", RUN+="{chmod_cmd} 000 /dev/%k", RUN+="{setfacl_cmd} -b /dev/%k"
"#
        );
    }

    // Create the udev rule content to move the device node
    let mut mv_early_rule = String::new();
    let mut mv_late_rule = String::new();
    if flags.contains(&HideFlag::MoveSourceDevice) {
        // Create the directory to move devnodes to
        tokio::fs::create_dir_all(SOURCES_DIR).await?;

        // Find the mv command to use for hiding
        let Some(mv_cmd) = find_executable("mv") else {
            return Err("Unable to determine mv command location".into());
        };
        let mv_cmd = mv_cmd.to_string_lossy().to_string();

        // Build the rule content
        mv_early_rule = format!(
            r#"KERNEL=="js[0-9]*|event[0-9]*", SUBSYSTEM=="{subsystem}", RUN+="{mv_cmd} /dev/input/%k /dev/inputplumber/sources/%k"
KERNEL=="hidraw[0-9]*", SUBSYSTEM=="{subsystem}", RUN+="{mv_cmd} /dev/%k /dev/inputplumber/sources/%k"
"#
        );
        mv_late_rule = mv_early_rule.clone();
    }

    // Create an early udev rule to hide the device. On a match this jumps
    // straight to the late rule below, skipping the uaccess/seat rules in
    // between so they never get a chance to tag the device.
    let rule = format!(
        r#"# Hides devices stemming from {name}
# Managed by InputPlumber, this file will be autoremoved during configuration changes.
{match_rule}, GOTO="inputplumber_valid"
GOTO="inputplumber_end"
LABEL="inputplumber_valid"
{chmod_early_rule}
{mv_early_rule}
LABEL="inputplumber_end"
"#
    );
    fs::create_dir_all(RULES_PREFIX)?;
    let rule_path = format!(
        "{RULES_PREFIX}/{RULE_HIDE_DEVICE_EARLY_PRIORITY}-inputplumber-hide-{name}-early.rules"
    );
    fs::write(rule_path, rule)?;

    // Create a late udev rule to hide the device. This is needed for devices that
    // are available at boot time because the early rule will not be applied.
    // Its label doubles as the early rule's jump target above.
    let rule = format!(
        r#"# Hides devices stemming from {name}
# Managed by InputPlumber, this file will be autoremoved during configuration changes.
{match_rule}, GOTO="inputplumber_valid"
GOTO="inputplumber_end"
LABEL="inputplumber_valid"
{chmod_late_rule}
{mv_late_rule}
LABEL="inputplumber_end"
"#
    );
    let rule_path = format!(
        "{RULES_PREFIX}/{RULE_HIDE_DEVICE_LATE_PRIORITY}-inputplumber-hide-{name}-late.rules"
    );
    fs::write(rule_path, rule)?;

    // Reload only updates the rules udev has on disk. Retriggering makes udev process
    // the devices that exist now so the new rule takes effect on their nodes.
    reload_children(parent).await?;

    // Write the record before replacing the node, so a crash cannot leave it hidden with
    // no way back.
    if !hidden {
        if let Some(attrs) = attrs {
            record_hidden_node(&name, &dst_path, attrs);
        }
    }

    // Replace the node so watchers close it and cannot open it again.
    if flags.contains(&HideFlag::ChangePermissions) && !flags.contains(&HideFlag::MoveSourceDevice)
    {
        // Strip any prefix before parsing.
        let node = device
            .node
            .trim_start_matches(|c: char| !c.is_ascii_digit());
        let Some((major, minor)) = node.split_once(':').and_then(|(major, minor)| {
            let major = major.parse::<u32>().ok()?;
            let minor = minor.parse::<u32>().ok()?;
            Some((major, minor))
        }) else {
            log::warn!(
                "Unable to parse device node number '{}', skipping node recreation",
                device.node
            );
            return Ok(());
        };
        if let Err(e) = recreate_hidden_node(&dst_path, major, minor) {
            log::warn!("Failed to recreate hidden node {dst_path}: {e}");
        }
    }

    Ok(())
}

/// Unlink the device node and recreate it as a character device with mode 000.
fn recreate_hidden_node(path: &str, major: u32, minor: u32) -> Result<(), Box<dyn Error>> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }

    let cpath = CString::new(path)?;
    let dev = libc::makedev(major, minor);
    let ret = unsafe { libc::mknod(cpath.as_ptr(), libc::S_IFCHR, dev) };
    if ret == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::ENODEV) => {
            log::warn!("Device behind {path} is gone, skipping node recreation");
            Ok(())
        }
        Some(libc::EEXIST) => {
            log::warn!("Node {path} already exists after removal, skipping recreation");
            Ok(())
        }
        _ => Err(e.into()),
    }
}

/// Remove the hide rules created for the device with the given name (e.g. "hidraw5").
pub fn remove_hide_rules(name: &str) {
    let rule_path = format!(
        "{RULES_PREFIX}/{RULE_HIDE_DEVICE_EARLY_PRIORITY}-inputplumber-hide-{name}-early.rules"
    );
    log::debug!("Removing hide rule: {rule_path}");
    let _ = fs::remove_file(&rule_path);
    let rule_path = format!(
        "{RULES_PREFIX}/{RULE_HIDE_DEVICE_LATE_PRIORITY}-inputplumber-hide-{name}-late.rules"
    );
    log::debug!("Removing hide rule: {rule_path}");
    let _ = fs::remove_file(&rule_path);
}

/// Unhide the given device
pub async fn unhide_device(path: String) -> Result<(), Box<dyn Error>> {
    // A device with no node left cannot be restored. Its rules and record have to go too,
    // or the next device using this name inherits them.
    let device = match get_device(path.clone()).await {
        Ok(device) => Some(device),
        Err(e) => {
            if Path::new(&path).exists() {
                return Err(e);
            }
            let name = path.rsplit('/').next().unwrap_or_default().to_string();
            log::debug!("Dropping rules and record of {path}, device is gone: {e}");
            remove_hide_rules(&name);
            forget_hidden_node(&name);
            None
        }
    };
    let Some(device) = device else {
        reload_rules().await?;
        return Ok(());
    };
    let name = device.name.as_str();
    let Some(parent) = device.get_parent() else {
        return Err("Unable to determine parent for device".into());
    };

    // Remove all created udev rules
    remove_hide_rules(name);

    restore_hidden_node(name, Some(&path));

    // Retrigger the parent so udev evaluates the rules again now that they are gone.
    reload_children(parent).await?;

    Ok(())
}

/// Unhide all devices hidden by InputPlumber
pub async fn unhide_all() -> Result<(), Box<dyn Error>> {
    // Remove all created udev rules
    if let Ok(entries) = fs::read_dir(RULES_PREFIX) {
        for entry in entries.flatten() {
            let filename = entry.file_name().to_string_lossy().to_string();
            if !filename.contains("-inputplumber-hide-") {
                continue;
            }
            let path = entry.path();
            log::debug!("Removing hide rule: {:?}", path);
            let _ = fs::remove_file(path);
        }
    }

    // Restore every node on record, whether it was hidden by permissions or moved aside.
    let mut names: HashSet<String> = HashSet::new();
    for dir in [HIDDEN_DIR, SOURCES_DIR] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name().to_string_lossy().to_string();
            names.insert(
                file_name
                    .strip_suffix(".attrs")
                    .unwrap_or(file_name.as_str())
                    .to_string(),
            );
        }
    }

    for name in names {
        restore_hidden_node(&name, None);
    }

    for dir in [HIDDEN_DIR, SOURCES_DIR] {
        let _ = fs::remove_dir(dir);
    }

    if let Ok(mut saved) = SAVED_PERMISSIONS.lock() {
        saved.clear();
    }

    let _ = fs::remove_dir("/dev/inputplumber");

    // Retrigger every managed subsystem so udev evaluates the rules again.
    reload_all().await?;

    Ok(())
}

/// Trigger udev to evaluate rules on the children of the given parent device path.
async fn reload_children(parent: String) -> Result<(), Box<dyn Error>> {
    reload_rules().await?;

    for action in ["remove", "add"] {
        log::debug!("Retriggering udev rules: udevadm trigger --action {action} -b {parent}");
        let _ = Command::new("udevadm")
            .args(["trigger", "--action", action, "-b", parent.as_str()])
            .output()
            .await?;
    }

    Ok(())
}

/// Trigger udev to evaluate rules on the children of the given parent device path
async fn reload_all() -> Result<(), Box<dyn Error>> {
    reload_rules().await?;

    for action in ["remove", "add"] {
        for subsystem in ["input", "hidraw"] {
            log::debug!(
                "Retriggering udev rules: udevadm trigger --action {action} -s {subsystem}"
            );
            let _ = Command::new("udevadm")
                .args(["trigger", "--action", action, "-s", subsystem])
                .output()
                .await?;
        }
    }

    Ok(())
}

/// Reload the udev ruleset so new and removed rules take effect.
async fn reload_rules() -> Result<(), Box<dyn Error>> {
    log::debug!("Reloading udev rules: udevadm control --reload-rules");
    let _ = Command::new("udevadm")
        .args(["control", "--reload-rules"])
        .output()
        .await?;

    Ok(())
}

/// Returns device information for the given device path using udevadm.
pub async fn get_device(path: String) -> Result<Device, Box<dyn Error>> {
    let mut device = Device::default();
    let output = Command::new("udevadm")
        .args(["info", path.as_str()])
        .output()
        .await?;
    let output = String::from_utf8(output.stdout)?;

    for line in output.split('\n') {
        if line.starts_with("P: ") {
            let line = line.replace("P: ", "");
            device.path = line;
            continue;
        }
        if line.starts_with("M: ") {
            let line = line.replace("M: ", "");
            device.name = line;
            continue;
        }
        if line.starts_with("R: ") {
            let line = line.replace("R: ", "");
            let number = line.parse().unwrap_or_default();
            device.number = number;
            continue;
        }
        if line.starts_with("U: ") {
            let line = line.replace("U: ", "");
            device.subsystem = line;
            continue;
        }
        if line.starts_with("T: ") {
            let line = line.replace("T: ", "");
            device.device_type = line;
            continue;
        }
        if line.starts_with("D: ") {
            let line = line.replace("D: ", "");
            device.node = line;
            continue;
        }
        if line.starts_with("I: ") {
            let line = line.replace("I: ", "");
            device.network_index = line;
            continue;
        }
        if line.starts_with("N: ") {
            let line = line.replace("N: ", "");
            device.node_name = line;
            continue;
        }
        if line.starts_with("L: ") {
            let line = line.replace("L: ", "");
            let priority = line.parse().unwrap_or_default();
            device.symlink_priority = priority;
            continue;
        }
        if line.starts_with("S: ") {
            let line = line.replace("S: ", "");
            device.symlink.push(line);
            continue;
        }
        if line.starts_with("Q: ") {
            let line = line.replace("Q: ", "");
            let seq = line.parse().unwrap_or_default();
            device.sequence_num = seq;
            continue;
        }
        if line.starts_with("V: ") {
            let line = line.replace("V: ", "");
            device.driver = line;
            continue;
        }
        if line.starts_with("E: ") {
            let line = line.replace("E: ", "");
            let mut parts = line.splitn(2, '=');
            if parts.clone().count() != 2 {
                continue;
            }
            let key = parts.next().unwrap();
            let value = parts.last().unwrap();
            device.properties.insert(key.to_string(), value.to_string());
            continue;
        }
    }

    Ok(device)
}

/// Returns a list of devices in the given subsystem that have a devnode property.
pub fn discover_devices(subsystem: &str) -> Result<Vec<udev::Device>, Box<dyn Error>> {
    let mut enumerator = Enumerator::new()?;
    enumerator.match_subsystem(subsystem)?;

    log::debug!("Started udev {subsystem} enumerator.");

    let mut node_devices = Vec::new();
    let devices = enumerator.scan_devices()?;
    for device in devices {
        log::trace!(
            "Udev {subsystem} enumerator found device: {:?}",
            device.sysname()
        );

        if device.devnode().is_none() {
            log::debug!("No devnode found for device: {:?}", device);
        };

        node_devices.push(device);
    }

    Ok(node_devices)
}

/// Look in the PATH directories for the given executable
pub fn find_executable(executable: &str) -> Option<PathBuf> {
    let path = std::env::var("PATH").ok()?;
    let search_paths: Vec<PathBuf> = path.split(":").map(PathBuf::from).collect();

    for search_path in search_paths {
        let exec_path = search_path.join(executable);
        if exec_path.exists() {
            return Some(exec_path);
        }
    }

    None
}
