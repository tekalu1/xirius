//! This device's one endpoint, shared by its host side and the side that operates hosts.
//!
//! A relay keeps one registration per key and drops the older one when the same key connects
//! again, so two endpoints with this device's key would cut each other off. One [`Device`] per
//! computer holds the key and the endpoint; [`Device::host`] and [`Device::guest`] use it.

use std::{fmt, net::SocketAddr, sync::Arc};

use iroh::{Endpoint, EndpointAddr, PublicKey};

use crate::{
    guest::Guest,
    host::{Gate, Host, Shared},
    net::{self, LinkError, Options, Settings},
    store::{DirLock, Store, clean_name},
};

/// This device on the remote link: its key, its endpoint, and the folder held for this
/// process.
pub struct Device {
    endpoint: Endpoint,
    host: Host,
    guest: Guest,
    lock: Arc<DirLock>,
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Device")
            .field("id", &self.endpoint.id().fmt_short().to_string())
            .finish_non_exhaustive()
    }
}

impl Device {
    /// Opens the endpoint: the folder and the key are made the first time, and accepting is as
    /// it was last saved. Asked only once this computer uses the remote link
    /// ([`Store::kept`], or the person asking for it now); until then nothing is made.
    ///
    /// Another Xirius (or another `Device`) holds the folder: [`LinkError::InUse`] before the
    /// key, the lists or any socket is touched.
    ///
    /// `name` is this device's name, shown on the devices it pairs with.
    pub async fn start(
        settings: &Settings,
        store: Store,
        name: &str,
        options: Options,
    ) -> Result<Device, LinkError> {
        let lock = Arc::new(store.lock()?.ok_or(LinkError::InUse)?);
        let key = store.device_key_or_create()?;
        let allowed = store.allowed()?;
        let hosts = store.hosts()?;
        let shared = Arc::new(Shared::new(allowed));
        let endpoint = net::bind(
            settings,
            &options,
            key,
            Vec::new(),
            Some(Gate(shared.clone())),
        )
        .await?;
        let name = clean_name(name);
        let host = Host::new(
            endpoint.clone(),
            shared,
            store.clone(),
            options.clone(),
            name.clone(),
            settings.code_relay(),
            lock.clone(),
        );
        // Registered devices may connect again if the person let them last time
        // ([`Host::save_accepting`]); the code is never kept.
        if store.accepting() {
            host.set_accepting(true);
        }
        let guest = Guest::new(endpoint.clone(), store, hosts, options, name, lock.clone());
        Ok(Device {
            endpoint,
            host,
            guest,
            lock,
        })
    }

    /// This device's key.
    pub fn id(&self) -> PublicKey {
        self.endpoint.id()
    }

    /// Where this device can be reached now.
    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    /// The sockets the endpoint listens on (127.0.0.1 with [`Settings::loopback`]).
    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        self.endpoint.bound_sockets()
    }

    /// Being operated: accepting, pairing codes, registered devices.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Operating hosts: pairing with them and linking to them.
    pub fn guest(&self) -> &Guest {
        &self.guest
    }

    /// Closes every link, both ways, and the endpoint, and lets go of the folder.
    pub async fn close(&self) {
        self.host.shut_down();
        self.endpoint.close().await;
        self.lock.release();
    }
}
