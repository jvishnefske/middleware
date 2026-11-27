//! [`PosixNodeConfig`]: the node's own settings, parsed purely from its
//! environment by [`PosixNodeConfig::from_env`].
//!
//! | variable | default | format |
//! |----------|---------|--------|
//! | `MW_POSIX_NODE_STATE` | `/var/lib/mw-posix-node` | directory holding the payload store and the trust record (created if missing, locked while the node runs) |
//! | `MW_POSIX_NODE_NODE_ID` | from the machine id | 16 hex digits ([`crate::node_id`]) |
//! | `MW_POSIX_NODE_MACHINE_ID` | `/etc/machine-id` | path of the systemd machine id file the node id is derived from |
//! | `MW_POSIX_NODE_MEMORY_BYTES` | `1048576` (1 MiB) | a payload's largest linear memory, decimal bytes, 65536..=67108864 |
//! | `MW_POSIX_NODE_LOCAL_SERIAL` | none | path of a serial port (a USB gadget's `/dev/ttyGS0`, or a PTY slave such as `/dev/pts/N`: a port without modem lines is accepted, RTS/DTR left alone, mw-gateway RG28) served beside the gateway at 115200 baud, for `mwctl` |
//! | `MW_POSIX_NODE_FUEL_PER_CALL` | `20000000` | instructions a payload may run per call (`init`, `tick`, a message, a request), 1000000..=1000000000; the microcontrollers' default is a twentieth of this |
//! | `MW_POSIX_NODE_DRIVER` | `none` | the control-module driver ([`crate::driver`]): `none`, `kd240` (the KD240's inputs, read only), or a name the binary supplies (`app::main_with_drivers`) |
//! | `MW_POSIX_NODE_KD240_INPUTS` | none | with `kd240`: `point=chip:offset[:low]`, comma-separated ([`crate::driver::kd240::parse_inputs`]) |
//! | `MW_POSIX_NODE_ESPNOW_BRIDGE` | none (gateway off) | path of the USB↔ESP-NOW bridge's serial port (`tools/espnow-bridge`, 460800 baud): the node gateways ESP-NOW devices onto Zenoh ([`crate::espnow_gw`]) |
//! | `MW_POSIX_NODE_ESPNOW_DOWNLINK` | none | with the bridge: `app` keys broadcast to the devices, comma-separated, at most 8; `app/cmd/**` is the key and everything below it, otherwise one key |
//! | `MW_POSIX_NODE_ZENOH_SYS` | `on` | `on` or `off`: the node's own `sys/...` keys served over Zenoh at `@mw/node/<sender id>/sys/**` ([`crate::zenoh_sys`]); never read under an old name |
//! | `MW_POSIX_NODE_MDNS` | `off` | `off`, `on` (announce the address routed to the mDNS group) or a unicast IPv4 address (announce that one, and multicast from its interface): the node's `_mw-node._tcp` record on the LAN ([`crate::mdns_node`], [`MdnsMode`]); never read under an old name |
//!
//! The in-process gateway reads its own `MW_GATEWAY_*` variables
//! (`mw_gateway::GatewayConfig`; `MW_GATEWAY_SERIAL` and `MW_GATEWAY_BAUD`
//! are not used, the device is in the process) and the runner its `MW_*`
//! variables (`mw_service::Config`; `MW_ZENOH_ROUTER` is required). One
//! default differs: when `MW_GATEWAY_STATE` is unset the gateway keeps its
//! control counter in `<MW_POSIX_NODE_STATE>/gateway`
//! ([`gateway_state_dir`]), so one directory holds all of the node's
//! state.
//!
//! Unset or empty is the default; a malformed value is a
//! [`PosixNodeConfigError`] naming the variable.
//!
//! # The old names
//!
//! The crate was `mw-pi-node` until it hosted more than Raspberry Pis.
//! Each `MW_POSIX_NODE_*` variable is still read under its old name,
//! `MW_PI_NODE_*`, when the new one is unset; [`PosixNodeConfig::deprecated`]
//! lists the old names that were used, and the binary logs a warning for
//! each. Likewise, when the state directory is the default and
//! `/var/lib/mw-posix-node` does not exist but `/var/lib/mw-pi-node` does,
//! the old directory is used (and reported), so a node keeps its payload,
//! trust record and control counter across the rename. The node id's hash
//! domain did not change ([`crate::node_id::DOMAIN`]).

use std::fmt;
use std::path::{Path, PathBuf};

