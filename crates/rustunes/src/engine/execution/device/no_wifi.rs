//! Wi-Fi where rustunes does not look for phones itself: everywhere but
//! Linux. It has `wifi`'s names, and refuses.
use super::{Connecting, DeviceProvider, Listed, WifiConfig};

use anyhow::{Result, bail};
use idevice::{Idevice, pairing_file::PairingFile};
use std::net::IpAddr;

pub(super) const PAIRING_RECORDS: &str = "";

/// Never made.
#[derive(Clone, Debug)]
pub(super) enum Phone {}
impl Phone {
    pub(super) fn address(&self) -> IpAddr {
        match *self {}
    }
    pub(super) fn connect(&self, _port: u16) -> Connecting<Idevice> {
        match *self {}
    }
    pub(super) fn pairing_file(&self) -> Connecting<PairingFile> {
        match *self {}
    }
}

/// Never made.
pub(super) struct Found {
    pub(super) provider: DeviceProvider,
    never: Phone,
}
impl Found {
    pub(super) fn slept(&self) -> bool {
        match self.never {}
    }
}

pub(super) async fn find(_config: &WifiConfig, _selected: Option<&str>) -> Result<Found> {
    bail!("rustunes reaches a phone over Wi-Fi on Linux only; connect it with a cable")
}
pub(super) async fn list(config: &WifiConfig) -> Result<Vec<Listed>> {
    find(config, None).await.map(|_| Vec::new())
}
pub(super) async fn list_if_searchable(_config: &WifiConfig) -> Result<Vec<Listed>> {
    Ok(Vec::new())
}
