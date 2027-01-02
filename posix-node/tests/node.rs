//! The node end to end, in one process: the device thread on a state
//! directory under the build's temporary directory, the in-process gateway
//! on the other end of its `ChannelIo` pair, and a "cluster" Zenoh session
//! listening on one explicit 127.0.0.1 port (reserved by binding port 0,
//! never probed) that the node's session connects to. A local link (the
//! second `ChannelIo` pair, what `MW_POSIX_NODE_LOCAL_SERIAL` opens on a
//! host) carries requests on the payload's served keys, which `gw/sys`
//! does not pass. No serial port is opened.
//!
//! The node is claimed over the local link (physical access, as over a
//! USB cable: `sys/trust/claim` never passes `gw/sys`). Then a signed
//! payload (the WAT fixture, signed with the golden vector's test key) is
//! uploaded and started with a signed control request through `gw/sys`,
//! as the service runner calls it, by an updater principal
//! (`MW_GATEWAY_UPDATERS`) with request ids, through the gateway's update
//! gate (RG20–RG27) and its persisted control counter floor. Unsigned
//! commits and starts, a replayed start and a caller that is not an
//! updater are refused. The payload's tick publications arrive on the
//! cluster session, a cluster sample on a downlink filter reaches it and
//! comes back, and its ABI 5 served key answers with the node id. After a
//! restart on the same state directory it starts by itself and a replayed
//! commit is denied.

use std::path::{Path, PathBuf};
use std::time::Duration;

use middleware::loader::trust::{ControlCounter, ControlOp, TARGET_LEN, Version};
use middleware::loader::{Caps, DeviceInfo, PayloadStatus, keys};
use middleware::serial::link::{INBOX_BYTES, LinkError, SerialLink};
use middleware::transport::{
    HandlerError, Publisher, Request, RequestMeta, RequestOptions, Requester, Subscribe, Subscriber,
};
use middleware::zenoh::{SessionConfig, ZenohSubscriber, ZenohTransport};
use middleware::{Key, KeyFilter, SenderId};
use mw_gateway::bridge::encode_sys_request;
use mw_gateway::io::{ChannelIo, pair};
use mw_gateway::state::{ControlStore, Persisted};
use mw_gateway::{GatewayConfig, SysForward, service};
use mw_posix_node::config::gateway_state_dir;
use mw_posix_node::service::CHIP;
use mw_posix_node::shell::Ended;
use mw_posix_node::{
    DeviceParts, GatewayParts, PosixNode, control_floor, facts, limits, open_state_flash, start,
    wall_clock_ms,
};
use mw_service::{Ctx, Links, Served};
use mwctl::plan::upload_plan;
use mwctl::sign::{Seed, sign_commit, sign_control};

const NODE: SenderId = SenderId([0x5e, 0x11, 0x0d, 0xe0, 0x2a, 0x9c, 0x41, 0x07]);
const TIMEOUT: Duration = Duration::from_secs(15);

/// The golden vector's key (`web/test/fixtures/trust-vector.json`, TEST
/// KEY ONLY: seed 00..1f).
fn test_seed() -> Seed {
    let mut b = [0u8; 32];
    for (i, x) in b.iter_mut().enumerate() {
        *x = i as u8;
    }
    Seed::new(b)
}

fn demo() -> Vec<u8> {
    wat::parse_str(include_str!("fixtures/pi_demo.wat")).expect("WAT")
}

