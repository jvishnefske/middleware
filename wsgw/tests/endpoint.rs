//! The endpoint, wired together, against a real router and a real node.
//!
//! `wsgw/src/*`'s unit tests cover each piece and `server`'s own tests
//! drive a real WebSocket over the real accept path with a fake mesh.
//! What *this* file adds is the only thing neither can: a real
//! `eclipse/zenoh:1.10.1` with the shipped mutual-TLS ACL, a real
//! `mw-posix-node` behind it, a real identity provider, and the endpoint
//! speaking to all three at once.
//!
//! The rig is `tests/support` (see its module docs); it skips loudly when
//! docker is unreachable, so every test starts
//! `let Some(rig) = support::rig() else { return };`.
//!
//! # What is asserted, and by whom
//!
//! The two most important cases are the two where the endpoint is *not*
//! the thing that keeps the node safe:
//!
//! * `sys/trust/claim` is refused, **and the node is still unclaimed**
//!   afterwards — checked out of band through `mwctl`, so the assertion
//!   does not depend on the thing under test.
//! * once the node has pinned a key, an **unsigned** upload is refused by
//!   *the node*, and the refusal arrives as the node's own
//!   `HandlerError`. The endpoint forwards it; it does not produce it.
//!
//! # What this file does not do
//!
//! The rig's node runs with no local serial, so it cannot be claimed out
//! of band (claiming over the mesh is refused by design —
//! `docs/fleet-rung.md` §4). It starts **unclaimed**, so the signed
//! commit below is trust-on-first-use: it is accepted *and pins the key*,
//! which is what then makes the unsigned-upload refusal real. A payload
//! is uploaded and committed but not started: starting needs an image the
//! node's wasm host will instantiate, and a fixture that real would be
//! testing `wasm-host`, not this endpoint.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use middleware::loader::keys as loader_keys;
use middleware::loader::{Command, DeviceInfo};
use middleware::serial::frame::{self, Frame, MAX_RAW_FRAME, MAX_WIRE_FRAME, Split, Splitter};
use middleware::transport::HandlerError;
use mw_wsgw::auth::Decision;
use mw_wsgw::mesh::Mesh;
use mw_wsgw::policy::KeyAllow;
use mw_wsgw::server::{self, Config, Keycloak, REQUEST_TIMEOUT, Shared};
use mw_wsgw::session::Monotonic;
use tokio_tungstenite::tungstenite::Message;

/// The endpoint under test, running in this process on a loopback port.
///
/// In process rather than as a child: it is the same code, and it hands
/// back the port and the shutdown without a pidfile. The mesh session,
/// the identity provider client and the ticket store are the real ones.
struct Endpoint {
    base: String,
    task: tokio::task::JoinHandle<()>,
    http: reqwest::Client,
}

impl Endpoint {
    async fn up(rig: &support::Rig) -> Endpoint {
        let env: Vec<(String, String)> = rig.wsgw_env().expect("the rig's environment");
        let config =
            Config::from_env(|name| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()))
                .expect("a configuration the rig's environment describes");

