//! The channel→wire-key binding: the one thing that differs between the
//! C5 bench rig and the C6 mesh rung.
//!
//! A middleware payload declares *channel names* in its `mw.channels`
//! section and is bound to *wire keys* at load time by a
//! `middleware::loader::binding::Binding` record. The record is **separate
//! from the image**: `mwctl bind` writes it onto the node and it applies at
//! the payload's next start. So the same `payload.wasm` — the same bytes,
//! the same SHA-256, the same golden — runs on both rungs, and only the
//! binding record changes. That is why `golden/robot.toml` applies
//! unchanged at C6, and why the C6 evidence record carries the same
//! `payload_wasm_sha256` as the C5 one for the same parameter set.
//!
//! # Why C6 keys live under `app/`
//!
//! On the mesh the plant loop does not reach the payload over a serial
//! link; it publishes onto the cluster and the node's gateway bridges the
//! keys through. That bridge is narrow by design: `gateway::bridge`'s
//! `uplink` keeps `sys/log`, handles `disc/<kind>` beacons, publishes keys
//! **below `app/`** to the cluster, and refuses everything else as
//! `Refusal::NotBridged`. The committed C5 keys (`robot/pose`,
//! `robot/goal`, `robot/wheels`) are not under `app/`, so over the mesh
//! they would not be bridged at all — the plant loop would publish into
//! nothing and never see a wheels message.
//!
//! [`Binding::mesh`] therefore prefixes each committed key with
//! [`MESH_PREFIX`]. The node maps a device `app/<rest>` onto the cluster's
//! `app/<rest>` when no namespace is configured (`KeyMap::flat`), so the
//! cluster keys are `app/robot/pose`, `app/robot/goal` and
//! `app/robot/wheels`, and `MW_GATEWAY_DOWNLINK` names the first two so
//! the gateway subscribes to them and delivers them to the payload.

use aluda_lower::payload_gen::CHANNEL_KEYS;

/// The only key space the node's gateway bridges onto the mesh (module
/// docs). Pinned against `gateway::bridge`'s `APP` by
/// `mesh_binding_is_the_committed_map_under_app`.
pub const MESH_PREFIX: &str = "app";

/// A channel→wire-key map for one rung.
///
/// Field order and the three channel names follow
/// `aluda_lower::payload_gen::CHANNEL_KEYS`, which is also the order
/// [`Binding::specs`] hands to `mwctl bind`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pose: String,
    goal: String,
    wheels: String,
}

/// The committed key of `channel` in `CHANNEL_KEYS`.
///
/// Total by construction: a channel name absent from `CHANNEL_KEYS` would
/// be drift between this crate and `aluda-lower`, and
/// `binding_tracks_the_committed_channel_keys` fails on it rather than
/// letting a silent fallback through.
fn committed(channel: &str) -> &'static str {
    CHANNEL_KEYS
        .iter()
        .find(|(c, _)| *c == channel)
        .map_or(channel_fallback(channel), |(_, key)| *key)
}

/// What [`committed`] returns for a channel `CHANNEL_KEYS` does not name:
/// a key that is obviously wrong rather than a plausible one, so the test
/// that pins the map fails loudly instead of subtly.
const fn channel_fallback(_channel: &str) -> &'static str {
    "unbound/channel"
}

impl Binding {
    /// The committed map (`CHANNEL_KEYS`): the keys `binding.bin` records,
    /// SIL binds in process, and the C5 rig binds over the PTY.
    #[must_use]
    pub fn local() -> Self {
        Binding {
            pose: committed("pose").to_owned(),
            goal: committed("goal").to_owned(),
            wheels: committed("wheels").to_owned(),
        }
    }

    /// The same channels under [`MESH_PREFIX`], the C6 map (module docs).
    #[must_use]
    pub fn mesh() -> Self {
        let under = |key: &str| format!("{MESH_PREFIX}/{key}");
        Binding {
            pose: under(committed("pose")),
            goal: under(committed("goal")),
            wheels: under(committed("wheels")),
        }
    }

    /// The `pose` channel's wire key (plant → payload, 24 bytes).
    #[must_use]
    pub fn pose(&self) -> &str {
        &self.pose
    }

    /// The `goal` channel's wire key (plant → payload, 16 bytes).
    #[must_use]
    pub fn goal(&self) -> &str {
        &self.goal
    }

    /// The `wheels` channel's wire key (payload → plant, 16 bytes).
    #[must_use]
    pub fn wheels(&self) -> &str {
        &self.wheels
    }

    /// `channel=key:<key>` specs in `CHANNEL_KEYS` order, as `mwctl bind`
    /// takes them.
    #[must_use]
    pub fn specs(&self) -> Vec<String> {
        self.pairs()
            .iter()
            .map(|(channel, key)| format!("{channel}=key:{key}"))
            .collect()
    }

    /// The (channel, key) pairs in `CHANNEL_KEYS` order.
    #[must_use]
    pub fn pairs(&self) -> [(&str, &str); 3] {
        [
            ("pose", self.pose.as_str()),
            ("goal", self.goal.as_str()),
            ("wheels", self.wheels.as_str()),
        ]
    }

    /// The comma-separated `MW_GATEWAY_DOWNLINK` value a node needs so its
    /// gateway subscribes to the cluster keys the plant publishes (`pose`
    /// and `goal`; `wheels` travels the other way and is uplinked).
    ///
    /// At most 8 filters are accepted (`gateway::config`); this is two.
    #[must_use]
    pub fn downlink_filters(&self) -> String {
        format!("{},{}", self.pose, self.goal)
    }
}
