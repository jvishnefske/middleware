//! The node's own `sys/*` keys over Zenoh.
//!
//! `mwctl --zenoh <endpoint> --node <id>` and the HIL discovery ask the board
//! itself (`sys/info`, addressed to the node id), as they ask an RT1050 that
//! serves those keys natively. A posix-node serves them through its gateway:
//! this module declares one responder per allowed key under the node's own
//! id and forwards each request to the device the way `gw/sys` does, under
//! the gateway's rules (`SysAllow`: only the allowlisted keys, by default
//! `sys/info`, `sys/log` and `sys/manifest`).
//!
//! Three groups go straight to the controller instead, as requests off the
//! mesh (`crate::controller::Via::Mesh`), each with its own gate there:
//!
//! * the enrolment keys (`sys/cert/...`, a certificate chain) and, on a
//!   node with a Linux A/B root, the root's keys (`sys/os/...`,
//!   [`OS_KEYS`]: 64 KiB chunks), because their bodies do not fit a serial
//!   frame (1 KiB). The controller wants a signed control (`reboot`,
//!   `confirm`, `abort`) and the root-signed cert at `commit` on a claimed
//!   node (posix-node `os.rs`);
//! * the deploy keys ([`DEPLOY_KEYS`]: the payload transfer and the
//!   payload's lifecycle), because the gateway's updater gate cannot admit
//!   them at all. A Zenoh query carries no authenticated principal
//!   (`src/zenoh.rs`), and `gateway::update::UpdateGate::admit` refuses
//!   any `sys/loader/*` or `sys/payload/start|stop` whose caller is not a
//!   known updater — so forwarding them through `gw/sys` is `Denied`
//!   whatever the allowlist and the updaters say. The node gates them on
//!   its own pinned key instead: a signed `start`/`stop` and a signed
//!   bind, verified against the key the node itself pinned, which is the
//!   stronger check anyway (`crate::controller::Controller::gate_control`).
//!
//! `sys/trust/claim` is deliberately not among them: claiming is for the
//! local serial port or the machine's own accept ([`crate::provision`]),
//! never for the mesh.

use std::time::Duration;

use crate::shell::{DIRECT_WAIT, DirectHandle};
use middleware::Key;
use middleware::loader::keys as loader_keys;
use middleware::os_ab::wire::{CHUNK_LEN, keys as os_keys};
use middleware::transport::{Handler, HandlerError, Request, Responder};
use middleware::zenoh::{ZenohError, ZenohTransport};
use mw_gateway::SysForward;
use mw_gateway::shell::SYS_ANSWER_MAX;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

/// The most a request may carry: the key and a body.
const REQUEST_MAX: usize = 4096;
/// The most a `sys/os/...` request carries: a chunk, `[offset][data]`.
const OS_REQUEST_MAX: usize = 4 + CHUNK_LEN;
/// The longest a direct request waits for the controller, whatever the
/// caller's deadline: a `commit` reads the written slot back to hash it
/// (a few GB from a USB stick).
const DIRECT_WAIT_MAX: Duration = Duration::from_secs(15 * 60);