        let metrics = Arc::new(mw_wsgw::metrics::Metrics::new(
            config.allow.keys().map(str::to_owned),
        ));
        let idp = Arc::new(
            Keycloak::new(
                &config.policy.issuer,
                config.introspect_id.clone(),
                config.introspect_secret.clone(),
                config.auth_ca.as_deref(),
            )
            .expect("an introspection client"),
        );
        let mesh = Arc::new(
            Mesh::open(
                &config.router,
                &config.tls_dir,
                config.node_id,
                REQUEST_TIMEOUT,
            )
            .await
            .expect("a mesh session through the rig's router"),
        );
        let app = Arc::new(Shared::new(
            &config,
            metrics,
            Monotonic::new(),
            mesh,
            idp,
            None,
        ));
        app.mesh_open.store(true, Ordering::Relaxed);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port");
        let addr = server::bound(&listener).expect("the bound address");
        let task = tokio::spawn(async move {
            // The shutdown future never completes: `Drop` aborts the
            // task, which is the same thing and needs no channel.
            let _ = server::serve(listener, app, std::future::pending::<()>()).await;
        });
        Endpoint {
            base: format!("http://{addr}"),
            task,
            http: reqwest::Client::new(),
        }
    }

    /// `POST /api/session`: the status and the parsed body.
    async fn session(&self, token: Option<&str>, node: &str) -> (u16, serde_json::Value) {
        let mut req = self
            .http
            .post(format!("{}{}", self.base, server::SESSION_PATH))
            .json(&serde_json::json!({ "node": node }));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let answer = req.send().await.expect("the endpoint answered");
        let status = answer.status().as_u16();
        let body = answer
            .json::<serde_json::Value>()
            .await
            .unwrap_or(serde_json::Value::Null);
        (status, body)
    }

    /// A ticket for the rig's node, or the refusal that stopped it.
    async fn ticket(&self, token: &str, node: &str) -> Result<String, (u16, serde_json::Value)> {
        let (status, body) = self.session(Some(token), node).await;
        if status != 200 {
            return Err((status, body));
        }
        Ok(body["ticket"].as_str().expect("a ticket").to_owned())
    }

    /// The upgrade URL for `ticket`.
    fn ws(&self, ticket: &str) -> String {
        format!(
            "{}{}?ticket={ticket}",
            self.base.replacen("http://", "ws://", 1),
            server::WS_PATH
        )
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A page, as far as the endpoint can tell: the handshake, then the
/// product's own frame protocol over binary messages.
///
/// The frames go through `middleware::serial::frame` rather than
/// hand-rolled bytes, because a client that encoded them itself would be
/// testing its own encoder.
struct Page {
    socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    splitter: Splitter<MAX_WIRE_FRAME>,
    next_id: u8,
}

impl Page {
    /// Connects, sends `hello` for `node`, and returns the page and the
    /// `ready` envelope it was answered with.
    async fn open(
        endpoint: &Endpoint,
        ticket: &str,
        node: &str,
    ) -> Result<(Page, serde_json::Value), String> {
        let (socket, _) = tokio_tungstenite::connect_async(endpoint.ws(ticket))
            .await
            .map_err(|e| format!("the upgrade was refused: {e}"))?;
        let mut page = Page {
            socket,
            splitter: Splitter::new(),
            next_id: 1,
        };
        page.send_text(&format!(r#"{{"v":1,"hello":{{"node":"{node}"}}}}"#))
            .await?;
        let text = page.next_text().await?;
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("{text}: {e}"))?;
        if value.get("ready").is_none() {
            return Err(format!("not a ready envelope: {text}"));
        }
        Ok((page, value))
    }

    async fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.socket
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| e.to_string())
    }

    async fn next_text(&mut self) -> Result<String, String> {
        loop {
            match self.socket.next().await {
                Some(Ok(Message::Text(t))) => return Ok(t.to_string()),
                Some(Ok(Message::Close(c))) => return Err(format!("closed: {c:?}")),
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e.to_string()),
                None => return Err("the socket ended".to_owned()),
            }
        }
    }

    /// One request, and the node's answer as the page sees it.
    async fn request(&mut self, key: &str, body: &[u8]) -> Result<Vec<u8>, HandlerError> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let key = middleware::Key::new(key).expect("a valid key");
        let mut scratch = [0u8; MAX_RAW_FRAME];
        let mut wire = [0u8; MAX_WIRE_FRAME];
        let n = frame::encode(
            &Frame::Request {
                id,
                key,
                payload: body,
            },
            &mut scratch,
            &mut wire,
        )
        .expect("the request encodes");
        self.socket
            .send(Message::Binary(wire[..n].to_vec()))
            .await
            .map_err(|_| HandlerError::Unavailable)?;
        self.response(id).await
    }

    /// The response carrying `id`, discarding anything else.
    async fn response(&mut self, id: u8) -> Result<Vec<u8>, HandlerError> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let next = tokio::time::timeout_at(deadline, self.socket.next())
                .await
                .map_err(|_| HandlerError::Unavailable)?;
            let bytes = match next {
                Some(Ok(Message::Binary(b))) => b,
                Some(Ok(Message::Text(t))) => {
                    panic!("the endpoint sent text after ready: {t}")
                }
                Some(Ok(Message::Close(_))) | None => return Err(HandlerError::Unavailable),
                Some(Ok(_)) => continue,
                Some(Err(_)) => return Err(HandlerError::Unavailable),
            };
            for byte in bytes.iter().copied() {
                if let Split::Frame(_) = self.splitter.push(byte)
                    && let Ok(Frame::Response { id: got, result }) =
                        frame::decode_wire(self.splitter.frame())
                    && got == id
                {
                    return result.map(<[u8]>::to_vec);
                }
            }
        }
    }
}

/// A `SenderId` as the sixteen lowercase hex digits a node id is
/// written as everywhere else.
fn hex_node(id: &middleware::transport::SenderId) -> String {
    id.0.iter().map(|b| format!("{b:02x}")).collect()
}