/// `MW_POSIX_NODE_STATE`.
pub const ENV_STATE: &str = "MW_POSIX_NODE_STATE";
/// `MW_POSIX_NODE_NODE_ID`.
pub const ENV_NODE_ID: &str = "MW_POSIX_NODE_NODE_ID";
/// `MW_POSIX_NODE_MACHINE_ID`.
pub const ENV_MACHINE_ID: &str = "MW_POSIX_NODE_MACHINE_ID";
/// `MW_POSIX_NODE_MEMORY_BYTES`.
pub const ENV_MEMORY_BYTES: &str = "MW_POSIX_NODE_MEMORY_BYTES";
/// `MW_POSIX_NODE_LOCAL_SERIAL`.
pub const ENV_LOCAL_SERIAL: &str = "MW_POSIX_NODE_LOCAL_SERIAL";
/// `MW_POSIX_NODE_FUEL_PER_CALL`.
pub const ENV_FUEL_PER_CALL: &str = "MW_POSIX_NODE_FUEL_PER_CALL";
/// Default fuel per call: twenty times the ABI's (a microcontroller's).
pub const DEFAULT_FUEL_PER_CALL: u64 = 20 * middleware::wasm_abi::FUEL_PER_CALL;
/// `MW_POSIX_NODE_DRIVER`.
pub const ENV_DRIVER: &str = "MW_POSIX_NODE_DRIVER";
/// `MW_POSIX_NODE_KD240_INPUTS`.
pub const ENV_KD240_INPUTS: &str = "MW_POSIX_NODE_KD240_INPUTS";
/// `MW_POSIX_NODE_OS_SLOTS`: the two Linux root slots, `a,b` paths.
pub const ENV_OS_SLOTS: &str = "MW_POSIX_NODE_OS_SLOTS";
/// `MW_POSIX_NODE_OS_STATE`: the device holding the A/B boot state.
pub const ENV_OS_STATE: &str = "MW_POSIX_NODE_OS_STATE";
/// `MW_POSIX_NODE_OS_CMDLINE`: where the running slot is read from.
pub const ENV_OS_CMDLINE: &str = "MW_POSIX_NODE_OS_CMDLINE";
/// `MW_POSIX_NODE_OS_REBOOT`: the command that reboots, or `none`.
pub const ENV_OS_REBOOT: &str = "MW_POSIX_NODE_OS_REBOOT";
/// The default of [`ENV_OS_CMDLINE`].
pub const DEFAULT_OS_CMDLINE: &str = "/proc/cmdline";
/// The default of [`ENV_OS_REBOOT`].
pub const DEFAULT_OS_REBOOT: &str = "systemctl --no-block reboot";

/// `MW_POSIX_NODE_ESPNOW_BRIDGE`.
pub const ENV_ESPNOW_BRIDGE: &str = "MW_POSIX_NODE_ESPNOW_BRIDGE";
/// `MW_POSIX_NODE_ESPNOW_DOWNLINK`.
pub const ENV_ESPNOW_DOWNLINK: &str = "MW_POSIX_NODE_ESPNOW_DOWNLINK";
/// `MW_POSIX_NODE_ZENOH_SYS` (no `MW_PI_NODE_` name: it is newer than the
/// rename).
pub const ENV_ZENOH_SYS: &str = "MW_POSIX_NODE_ZENOH_SYS";
/// `MW_POSIX_NODE_MDNS` (no `MW_PI_NODE_` name: it is newer than the
/// rename).
pub const ENV_MDNS: &str = "MW_POSIX_NODE_MDNS";
/// Most downlink filters.
pub const MAX_ESPNOW_DOWNLINK: usize = 8;
/// A downlink filter: its key fits an ESP-NOW frame's key.
pub type DownlinkFilter = middleware::key::KeyFilterBuf<{ middleware::espnow::MAX_KEY }>;

/// Default state directory.
pub const DEFAULT_STATE: &str = "/var/lib/mw-posix-node";
/// The default state directory before the rename, still used when it
/// exists and [`DEFAULT_STATE`] does not.
pub const LEGACY_STATE: &str = "/var/lib/mw-pi-node";
/// The variables' prefix before the rename.
pub const LEGACY_PREFIX: &str = "MW_PI_NODE_";
/// Their prefix now.
pub const PREFIX: &str = "MW_POSIX_NODE_";

/// A variable's name before the rename: `MW_POSIX_NODE_X` is `MW_PI_NODE_X`.
pub fn legacy_name(name: &str) -> String {
    match name.strip_prefix(PREFIX) {
        Some(rest) => format!("{LEGACY_PREFIX}{rest}"),
        None => name.to_owned(),
    }
}
/// Default machine id file.
pub const DEFAULT_MACHINE_ID: &str = "/etc/machine-id";
/// Default payload memory cap.
pub const DEFAULT_MEMORY_BYTES: u32 = 1024 * 1024;
/// Smallest memory cap: one 64 KiB page.
pub const MIN_MEMORY_BYTES: u32 = 64 * 1024;
/// Largest memory cap.
pub const MAX_MEMORY_BYTES: u32 = 64 * 1024 * 1024;

/// A variable whose value could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PosixNodeConfigError {
    /// The variable.
    pub var: &'static str,
    /// Its value.
    pub value: String,
    /// What is wrong with it.
    pub reason: &'static str,
}

