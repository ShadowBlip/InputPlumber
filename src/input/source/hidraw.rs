pub mod ayaneo_haptics;
pub mod blocked;
pub mod dualsense;
pub mod flydigi_vader_4_pro;
pub mod fts3528;
pub mod generic;
pub mod gpd_device;
pub mod horipad_steam;
pub mod legion_go;
pub mod legion_go_s;
pub mod msi_claw;
pub mod opineo_touchpad;
pub mod oxp_hid;
pub mod rog_ally;
pub mod steam_deck;
pub mod ultimate_2;
pub mod xpad_uhid;
pub mod zotac_zone;

use std::{error::Error, time::Duration};

use crate::{
    config::{
        self,
        capability_map::{load_capability_mappings, CapabilityMapConfig},
    },
    constants::BUS_SOURCES_PREFIX,
    drivers::{self},
    input::{
        capability::Capability, composite_device::client::CompositeDeviceClient,
        info::DeviceInfoRef, output_capability::OutputCapability,
        source::hidraw::legion_go::touchpad::LegionGoTouchpad,
    },
    udev::device::UdevDevice,
};

use self::{
    ayaneo_haptics::AyaneoHaptics,
    blocked::BlockedHidrawDevice,
    dualsense::DualSenseController,
    flydigi_vader_4_pro::Vader4Pro,
    fts3528::Fts3528Touchscreen,
    generic::GenericDevice,
    gpd_device::{
        macro_keyboard::GpdMacroKeyboard, touchpad_2023::GpdTouchpad2023,
        touchpad_2024::GpdTouchpad2024,
    },
    horipad_steam::HoripadSteam,
    legion_go::go1::LegionGoController,
    legion_go::go2::LegionGo2Controller,
    legion_go_s::{
        imu::LegionGoSImuController, touchpad::LegionGoSTouchpadController,
        xinput::LegionGoSXInputController,
    },
    msi_claw::MsiClawController,
    opineo_touchpad::OrangePiNeoTouchpad,
    oxp_hid::OxpHid,
    rog_ally::RogAlly,
    steam_deck::DeckController,
    ultimate_2::Ultimate2,
    xpad_uhid::XpadUhid,
    zotac_zone::ZotacZone,
};
use super::{
    client::SourceDeviceClient, InputError, OutputError, SourceDeviceCompatible, SourceDriver,
    SourceDriverOptions,
};

/// List of available drivers
#[derive(Clone, Debug)]
pub enum DriverType {
    AyaneoHaptics,
    Blocked,
    DualSense,
    Fts3528Touchscreen,
    Generic,
    GpdMacroKeyboard,
    GpdTouchpad2023,
    GpdTouchpad2024,
    HoripadSteam,
    LegionGo,
    LegionGo2,
    LegionGoSImu,
    LegionGoSTouchpad,
    LegionGoSXInput,
    LegionGoTouchpad,
    MsiClaw,
    OrangePiNeoTouchpad,
    OxpHid,
    RogAlly,
    SteamDeck,
    Vader4Pro,
    Ultimate2,
    XpadUhid,
    ZotacZone,
}

/// [HidRawDevice] represents an input device using the hidraw subsystem.
#[whichever::dispatch(SourceDeviceCompatible, from = false)]
#[derive(Debug)]
pub enum HidRawDevice {
    AyaneoHaptics(SourceDriver<AyaneoHaptics>),
    Blocked(SourceDriver<BlockedHidrawDevice>),
    DualSense(SourceDriver<DualSenseController>),
    Fts3528Touchscreen(SourceDriver<Fts3528Touchscreen>),
    GenericDevice(SourceDriver<GenericDevice>),
    GpdMacroKeyboard(SourceDriver<GpdMacroKeyboard>),
    GpdTouchpad2023(SourceDriver<GpdTouchpad2023>),
    GpdTouchpad2024(SourceDriver<GpdTouchpad2024>),
    HoripadSteam(SourceDriver<HoripadSteam>),
    LegionGo(SourceDriver<LegionGoController>),
    LegionGo2(SourceDriver<LegionGo2Controller>),
    LegionGoSImu(SourceDriver<LegionGoSImuController>),
    LegionGoSTouchpad(SourceDriver<LegionGoSTouchpadController>),
    LegionGoSXInput(SourceDriver<LegionGoSXInputController>),
    LegionGoTouchpad(SourceDriver<LegionGoTouchpad>),
    MsiClawController(SourceDriver<MsiClawController>),
    OrangePiNeo(SourceDriver<OrangePiNeoTouchpad>),
    OxpHid(SourceDriver<OxpHid>),
    RogAlly(SourceDriver<RogAlly>),
    SteamDeck(SourceDriver<DeckController>),
    Vader4Pro(SourceDriver<Vader4Pro>),
    Ultimate2(SourceDriver<Ultimate2>),
    XpadUhid(SourceDriver<XpadUhid>),
    ZotacZone(SourceDriver<ZotacZone>),
}