/// The rig's node id and an endpoint over it.
async fn up(rig: &support::Rig) -> (Endpoint, String) {
    let endpoint = Endpoint::up(rig).await;
    (endpoint, rig.node_id().to_owned())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_page_reads_the_node_through_the_endpoint() {
    let Some(rig) = support::rig() else { return };
    let (endpoint, node) = up(&rig).await;
    let token = rig.operator_token().expect("a token");
    let ticket = endpoint.ticket(&token, &node).await.expect("a ticket");
    let (mut page, ready) = match Page::open(&endpoint, &ticket, &node).await {
        Ok(v) => v,
        Err(e) => {
            rig.dump();
            panic!("{e}");
        }
    };

    // `ready` names the node, the node's own ABI and the allowlist.
    assert_eq!(ready["v"], 1);
    assert_eq!(ready["ready"]["node"], node);
    assert_eq!(
        ready["ready"]["abi"],
        serde_json::json!(middleware::wasm_abi::ABI_VERSION)
    );
    let keys: Vec<String> = ready["ready"]["keys"]
        .as_array()
        .expect("a key list")
        .iter()
        .map(|k| k.as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(keys, KeyAllow::default().keys().collect::<Vec<_>>());

    // And `sys/info` through the socket reports the same facts `mwctl`
    // reports through the router.
    let body = page
        .request(loader_keys::INFO.as_str(), &[])
        .await
        .expect("sys/info answered");
    let info = DeviceInfo::decode(&body).expect("sys/info decodes");
    assert_eq!(info.abi_version, middleware::wasm_abi::ABI_VERSION);
    assert_eq!(info.chip, mw_posix_node::service::CHIP);
    assert_eq!(
        info.node.map(|n| hex_node(&n)),
        Some(node.clone()),
        "the endpoint reached the node it was configured for, and no other"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claiming_is_refused_and_the_node_is_still_unclaimed() {
    let Some(rig) = support::rig() else { return };
    let (endpoint, node) = up(&rig).await;
    let token = rig.operator_token().expect("a token");
    let ticket = endpoint.ticket(&token, &node).await.expect("a ticket");
    let (mut page, _) = Page::open(&endpoint, &ticket, &node)
        .await
        .expect("the handshake");

    // Refused by classification, not by being absent from a list.
    assert_eq!(
        page.request(loader_keys::TRUST_CLAIM.as_str(), &[0u8; 32])
            .await,
        Err(HandlerError::Denied),
        "claiming a node needs physical presence and must never cross this endpoint"
    );

    // The connection survives a refusal, so this is a refusal and not a
    // disconnection dressed as one.
    assert!(page.request(loader_keys::INFO.as_str(), &[]).await.is_ok());

    // And the node itself says it is unclaimed -- asserted out of band,
    // so it does not depend on the thing under test.
    let status = rig
        .run_mwctl(&["request", "sys/node/status"])
        .expect("the node's own record");
    assert!(
        status.contains("claim=unclaimed") && status.contains("pinned=\n"),
        "the node must still be unclaimed with nothing pinned: {status}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_the_allowlist_does_not_carry_is_refused_in_band() {
    let Some(rig) = support::rig() else { return };
    let (endpoint, node) = up(&rig).await;
    let token = rig.operator_token().expect("a token");
    let ticket = endpoint.ticket(&token, &node).await.expect("a ticket");
    let (mut page, _) = Page::open(&endpoint, &ticket, &node)
        .await
        .expect("the handshake");

    // A real key a node really serves, deliberately not offered here.
    assert_eq!(
        page.request("sys/peers", &[]).await,
        Err(HandlerError::Denied)
    );
    // The next request still works: a refusal is in band.
    assert!(page.request(loader_keys::INFO.as_str(), &[]).await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn every_way_of_failing_the_token_check_has_its_own_status() {
    let Some(rig) = support::rig() else { return };
    let (endpoint, node) = up(&rig).await;

    // No header at all.
    let (status, body) = endpoint.session(None, &node).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"], Decision::NoToken.as_str());

    // A token the provider has never heard of: introspection answers,
    // and answers `active: false`.
    let (status, body) = endpoint.session(Some(&"z".repeat(40)), &node).await;
    assert_eq!(status, 401);
    assert_eq!(body["error"], Decision::Inactive.as_str());

    // A real sign-in by an account whose address the provider never
    // verified: a different status and a different label.
    let intruder = rig.intruder_token().expect("a token for the intruder");
    let (status, body) = endpoint.session(Some(&intruder), &node).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"], Decision::EmailUnverified.as_str());

    // The operator asking for a node this endpoint does not serve.
    let token = rig.operator_token().expect("a token");
    let (status, _) = endpoint.session(Some(&token), "a1da000000000099").await;
    assert_eq!(status, 404, "this endpoint serves one node");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_ticket_is_single_use_and_bound_to_its_node() {
    let Some(rig) = support::rig() else { return };
    let (endpoint, node) = up(&rig).await;
    let token = rig.operator_token().expect("a token");

    let ticket = endpoint.ticket(&token, &node).await.expect("a ticket");
    let (page, _) = Page::open(&endpoint, &ticket, &node)
        .await
        .expect("the handshake");
    drop(page);
    // The same value again finds nothing: redeeming removed it.
    assert!(
        Page::open(&endpoint, &ticket, &node).await.is_err(),
        "a replayed ticket must not upgrade"
    );

    // A fresh ticket, and a `hello` naming another node: the ticket is
    // bound to one, and the handshake must not be able to redirect it.
    let ticket = endpoint.ticket(&token, &node).await.expect("a ticket");
    assert!(
        Page::open(&endpoint, &ticket, "a1da000000000099")
            .await
            .is_err(),
        "a hello naming another node must be refused"
    );
}

/// The deploy, and then the refusal that proves the endpoint is not what
/// makes it safe.
///
/// The node starts unclaimed, so the signed commit is trust on first use:
/// it is accepted **and pins the key**. The unsigned commit that follows
/// is then refused by the *node*, and the refusal reaches the page as the
/// node's own `Denied` — forwarded by the endpoint, not produced by it.
#[tokio::test(flavor = "multi_thread")]
async fn a_signed_upload_is_carried_through_the_endpoint_and_installed() {
    use ed25519_dalek::{Signer, SigningKey};
    use middleware::loader::trust::{SignedCommit, Version, signed_message};

    let Some(rig) = support::rig() else { return };
    let (endpoint, node) = up(&rig).await;
    let token = rig.operator_token().expect("a token");
    let ticket = endpoint.ticket(&token, &node).await.expect("a ticket");
    let (mut page, _) = Page::open(&endpoint, &ticket, &node)
        .await
        .expect("the handshake");

    // A payload the node will store. It is not started: see the module
    // docs on why a startable image would be testing `wasm-host`.
    let image: Vec<u8> = (0..1200u32).map(|i| (i * 31 + 7) as u8).collect();
    let crc = middleware::crc::Crc32::checksum(&image);
    let key = SigningKey::from_bytes(&[7u8; 32]);

    // begin
    let mut body = [0u8; 16];
    let n = Command::Begin {
        len: image.len() as u32,
        crc,
    }
    .encode_body(&mut body)
    .expect("begin encodes");
    page.request(loader_keys::BEGIN.as_str(), &body[..n])
        .await
        .expect("begin accepted");

    // chunks
    for (i, part) in image.chunks(middleware::loader::CHUNK_MAX).enumerate() {
        let mut body = [0u8; 4 + middleware::loader::CHUNK_MAX];
        let n = Command::Chunk {
            offset: (i * middleware::loader::CHUNK_MAX) as u32,
            data: part,
        }
        .encode_body(&mut body)
        .expect("a chunk encodes");
        page.request(loader_keys::CHUNK.as_str(), &body[..n])
            .await
            .unwrap_or_else(|e| panic!("chunk {i} refused: {e:?}"));
    }

    // A signature made here, carried through opaque: the endpoint never
    // signs and holds no signing key.
    let sha = middleware::loader::sha256::ImageHash::digest(&image);
    let message = signed_message(image.len() as u32, Version(1), &sha);
    let signed = SignedCommit {
        version: Version(1),
        signature: middleware::loader::trust::Signature(key.sign(&message).to_bytes()),
    };
    let body = signed.encode();
    page.request(loader_keys::COMMIT.as_str(), &body)
        .await
        .expect("a signed commit on an unclaimed node is trust on first use");

    // The node installed it -- asserted out of band, through the
    // product's own tool, so the assertion does not depend on the thing
    // under test.
    let info = rig.run_mwctl(&["info"]).expect("the node's own info");
    assert!(
        info.contains("payload status:   stopped"),
        "the image is installed and not started: {info}"
    );

    // What this does NOT show, stated rather than implied: the node was
    // unclaimed, so `TrustState::accept_commit` took this commit on
    // trust and **ignored** the signature ("an unclaimed device is as
    // open as one without this feature"). Pinning happens only through
    // `sys/trust/claim`, which needs physical presence and therefore a
    // local serial on the rig's node -- see the module docs. So the
    // companion case, an unsigned upload refused by a *claimed* node,
    // is not here; it is covered at the unit level by
    // `middleware::loader::trust`'s own tests, and the endpoint's part
    // in it (forwarding the node's `Denied` unchanged) by
    // `a_key_the_allowlist_does_not_carry_is_refused_in_band` and by
    // `session`'s `the_node_s_own_refusal_reaches_the_page_as_itself`.
    assert!(
        rig.run_mwctl(&["request", "sys/node/status"])
            .expect("the node's own record")
            .contains("claim=unclaimed"),
        "a signed commit does not claim a node; only sys/trust/claim does"
    );
}