impl fmt::Display for PosixNodeConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}={:?}: {}", self.var, self.value, self.reason)
    }
}

impl std::error::Error for PosixNodeConfigError {}

/// Where the node id comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeIdSource {
    /// `MW_POSIX_NODE_NODE_ID`, already checked.
    Configured(middleware::SenderId),
    /// Derived from the machine id file at this path.
    MachineId(PathBuf),
}

/// Whether and on which address the node announces itself on mDNS
/// (`MW_POSIX_NODE_MDNS`, [`crate::mdns_node`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MdnsMode {
    /// No announcement (the default: nothing goes on the LAN unasked).
    #[default]
    Off,
    /// Announce the local address the routing table picks for the mDNS
    /// group, re-checked as it changes (`on`).
    Auto,
    /// Announce this address, join the group and multicast on its
    /// interface. Unicast: never unspecified, loopback, multicast or
    /// broadcast.
    Pinned(std::net::Ipv4Addr),
}

impl MdnsMode {
    /// Parses `off`, `on` or a unicast IPv4 address (surrounding space
    /// ignored). Pure.
    pub fn parse(v: &str) -> Option<Self> {
        match v.trim() {
            "off" => Some(MdnsMode::Off),
            "on" => Some(MdnsMode::Auto),
            other => {
                let ip: std::net::Ipv4Addr = other.parse().ok()?;
                let unicast = !(ip.is_unspecified()
                    || ip.is_loopback()
                    || ip.is_multicast()
                    || ip.is_broadcast());
                unicast.then_some(MdnsMode::Pinned(ip))
            }
        }
    }
}

/// The node's settings (module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PosixNodeConfig {
    /// The state directory.
    pub state: PathBuf,
    /// Where the node id comes from.
    pub node_id: NodeIdSource,
    /// A payload's largest linear memory in bytes.
    pub memory_bytes: u32,
    /// A local serial port served beside the gateway.
    pub local_serial: Option<String>,
    /// Fuel per payload call.
    pub fuel_per_call: u64,
    /// The control-module driver.
    pub driver: crate::driver::DriverChoice,
    /// The USB↔ESP-NOW bridge's serial port; `None`: no ESP-NOW gateway.
    pub espnow_bridge: Option<String>,
    /// `app` filters broadcast to the ESP-NOW devices.
    pub espnow_downlink: Vec<DownlinkFilter>,
    /// Serve the node's `sys/...` keys over Zenoh ([`crate::zenoh_sys`]).
    pub zenoh_sys: bool,
    /// Announce the node on mDNS ([`crate::mdns_node`]).
    pub mdns: MdnsMode,
    /// Old names that were used: `MW_PI_NODE_*` variables, and
    /// [`LEGACY_STATE`] when it was chosen. The binary warns about each.
    pub deprecated: Vec<String>,
    /// The Linux A/B root, when its slots are configured.
    pub os: Option<OsConfig>,
}

/// The Linux A/B root's devices (`crate::os`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsConfig {
    /// The two root slots, in slot order (A, B).
    pub slots: [PathBuf; 2],
    /// The device (or file) holding the boot state's two copies.
    pub state: PathBuf,
    /// Where the running slot is read from (`mw.slot=`).
    pub cmdline: PathBuf,
    /// The reboot command; empty: no reboot (a simulation).
    pub reboot: Vec<String>,
}

impl Default for PosixNodeConfig {
    fn default() -> Self {
        PosixNodeConfig {
            state: PathBuf::from(DEFAULT_STATE),
            node_id: NodeIdSource::MachineId(PathBuf::from(DEFAULT_MACHINE_ID)),
            memory_bytes: DEFAULT_MEMORY_BYTES,
            local_serial: None,
            os: None,
            fuel_per_call: DEFAULT_FUEL_PER_CALL,
            driver: crate::driver::DriverChoice::None,
            espnow_bridge: None,
            espnow_downlink: Vec::new(),
            zenoh_sys: true,
            mdns: MdnsMode::default(),
            deprecated: Vec::new(),
        }
    }
}