fn state_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("posix-node-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// The cluster session (listening on a fresh loopback port) and a session
/// for the node connected to it.
async fn zenoh_pair() -> (ZenohTransport, ZenohTransport) {
    let port = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind")
        .local_addr()
        .expect("addr")
        .port();
    let endpoint = format!("tcp/127.0.0.1:{port}");
    let cluster = SessionConfig::new()
        .listen(endpoint.clone())
        .build()
        .expect("config");
    let node = SessionConfig::new()
        .connect(endpoint)
        .build()
        .expect("config");
    let cluster = ZenohTransport::open(cluster).await.expect("open cluster");
    let node = ZenohTransport::open(node).await.expect("open node");
    (cluster, node)
}

const UPDATER: &str = "spiffe://infra.local/ns/apps/sa/updater";
const STRANGER: &str = "spiffe://infra.local/ns/apps/sa/someone-else";

/// The gateway's settings for the test: one updater, `app/pi/in` relayed
/// down to the node, the gateway's state under the node's.
fn gateway_config(state: &Path) -> GatewayConfig {
    let mut c = GatewayConfig::from_env(&|k| match k {
        "MW_GATEWAY_DOWNLINK" => Some("app/pi/in".into()),
        "MW_GATEWAY_UPDATERS" => Some(UPDATER.into()),
        _ => None,
    })
    .expect("config");
    c.state_dir = gateway_state_dir(None, state);
    c
}

/// `gw/sys` as the service runner calls it, for a caller.
struct Sys {
    served: Vec<Served>,
    ids: u32,
}

impl Sys {
    fn new(sys: SysForward, state: &Path) -> Self {
        let (spec, served) = service(&gateway_config(state), sys)
            .expect("service")
            .into_parts();
        assert_eq!(spec.serves, ["gw/sys"]);
        Sys { served, ids: 0 }
    }

    /// One call as `principal` (anonymous for `None`) with a fresh request id.
    async fn call_as(
        &mut self,
        principal: Option<&str>,
        key: Key<'_>,
        body: &[u8],
    ) -> Result<Vec<u8>, HandlerError> {
        self.ids += 1;
        let id = format!("pn8-{}", self.ids);
        let meta = RequestMeta::NONE.with_request_id_str(&id);
        let meta = match principal {
            Some(p) => meta.with_principal(p),
            None => meta,
        };
        let handler = &mut self.served[0].handler;
        let mut req = vec![0u8; 1 + key.as_str().len() + body.len()];
        let n = encode_sys_request(key, body, &mut req).expect("body");
        let request = Request::new(Key::from_static("gw/sys"), &req[..n]);
        let mut links = Links::new();
        let mut ctx = Ctx::new(meta, None, &mut links);
        let mut out = vec![0u8; 2048];
        let len = handler.call(&mut ctx, &request, &mut out).await?;
        out.truncate(len);
        Ok(out)
    }

    /// One call as the updater.
    async fn call(&mut self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, HandlerError> {
        self.call_as(Some(UPDATER), key, body).await
    }

    /// Uploads `image` as the updater (signed as `version`, when given);
    /// the commit's reply.
    async fn upload(
        &mut self,
        image: &[u8],
        version: Option<u32>,
    ) -> Result<Vec<u8>, HandlerError> {
        let auth = version.and_then(|v| sign_commit(image, &test_seed(), Version(v)).ok());
        let steps = upload_plan(image, None, auth).expect("plan");
        let (commit, transfer) = steps.split_last().expect("steps");
        for step in transfer {
            self.call(step.key, &step.body).await?;
        }
        self.call(commit.key, &commit.body).await
    }

    /// A signed `sys/payload/start` as the updater, with `counter`.
    async fn signed_start(&mut self, counter: u64) -> Result<Vec<u8>, HandlerError> {
        let mut target = [0u8; TARGET_LEN];
        target.copy_from_slice(&NODE.0[..TARGET_LEN]);
        let body = sign_control(
            &test_seed(),
            ControlOp::Start,
            &target,
            ControlCounter(counter),
        )
        .unwrap()
        .encode();
        self.call(keys::START, &body).await
    }

    /// Asks `sys/info` until the gateway's link to the device answers;
    /// the raw reply (decode with `DeviceInfo::decode`).
    async fn info(&mut self) -> Vec<u8> {
        tokio::time::timeout(TIMEOUT, async {
            loop {
                if let Ok(b) = self.call_as(None, keys::INFO, &[]).await {
                    return b;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("sys/info")
    }
}

/// Waits for a publication on the subscriber; its payload.
async fn next(sub: &mut ZenohSubscriber) -> Vec<u8> {
    let mut buf = vec![0u8; 2048];
    let s = tokio::time::timeout(TIMEOUT, sub.recv(&mut buf))
        .await
        .expect("in time")
        .expect("sample");
    s.payload.to_vec()
}

type Local = SerialLink<ChannelIo, INBOX_BYTES>;

async fn local_request(
    link: &mut Local,
    key: &'static str,
    body: &[u8],
) -> Result<Vec<u8>, LinkError<mw_gateway::io::Closed>> {
    let mut out = vec![0u8; 1024];
    let r = tokio::time::timeout(
        TIMEOUT,
        link.request_with(
            Key::from_static(key),
            body,
            &mut out,
            &RequestOptions::default(),
        ),
    )
    .await
    .expect("in time")?;
    Ok(r.to_vec())
}

async fn node(state: &Path, session: ZenohTransport) -> (PosixNode, Sys, Local) {
    let (local_test, local_node) = pair();
    let config = gateway_config(state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let device = DeviceParts {
        flash: open_state_flash(state).expect("state"),
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: None,
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: None,
        os: None,
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    (pi, Sys::new(sys, state), SerialLink::with_inbox(local_test))
}

/// The wall clock in milliseconds: a control counter above the floor.
fn now_ms() -> u64 {
    wall_clock_ms().expect("clock")
}

#[tokio::test(flavor = "multi_thread")]
async fn pn8_a_signed_payload_through_gw_sys_publishes_to_zenoh_and_serves() {
    let state = state_dir("e2e");
    let (mut cluster, session) = zenoh_pair().await;
    let mut count = cluster
        .subscribe(KeyFilter::Exact(Key::from_static("app/pi/count")))
        .await
        .expect("subscribe");
    let mut out = cluster
        .subscribe(KeyFilter::Exact(Key::from_static("app/pi/out")))
        .await
        .expect("subscribe");
    let (pi, mut sys, mut local) = node(&state, session).await;

    // sys/info through gw/sys: the node is a board named after its platform.
    let raw = sys.info().await;
    let info = DeviceInfo::decode(&raw).expect("decode");
    assert_eq!(info.chip, CHIP);
    assert_eq!(info.node, Some(NODE));
    assert_eq!(info.caps, Caps::SERVE);
    assert_eq!(info.status, PayloadStatus::Empty);
    assert_eq!(info.capacity, 252 * 1024);

    // Claim over the local link: physical access. Through gw/sys a claim
    // is always refused, even for an updater.
    assert_eq!(
        sys.call(keys::TRUST_CLAIM, test_seed().public_key().as_bytes())
            .await,
        Err(HandlerError::Denied)
    );
    local_request(
        &mut local,
        "sys/trust/claim",
        test_seed().public_key().as_bytes(),
    )
    .await
    .expect("claim");
    // The gateway learns the claim from a forwarded sys/trust/info.
    sys.call(keys::TRUST_INFO, &[]).await.expect("trust info");

    let image = demo();
    // Not an updater: refused before the device.
    assert_eq!(
        sys.call_as(Some(STRANGER), keys::BEGIN, &[0; 8]).await,
        Err(HandlerError::Denied)
    );
    assert_eq!(
        sys.call_as(None, keys::BEGIN, &[0; 8]).await,
        Err(HandlerError::Denied)
    );
    // Unsigned commit: refused; signed: installs.
    assert_eq!(sys.upload(&image, None).await, Err(HandlerError::Denied));
    sys.upload(&image, Some(1_761_500_000))
        .await
        .expect("signed upload");
    // Unsigned start refused; a signed start runs it; its replay is refused.
    assert_eq!(sys.call(keys::START, &[]).await, Err(HandlerError::Denied));
    let counter = now_ms() + 1_000;
    sys.signed_start(counter).await.expect("signed start");
    assert_eq!(sys.signed_start(counter).await, Err(HandlerError::Denied));

    // The payload's tick publications reach the cluster.
    let first = u32::from_le_bytes(next(&mut count).await.try_into().expect("u32"));
    let second = u32::from_le_bytes(next(&mut count).await.try_into().expect("u32"));
    assert!(second > first, "{first} then {second}");

    // A cluster sample on the downlink filter reaches on_message, and its
    // republication comes back.
    let echoed = tokio::time::timeout(TIMEOUT, async {
        let mut buf = vec![0u8; 256];
        loop {
            cluster
                .publish(Key::from_static("app/pi/in"), b"from the cluster")
                .await
                .expect("publish");
            if let Ok(Ok(s)) =
                tokio::time::timeout(Duration::from_millis(200), out.recv(&mut buf)).await
            {
                return s.payload.to_vec();
            }
        }
    })
    .await
    .expect("downlink round trip");
    assert_eq!(echoed, b"from the cluster");

    // The ABI 5 served key answers over the local link with the node id.
    let reply = local_request(&mut local, "app/pi/echo", b"hello")
        .await
        .expect("echo");
    assert_eq!(&reply[..8], &NODE.0);
    assert_eq!(&reply[8..], b"hello");
    assert!(matches!(
        local_request(&mut local, "app/pi/none", b"").await,
        Err(LinkError::Handler(HandlerError::NotFound))
    ));
    // An unsigned stop is refused, even for the updater.
    assert_eq!(sys.call(keys::STOP, &[]).await, Err(HandlerError::Denied));
    // The log tail holds the payload's lines.
    let log = sys.call_as(None, keys::LOG, &[]).await.expect("log");
    assert!(String::from_utf8_lossy(&log).contains("pi: started"));

    let report = pi.stop().await;
    assert_eq!(report.device.ended, Some(Ended::Stopped));
    assert!(report.device.synced);
    assert_eq!(report.gateway.device, Some(NODE));
    // The accepted start's counter is persisted in the gateway's state,
    // under the node's state directory.
    assert_eq!(
        ControlStore::in_dir(gateway_state_dir(None, &state)).load(),
        Persisted::At(ControlCounter(counter))
    );

    // Restart on the same state directory: the payload starts by itself,
    // the pinned key and min_version hold.
    let (mut cluster, session) = zenoh_pair().await;
    let mut count = cluster
        .subscribe(KeyFilter::Exact(Key::from_static("app/pi/count")))
        .await
        .expect("subscribe");
    let (pi, mut sys, mut local) = node(&state, session).await;
    let raw = sys.info().await;
    assert_eq!(
        DeviceInfo::decode(&raw).expect("decode").status,
        PayloadStatus::Running
    );
    next(&mut count).await;
    sys.call(keys::TRUST_INFO, &[]).await.expect("trust info");
    assert_eq!(
        sys.upload(&image, Some(1_761_500_000)).await,
        Err(HandlerError::Denied)
    );
    assert!(matches!(
        local_request(
            &mut local,
            "sys/trust/claim",
            Seed::new([9; 32]).public_key().as_bytes()
        )
        .await,
        Err(LinkError::Handler(HandlerError::Denied))
    ));
    let report = pi.stop().await;
    assert!(report.device.synced);
    let _ = std::fs::remove_dir_all(&state);
}

#[tokio::test(flavor = "multi_thread")]
async fn pn4_the_state_directory_is_held_by_one_node() {
    let state = state_dir("lock");
    let held = open_state_flash(&state).expect("first");
    let e = open_state_flash(&state).expect_err("second");
    assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock);
    drop(held);
    let _ = std::fs::remove_dir_all(&state);
}

/// What `mwctl --zenoh --node` sends: `sys/info` addressed to the node id.
/// The node serves its gateway's allowlisted sys keys per node (sysnode.rs),
/// so a board-style query is answered by the device through the gateway.
#[tokio::test(flavor = "multi_thread")]
async fn pn18_sys_info_is_served_per_node_over_zenoh() {
    use middleware::transport::Target;
    let state = state_dir("sysnode");
    let (mut cluster, session) = zenoh_pair().await;
    let front = ZenohTransport::new(session.session().clone()).with_sender(NODE);
    let (_local_test, local_node) = pair();
    let config = gateway_config(&state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let device = DeviceParts {
        flash: open_state_flash(&state).expect("state"),
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: None,
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: None,
        os: None,
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    let keys_served = config
        .sys_allow
        .keys()
        .map(|k| k.as_str().to_owned())
        .collect::<Vec<_>>();
    assert!(keys_served.iter().any(|k| k == "sys/info"));
    let tasks = mw_posix_node::sysnode::serve(&front, &sys, &pi.direct(), keys_served)
        .await
        .expect("serve");

    let opts = RequestOptions::DEFAULT
        .with_target(Target::Node(NODE))
        .with_timeout(Duration::from_secs(2));
    let raw = tokio::time::timeout(TIMEOUT, async {
        loop {
            let mut out = vec![0u8; 4096];
            if let Ok(r) = cluster.request_with(keys::INFO, &[], &mut out, &opts).await {
                return r.to_vec();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("sys/info per node");
    let info = DeviceInfo::decode(&raw).expect("decode");
    assert_eq!(info.chip, CHIP);
    assert_eq!(info.node, Some(NODE));

    // What `mwctl scout` asks: a wildcard over every node. The reply is under
    // this node's concrete key, so the asker can name the node.
    let replies = cluster
        .session()
        .get("@mw/node/*/sys/info")
        .timeout(Duration::from_secs(5))
        .await
        .expect("get");
    let mut keys_seen = Vec::new();
    while let Ok(reply) = replies.recv_async().await {
        if let Ok(sample) = reply.result() {
            keys_seen.push(sample.key_expr().as_str().to_owned());
        }
    }
    let want = middleware::zenoh::node_key(NODE, keys::INFO);
    assert_eq!(keys_seen, [want], "answered under the concrete node key");

    // A key the gateway does not allow has no per-node responder at all.
    let mut out = vec![0u8; 256];
    assert!(
        cluster
            .request_with(keys::TRUST_CLAIM, &[0; 33], &mut out, &opts)
            .await
            .is_err(),
        "a claim is never served over Zenoh per node"
    );

    for t in tasks {
        t.abort();
    }
    let _ = pi.stop().await;
    let _ = std::fs::remove_dir_all(&state);
}

/// The enrolment over Zenoh: `sys/cert/csr`, then `sys/cert/install` with a
/// signed chain larger than a serial frame (1 KiB), which the gateway link
/// could not carry. The node serves both straight from its controller
/// (sysnode.rs), as a network request.
#[tokio::test(flavor = "multi_thread")]
async fn pn19_a_chain_larger_than_a_frame_installs_over_zenoh() {
    use middleware::transport::Target;
    use rcgen::{
        BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
        DnType, IsCa, Issuer, KeyPair,
    };
    let state = state_dir("enrol");
    let tls = state.join("tls");
    let (mut cluster, session) = zenoh_pair().await;
    let front = ZenohTransport::new(session.session().clone()).with_sender(NODE);
    let (_local_test, local_node) = pair();
    let config = gateway_config(&state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let device = DeviceParts {
        flash: open_state_flash(&state).expect("state"),
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: Some(mw_posix_node::cert::CertStore::new(&tls, NODE)),
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: None,
        os: None,
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    let tasks = mw_posix_node::sysnode::serve(
        &front,
        &sys,
        &pi.direct(),
        ["sys/cert/csr".to_owned(), "sys/cert/install".to_owned()],
    )
    .await
    .expect("serve");
    let opts = RequestOptions::DEFAULT
        .with_target(Target::Node(NODE))
        .with_timeout(Duration::from_secs(5));
    async fn ask(
        cluster: &mut ZenohTransport,
        opts: &RequestOptions<'_>,
        key: &'static str,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, HandlerError> {
        let mut out = vec![0u8; 4096];
        let n = tokio::time::timeout(TIMEOUT, async {
            loop {
                match cluster
                    .request_with(Key::new(key).unwrap(), &body, &mut out, opts)
                    .await
                {
                    Ok(r) => return Ok(r.len()),
                    Err(middleware::zenoh::ZenohError::Handler(e)) => return Err(e),
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        })
        .await
        .expect("answered");
        n.map(|n| out[..n].to_vec())
    }

    let csr = String::from_utf8(
        ask(&mut cluster, &opts, "sys/cert/csr", vec![])
            .await
            .expect("csr"),
    )
    .expect("pem");
    assert!(csr.contains("BEGIN CERTIFICATE REQUEST"));

    // A CA signs it as this node.
    let ca_key = KeyPair::generate().expect("ca key");
    let mut ca_params = CertificateParams::default();
    let mut dn = DistinguishedName::new();
    dn.push(DnType::CommonName, "pn19-ca");
    ca_params.distinguished_name = dn;
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    let ca_pem = ca_params.self_signed(&ca_key).expect("ca").pem();
    let issuer = Issuer::new(ca_params, ca_key);
    let mut req = CertificateSigningRequestParams::from_pem(&csr).expect("csr params");
    let mut dn = DistinguishedName::new();
    dn.push(
        DnType::CommonName,
        format!("kd240-{}", mw_posix_node::node_id::hex(NODE)),
    );
    req.params.distinguished_name = dn;
    let leaf = req.signed_by(&issuer).expect("signed").pem();
    let body = format!("router=tcp/127.0.0.1:17447\n{leaf}{ca_pem}").into_bytes();
    assert!(
        body.len() > 1024,
        "the chain is larger than a serial frame ({})",
        body.len()
    );

    ask(&mut cluster, &opts, "sys/cert/install", body)
        .await
        .expect("install");
    for f in ["cert", "ca", "env"] {
        assert!(tls.join(f).is_file(), "{f} written");
    }
    assert!(!tls.join("key").exists() || tls.join("key").is_file());
    let env = std::fs::read_to_string(tls.join("env")).expect("env");
    assert!(env.contains("MW_ZENOH_ROUTER=tcp/127.0.0.1:17447"));

    // A garbage body is refused, not served as an install.
    assert_eq!(
        ask(
            &mut cluster,
            &opts,
            "sys/cert/install",
            b"router=x\nnot a chain".to_vec()
        )
        .await,
        Err(HandlerError::InvalidRequest)
    );

    for t in tasks {
        t.abort();
    }
    let _ = pi.stop().await;
    let _ = std::fs::remove_dir_all(&state);
}

/// `mwctl os update` over Zenoh: a node with a Linux A/B root serves
/// `sys/os/*` per node straight from its controller (sysnode.rs), beside the
/// gateway's allowlist, so a full 64 KiB chunk (a serial frame is 1 KiB)
/// arrives. Unclaimed, the node answers only `info` over the network; once
/// claimed over its local link, a root signed by the pinned key is written
/// into the inactive slot and committed.
#[tokio::test(flavor = "multi_thread")]
async fn pn20_a_root_is_written_and_committed_over_zenoh() {
    use ed25519_dalek::Signer;
    use middleware::loader::release::{
        COMMIT_BODY_MAX, CertKind, RELEASE_MESSAGE_MAX, SignedCert, SoftwareCert, release_message,
    };
    use middleware::loader::trust::Signature;
    use middleware::os_ab::bootstate::Slot;
    use middleware::os_ab::wire::{CHUNK_LEN, Command, OsInfo, StateCode, keys as os_keys};
    use middleware::transport::Target;
    use mw_posix_node::os::{MemDevice, OsUpdates, RECORD_FILE};
    use sha2::{Digest, Sha256};

    let state = state_dir("os");
    let (mut cluster, session) = zenoh_pair().await;
    let front = ZenohTransport::new(session.session().clone()).with_sender(NODE);
    let (local_test, local_node) = pair();
    let config = gateway_config(&state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let flash = open_state_flash(&state).expect("state");
    let card = MemDevice::new(2 * CHUNK_LEN);
    let os = OsUpdates::open(Box::new(card.clone()), state.join(RECORD_FILE), NODE).expect("os");
    let device = DeviceParts {
        flash,
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: None,
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: None,
        os: Some(os),
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    let mut local: Local = SerialLink::with_inbox(local_test);
    // What app.rs serves on a node with a root: the allowlist and the root's
    // keys (sys/info is in both lists' reach, served once).
    let keys_served = config
        .sys_allow
        .keys()
        .map(|k| k.as_str().to_owned())
        .chain(mw_posix_node::sysnode::OS_KEYS.map(|k| k.as_str().to_owned()))
        .chain(["sys/info".to_owned()])
        .collect::<Vec<_>>();
    let tasks = mw_posix_node::sysnode::serve(&front, &sys, &pi.direct(), keys_served)
        .await
        .expect("serve");
    let opts = RequestOptions::DEFAULT
        .with_target(Target::Node(NODE))
        .with_timeout(Duration::from_secs(5));
    async fn ask(
        cluster: &mut ZenohTransport,
        opts: &RequestOptions<'_>,
        key: Key<'static>,
        body: &[u8],
    ) -> Result<Vec<u8>, HandlerError> {
        let mut out = vec![0u8; 4096];
        let n = tokio::time::timeout(TIMEOUT, async {
            loop {
                match cluster.request_with(key, body, &mut out, opts).await {
                    Ok(r) => return Ok(r.len()),
                    Err(middleware::zenoh::ZenohError::Handler(e)) => return Err(e),
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        })
        .await
        .expect("answered");
        n.map(|n| out[..n].to_vec())
    }
    fn body(cmd: &Command<'_>) -> Vec<u8> {
        let mut b = vec![0u8; 4 + CHUNK_LEN];
        let n = cmd.encode_body(&mut b).expect("encode");
        b.truncate(n);
        b
    }

    let info = OsInfo::decode(
        &ask(&mut cluster, &opts, os_keys::INFO, &[])
            .await
            .expect("info"),
    )
    .expect("decode");
    assert_eq!(
        (info.running, info.state, info.target),
        (Slot::A, StateCode::Idle, Some(Slot::B))
    );

    // Two chunks, the first a full one, signed by the key the node pins.
    let version = Version(0x0001_0001);
    let image: Vec<u8> = (0..CHUNK_LEN + 1000)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(7))
        .collect();
    let sha256: [u8; 32] = Sha256::digest(&image).into();
    let begin = body(&Command::Begin {
        len: image.len() as u32,
        version,
        sha256,
    });

    // Unclaimed: nothing authenticates a network request, so no root is
    // written over Zenoh.
    assert_eq!(
        ask(&mut cluster, &opts, os_keys::BEGIN, &begin).await,
        Err(HandlerError::Denied),
        "an unclaimed node takes no root over the network"
    );

    // Claimed over the local link (physical access).
    local_request(
        &mut local,
        "sys/trust/claim",
        test_seed().public_key().as_bytes(),
    )
    .await
    .expect("claim");

    assert_eq!(
        ask(&mut cluster, &opts, os_keys::BEGIN, &begin).await,
        Ok(vec![1]),
        "the inactive slot B"
    );
    for (i, data) in image.chunks(CHUNK_LEN).enumerate() {
        let chunk = Command::Chunk {
            offset: (i * CHUNK_LEN) as u32,
            data,
        };
        let b = body(&chunk);
        assert!(i > 0 || b.len() > 1024, "larger than a serial frame");
        ask(&mut cluster, &opts, os_keys::CHUNK, &b)
            .await
            .expect("chunk");
    }
    let cert = SoftwareCert {
        kind: CertKind::Os,
        target: CHIP,
        channel: "stable",
        version,
        len: image.len() as u32,
        sha256,
    };
    let mut buf = [0u8; RELEASE_MESSAGE_MAX];
    let msg = release_message(&cert, &mut buf).expect("release message");
    let signature = ed25519_dalek::SigningKey::from_bytes(test_seed().bytes())
        .sign(msg)
        .to_bytes();
    let mut commit = vec![0u8; COMMIT_BODY_MAX];
    let n = SignedCert {
        cert,
        signature: Signature(signature),
    }
    .encode(&mut commit)
    .expect("encode cert");
    commit.truncate(n);
    ask(&mut cluster, &opts, os_keys::COMMIT, &commit)
        .await
        .expect("commit");
    let info = OsInfo::decode(
        &ask(&mut cluster, &opts, os_keys::INFO, &[])
            .await
            .expect("info"),
    )
    .expect("decode");
    assert_eq!(info.state, StateCode::Committed);
    assert_eq!(
        &card.0.lock().unwrap().slots[1][..image.len()],
        &image[..],
        "slot B holds the image"
    );

    for t in tasks {
        t.abort();
    }
    let _ = pi.stop().await;
    let _ = std::fs::remove_dir_all(&state);
}

/// The SSH claim (provision.rs): a public key proposed over Zenoh is only
/// pending; once root on the machine accepts its fingerprint (the
/// `mw-posix-node trust accept` CLI), the node pins it, and a later
/// proposal is refused because the node is claimed.
#[tokio::test(flavor = "multi_thread")]
async fn pn21_a_key_proposed_over_zenoh_is_pinned_once_accepted_on_the_machine() {
    use middleware::transport::Target;
    use mw_posix_node::provision::{PROPOSE, Provision};

    let state = state_dir("propose");
    let (mut cluster, session) = zenoh_pair().await;
    let front = ZenohTransport::new(session.session().clone()).with_sender(NODE);
    let (local_test, local_node) = pair();
    let config = gateway_config(&state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let flash = open_state_flash(&state).expect("state");
    let device = DeviceParts {
        flash,
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: None,
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: Some(Provision::new(&state)),
        os: None,
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    let mut local: Local = SerialLink::with_inbox(local_test);
    let tasks = mw_posix_node::sysnode::serve(&front, &sys, &pi.direct(), [PROPOSE.to_owned()])
        .await
        .expect("serve");
    let opts = RequestOptions::DEFAULT
        .with_target(Target::Node(NODE))
        .with_timeout(Duration::from_secs(5));
    let propose = |cluster: &mut ZenohTransport, hex: String| {
        let opts = &opts;
        let mut cluster = cluster.clone();
        async move {
            let mut out = vec![0u8; 256];
            tokio::time::timeout(TIMEOUT, async {
                loop {
                    match cluster
                        .request_with(Key::from_static(PROPOSE), hex.as_bytes(), &mut out, opts)
                        .await
                    {
                        Ok(r) => return Ok(String::from_utf8(r.to_vec()).expect("text")),
                        Err(middleware::zenoh::ZenohError::Handler(e)) => return Err(e),
                        Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                    }
                }
            })
            .await
            .expect("answered")
        }
    };
    let key = test_seed().public_key();
    let hex: String = key.as_bytes().iter().map(|b| format!("{b:02x}")).collect();

    let fp = propose(&mut cluster, hex.clone()).await.expect("proposed");
    assert_eq!(fp, mw_posix_node::provision::fingerprint(&key));
    // Pending only: the trust record is still unclaimed.
    let info = local_request(&mut local, "sys/trust/info", &[])
        .await
        .expect("trust info");
    assert_eq!(info.first(), Some(&0), "unclaimed while pending: {info:?}");

    // Root on the machine accepts it.
    let dir = state.clone();
    let code = tokio::task::spawn_blocking(move || {
        mw_posix_node::provision::cli(&dir, &["accept".to_owned(), fp])
    })
    .await
    .expect("cli");
    assert_eq!(code, std::process::ExitCode::SUCCESS);
    let info = local_request(&mut local, "sys/trust/info", &[])
        .await
        .expect("trust info");
    assert_ne!(info.first(), Some(&0), "claimed: {info:?}");
    assert!(
        info.windows(key.as_bytes().len())
            .any(|w| w == key.as_bytes()),
        "the proposed key is the pinned one"
    );

    // Claimed: no proposal is taken any more.
    assert_eq!(propose(&mut cluster, hex).await, Err(HandlerError::Denied));

    for t in tasks {
        t.abort();
    }
    let _ = pi.stop().await;
    let _ = std::fs::remove_dir_all(&state);
}

/// PN: the node's own record on the read-only `sys/node/status` key, served
/// per node id over Zenoh: its id, host, claim state and the seconds since
/// boot (mw_posix_node::provision::NodeRecord).
#[tokio::test(flavor = "multi_thread")]
async fn pn22_the_node_answers_its_own_record_on_sys_node_status() {
    use middleware::transport::Target;
    use mw_posix_node::node_id;
    use mw_posix_node::provision::{Provision, STATUS};

    let state = state_dir("status");
    let (mut cluster, session) = zenoh_pair().await;
    let front = ZenohTransport::new(session.session().clone()).with_sender(NODE);
    let (_local_test, local_node) = pair();
    let config = gateway_config(&state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let device = DeviceParts {
        flash: open_state_flash(&state).expect("state"),
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: None,
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: Some(Provision::new(&state)),
        os: None,
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    let tasks = mw_posix_node::sysnode::serve(&front, &sys, &pi.direct(), [STATUS.to_owned()])
        .await
        .expect("serve");
    let opts = RequestOptions::DEFAULT
        .with_target(Target::Node(NODE))
        .with_timeout(Duration::from_secs(5));
    let mut out = vec![0u8; 1024];
    let body = tokio::time::timeout(TIMEOUT, async {
        loop {
            match cluster
                .request_with(Key::from_static(STATUS), &[], &mut out, &opts)
                .await
            {
                Ok(r) => return r.to_vec(),
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .expect("answered");
    let record = String::from_utf8(body).expect("text");
    let lines: Vec<&str> = record.lines().collect();
    assert_eq!(lines[0], format!("id={}", node_id::hex(NODE)));
    assert!(lines[1].starts_with("host="), "{record}");
    assert_eq!(lines[2], "claim=unclaimed");
    assert_eq!(lines[3], "pinned=");
    assert_eq!(lines[4], "pending=");
    assert_eq!(lines[5], "origin=");
    // `up` only the status answer carries, and only where /proc/uptime is.
    assert!(
        lines[6].starts_with("up=") && lines[6]["up=".len()..].parse::<u64>().is_ok(),
        "{record}"
    );

    for t in tasks {
        t.abort();
    }
    let _ = pi.stop().await;
    let _ = std::fs::remove_dir_all(&state);
}

/// PN24 A node that answers `sys/info` answers all of its keys: callers
/// take the first `sys/info` for "the node is up" (`mwctl`'s
/// `wait_for_board`) and send their request right behind it.
#[tokio::test(flavor = "multi_thread")]
async fn pn24_a_node_that_answers_sys_info_answers_every_key() {
    use middleware::transport::Target;
    use middleware::zenoh::ZenohError;
    use mw_posix_node::provision::Provision;

    let state = state_dir("ready");
    let (mut cluster, session) = zenoh_pair().await;
    let front = ZenohTransport::new(session.session().clone()).with_sender(NODE);
    let config = gateway_config(&state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let (_local_test, local_node) = pair();
    let device = DeviceParts {
        flash: open_state_flash(&state).expect("state"),
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: None,
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: Some(Provision::new(&state)),
        os: None,
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    let served = mw_posix_node::sysnode::keys_served(["sys/info".to_owned()], false, false);
    let others: Vec<String> = served
        .iter()
        .filter(|k| *k != "sys/info")
        .cloned()
        .collect();

    let caller = tokio::spawn(async move {
        let opts = RequestOptions::DEFAULT
            .with_target(Target::Node(NODE))
            .with_timeout(Duration::from_secs(5));
        let mut out = vec![0u8; 1024];
        let info = Key::from_static("sys/info");
        while cluster
            .request_with(info, &[], &mut out, &opts)
            .await
            .is_err()
        {
            tokio::task::yield_now().await;
        }
        let mut silent = Vec::new();
        // The last one first: that is where a node still starting is caught.
        for name in others.iter().rev() {
            let key = Key::new(name).expect("a key");
            let answer = cluster.request_with(key, &[], &mut out, &opts).await;
            if matches!(answer, Err(ZenohError::NoReply)) {
                silent.push(name.clone());
            }
        }
        silent
    });
    let tasks = mw_posix_node::sysnode::serve(&front, &sys, &pi.direct(), served)
        .await
        .expect("serve");
    let silent = tokio::time::timeout(TIMEOUT, caller).await;
    assert_eq!(silent.expect("in time").expect("the caller"), [""; 0]);

    for t in tasks {
        t.abort();
    }
    let _ = pi.stop().await;
    let _ = std::fs::remove_dir_all(&state);
}

/// PN23 `mwctl --zenoh --node <id> deploy`: the deploy keys
/// (`sysnode::DEPLOY_KEYS`) are served per node straight from the
/// controller, so a signed payload is installed and started over the mesh
/// without a `gw/sys` updater — which could never have admitted the
/// request, since a Zenoh query carries no principal. A claimed node takes
/// the transfer, needs the pinned key's signature on the commit and on the
/// `start`, and refuses a replay of the same control counter.
#[tokio::test(flavor = "multi_thread")]
async fn pn23_a_signed_payload_is_deployed_and_started_over_zenoh_per_node() {
    use middleware::transport::Target;

    let state = state_dir("deploy");
    let (mut cluster, session) = zenoh_pair().await;
    let front = ZenohTransport::new(session.session().clone()).with_sender(NODE);
    let (local_test, local_node) = pair();
    let config = gateway_config(&state);
    let store = ControlStore::in_dir(&config.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    let device = DeviceParts {
        flash: open_state_flash(&state).expect("state"),
        facts: facts(NODE),
        limits: limits(1024 * 1024),
        certs: None,
        local: Some(local_node),
        driver: Box::new(mw_posix_node::driver::NoDriver),
        provision: None,
        os: None,
        native: None,
    };
    let gateway = GatewayParts {
        bridge: config.bridge_with_floor(floor),
        options: config.shell_options(),
        store,
    };
    let (pi, sys) = start(device, gateway, session).await.expect("start");
    let mut local: Local = SerialLink::with_inbox(local_test);
    // Exactly what app.rs serves: the gateway's allowlist and the deploy
    // keys, with no Linux A/B root.
    let keys_served = mw_posix_node::sysnode::keys_served(
        config.sys_allow.keys().map(|k| k.as_str().to_owned()),
        false,
        false,
    );
    for k in mw_posix_node::sysnode::DEPLOY_KEYS {
        assert!(
            keys_served.iter().any(|s| s == k.as_str()),
            "{}",
            k.as_str()
        );
    }
    let tasks = mw_posix_node::sysnode::serve(&front, &sys, &pi.direct(), keys_served)
        .await
        .expect("serve");
    let opts = RequestOptions::DEFAULT
        .with_target(Target::Node(NODE))
        .with_timeout(Duration::from_secs(5));
    async fn ask(
        cluster: &mut ZenohTransport,
        opts: &RequestOptions<'_>,
        key: Key<'static>,
        body: &[u8],
    ) -> Result<Vec<u8>, HandlerError> {
        let mut out = vec![0u8; 4096];
        let n = tokio::time::timeout(TIMEOUT, async {
            loop {
                match cluster.request_with(key, body, &mut out, opts).await {
                    Ok(r) => return Ok(r.len()),
                    Err(middleware::zenoh::ZenohError::Handler(e)) => return Err(e),
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        })
        .await
        .expect("answered");
        n.map(|n| out[..n].to_vec())
    }
    let status = |cluster: &mut ZenohTransport| {
        let opts = &opts;
        let mut cluster = cluster.clone();
        async move {
            let raw = ask(&mut cluster, opts, keys::INFO, &[])
                .await
                .expect("sys/info");
            DeviceInfo::decode(&raw).expect("decode").status
        }
    };
    // Claimed over the local link (physical access), as a board is over USB.
    local_request(
        &mut local,
        "sys/trust/claim",
        test_seed().public_key().as_bytes(),
    )
    .await
    .expect("claim");

    // The transfer and a commit signed by the pinned key, all over Zenoh.
    let image = demo();
    let auth = sign_commit(&image, &test_seed(), Version(1_761_600_000)).expect("sign");
    let steps = upload_plan(&image, None, Some(auth)).expect("plan");
    let (commit, transfer) = steps.split_last().expect("steps");
    for step in transfer {
        ask(&mut cluster, &opts, step.key, &step.body)
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", step.key.as_str()));
    }
    // (An unsigned commit on a claimed node is refused on every link and
    // abandons the transfer; the service tests cover that rule, so this
    // one does not spend its transfer on it.)
    ask(&mut cluster, &opts, commit.key, &commit.body)
        .await
        .expect("signed commit");
    assert_eq!(status(&mut cluster).await, PayloadStatus::Stopped);

    // The start needs a control request signed for this node and command.
    let signed = |op: ControlOp, counter: u64| {
        sign_control(
            &test_seed(),
            op,
            &mwctl::zlink::target(NODE),
            ControlCounter(counter),
        )
        .expect("sign")
        .encode()
        .to_vec()
    };
    assert_eq!(
        ask(&mut cluster, &opts, keys::START, &[]).await,
        Err(HandlerError::Denied),
        "unsigned"
    );
    ask(
        &mut cluster,
        &opts,
        keys::START,
        &signed(ControlOp::Start, 1),
    )
    .await
    .expect("signed start");
    assert_eq!(status(&mut cluster).await, PayloadStatus::Running);
    // The same request again: refused, the payload keeps running.
    assert_eq!(
        ask(
            &mut cluster,
            &opts,
            keys::START,
            &signed(ControlOp::Start, 1)
        )
        .await,
        Err(HandlerError::Denied),
        "replayed counter"
    );
    assert_eq!(status(&mut cluster).await, PayloadStatus::Running);
    ask(&mut cluster, &opts, keys::STOP, &signed(ControlOp::Stop, 2))
        .await
        .expect("signed stop");
    assert_eq!(status(&mut cluster).await, PayloadStatus::Stopped);

    for t in tasks {
        t.abort();
    }
    let _ = pi.stop().await;
    let _ = std::fs::remove_dir_all(&state);
}
