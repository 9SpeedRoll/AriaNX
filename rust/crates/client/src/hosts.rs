//! File-backed host operations shared by platform front ends.
//! Run connection and PIN exchange methods off the application thread.
use crate::address::Address;
use crate::control::{Connected, Endpoint, Interruptible, Result};
use crate::credentials;
use crate::desktop::Desktop;
use crate::pair::Cancellation;
use artemis_host::App;
use artemis_library::{Host, HostLibrary};
use artemis_settings::{ProfileStore, Settings};
use std::path::{Path, PathBuf};

pub struct Library {
    home: PathBuf,
    pub settings: Settings,
    pub hosts: HostLibrary,
    pub profiles: ProfileStore,
}

impl Library {
    pub fn open(home: impl AsRef<Path>) -> Result<Self> {
        let home = home.as_ref().to_owned();
        let settings = Settings::load(&home)?;
        let hosts = HostLibrary::from_settings(&settings)?;
        let profiles = ProfileStore::load(&home)?;
        Ok(Self {
            home,
            settings,
            hosts,
            profiles,
        })
    }

    fn commit_hosts(&mut self, hosts: HostLibrary) -> Result<()> {
        let mut next = self.settings.clone();
        hosts.write_to(&mut next)?;
        next.save(&self.home)?;
        self.settings = next;
        self.hosts = hosts;
        Ok(())
    }

    pub fn remember(&mut self, host: Host) -> Result<usize> {
        let mut hosts = self.hosts.clone();
        let index = hosts
            .upsert(host)
            .ok_or("Invalid or conflicting host address or identity")?;
        self.commit_hosts(hosts)?;
        Ok(index)
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn rename(&mut self, index: usize, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err("Invalid host name".into());
        }
        let mut next = self.settings.clone();
        // Serialized rows carry the stable credential ID even for legacy hosts.
        // Editing this row never goes through untrusted discovery merge logic.
        self.hosts.write_to(&mut next)?;
        let row = next.hosts.get_mut(index).ok_or("Unknown host")?;
        row["hostname"] = name.into();
        self.commit_hosts(HostLibrary::from_settings(&next)?)
    }

    /// Forget the saved row and favorites. Keep pins and profile data intact.
    pub fn forget(&mut self, index: usize) -> Result<()> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        let mut next = self.hosts.clone();
        if !next.remove(host) {
            return Err("Unknown host".into());
        }
        self.commit_hosts(next)
    }

    pub fn rename_profile(&mut self, id: &str, name: &str) -> Result<()> {
        let mut next = self.profiles.clone();
        if name.chars().any(char::is_control) || !next.rename(id, name.trim()) {
            return Err("Invalid profile name or ID".into());
        }
        next.save(&self.home)?;
        self.profiles = next;
        Ok(())
    }

    pub fn delete_profile(&mut self, id: &str) -> Result<()> {
        let mut next = self.profiles.clone();
        if !next.remove(id) {
            return Err("Unknown profile".into());
        }
        next.save(&self.home)?;
        self.profiles = next;
        Ok(())
    }

    pub fn favorite(&mut self, index: usize, app: &App, on: bool) -> Result<()> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        let mut hosts = self.hosts.clone();
        if !hosts.set_favorite(host, app, on) {
            return Err("Unknown host".into());
        }
        self.commit_hosts(hosts)
    }

    pub fn select_profile(&mut self, index: usize, profile: Option<&str>) -> Result<()> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        if profile.is_some_and(|id| self.profiles.get(id).is_none()) {
            return Err("Unknown profile".into());
        }
        let mut next = self.profiles.clone();
        next.select_for_host(host.profile_key(""), profile.unwrap_or_default());
        next.save(&self.home)?;
        self.profiles = next;
        Ok(())
    }

    pub fn target(&self, index: usize) -> Result<Target> {
        let host = self.hosts.list().get(index).ok_or("Unknown host")?;
        // Neither host-controlled names nor addresses are path components.
        let dir = self.home.join("key").join(host.credential_id());
        Ok(Target {
            host: host.clone(),
            dir,
        })
    }
}

pub struct Target {
    host: Host,
    dir: PathBuf,
}

pub struct Applications {
    pub host: Connected<Desktop>,
    pub apps: Vec<App>,
}

impl Target {
    pub fn has_pin(&self) -> Result<bool> {
        Ok(self.dir.join("server.der").try_exists()?)
    }

    /// Try saved addresses in priority order. A pin is mandatory for every
    /// attempt. Explicit VPN peers require a lease before using this method.
    pub fn applications(&self) -> Result<Applications> {
        self.applications_cancellable(&Cancellation::default())
    }

    pub fn applications_cancellable(&self, cancel: &Cancellation) -> Result<Applications> {
        let host = self.connect_cancellable(cancel)?;
        Ok(Applications {
            apps: host.apps_cancellable(cancel)?,
            host,
        })
    }

    pub(crate) fn connect_cancellable(&self, cancel: &Cancellation) -> Result<Connected<Desktop>> {
        cancel.check()?;
        let identity = credentials::load(&self.dir)?;
        let pin = credentials::load_pin(&self.dir)?;
        let authenticated = Desktop::paired(identity.cert_pem(), identity.key_pem(), &pin)?;
        let mut last_error = None;
        for address in self.host.connection_addresses() {
            cancel.check()?;
            let Ok(address) = address.parse::<Address>() else {
                continue;
            };
            match Endpoint::direct(address).connect_cancellable(authenticated.clone(), cancel) {
                Ok(host) => return Ok(host),
                Err(err) => last_error = Some(err),
            }
        }
        Err(last_error.unwrap_or_else(|| "No usable host address".into()))
    }

    pub fn pair(&self, pin: &str, cancel: Cancellation) -> Result<()> {
        self.pair_inner(pin, cancel, false)
    }

    /// Only call after an explicit user request to replace an existing pin.
    pub fn pair_again(&self, pin: &str, cancel: Cancellation) -> Result<()> {
        self.pair_inner(pin, cancel, true)
    }

    fn pair_inner(&self, pin: &str, cancel: Cancellation, renew: bool) -> Result<()> {
        cancel.check()?;
        let endpoint = Endpoint::direct(self.host.preferred_address().parse()?);
        let identity = if renew {
            credentials::for_pairing(&self.dir)?
        } else {
            credentials::load_or_create(&self.dir)?
        };
        let peer = endpoint.pair(&Desktop::plain(), &identity, pin, cancel, |der| {
            Desktop::paired(identity.cert_pem(), identity.key_pem(), der)
        })?;
        credentials::save_pin(&self.dir, &peer)
    }
}

pub fn lookup(address: Address) -> Result<Host> {
    lookup_cancellable(address, &Default::default())
}

pub fn lookup_cancellable(address: Address, cancel: &Cancellation) -> Result<Host> {
    let endpoint = Endpoint::direct(address);
    let info = endpoint.probe(&Interruptible(&Desktop::plain(), cancel))?;
    let mut host = Host {
        hostname: info.hostname,
        mac: info.mac,
        ..Host::default()
    };
    let label = if endpoint.address.is_remote() {
        "Remote"
    } else {
        "Local"
    };
    host.add_endpoint(label, &endpoint.address.to_string());
    Ok(host)
}