impl PosixNodeConfig {
    /// Parses the variables of the module docs through `var`. Pure.
    pub fn from_env(var: &impl Fn(&str) -> Option<String>) -> Result<Self, PosixNodeConfigError> {
        let used = std::cell::RefCell::new(Vec::new());
        let set = |name: &str| var(name).filter(|v| !v.trim().is_empty());
        let get = |name: &'static str| {
            set(name).or_else(|| {
                let old = legacy_name(name);
                let v = set(&old)?;
                used.borrow_mut().push(old);
                Some(v)
            })
        };
        let err = |var: &'static str, value: &str, reason: &'static str| PosixNodeConfigError {
            var,
            value: value.to_owned(),
            reason,
        };
        let d = PosixNodeConfig::default();
        let state = get(ENV_STATE).map_or(d.state, |v| PathBuf::from(v.trim()));
        let node_id = match (get(ENV_NODE_ID), get(ENV_MACHINE_ID)) {
            (Some(v), _) => NodeIdSource::Configured(
                crate::node_id::parse_node_id(&v)
                    .map_err(|_| err(ENV_NODE_ID, &v, "not 16 hex digits (and not all zeros)"))?,
            ),
            (None, Some(path)) => NodeIdSource::MachineId(PathBuf::from(path.trim())),
            (None, None) => d.node_id,
        };
        let memory_bytes = match get(ENV_MEMORY_BYTES) {
            Some(v) => v
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (MIN_MEMORY_BYTES..=MAX_MEMORY_BYTES).contains(n))
                .ok_or_else(|| err(ENV_MEMORY_BYTES, &v, "not 65536..=67108864 bytes"))?,
            None => d.memory_bytes,
        };
        let local_serial = get(ENV_LOCAL_SERIAL).map(|v| v.trim().to_owned());
        let fuel_per_call = match set(ENV_FUEL_PER_CALL) {
            Some(v) => v
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|n| (1_000_000..=1_000_000_000).contains(n))
                .ok_or_else(|| err(ENV_FUEL_PER_CALL, &v, "not 1000000..=1000000000"))?,
            None => d.fuel_per_call,
        };
        let os = match (set(ENV_OS_SLOTS), set(ENV_OS_STATE)) {
            (None, None) => None,
            (Some(v), Some(state)) => {
                let parts: Vec<&str> = v.split(',').map(str::trim).collect();
                if parts.len() != 2 || parts.iter().any(|p| p.is_empty()) {
                    return Err(err(ENV_OS_SLOTS, &v, "not two paths, a,b"));
                }
                let reboot = match get(ENV_OS_REBOOT).map(|r| r.trim().to_owned()) {
                    None => DEFAULT_OS_REBOOT
                        .split_whitespace()
                        .map(str::to_owned)
                        .collect(),
                    Some(r) if r == "none" => Vec::new(),
                    Some(r) => r.split_whitespace().map(str::to_owned).collect(),
                };
                Some(OsConfig {
                    slots: [PathBuf::from(parts[0]), PathBuf::from(parts[1])],
                    state: PathBuf::from(state.trim()),
                    cmdline: get(ENV_OS_CMDLINE).map_or(PathBuf::from(DEFAULT_OS_CMDLINE), |c| {
                        PathBuf::from(c.trim())
                    }),
                    reboot,
                })
            }
            (Some(v), None) => {
                return Err(err(
                    ENV_OS_STATE,
                    &v,
                    "required with MW_POSIX_NODE_OS_SLOTS",
                ));
            }
            (None, Some(v)) => {
                return Err(err(
                    ENV_OS_SLOTS,
                    &v,
                    "required with MW_POSIX_NODE_OS_STATE",
                ));
            }
        };
        let inputs = set(ENV_KD240_INPUTS);
        let driver = match set(ENV_DRIVER).as_deref().map(str::trim) {
            None | Some("none") => {
                if let Some(v) = inputs {
                    return Err(err(
                        ENV_KD240_INPUTS,
                        &v,
                        "only with MW_POSIX_NODE_DRIVER=kd240",
                    ));
                }
                crate::driver::DriverChoice::None
            }
            Some("kd240") => crate::driver::DriverChoice::Kd240(match inputs {
                Some(v) => crate::driver::kd240::parse_inputs(&v).map_err(|_| {
                    err(
                        ENV_KD240_INPUTS,
                        &v,
                        "not point=chip:offset[:low], comma-separated",
                    )
                })?,
                None => Vec::new(),
            }),
            Some(name)
                if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                    && !name.is_empty() =>
            {
                crate::driver::DriverChoice::Named(name.to_owned())
            }
            Some(other) => {
                return Err(err(ENV_DRIVER, other, "not none, kd240 or a driver's name"));
            }
        };
        let espnow_bridge = get(ENV_ESPNOW_BRIDGE).map(|v| v.trim().to_owned());
        let espnow_downlink = match get(ENV_ESPNOW_DOWNLINK) {
            Some(v) => parse_downlink(&v).map_err(|reason| err(ENV_ESPNOW_DOWNLINK, &v, reason))?,
            None => Vec::new(),
        };
        let zenoh_sys = match set(ENV_ZENOH_SYS) {
            None => d.zenoh_sys,
            Some(v) => match v.trim() {
                "on" => true,
                "off" => false,
                _ => return Err(err(ENV_ZENOH_SYS, &v, "not on or off")),
            },
        };
        let mdns = match set(ENV_MDNS) {
            None => d.mdns,
            Some(v) => MdnsMode::parse(&v)
                .ok_or_else(|| err(ENV_MDNS, &v, "not off, on or a unicast IPv4 address"))?,
        };
        Ok(PosixNodeConfig {
            state,
            node_id,
            memory_bytes,
            local_serial,
            fuel_per_call,
            driver,
            espnow_bridge,
            espnow_downlink,
            zenoh_sys,
            mdns,
            deprecated: used.into_inner(),
            os,
        })
    }

    /// The default state directory, unless only the old one exists
    /// (`exists` asks the file system). A configured directory is kept.
    /// Pure.
    pub fn with_legacy_state(mut self, exists: impl Fn(&Path) -> bool) -> Self {
        let old = Path::new(LEGACY_STATE);
        if self.state == Path::new(DEFAULT_STATE) && !exists(&self.state) && exists(old) {
            self.state = old.to_path_buf();
            self.deprecated.push(LEGACY_STATE.to_owned());
        }
        self
    }

    /// [`PosixNodeConfig::from_env`] over the process environment, then
    /// [`PosixNodeConfig::with_legacy_state`] over the file system.
    pub fn from_process_env() -> Result<Self, PosixNodeConfigError> {
        Ok(Self::from_env(&|k| std::env::var(k).ok())?.with_legacy_state(|p| p.exists()))
    }
}