impl HidRawDevice {
    /// Create a new [HidRawDevice] with the given [DriverType].
    pub fn new(
        device_info: UdevDevice,
        composite_device: CompositeDeviceClient,
        conf: Option<config::SourceDevice>,
        driver_type: DriverType,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        match driver_type {
            DriverType::Generic => {
                // A capability map is required to use the generic driver
                let Some(source_conf) = conf.as_ref() else {
                    return Err(
                        "No driver or source device config for hidraw interface found".into(),
                    );
                };
                let Some(map_id) = source_conf.capability_map_id.as_ref() else {
                    return Err("No driver or capability map id for hidraw interface found".into());
                };
                let mappings = load_capability_mappings();
                let Some(CapabilityMapConfig::V2(capability_map)) = mappings.get(map_id) else {
                    return Err("No driver or capability map v2 for hidraw interface found".into());
                };
                let device = GenericDevice::new(device_info.clone(), capability_map)?;
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::GenericDevice(source_device))
            }
            DriverType::AyaneoHaptics => {
                let device = AyaneoHaptics::new(device_info.clone())?;
                let source_device =
                    SourceDriver::new(composite_device, device, device_info.into(), conf);
                Ok(Self::AyaneoHaptics(source_device))
            }
            DriverType::Blocked => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(500),
                    buffer_size: 4096,
                };
                let device = BlockedHidrawDevice::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::Blocked(source_device))
            }
            DriverType::DualSense => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(1),
                    buffer_size: 2048,
                };
                let device = DualSenseController::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::DualSense(source_device))
            }
            DriverType::SteamDeck => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = DeckController::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::SteamDeck(source_device))
            }
            DriverType::LegionGo => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = LegionGoController::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::LegionGo(source_device))
            }
            DriverType::LegionGo2 => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = LegionGo2Controller::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::LegionGo2(source_device))
            }
            DriverType::LegionGoSImu => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = LegionGoSImuController::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::LegionGoSImu(source_device))
            }
            DriverType::LegionGoSTouchpad => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = LegionGoSTouchpadController::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::LegionGoSTouchpad(source_device))
            }
            DriverType::LegionGoSXInput => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = LegionGoSXInputController::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::LegionGoSXInput(source_device))
            }
            DriverType::LegionGoTouchpad => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = LegionGoTouchpad::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::LegionGoTouchpad(source_device))
            }
            DriverType::MsiClaw => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = MsiClawController::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::MsiClawController(source_device))
            }
            DriverType::OrangePiNeoTouchpad => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = OrangePiNeoTouchpad::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::OrangePiNeo(source_device))
            }
            DriverType::Fts3528Touchscreen => {
                let device = Fts3528Touchscreen::new(device_info.clone())?;
                let source_device =
                    SourceDriver::new(composite_device, device, device_info.into(), conf);
                Ok(Self::Fts3528Touchscreen(source_device))
            }
            DriverType::XpadUhid => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let device = XpadUhid::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::XpadUhid(source_device))
            }
            DriverType::RogAlly => {
                let device = RogAlly::new(device_info.clone())?;
                let options = SourceDriverOptions {
                    poll_rate: drivers::rog_ally::GAMEPAD_WRITE_TIMEOUT,
                    buffer_size: 1024,
                };
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::RogAlly(source_device))
            }
            DriverType::HoripadSteam => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 2048,
                };
                let device = HoripadSteam::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::HoripadSteam(source_device))
            }
            DriverType::Vader4Pro => {
                let device = Vader4Pro::new(device_info.clone())?;
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::Vader4Pro(source_device))
            }
            DriverType::ZotacZone => {
                let device = ZotacZone::new(device_info.clone())?;
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(500),
                    buffer_size: 1024,
                };
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::ZotacZone(source_device))
            }
            DriverType::GpdTouchpad2023 => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let device = GpdTouchpad2023::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::GpdTouchpad2023(source_device))
            }
            DriverType::GpdTouchpad2024 => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let device = GpdTouchpad2024::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::GpdTouchpad2024(source_device))
            }
            DriverType::GpdMacroKeyboard => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let device = GpdMacroKeyboard::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::GpdMacroKeyboard(source_device))
            }
            DriverType::OxpHid => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let device = OxpHid::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::OxpHid(source_device))
            }

            DriverType::Ultimate2 => {
                let options = SourceDriverOptions {
                    poll_rate: Duration::from_millis(0),
                    buffer_size: 1024,
                };
                let device = Ultimate2::new(device_info.clone())?;
                let source_device = SourceDriver::new_with_options(
                    composite_device,
                    device,
                    device_info.into(),
                    options,
                    conf,
                );
                Ok(Self::Ultimate2(source_device))
            }
        }
    }

    /// Return the driver type for this hidraw interface. Returns None if no
    /// driver or capability map matches.
    pub fn get_driver_type(
        device: &UdevDevice,
        conf: Option<&config::SourceDevice>,
    ) -> Option<DriverType> {
        log::debug!("Finding driver for interface: {:?}", device);
        let is_blocked = conf.and_then(|c| c.blocked).unwrap_or(false);
        if is_blocked {
            return Some(DriverType::Blocked);
        }
        let vid = device.id_vendor();
        let pid = device.id_product();
        let iid = device.interface_number();

        // AYANEO DirectInput controller haptics
        if vid == ayaneo_haptics::VID && pid == ayaneo_haptics::PID {
            log::info!("Detected AYANEO DirectInput haptics");
            return Some(DriverType::AyaneoHaptics);
        }

        // Sony DualSense
        if vid == dualsense::VID && dualsense::PIDS.contains(&pid) {
            log::info!("Detected Sony DualSense");
            return Some(DriverType::DualSense);
        }

        // Steam Deck
        if vid == drivers::steam_deck::VID
            && pid == drivers::steam_deck::ProductId::SteamDeck.to_u16()
        {
            log::info!("Detected Steam Deck");
            return Some(DriverType::SteamDeck);
        }

        // Legion Go
        if vid == drivers::legion_go::VID
            && drivers::legion_go::GO1_PIDS.contains(&pid)
            && iid == drivers::legion_go::GP_IID
        {
            log::info!("Detected Legion Go Controller");
            return Some(DriverType::LegionGo);
        }

        // Legion Go 2
        if vid == drivers::legion_go::VID
            && drivers::legion_go::GO2_PIDS.contains(&pid)
            && iid == drivers::legion_go::GP_IID
        {
            log::info!("Detected Legion Go 2 Controller");
            return Some(DriverType::LegionGo2);
        }

        // Legion Go Touchpad
        if vid == drivers::legion_go::VID
            && (drivers::legion_go::GO_TOUCHPAD_D_PIDS.contains(&pid)
                || drivers::legion_go::GO_TOUCHPAD_X_PIDS.contains(&pid))
            && iid == drivers::legion_go::TP_IID
        {
            log::info!("Detected Legion Go Touchpad");
            return Some(DriverType::LegionGoTouchpad);
        }

        // Legion Go S IMU
        if vid == drivers::legion_go_s::VID
            && drivers::legion_go_s::PIDS.contains(&pid)
            && iid == drivers::legion_go_s::IMU_IID
        {
            log::info!("Detected Legion Go S IMU");
            return Some(DriverType::LegionGoSImu);
        }

        // Legion Go S Touchpad
        if vid == drivers::legion_go_s::VID
            && drivers::legion_go_s::PIDS.contains(&pid)
            && iid == drivers::legion_go_s::TP_IID
        {
            log::info!("Detected Legion Go S Touchpad");
            return Some(DriverType::LegionGoSTouchpad);
        }

        // Legion Go S XInput
        if vid == drivers::legion_go_s::VID
            && drivers::legion_go_s::PIDS.contains(&pid)
            && iid == drivers::legion_go_s::GP_IID
        {
            log::info!("Detected Legion Go S Controller");
            return Some(DriverType::LegionGoSXInput);
        }

        // MSI Claw Dinput
        if vid == drivers::msi_claw::VID && pid == drivers::msi_claw::PID {
            log::info!("Detected MSI Claw");

            return Some(DriverType::MsiClaw);
        }

        // OrangePi NEO. The GPD Win Mini (2024+) touchpad shares the same
        // VID/PID, so it must be positively identified by device name.
        if vid == drivers::opineo::VID
            && pid == drivers::opineo::PID
            && (device.name().starts_with("OPI000") || device.name().starts_with("SYNA3602"))
        {
            log::info!("Detected OrangePi NEO Touchpad");

            return Some(DriverType::OrangePiNeoTouchpad);
        }

        // FTS3528 Touchscreen
        if vid == drivers::fts3528::driver::VID && pid == drivers::fts3528::driver::PID {
            log::info!("Detected FTS3528 Touchscreen");
            return Some(DriverType::Fts3528Touchscreen);
        }

        // Rog Ally
        if vid == drivers::rog_ally::VID && drivers::rog_ally::PIDS.contains(&pid) {
            log::info!("Detected ROG Ally");
            return Some(DriverType::RogAlly);
        }

        // XpadUhid
        let drivers = device.drivers();
        if drivers.contains(&"microsoft".to_string()) {
            let syspath = device.syspath();
            if syspath.contains("uhid") {
                log::info!("Detected UHID XPAD");
                return Some(DriverType::XpadUhid);
            }
        }

        // Horipad Steam Controller
        if vid == drivers::horipad_steam::VID && drivers::horipad_steam::PIDS.contains(&pid) {
            log::info!("Detected Horipad Steam Controller");
            return Some(DriverType::HoripadSteam);
        }

        // Flydigi Vader 4 Pro
        if vid == drivers::flydigi_vader_4_pro::driver::VID
            && pid == drivers::flydigi_vader_4_pro::driver::PID
        {
            log::info!("Detected Flydigi Vader 4 Pro");
            return Some(DriverType::Vader4Pro);
        }

        // Zotac Zone
        if vid == drivers::zotac_zone::driver::VID
            && drivers::zotac_zone::driver::PIDS.contains(&pid)
        {
            log::info!("Detected ZOTAC Zone");
            return Some(DriverType::ZotacZone);
        }

        // OXP X1 HID Controller
        if vid == drivers::oxp_hid::VID && pid == drivers::oxp_hid::PID {
            log::info!("Detected OXP X1 HID controller");
            return Some(DriverType::OxpHid);
        }

        // GPD Win Mini (2023)
        if vid == drivers::gpd_device::TOUCHPAD_2023_VID
            && pid == drivers::gpd_device::TOUCHPAD_2023_PID
            && iid == drivers::gpd_device::TOUCHPAD_2023_IID
        {
            log::info!("Detected GPD Win Mini Touchpad (2023)");
            return Some(DriverType::GpdTouchpad2023);
        }

        // GPD Win Mini (2024+). Shares VID/PID with the Orange Pi Neo, so it
        // must be matched by device name instead. (E.g. "HTIX5288:00")
        if vid == drivers::gpd_device::TOUCHPAD_2024_VID
            && pid == drivers::gpd_device::TOUCHPAD_2024_PID
            && device
                .name()
                .starts_with(drivers::gpd_device::TOUCHPAD_2024_DEVICE_NAME_PREFIX)
        {
            log::info!("Detected GPD Win Mini Touchpad (2024)");
            return Some(DriverType::GpdTouchpad2024);
        }

        if vid == drivers::gpd_device::macro_keyboard_driver::VID
            && pid == drivers::gpd_device::macro_keyboard_driver::PID
            && iid == drivers::gpd_device::macro_keyboard_driver::IID
        {
            log::info!("Detected GPD Win Mini Macro keyboard");
            return Some(DriverType::GpdMacroKeyboard);
        }

        if vid == drivers::ultimate_2::VID && pid == drivers::ultimate_2::PID {
            log::info!("Detected 8BitDo Ultimate 2 Gamepad");
            return Some(DriverType::Ultimate2);
        }

        // The generic driver handles the interface when the config provides a
        // capability map that exists.
        let map_id = conf?.capability_map_id.as_ref()?;
        let mappings = load_capability_mappings();
        if matches!(mappings.get(map_id), Some(CapabilityMapConfig::V2(_))) {
            return Some(DriverType::Generic);
        }
        None
    }
}

/// Returns the DBus path for a [HIDRawDevice] from a device path (E.g. /dev/hidraw0)
pub fn get_dbus_path(device_name: String) -> String {
    format!("{BUS_SOURCES_PREFIX}/{device_name}")
}
