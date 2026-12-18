use std::{
    collections::HashMap,
    error::Error,
    ffi::OsStr,
    fs::{self, read_link},
    path::{Path, PathBuf},
};

pub trait AttributeGetter {
    /// Looks for the given attribute at the given path using sysfs.
    fn get_attribute_from_sysfs(&self, path: &str, attribute: &str) -> Option<String>;
    /// Gets an attribute from the first device in the device tree to match the attribute.
    fn get_attribute_from_tree(&self, attribute: &str) -> String;
    /// Return the bustype attribute from the device
    fn id_bustype(&self) -> u16;
    /// Returns the product ID of the device
    fn id_product(&self) -> u16;
    /// Returns the vendor ID of the device
    fn id_vendor(&self) -> u16;
    /// Returns the hardware version of the device
    fn id_version(&self) -> u16;
    fn interface_number(&self) -> i32;
    fn manufacturer(&self) -> String;
    fn name(&self) -> String;
    fn phys(&self) -> String;
    fn product(&self) -> String;
    fn serial_number(&self) -> String;
    fn uniq(&self) -> String;
    fn get_attributes(&self) -> HashMap<String, String>;
    /// Returns the value of the given property from the device
    #[allow(dead_code)]
    fn get_property(&self, property: &str) -> Option<String>;
    /// Gets a property from the first device in the device tree to match the property.
    fn get_property_from_tree(&self, property: &str) -> Option<String>;
    /// Returns device properties for the device. E.g. {"ID_INPUT": "1", ...}
    fn get_properties(&self) -> HashMap<String, String>;
    /// Returns a list of all drivers used for this device. This list will be
    /// in ascending order, with the first item in the list being the first
    /// discovered driver in the device tree.
    fn drivers(&self) -> Vec<String>;
}

/// Parses a HID_ID uevent property ("0005:0000054C:00000CE6") into bus, vendor and product.
pub fn parse_hid_id(value: &str) -> Option<(u16, u16, u16)> {
    let mut fields = value.split(':').map(|field| {
        u32::from_str_radix(field, 16)
            .ok()
            .and_then(|v| u16::try_from(v).ok())
    });
    let bus = fields.next()??;
    let vendor = fields.next()??;
    let product = fields.next()??;
    Some((bus, vendor, product))
}

/// Returns the bus, vendor and product of a hidraw device from the HID_ID
/// property of its HID parent. Unlike idVendor/idProduct found up the tree, it
/// cannot belong to a USB Bluetooth adapter, and unlike the input children it
/// already exists when the hidraw node is created.
fn hid_id(device: &::udev::Device) -> Option<(u16, u16, u16)> {
    if device.subsystem().is_none_or(|s| s != "hidraw") {
        return None;
    }
    parse_hid_id(&device.get_property_from_tree("HID_ID")?)
}

impl AttributeGetter for ::udev::Device {
    /// Return the bustype attribute from the device
    fn id_bustype(&self) -> u16 {
        if let Some((bus, _, _)) = hid_id(self) {
            return bus;
        }
        let orig = self.get_attribute_from_tree("id/bustype");
        let stripped = orig.strip_prefix("0x").unwrap_or(orig.as_str());
        let attr = u16::from_str_radix(stripped, 16).unwrap_or(0);
        if attr != 0 {
            return attr;
        }
        let Some(attr) = self.get_attribute_from_sysfs("input", "id/bustype") else {
            return 0;
        };
        u16::from_str_radix(attr.as_str(), 16).unwrap_or(0)
    }

    /// Returns the product ID of the device
    fn id_product(&self) -> u16 {
        let Some(subsystem) = self.subsystem() else {
            return 0;
        };
        match subsystem.to_string_lossy().to_string().as_str() {
            "input" => {
                let orig = self.get_attribute_from_tree("id/product");
                let stripped = orig.strip_prefix("0x").unwrap_or(orig.as_str());
                u16::from_str_radix(stripped, 16).unwrap_or(0)
            }
            _ => {
                if let Some((_, _, product)) = hid_id(self) {
                    return product;
                }
                let orig = self.get_attribute_from_tree("idProduct");
                let stripped = orig.strip_prefix("0x").unwrap_or(orig.as_str());
                let attr = u16::from_str_radix(stripped, 16).unwrap_or(0);
                if attr != 0 {
                    return attr;
                }
                let Some(attr) = self.get_attribute_from_sysfs("input", "id/product") else {
                    return 0;
                };
                u16::from_str_radix(attr.as_str(), 16).unwrap_or(0)
            }
        }
    }