/// Parses `MW_POSIX_NODE_ESPNOW_DOWNLINK`: comma-separated `app` keys, a
/// trailing `/**` meaning the key and everything below it, at most
/// [`MAX_ESPNOW_DOWNLINK`]. Pure.
pub fn parse_downlink(v: &str) -> Result<Vec<DownlinkFilter>, &'static str> {
    use middleware::key::{Filter, KeyBuf};
    let mut out = Vec::new();
    for item in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (key, prefix) = match item.strip_suffix("/**") {
            Some(k) => (k, true),
            None => (item, false),
        };
        let key = KeyBuf::new(key).map_err(|_| "not a key, or longer than 64 bytes")?;
        if key.as_str() != "app" && !key.as_str().starts_with("app/") {
            return Err("only keys under app are broadcast");
        }
        out.push(if prefix {
            Filter::Prefix(key)
        } else {
            Filter::Exact(key)
        });
    }
    if out.len() > MAX_ESPNOW_DOWNLINK {
        return Err("more than 8 filters");
    }
    Ok(out)
}

/// The subdirectory of the node's state the gateway's state defaults to.
pub const GATEWAY_STATE_SUBDIR: &str = "gateway";

/// Where the in-process gateway keeps its state: `MW_GATEWAY_STATE` when
/// set (`configured`, the raw variable; the gateway checks it is
/// absolute), else `<node state>/gateway`. Pure.
pub fn gateway_state_dir(configured: Option<&str>, node_state: &Path) -> PathBuf {
    match configured.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v),
        None => node_state.join(GATEWAY_STATE_SUBDIR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use middleware::SenderId;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    #[test]
    fn pn1_defaults() {
        let c = PosixNodeConfig::from_env(&env(&[])).expect("defaults");
        assert_eq!(c, PosixNodeConfig::default());
        assert_eq!(c.state, PathBuf::from("/var/lib/mw-posix-node"));
        assert_eq!(
            c.node_id,
            NodeIdSource::MachineId(PathBuf::from("/etc/machine-id"))
        );
        assert_eq!(c.memory_bytes, 1024 * 1024);
        assert_eq!(c.local_serial, None);
        // Empty is unset.
        let c = PosixNodeConfig::from_env(&env(&[(ENV_STATE, ""), (ENV_MEMORY_BYTES, " ")]))
            .expect("empty");
        assert_eq!(c, PosixNodeConfig::default());
    }

    #[test]
    fn pn1_parses_every_variable() {
        let c = PosixNodeConfig::from_env(&env(&[
            (ENV_STATE, "/srv/node"),
            (ENV_MACHINE_ID, "/run/machine-id"),
            (ENV_MEMORY_BYTES, "65536"),
            (ENV_LOCAL_SERIAL, "/dev/ttyGS0"),
        ]))
        .expect("config");
        assert_eq!(c.state, PathBuf::from("/srv/node"));
        assert_eq!(
            c.node_id,
            NodeIdSource::MachineId(PathBuf::from("/run/machine-id"))
        );
        assert_eq!(c.memory_bytes, 65536);
        assert_eq!(c.local_serial.as_deref(), Some("/dev/ttyGS0"));
        // A configured node id wins over the machine id file.
        let c = PosixNodeConfig::from_env(&env(&[
            (ENV_NODE_ID, "00000000000000ff"),
            (ENV_MACHINE_ID, "/run/machine-id"),
            (ENV_MEMORY_BYTES, "67108864"),
        ]))
        .expect("config");
        assert_eq!(
            c.node_id,
            NodeIdSource::Configured(SenderId([0, 0, 0, 0, 0, 0, 0, 0xff]))
        );
        assert_eq!(c.memory_bytes, 64 * 1024 * 1024);
    }

    #[test]
    fn pn1_the_gateway_state_defaults_under_the_node_state() {
        let node = Path::new("/var/lib/mw-posix-node");
        assert_eq!(
            gateway_state_dir(None, node),
            PathBuf::from("/var/lib/mw-posix-node/gateway")
        );
        assert_eq!(
            gateway_state_dir(Some(" "), node),
            PathBuf::from("/var/lib/mw-posix-node/gateway")
        );
        assert_eq!(
            gateway_state_dir(Some("/srv/gw"), node),
            PathBuf::from("/srv/gw")
        );
    }

    #[test]
    fn pn1_malformed_values_name_the_variable() {
        for (var, value) in [
            (ENV_NODE_ID, "xyz"),
            (ENV_NODE_ID, "0000000000000000"),
            (ENV_MEMORY_BYTES, "65535"),
            (ENV_MEMORY_BYTES, "67108865"),
            (ENV_MEMORY_BYTES, "1MiB"),
        ] {
            let e = PosixNodeConfig::from_env(&env(&[(var, value)])).expect_err(value);
            assert_eq!(e.var, var);
            assert_eq!(e.value, value);
            assert!(e.to_string().starts_with(var), "{e}");
        }
    }

    #[test]
    fn pn1_the_old_names_still_work_and_are_reported() {
        let c = PosixNodeConfig::from_env(&env(&[
            ("MW_PI_NODE_STATE", "/srv/old"),
            ("MW_PI_NODE_MEMORY_BYTES", "131072"),
            (ENV_LOCAL_SERIAL, "/dev/ttyGS0"),
            ("MW_PI_NODE_LOCAL_SERIAL", "/dev/ignored"),
        ]))
        .expect("old names");
        assert_eq!(c.state, PathBuf::from("/srv/old"));
        assert_eq!(c.memory_bytes, 131072);
        // The new name wins, and only old names actually used are reported.
        assert_eq!(c.local_serial.as_deref(), Some("/dev/ttyGS0"));
        assert_eq!(
            c.deprecated,
            ["MW_PI_NODE_STATE", "MW_PI_NODE_MEMORY_BYTES"]
        );
        assert!(
            PosixNodeConfig::from_env(&env(&[]))
                .unwrap()
                .deprecated
                .is_empty()
        );
        // An old name's bad value is still refused.
        assert!(PosixNodeConfig::from_env(&env(&[("MW_PI_NODE_MEMORY_BYTES", "7")])).is_err());
        assert_eq!(legacy_name(ENV_NODE_ID), "MW_PI_NODE_NODE_ID");
    }

    #[test]
    fn pn1_an_existing_old_state_directory_is_kept() {
        let d = PosixNodeConfig::default();
        let only_old = |p: &Path| p == Path::new(LEGACY_STATE);
        let c = d.clone().with_legacy_state(only_old);
        assert_eq!(c.state, PathBuf::from(LEGACY_STATE));
        assert_eq!(c.deprecated, [LEGACY_STATE]);
        let both = |_: &Path| true;
        assert_eq!(
            d.clone().with_legacy_state(both).state,
            PathBuf::from(DEFAULT_STATE)
        );
        let neither = |_: &Path| false;
        assert_eq!(
            d.clone().with_legacy_state(neither).state,
            PathBuf::from(DEFAULT_STATE)
        );
        let configured = PosixNodeConfig {
            state: PathBuf::from("/srv/x"),
            ..d
        };
        assert_eq!(
            configured.with_legacy_state(only_old).state,
            PathBuf::from("/srv/x")
        );
    }

    #[test]
    fn pn19_the_driver_is_chosen_by_name() {
        use crate::driver::DriverChoice;
        assert_eq!(
            PosixNodeConfig::from_env(&env(&[])).unwrap().driver,
            DriverChoice::None
        );
        assert_eq!(
            PosixNodeConfig::from_env(&env(&[(ENV_DRIVER, "emco-sim")]))
                .unwrap()
                .driver,
            DriverChoice::Named("emco-sim".into())
        );
        let c = PosixNodeConfig::from_env(&env(&[
            (ENV_DRIVER, "kd240"),
            (ENV_KD240_INPUTS, "x_home=gpiochip2:12:low"),
        ]))
        .unwrap();
        let DriverChoice::Kd240(lines) = c.driver else {
            panic!()
        };
        assert_eq!(
            (
                lines[0].point.as_str(),
                lines[0].offset,
                lines[0].active_low
            ),
            ("x_home", 12, true)
        );
        for (pairs, var) in [
            (&[(ENV_DRIVER, "Bad_Name")][..], ENV_DRIVER),
            (
                &[(ENV_DRIVER, "kd240"), (ENV_KD240_INPUTS, "nonsense")][..],
                ENV_KD240_INPUTS,
            ),
            (&[(ENV_KD240_INPUTS, "x=c:1")][..], ENV_KD240_INPUTS),
        ] {
            assert_eq!(PosixNodeConfig::from_env(&env(pairs)).unwrap_err().var, var);
        }
    }

    #[test]
    fn eg11_espnow_defaults_off() {
        let c = PosixNodeConfig::from_env(&env(&[])).unwrap();
        assert_eq!((c.espnow_bridge, c.espnow_downlink), (None, Vec::new()));
        let c =
            PosixNodeConfig::from_env(&env(&[(ENV_ESPNOW_BRIDGE, " "), (ENV_ESPNOW_DOWNLINK, "")]))
                .unwrap();
        assert_eq!(c, PosixNodeConfig::default());
    }

    #[test]
    fn eg11_parses() {
        use middleware::key::{Filter, KeyBuf};
        let c = PosixNodeConfig::from_env(&env(&[
            (ENV_ESPNOW_BRIDGE, "/dev/ttyUSB0"),
            (ENV_ESPNOW_DOWNLINK, "app/cmd/**, app/time"),
        ]))
        .unwrap();
        assert_eq!(c.espnow_bridge.as_deref(), Some("/dev/ttyUSB0"));
        assert_eq!(
            c.espnow_downlink,
            [
                Filter::Prefix(KeyBuf::new("app/cmd").unwrap()),
                Filter::Exact(KeyBuf::new("app/time").unwrap())
            ]
        );
        assert_eq!(
            parse_downlink("app/**").unwrap(),
            [Filter::Prefix(KeyBuf::new("app").unwrap())]
        );
        // The old prefix is read too.
        let c = PosixNodeConfig::from_env(&env(&[("MW_PI_NODE_ESPNOW_BRIDGE", "/dev/ttyUSB1")]))
            .unwrap();
        assert_eq!(c.espnow_bridge.as_deref(), Some("/dev/ttyUSB1"));
        assert_eq!(c.deprecated, ["MW_PI_NODE_ESPNOW_BRIDGE"]);
    }

    #[test]
    fn eg11_bad_downlink_names_the_variable() {
        let nine = ["app/a"; 9].join(",");
        for bad in [
            "sys/info",
            "disc/**",
            "apple",
            "app//x",
            "app/*",
            nine.as_str(),
        ] {
            let e = PosixNodeConfig::from_env(&env(&[(ENV_ESPNOW_DOWNLINK, bad)])).expect_err(bad);
            assert_eq!(e.var, ENV_ESPNOW_DOWNLINK, "{bad}");
            assert_eq!(e.value, bad);
        }
    }

    #[test]
    fn pn1_fuel_per_call_has_a_linux_default_and_bounds() {
        let d = PosixNodeConfig::from_env(&env(&[])).unwrap();
        assert_eq!(d.fuel_per_call, 20 * middleware::wasm_abi::FUEL_PER_CALL);
        let c = PosixNodeConfig::from_env(&env(&[(ENV_FUEL_PER_CALL, "5000000")])).unwrap();
        assert_eq!(c.fuel_per_call, 5_000_000);
        for bad in ["999999", "2000000000", "lots"] {
            assert_eq!(
                PosixNodeConfig::from_env(&env(&[(ENV_FUEL_PER_CALL, bad)]))
                    .unwrap_err()
                    .var,
                ENV_FUEL_PER_CALL
            );
        }
        assert_eq!(crate::limits(1 << 20).fuel_per_call, DEFAULT_FUEL_PER_CALL);
        assert_eq!(
            crate::limits(1 << 20).max_subscriptions as usize,
            middleware::wasm_abi::SLOT_MAX
        );
    }

    #[test]
    fn pn26_zenoh_sys_defaults_on() {
        assert!(PosixNodeConfig::default().zenoh_sys);
        assert!(PosixNodeConfig::from_env(&env(&[])).unwrap().zenoh_sys);
        assert!(
            PosixNodeConfig::from_env(&env(&[(ENV_ZENOH_SYS, " ")]))
                .unwrap()
                .zenoh_sys
        );
        assert!(
            PosixNodeConfig::from_env(&env(&[(ENV_ZENOH_SYS, "on")]))
                .unwrap()
                .zenoh_sys
        );
        assert!(
            !PosixNodeConfig::from_env(&env(&[(ENV_ZENOH_SYS, "off")]))
                .unwrap()
                .zenoh_sys
        );
        assert!(
            !PosixNodeConfig::from_env(&env(&[(ENV_ZENOH_SYS, " off ")]))
                .unwrap()
                .zenoh_sys
        );
    }

    #[test]
    fn pn26_zenoh_sys_rejects_anything_else_and_has_no_old_name() {
        for bad in ["yes", "1", "true", "OFF", "of"] {
            let e = PosixNodeConfig::from_env(&env(&[(ENV_ZENOH_SYS, bad)])).expect_err(bad);
            assert_eq!(e.var, ENV_ZENOH_SYS, "{bad}");
            assert_eq!(e.value, bad);
        }
        // A new variable: never read under the pre-rename prefix.
        let c = PosixNodeConfig::from_env(&env(&[("MW_PI_NODE_ZENOH_SYS", "off")])).unwrap();
        assert!(c.zenoh_sys);
        assert!(c.deprecated.is_empty());
    }

    fn mdns(v: &str) -> Result<MdnsMode, PosixNodeConfigError> {
        PosixNodeConfig::from_env(&env(&[(ENV_MDNS, v)])).map(|c| c.mdns)
    }

    #[test]
    fn d27_mdns_defaults_off() {
        assert_eq!(MdnsMode::default(), MdnsMode::Off);
        assert_eq!(PosixNodeConfig::default().mdns, MdnsMode::Off);
        assert_eq!(
            PosixNodeConfig::from_env(&env(&[])).unwrap().mdns,
            MdnsMode::Off
        );
        assert_eq!(mdns(""), Ok(MdnsMode::Off));
        assert_eq!(mdns("  "), Ok(MdnsMode::Off));
    }

    #[test]
    fn d27_mdns_parses_off_on_and_an_address() {
        use std::net::Ipv4Addr;
        assert_eq!(mdns("off"), Ok(MdnsMode::Off));
        assert_eq!(mdns("on"), Ok(MdnsMode::Auto));
        assert_eq!(mdns(" on "), Ok(MdnsMode::Auto));
        assert_eq!(
            mdns("192.168.1.20"),
            Ok(MdnsMode::Pinned(Ipv4Addr::new(192, 168, 1, 20)))
        );
        assert_eq!(
            mdns(" 10.0.0.2 "),
            Ok(MdnsMode::Pinned(Ipv4Addr::new(10, 0, 0, 2)))
        );
        assert_eq!(
            mdns("169.254.3.4"),
            Ok(MdnsMode::Pinned(Ipv4Addr::new(169, 254, 3, 4)))
        );
    }

    #[test]
    fn d27_mdns_rejects_loopback_unspecified_multicast_and_words() {
        for bad in [
            "0.0.0.0",
            "127.0.0.1",
            "127.1.2.3",
            "224.0.0.251",
            "239.1.1.1",
            "255.255.255.255",
            "yes",
            "ON",
            "true",
            "1",
            "eth0",
            "::1",
            "fe80::1",
            "192.168.1",
            "192.168.1.20:5353",
        ] {
            let e = mdns(bad).expect_err(bad);
            assert_eq!(e.var, ENV_MDNS, "{bad}");
            assert_eq!(e.value, bad);
            assert!(e.to_string().starts_with("MW_POSIX_NODE_MDNS="), "{e}");
        }
    }

    #[test]
    fn d27_mdns_has_no_old_name() {
        let c = PosixNodeConfig::from_env(&env(&[("MW_PI_NODE_MDNS", "on")])).unwrap();
        assert_eq!(c.mdns, MdnsMode::Off);
        assert!(c.deprecated.is_empty());
    }

    #[test]
    fn os_root_is_configured_by_its_slots_and_state_together() {
        let c = PosixNodeConfig::from_env(&env(&[
            (ENV_OS_SLOTS, "/dev/a,/dev/b"),
            (ENV_OS_STATE, "/dev/card"),
        ]))
        .unwrap();
        let os = c.os.expect("configured");
        assert_eq!(os.slots, [PathBuf::from("/dev/a"), PathBuf::from("/dev/b")]);
        assert_eq!(os.state, PathBuf::from("/dev/card"));
        assert_eq!(os.cmdline, PathBuf::from(DEFAULT_OS_CMDLINE));
        assert_eq!(os.reboot, ["systemctl", "--no-block", "reboot"]);
        let none = PosixNodeConfig::from_env(&env(&[
            (ENV_OS_SLOTS, "/dev/a,/dev/b"),
            (ENV_OS_STATE, "/dev/card"),
            (ENV_OS_REBOOT, "none"),
        ]))
        .unwrap();
        assert!(none.os.unwrap().reboot.is_empty());
        assert!(PosixNodeConfig::default().os.is_none());
    }

    #[test]
    fn os_root_refuses_a_half_configuration_and_a_bad_slot_list() {
        let only_slots =
            PosixNodeConfig::from_env(&env(&[(ENV_OS_SLOTS, "/dev/a,/dev/b")])).expect_err("state");
        assert_eq!(only_slots.var, ENV_OS_STATE);
        let only_state =
            PosixNodeConfig::from_env(&env(&[(ENV_OS_STATE, "/dev/card")])).expect_err("slots");
        assert_eq!(only_state.var, ENV_OS_SLOTS);
        let three = PosixNodeConfig::from_env(&env(&[
            (ENV_OS_SLOTS, "/dev/a,/dev/b,/dev/c"),
            (ENV_OS_STATE, "/dev/card"),
        ]))
        .expect_err("three");
        assert_eq!(three.var, ENV_OS_SLOTS);
    }
}