/// The Linux A/B root's keys: served per node when the node has a root
/// (`MW_POSIX_NODE_OS_*`), beside the gateway's allowlist.
pub const OS_KEYS: [Key<'static>; 7] = os_keys::ALL;

/// The native payload's keys ([`middleware::native`]): served per node when
/// the node takes native payloads (`MW_POSIX_NODE_NATIVE=1`). They go
/// straight to the controller, which gates every one of them on the pinned
/// key (`crate::native`): the transfer's chunks are 64 KiB, and a Zenoh
/// query names no principal the gateway could admit.
pub const NATIVE_KEYS: [Key<'static>; 6] = middleware::native::keys::ALL;

/// The deploy keys: the payload transfer and the payload's lifecycle,
/// served per node whatever the gateway's allowlist holds (the module
/// docs say why; [`crate::app`] serves them).
pub const DEPLOY_KEYS: [Key<'static>; 6] = [
    loader_keys::BEGIN,
    loader_keys::CHUNK,
    loader_keys::COMMIT,
    loader_keys::BIND,
    loader_keys::START,
    loader_keys::STOP,
];

/// Whether `key` goes straight to the controller rather than through the
/// gateway's serial frame: the enrolment and root keys (bodies larger than
/// a frame), the deploy keys ([`DEPLOY_KEYS`], which the gateway's updater
/// gate can never admit over Zenoh) and the provisioning keys
/// ([`crate::provision`]), because `gw/sys` classifies everything under
/// `sys/trust/` as `Never` and would refuse to forward a propose, and
/// because the node's own record (`sys/node/status`, outside
/// `sys/trust/`) is the node's to answer.
fn is_direct(key: &str) -> bool {
    key.starts_with("sys/cert/")
        || key.starts_with("sys/os/")
        || key.starts_with(middleware::native::PREFIX)
        || DEPLOY_KEYS.iter().any(|k| k.as_str() == key)
        || key == crate::provision::PROPOSE
        || key == crate::provision::STATUS
}

/// The scratch a responder for `key` needs: the request and the answer.
/// Only the root's chunks need more than [`REQUEST_MAX`]; a payload chunk
/// is `[offset u32][≤CHUNK_MAX]` with `CHUNK_MAX` 512 bytes, which fits
/// the small scratch many times over (the test below pins that).
fn scratch_len(key: &str) -> usize {
    let request = if key.starts_with("sys/os/") || key.starts_with(middleware::native::PREFIX) {
        OS_REQUEST_MAX
    } else {
        REQUEST_MAX
    };
    request + SYS_ANSWER_MAX
}

/// How long a direct request waits: the caller's deadline when it sent
/// one (at most [`DIRECT_WAIT_MAX`]), else [`DIRECT_WAIT`].
fn direct_wait(deadline_ms: Option<u32>) -> Duration {
    deadline_ms.map_or(DIRECT_WAIT, |ms| {
        Duration::from_millis(u64::from(ms)).min(DIRECT_WAIT_MAX)
    })
}

/// Forwards a request on `key` to the device as `gw/sys` does:
/// `[key_len][key][body]`.
struct Forward {
    sys: SysForward,
    rt: Handle,
}

impl Handler for Forward {
    fn handle(&mut self, req: &Request<'_>, response: &mut [u8]) -> Result<usize, HandlerError> {
        let key = req.key.as_str().as_bytes();
        let len = u8::try_from(key.len()).map_err(|_| HandlerError::InvalidRequest)?;
        let mut body = Vec::with_capacity(1 + key.len() + req.body.len());
        body.push(len);
        body.extend_from_slice(key);
        body.extend_from_slice(req.body);
        let (sys, rt, meta) = (&mut self.sys, &self.rt, &req.meta);
        // The responder calls this synchronously from an async task on the
        // multi-thread runtime; the forward waits for the device.
        tokio::task::block_in_place(|| rt.block_on(sys.forward_as(meta, &body, response)))
    }
}

/// Asks the controller directly (no serial frame): the enrolment and root
/// keys, whose bodies are larger than a frame. A network request.
struct Straight {
    direct: DirectHandle,
    rt: Handle,
}

impl Handler for Straight {
    fn handle(&mut self, req: &Request<'_>, response: &mut [u8]) -> Result<usize, HandlerError> {
        let (direct, rt) = (&self.direct, &self.rt);
        let body = req.body.to_vec();
        let wait = direct_wait(req.meta.deadline_ms);
        let out = tokio::task::block_in_place(|| {
            rt.block_on(direct.request_within(req.key.as_str(), body, wait))
        })?;
        let dst = response
            .get_mut(..out.len())
            .ok_or(HandlerError::BufferTooSmall)?;
        dst.copy_from_slice(&out);
        Ok(out.len())
    }
}

/// The keys a node serves under its own node id ([`serve`]), given the
/// gateway's allowlist `allow` (`MW_GATEWAY_SYS_ALLOW`, forwarded to the
/// device in serial frames) and whether the node has a Linux A/B root:
///
/// * the allowlist, as `gw/sys` would forward it;
/// * with a root, its keys too ([`OS_KEYS`], `mwctl os update` over Zenoh,
///   design.md OS7);
/// * with native payloads, their keys ([`NATIVE_KEYS`], `mwctl native
///   install` over Zenoh, design.md NP8);
/// * the deploy keys ([`DEPLOY_KEYS`]) always, whatever the allowlist
///   holds, because the gateway's updater gate can never admit them over
///   Zenoh (a query names no principal, so
///   `gateway::update::UpdateGate::admit` refuses every `sys/loader/*` and
///   `sys/payload/start|stop`), and because `MAX_SYS_ALLOW` is eight keys,
///   so an operator could not list these six beside `sys/info`, `sys/log`
///   and `sys/manifest` even if the forward would have worked. They carry
///   their own gate instead: the node checks the operator's signature
///   against the key it pinned (`crate::controller`);
/// * the key proposed for the SSH claim ([`crate::provision`]), pinned
///   only once root on the machine accepts it, and the node's own record,
///   read-only: what it is, what it has pinned and how long it has been
///   up.
///
/// A key listed twice is served once ([`serve`]), so an operator who also
/// names a deploy key in the allowlist loses nothing.
pub fn keys_served(allow: impl IntoIterator<Item = String>, os: bool, native: bool) -> Vec<String> {
    let mut keys: Vec<String> = allow.into_iter().collect();
    if os {
        keys.extend(OS_KEYS.iter().map(|k| k.as_str().to_owned()));
    }
    if native {
        keys.extend(NATIVE_KEYS.iter().map(|k| k.as_str().to_owned()));
    }
    keys.extend(DEPLOY_KEYS.iter().map(|k| k.as_str().to_owned()));
    keys.push(crate::provision::PROPOSE.to_owned());
    keys.push(crate::provision::STATUS.to_owned());
    keys
}

/// `keys` without repeats, in their order but for `sys/info`, which comes
/// last ([`serve`]).
fn declared_in_order(keys: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    for k in keys {
        if !order.contains(&k) {
            order.push(k);
        }
    }
    order.sort_by_key(|k| k == loader_keys::INFO.as_str());
    order
}

/// Serves each of `keys` per node on `session` (opened with the node's own
/// sender id). The enrolment keys (`sys/cert/...`), the root's
/// (`sys/os/...`) and the deploy keys ([`DEPLOY_KEYS`]) go straight to the
/// controller through `direct` ([`is_direct`]); the rest are forwarded to
/// the device through `sys`, under the gateway's rules. A
/// key listed twice is served once. The tasks end with the session; abort
/// them to stop sooner. Needs the multi-thread runtime.
///
/// `sys/info` is declared last, whatever its place in `keys`: callers take
/// its first answer for "the node is up" and ask for the next key at once,
/// and a query on a key that is not declared yet gets no reply at all.
pub async fn serve(
    session: &ZenohTransport,
    sys: &SysForward,
    direct: &DirectHandle,
    keys: impl IntoIterator<Item = String>,
) -> Result<Vec<JoinHandle<()>>, String> {
    let mut tasks = Vec::new();
    for k in declared_in_order(keys) {
        // A handful of keys for the life of the process.
        let name: &'static str = Box::leak(k.into_boxed_str());
        let key = Key::new(name).map_err(|e| format!("{name}: {e:?}"))?;
        let mut responder = session
            .responder(key)
            .await
            .map_err(|e| format!("{name}: {e:?}"))?;
        let rt = Handle::current();
        let scratch_len = scratch_len(name);
        if is_direct(name) {
            let mut handler = Straight {
                direct: direct.clone(),
                rt,
            };
            tasks.push(tokio::spawn(async move {
                let mut scratch = vec![0u8; scratch_len];
                while !matches!(
                    responder.serve_one(&mut handler, &mut scratch).await,
                    Err(ZenohError::Closed)
                ) {}
            }));
        } else {
            let mut handler = Forward {
                sys: sys.clone(),
                rt,
            };
            tasks.push(tokio::spawn(async move {
                let mut scratch = vec![0u8; scratch_len];
                while !matches!(
                    responder.serve_one(&mut handler, &mut scratch).await,
                    Err(ZenohError::Closed)
                ) {}
            }));
        }
    }
    Ok(tasks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_info_is_declared_last_and_each_key_once() {
        let keys = ["sys/info", "sys/log", "sys/node/status", "sys/log"];
        assert_eq!(
            declared_in_order(keys.map(str::to_owned)),
            ["sys/log", "sys/node/status", "sys/info"]
        );
    }

    #[test]
    fn the_root_enrolment_and_deploy_keys_go_straight_to_the_controller() {
        for k in OS_KEYS {
            assert!(is_direct(k.as_str()), "{}", k.as_str());
        }
        for k in DEPLOY_KEYS {
            assert!(is_direct(k.as_str()), "{}", k.as_str());
        }
        assert!(is_direct("sys/cert/install"));
        assert!(is_direct(crate::provision::PROPOSE));
        assert!(is_direct(crate::provision::STATUS));
        // Claiming is never served over the mesh, and neither is the
        // record that says what is pinned: both belong to the serial port
        // and the machine's own accept.
        for k in [
            "sys/info",
            "sys/log",
            "sys/manifest",
            "sys/trust/claim",
            "sys/trust/info",
        ] {
            assert!(!is_direct(k), "{k}");
        }
    }

    /// The deploy keys are the loader's own constants, not spellings of
    /// them: a key renamed in `middleware::loader` renames these too.
    #[test]
    fn the_deploy_keys_are_the_loader_keys() {
        assert_eq!(
            DEPLOY_KEYS.map(|k| k.as_str()),
            [
                "sys/loader/begin",
                "sys/loader/chunk",
                "sys/loader/commit",
                "sys/payload/bind",
                "sys/payload/start",
                "sys/payload/stop",
            ]
        );
    }

    /// The deploy keys are served whatever the allowlist holds, and they
    /// do not spend it: a default node still serves its three allowlisted
    /// keys, and all six deploy keys, without exceeding `MAX_SYS_ALLOW`
    /// (eight) — which the six could not have fitted into.
    #[test]
    fn the_deploy_keys_are_served_without_spending_the_allowlist() {
        let allow = ["sys/info", "sys/log", "sys/manifest"];
        let served = keys_served(allow.iter().map(|k| (*k).to_string()), false, false);
        for k in allow {
            assert!(served.iter().any(|s| s == k), "{k}");
        }
        for k in DEPLOY_KEYS {
            assert!(served.iter().any(|s| s == k.as_str()), "{}", k.as_str());
        }
        for k in OS_KEYS {
            assert!(!served.iter().any(|s| s == k.as_str()), "{}", k.as_str());
        }
        assert!(allow.len() + DEPLOY_KEYS.len() > mw_gateway::bridge::MAX_SYS_ALLOW);
        assert!(served.iter().any(|s| s == crate::provision::PROPOSE));
        assert!(served.iter().any(|s| s == crate::provision::STATUS));
        // With a root, its keys as well.
        let with_os = keys_served(allow.iter().map(|k| (*k).to_string()), true, false);
        for k in OS_KEYS {
            assert!(with_os.iter().any(|s| s == k.as_str()), "{}", k.as_str());
        }
        for k in NATIVE_KEYS {
            assert!(!with_os.iter().any(|s| s == k.as_str()), "{}", k.as_str());
        }
    }

    /// NP8: a node that takes native payloads serves their keys per node,
    /// straight to the controller, with room for a 64 KiB chunk.
    #[test]
    fn np8_the_native_keys_are_served_direct_with_room_for_a_chunk() {
        let served = keys_served(std::iter::empty(), false, true);
        for k in NATIVE_KEYS {
            assert!(served.iter().any(|s| s == k.as_str()), "{}", k.as_str());
            assert!(is_direct(k.as_str()), "{}", k.as_str());
            assert!(
                scratch_len(k.as_str()) >= 4 + middleware::native::CHUNK_LEN + SYS_ANSWER_MAX,
                "{}",
                k.as_str()
            );
        }
        assert_eq!(middleware::native::CHUNK_LEN, CHUNK_LEN);
    }

    #[test]
    fn a_full_chunk_and_its_answer_fit_the_scratch() {
        let chunk = 4 + CHUNK_LEN;
        assert!(scratch_len(os_keys::CHUNK.as_str()) >= chunk + SYS_ANSWER_MAX);
        // The other keys keep the small scratch.
        assert_eq!(scratch_len("sys/info"), REQUEST_MAX + SYS_ANSWER_MAX);
    }

    /// A payload chunk is `[offset u32][≤CHUNK_MAX]`: 516 bytes of body
    /// against a 4096-byte request scratch, so the loader keys keep the
    /// small one. CHUNK_MAX is pinned here, because widening it there
    /// would have to be looked at here.
    #[test]
    fn a_full_payload_chunk_and_its_answer_fit_the_small_scratch() {
        assert_eq!(middleware::loader::CHUNK_MAX, 512);
        let body = 4 + middleware::loader::CHUNK_MAX;
        let framed = loader_keys::CHUNK.as_str().len() + body;
        assert!(framed <= REQUEST_MAX, "{framed} bytes of request");
        for k in DEPLOY_KEYS {
            assert_eq!(
                scratch_len(k.as_str()),
                REQUEST_MAX + SYS_ANSWER_MAX,
                "{}",
                k.as_str()
            );
        }
    }

    #[test]
    fn a_direct_request_waits_for_the_caller_within_a_bound() {
        assert_eq!(direct_wait(None), DIRECT_WAIT);
        assert_eq!(direct_wait(Some(120_000)), Duration::from_secs(120));
        assert_eq!(direct_wait(Some(u32::MAX)), DIRECT_WAIT_MAX);
    }
}