    /// Returns the vendor ID of the device
    fn id_vendor(&self) -> u16 {
        let Some(subsystem) = self.subsystem() else {
            return 0;
        };
        match subsystem.to_string_lossy().to_string().as_str() {
            "input" => {
                let orig = self.get_attribute_from_tree("id/vendor");
                let stripped = orig.strip_prefix("0x").unwrap_or(orig.as_str());
                u16::from_str_radix(stripped, 16).unwrap_or(0)
            }
            _ => {
                if let Some((_, vendor, _)) = hid_id(self) {
                    return vendor;
                }
                let orig = self.get_attribute_from_tree("idVendor");
                let stripped = orig.strip_prefix("0x").unwrap_or(orig.as_str());
                let attr = u16::from_str_radix(stripped, 16).unwrap_or(0);
                if attr != 0 {
                    return attr;
                }
                let Some(attr) = self.get_attribute_from_sysfs("input", "id/vendor") else {
                    return 0;
                };
                u16::from_str_radix(attr.as_str(), 16).unwrap_or(0)
            }
        }
    }

    /// Returns the hardware version of the device
    fn id_version(&self) -> u16 {
        let orig = self.get_attribute_from_tree("id/version");
        let stripped = orig.strip_prefix("0x").unwrap_or(orig.as_str());
        let attr = u16::from_str_radix(stripped, 16).unwrap_or(0);
        if attr != 0 {
            return attr;
        }
        let Some(attr) = self.get_attribute_from_sysfs("input", "id/version") else {
            return 0;
        };
        u16::from_str_radix(attr.as_str(), 16).unwrap_or(0)
    }

    fn interface_number(&self) -> i32 {
        let orig = self.get_attribute_from_tree("bInterfaceNumber");
        let stripped = orig.strip_prefix("0x").unwrap_or(orig.as_str());
        i32::from_str_radix(stripped, 16).unwrap_or(0)
    }

    fn manufacturer(&self) -> String {
        self.get_attribute_from_tree("manufacturer")
    }

    fn name(&self) -> String {
        let attr = self.get_attribute_from_tree("name");
        if !attr.is_empty() {
            return attr;
        }
        let Some(attr) = self.get_attribute_from_sysfs("input", "name") else {
            return "".to_string();
        };
        attr
    }

    fn phys(&self) -> String {
        let attr = self.get_attribute_from_tree("phys");
        if !attr.is_empty() {
            return attr;
        }
        let Some(attr) = self.get_attribute_from_sysfs("input", "phys") else {
            return "".to_string();
        };
        attr
    }

    fn product(&self) -> String {
        self.get_attribute_from_tree("product")
    }

    fn serial_number(&self) -> String {
        self.get_attribute_from_tree("serial")
    }

    fn uniq(&self) -> String {
        let attr = self.get_attribute_from_tree("uniq");
        if !attr.is_empty() {
            return attr;
        }
        let Some(attr) = self.get_attribute_from_sysfs("input", "uniq") else {
            return "".to_string();
        };
        attr
    }

    /// Returns a list of all drivers used for this device. This list will be
    /// in ascending order, with the first item in the list being the first
    /// discovered driver in the device tree.
    fn drivers(&self) -> Vec<String> {
        let mut drivers = vec![];
        if let Some(driver) = self.driver() {
            let value = driver.to_string_lossy().to_string();
            if !value.is_empty() {
                drivers.push(value);
            }
        }

        // Walk up the device tree and query for each driver
        let mut parent = self.parent();
        while parent.is_some() {
            let current_parent = parent.unwrap();
            if let Some(driver) = current_parent.driver() {
                let value = driver.to_string_lossy().to_string();
                if !value.is_empty() {
                    drivers.push(value);
                }
            }

            parent = current_parent.parent();
        }

        drivers
    }

    /// Looks for the given attribute at the given path using sysfs.
    fn get_attribute_from_sysfs(&self, path: &str, attribute: &str) -> Option<String> {
        let parent = self.parent()?;

        let input_path_string = format!("{}/{path}", parent.syspath().to_str().unwrap());
        let input_path = Path::new(input_path_string.as_str());
        if !input_path.exists() {
            return None;
        }

        let paths = fs::read_dir(input_path).ok()?;

        for path in paths {
            let p = path.ok()?;
            let path = p.path();
            let attr_path_string = format!("{}/{attribute}", path.display());
            let attr_path = Path::new(attr_path_string.as_str());
            if attr_path.exists() {
                let attr = fs::read_to_string(attr_path)
                    .ok()
                    .map(|s| s.trim().to_string());
                if let Some(ref str) = attr {
                    if str.is_empty() {
                        return None;
                    }
                }
                return attr;
            }
        }

        None
    }

