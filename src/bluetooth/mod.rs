pub mod device1;

use thiserror::Error;
use zbus::Connection;

use crate::bluetooth::device1::Device1Proxy;

#[derive(Debug, Error)]
pub enum BluetoothError {
    #[error("failed to query BlueZ: {0}")]
    BlueZ(#[from] zbus::Error),
    #[error("failed to query BlueZ objects: {0}")]
    ObjectManager(#[from] zbus::fdo::Error),
}

/// Disconnect the connected BlueZ device with the given address, if any
pub async fn disconnect_device(conn: &Connection, address: &str) -> Result<(), BluetoothError> {
    let object_manager = zbus::fdo::ObjectManagerProxy::builder(conn)
        .destination("org.bluez")?
        .path("/")?
        .build()
        .await?;
    let objects = object_manager.get_managed_objects().await?;

    for (path, interfaces) in objects.iter() {
        if !interfaces.contains_key("org.bluez.Device1") {
            continue;
        }

        let device = Device1Proxy::builder(conn)
            .destination("org.bluez")?
            .path(path)?
            .build()
            .await?;
        if !device.connected().await? {
            continue;
        }
        if !device.address().await?.eq_ignore_ascii_case(address) {
            continue;
        }

        device.disconnect().await?;
        return Ok(());
    }

    Ok(())
}
