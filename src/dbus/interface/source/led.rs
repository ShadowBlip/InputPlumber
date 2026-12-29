use crate::dbus::{interface::Unregisterable, polkit::check_polkit};
use crate::input::source::led::multicolor::{LedMcError, LedMultiColor};
use crate::udev::device::UdevDevice;
use zbus::Connection;
use zbus::{fdo, message::Header};
use zbus_macros::interface;

impl From<LedMcError> for fdo::Error {
    fn from(value: LedMcError) -> Self {
        fdo::Error::Failed(value.to_string())
    }
}

/// DBusInterface exposing information about a led device
pub struct SourceLedInterface {
    device: UdevDevice,
}

impl SourceLedInterface {
    pub fn new(device: UdevDevice) -> SourceLedInterface {
        SourceLedInterface { device }
    }
}

#[interface(name = "org.shadowblip.Input.Source.LEDDevice")]
impl SourceLedInterface {
    /// Returns the human readable name of the device (e.g. XBox 360 Pad)
    #[zbus(property)]
    async fn id(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Option<Header<'_>>,
    ) -> fdo::Result<String> {
        check_polkit(conn, hdr, "org.shadowblip.Input.Source.LEDDevice.Id").await?;
        Ok(self.device.sysname())
    }

    /// The current effect of the LED. Only available on LEDs that support effects.
    #[zbus(property)]
    async fn effect(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Option<Header<'_>>,
    ) -> fdo::Result<String> {
        check_polkit(conn, hdr, "org.shadowblip.Input.Source.LEDDevice.Effect").await?;
        let led = LedMultiColor::new(self.device.clone())?;
        Ok(led.get_effect()?)
    }

    #[zbus(property)]
    async fn set_effect(
        &mut self,
        effect: String,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Option<Header<'_>>,
    ) -> fdo::Result<()> {
        check_polkit(conn, hdr, "org.shadowblip.Input.Source.LEDDevice.SetEffect").await?;
        let led = LedMultiColor::new(self.device.clone())?;
        Ok(led.set_effect(&effect)?)
    }

    /// The effects the LED supports (e.g. monocolor, breathe, rainbow). Only
    /// available on LEDs that support effects.
    #[zbus(property)]
    async fn effects(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Option<Header<'_>>,
    ) -> fdo::Result<Vec<String>> {
        check_polkit(conn, hdr, "org.shadowblip.Input.Source.LEDDevice.Effects").await?;
        let led = LedMultiColor::new(self.device.clone())?;
        Ok(led.get_effects()?)
    }
}

impl Unregisterable for SourceLedInterface {}