    /// Recursively gets attributes for this device and all parent devices.
    fn get_attributes(&self) -> HashMap<String, String> {
        let mut attributes = HashMap::new();
        for attr in self.attributes() {
            let key = attr.name().to_string_lossy().to_string();
            if attributes.contains_key(&key) {
                continue;
            }
            let value = attr.value().to_string_lossy().to_string();
            attributes.insert(key, value);
        }

        // Walk up the device tree and query each device
        let mut parent = self.parent();
        while parent.is_some() {
            let current_parent = parent.unwrap();
            for attr in current_parent.attributes() {
                let key = attr.name().to_string_lossy().to_string();
                if attributes.contains_key(&key) {
                    continue;
                }
                let value = attr.value().to_string_lossy().to_string();
                attributes.insert(key, value);
            }

            parent = current_parent.parent();
        }

        attributes
    }

    /// Gets an attribute from the first device in the device tree to match the attribute.
    fn get_attribute_from_tree(&self, attribute: &str) -> String {
        // Check if the current device has this attribute
        //log::debug!("Looking for {attribute}.");
        let attr = match self.attribute_value(attribute) {
            Some(attr) => attr,
            None => {
                if let Some(parent) = self.parent() {
                    //log::debug!("Could not find {attribute}. Checking parrent...");
                    return parent.get_attribute_from_tree(attribute);
                } else {
                    //log::debug!("No more parents to check. Returning nil");
                    return "".to_string();
                };
            }
        };
        attr.to_string_lossy().to_string()
    }

    /// Returns the value of the given property from the device
    fn get_property(&self, property: &str) -> Option<String> {
        self.property_value(property)
            .map(|v| v.to_string_lossy().to_string())
    }

    /// Gets a property from the first device in the device tree to match the property.
    fn get_property_from_tree(&self, property: &str) -> Option<String> {
        if let Some(prop) = self.property_value(property) {
            return Some(prop.to_string_lossy().to_string());
        }

        let parent = self.parent()?;
        parent.get_property_from_tree(property)
    }

    /// Returns device properties for the device. E.g. {"ID_INPUT": "1", ...}
    fn get_properties(&self) -> HashMap<String, String> {
        let mut properties = HashMap::new();
        for property in self.properties() {
            let key = property.name().to_string_lossy().to_string();
            let value = property.value().to_string_lossy().to_string();
            properties.insert(key, value);
        }

        properties
    }
}

pub trait AttributeSetter {
    /// Sets an attribute from the first device in the device tree to match the attribute with the
    /// given value.
    fn set_attribute_on_tree(&mut self, attribute: &str, value: &str)
        -> Result<(), Box<dyn Error>>;
}

impl AttributeSetter for ::udev::Device {
    /// Sets an attribute from the first device in the device tree to match the attribute with the
    /// given value.
    fn set_attribute_on_tree(
        &mut self,
        attribute: &str,
        value: &str,
    ) -> Result<(), Box<dyn Error>> {
        match self.attribute_value(attribute) {
            Some(_) => {
                log::trace!("Set '{attribute}' on {:?}", self.syspath(),);
                Ok(self.set_attribute_value(attribute, value)?)
            }
            None => {
                if let Some(mut parent) = self.parent() {
                    log::trace!(
                        "Couldn't find '{attribute}' on {:?}, checking parent {:?}",
                        self.syspath(),
                        parent.syspath()
                    );
                    parent.set_attribute_on_tree(attribute, value)
                } else {
                    Err(format!("Failed to find '{attribute}' on device tree.").into())
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct UdevDevice {
    devnode: String,
    subsystem: String,
    syspath: String,
    sysname: String,
    name: Option<String>,
    vendor_id: Option<u16>,
    product_id: Option<u16>,
    bus_type: Option<u16>,
    properties: HashMap<String, String>,
    initialized: bool,
}

impl UdevDevice {
    /// Returns a UdevDevice object from the given base path and name.
    /// e.g. UdevDevice::from_devnode("/dev", "hidraw0");
    pub fn from_devnode(base_path: &str, name: &str) -> Self {
        let devnode = format!("{base_path}/{name}");
        let subsystem = {
            match base_path {
                "/dev" => {
                    if name.starts_with("hidraw") {
                        Some("hidraw")
                    } else if name.starts_with("iio:") {
                        Some("iio")
                    } else {
                        None
                    }
                }
                "/dev/input" => Some("input"),

                _ => None,
            }
        }
        .unwrap_or_default()
        .to_string();

        // Try to look up the syspath of the device
        let result = ::udev::Device::from_subsystem_sysname(subsystem.clone(), name.to_string());
        let syspath = match result.as_ref() {
            Ok(device) => device.syspath().to_string_lossy().to_string(),
            Err(_) => "".to_string(),
        };
        let initialized = result.as_ref().is_ok_and(|device| device.is_initialized());
        let properties = match result {
            Ok(device) => device.get_properties(),
            Err(_) => HashMap::new(),
        };

        Self {
            devnode,
            subsystem,
            syspath,
            properties,
            sysname: name.to_string(),
            name: None,
            vendor_id: None,
            product_id: None,
            bus_type: None,
            initialized,
        }
    }

    /// Returns a UdevDevice object from the given path.
    /// e.g. UdevDevice::from_devnode_path("/dev/hidraw0");
    pub fn from_devnode_path(path: &str) -> Self {
        // Break up the dev node name and base path
        let path_buf = PathBuf::from(path);
        let name = path_buf
            .file_name()
            .and_then(|p| p.to_str())
            .unwrap_or_default();
        let base_path = path_buf
            .parent()
            .and_then(|p| p.to_str())
            .unwrap_or_default();

        UdevDevice::from_devnode(base_path, name)
    }

    /// Returns a UdevDevice object from the given syspath.
    /// e.g. UdevDevice::from_syspath("/sys/firmware/devicetree/base");
    pub fn from_syspath(path: &str) -> Self {
        let path = PathBuf::from(path);
        let device = match ::udev::Device::from_syspath(path.as_path()) {
            Ok(dev) => dev,
            Err(_) => return Default::default(),
        };

        Self {
            devnode: device
                .devnode()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default(),
            subsystem: device
                .subsystem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            syspath: device.syspath().to_string_lossy().to_string(),
            sysname: device.sysname().to_string_lossy().to_string(),
            name: Some(device.name().to_string()),
            vendor_id: None,
            product_id: None,
            bus_type: None,
            properties: Default::default(),
            initialized: device.is_initialized(),
        }
    }

    /// Returns a udev::Device from the stored syspath.
    pub fn get_device(&self) -> Result<::udev::Device, Box<dyn Error + Send + Sync>> {
        match ::udev::Device::from_syspath(Path::new(self.syspath.as_str())) {
            Ok(device) => Ok(device),
            Err(e) => Err(e.into()),
        }
    }

    /// Returns true if udev has finished initializing the device. Devices
    /// that are still being processed by udev only have a minimal set of
    /// properties available and may not match their config at initial
    /// detection.
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Returns true if this device is virtual
    pub fn is_virtual(&self) -> bool {
        self.syspath().contains("/devices/virtual") || self.syspath().contains("vhci_hcd")
    }

    /// Returns the devnode of the device. The devnode is the full path to the
    /// device in the "/dev" filesystem. E.g. "/dev/input/event0", "/dev/hidraw0"
    pub fn devnode(&self) -> String {
        self.devnode.clone()
    }

    pub fn devpath(&self) -> String {
        let Ok(device) = self.get_device() else {
            return "".to_string();
        };
        device.devpath().to_string_lossy().to_string()
    }

    /// Recursively returns all drivers associated with the device.
    pub fn drivers(&self) -> Vec<String> {
        let Ok(device) = self.get_device() else {
            return vec![];
        };
        device.drivers()
    }

    /// Return the bustype attribute from the device
    pub fn id_bustype(&self) -> u16 {
        if let Some(bus_type) = self.bus_type {
            return bus_type;
        }
        let Ok(device) = self.get_device() else {
            return 0;
        };
        device.id_bustype()
    }

    /// Returns the product ID of the device
    pub fn id_product(&self) -> u16 {
        if let Some(value) = self.product_id {
            return value;
        }
        let Ok(device) = self.get_device() else {
            return 0;
        };
        device.id_product()
    }

    /// Returns the vendor ID of the device
    pub fn id_vendor(&self) -> u16 {
        if let Some(value) = self.vendor_id {
            return value;
        }
        let Ok(device) = self.get_device() else {
            return 0;
        };
        device.id_vendor()
    }

    /// Returns the hardware version of the device
    pub fn id_version(&self) -> u16 {
        let Ok(device) = self.get_device() else {
            return 0;
        };
        device.id_version()
    }

    /// Returns the USB interface number
    pub fn interface_number(&self) -> i32 {
        let Ok(device) = self.get_device() else {
            return -1;
        };
        device.interface_number()
    }

    /// Returns the USB manufacturer string
    pub fn manufacturer(&self) -> String {
        let Ok(device) = self.get_device() else {
            return "".to_string();
        };
        device.manufacturer()
    }

    /// Returns the name property of the device
    pub fn name(&self) -> String {
        if let Some(ref value) = self.name {
            return value.clone();
        }
        let Ok(device) = self.get_device() else {
            return "".to_string();
        };
        device.name()
    }

    /// Returns the phys property of the device
    pub fn phys(&self) -> String {
        let Ok(device) = self.get_device() else {
            return "".to_string();
        };
        device.phys()
    }

    /// Returns the product string of the device
    pub fn product(&self) -> String {
        let Ok(device) = self.get_device() else {
            return "".to_string();
        };
        device.product()
    }

    /// Returns the serial number of the device
    pub fn serial_number(&self) -> String {
        let Ok(device) = self.get_device() else {
            return "".to_string();
        };
        device.serial_number()
    }

    /// Returns the subsystem that the device belongs to. E.g. "input", "hidraw"
    pub fn subsystem(&self) -> String {
        self.subsystem.clone()
    }

    /// Returns the system name of the device. E.g. "event0", "hidraw0"
    pub fn sysname(&self) -> String {
        self.sysname.clone()
    }

    /// Returns the syspath of the device.
    ///
    /// The path is an absolute path and includes the sys mount point. For example, the syspath for
    /// `tty0` could be `/sys/devices/virtual/tty/tty0`, which includes the sys mount point,
    /// `/sys`.
    pub fn syspath(&self) -> String {
        self.syspath.clone()
    }

    /// Returns the uniq property of the device
    pub fn uniq(&self) -> String {
        let Ok(device) = self.get_device() else {
            return "".to_string();
        };
        device.uniq()
    }

    /// Returns the HID enumeration id contained in the device syspath.
    pub fn enumeration_id(&self) -> String {
        for part in self.syspath.split('/') {
            let p = part.as_bytes();
            if p.len() == 19 && p[4] == b':' && p[9] == b':' && p[14] == b'.' {
                return part.to_string();
            }
        }
        String::new()
    }
    pub fn get_id(&self) -> String {
        match self.subsystem().as_str() {
            "input" => {
                format!("evdev://{}", self.sysname)
            }
            "hidraw" => {
                format!("hidraw://{}", self.sysname)
            }
            "iio" => {
                format!("iio://{}", self.sysname)
            }
            "leds" => {
                format!("leds://{}", self.sysname)
            }
            _ => "".to_string(),
        }
    }

    /// Recursively gets attributes for this device and all parent devices.
    pub fn get_attributes(&self) -> HashMap<String, String> {
        let Ok(device) = self.get_device() else {
            return HashMap::new();
        };
        device.get_attributes()
    }

    /// Gets an attribute from the first device in the device tree to match the attribute.
    pub fn get_attribute_from_tree(&self, attribute: &str) -> Option<String> {
        let Ok(device) = self.get_device() else {
            return None;
        };
        let value = device.get_attribute_from_tree(attribute);
        if value.is_empty() {
            None
        } else {
            Some(value)
        }
    }

    /// Returns the value of the given property from the device
    #[allow(dead_code)]
    pub fn get_property(&self, property: &str) -> Option<String> {
        // Use cached properties if they exist
        if let Some(value) = self.properties.get(property) {
            return Some(value.to_owned());
        }
        let Ok(device) = self.get_device() else {
            return None;
        };
        device.get_property(property)
    }

    /// Returns the value of the given property from the first device in the
    /// device tree.
    pub fn get_property_from_tree(&self, property: &str) -> Option<String> {
        // Use cached properties if they exist
        if let Some(value) = self.properties.get(property) {
            return Some(value.to_owned());
        }
        let Ok(device) = self.get_device() else {
            return None;
        };
        device.get_property_from_tree(property)
    }

    /// Returns device properties for the device. E.g. {"ID_INPUT": "1", ...}
    pub fn get_properties(&self) -> HashMap<String, String> {
        // Use cached properties if they exist
        if !self.properties.is_empty() {
            return self.properties.clone();
        }
        let Ok(device) = self.get_device() else {
            return HashMap::new();
        };
        device.get_properties()
    }
}

impl From<::udev::Device> for UdevDevice {
    fn from(device: ::udev::Device) -> Self {
        let devnode = device
            .devnode()
            .unwrap_or(Path::new(""))
            .to_string_lossy()
            .to_string();
        let subsystem = device
            .subsystem()
            .unwrap_or(OsStr::new(""))
            .to_string_lossy()
            .to_string();
        let sysname = device.sysname().to_string_lossy().to_string();
        let syspath = device.syspath().to_string_lossy().to_string();
        let properties = device.get_properties();

        Self {
            devnode,
            subsystem,
            sysname,
            syspath,
            properties,
            name: Some(device.name()),
            vendor_id: Some(device.id_vendor()),
            product_id: Some(device.id_product()),
            bus_type: Some(device.id_bustype()),
            initialized: device.is_initialized(),
        }
    }
}

/// Container for system devices
/// This contains parsed data from a single device entry from 'udevadm info'
#[derive(Debug, Clone, Default)]
pub struct Device {
    /// P: Device path in /sys
    pub path: String,
    /// M: Device name in /sys (i.e. the last component of "P:")
    pub name: String,
    /// R: Device number in /sys (i.e. the numeric suffix of the last component of "P:")
    pub number: u32,
    /// U: Kernel subsystem
    pub subsystem: String,
    /// T: Device type within subsystem
    pub device_type: String,
    /// D: Kernel device node major/minor
    pub node: String,
    /// I: Network interface index
    pub network_index: String,
    /// N: Kernel device node name
    pub node_name: String,
    /// L: Device node symlink priority
    pub symlink_priority: u32,
    /// S: Device node symlink
    pub symlink: Vec<String>,
    /// Q: Block device sequence number (DISKSEQ)
    pub sequence_num: u32,
    /// V: Attached driver
    pub driver: String,
    /// E: Device property
    pub properties: HashMap<String, String>,
}

impl Device {
    /// Returns the parent sysfs device path
    pub fn get_parent(&self) -> Option<String> {
        let path = format!("/sys{}/device", self.path.clone());
        let base_path = format!("/sys{}", self.path.clone());
        let device_path = read_link(path.clone()).ok()?.to_string_lossy().to_string();
        let relative_path = format!("{base_path}/{device_path}");
        let full_path = fs::canonicalize(relative_path).ok()?;
        let full_path = full_path.to_string_lossy().to_string();
        Some(full_path.replacen("/sys", "", 1))
    }

    /// Returns the name of the parent (e.g. input26)
    pub fn get_parent_device_name(&self) -> Option<String> {
        let path = format!("/sys{}/device", self.path.clone());
        let device_path = read_link(path).ok()?;
        let name = device_path.file_name()?;
        Some(name.to_string_lossy().to_string())
    }

    /// Returns a udev rule that will match the given device
    pub fn get_match_rule(&self) -> Option<String> {
        let subsystem = self.subsystem.clone();

        // Create a match rule based on subsystem
        let match_rule = match subsystem.as_str() {
            "hidraw" => {
                let name = self.name.clone();
                // match by parent device name too to prevent killing our own output device
                let device_name = self.get_parent_device_name()?;
                Some(format!(
                    r#"ACTION=="add|change", SUBSYSTEM=="{subsystem}", KERNEL=="{name}", KERNELS=="{device_name}""#
                ))
            }
            "input" => {
                let rule_fn = || {
                    let device_name = self.get_parent_device_name()?;
                    let vid = self.get_vendor_id()?;
                    let pid = self.get_product_id()?;

                    Some(format!(
                        r#"ACTION=="add|change", SUBSYSTEM=="{subsystem}", KERNELS=="{device_name}", ATTRS{{id/vendor}}=="{vid}", ATTRS{{id/product}}=="{pid}""#
                    ))
                };
                rule_fn()
            }
            _ => None,
        };

        match_rule
    }

    /// Returns the vendor id for the given device. Will only work with event
    /// devices.
    pub fn get_vendor_id(&self) -> Option<String> {
        let path = format!("/sys{}/device/id/vendor", self.path.clone());
        let id = fs::read_to_string(path).ok()?;
        Some(id.replace('\n', ""))
    }

    /// Returns the product id for the given device. Will only work with event
    /// devices.
    pub fn get_product_id(&self) -> Option<String> {
        let path = format!("/sys{}/device/id/product", self.path.clone());
        let id = fs::read_to_string(path).ok()?;
        Some(id.replace('\n', ""))
    }
}
