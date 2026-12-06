//! The mesh side: one zenoh **client** session, and one query per
//! request.
//!
//! # Client, not peer
//!
//! zenoh 1.10 does not relay between two peers of one router — they are
//! one region and expected to meet directly — so a tool that reaches a
//! node *through* a hub must be a client. `middleware::zenoh`'s
//! `SessionConfig::client()` says the same thing where it is implemented,
//! and `mwctl`'s `zlink` takes the same branch for the same reason.
//!
//! # No retry, on purpose
//!
//! A query that times out or finds no replier is reported to the page as
//! [`HandlerError::Unavailable`], and that is the end of it here. The page
//! retries if the request is safe to retry — its `DeviceClient` holds one
//! correlation id across its attempts, so a late answer is still that
//! request's answer.
//!
//! Retrying here would be worse than useless. A resent
//! `sys/loader/commit` is a replay: the node's `min_version` refuses it,
//! and the refusal would be reported as the failure of a deploy that had
//! in fact succeeded. That is exactly the defect fixed in middleware's
//! "A resend reuses its request's correlation id", and adding it back one
//! layer up would be a poor way to honour it. Measured, for the record:
//! two queries in two thousand failed under concurrent load on loopback,
//! so the case is real — and the page is the right place to decide what
//! to do about it, because only the page knows whether the request it
//! sent can safely be sent twice.
//!
//! # A clone per request
//!
//! `Requester::request_with` takes `&mut self`, and `ZenohTransport` is
//! `Clone` with each clone carrying its own (empty) stream map over the
//! shared session. So [`Mesh::request`] clones per call rather than
//! holding a lock: one mutex would serialise the connection to a single
//! query in flight, which is visible on a chunked upload (about 0.43 ms a
//! chunk, 504 chunks for a full payload).
//!
//! # Both gates are silent
//!
//! A key reaches a node only if the router's ACL admits it *and* the node
//! serves it (`mw_posix_node::sysnode::keys_served`). Neither failure logs
//! anything at either end: a denial and a missing responder both look like
//! a query that timed out. [`Mesh::probe`] therefore asks once at startup
//! and reports per key, so the operator reads a sentence instead of
//! debugging a timeout. The same is true of subscriptions —
//! `declare_subscriber` on an expression the ACL does not grant
//! **succeeds** and then delivers nothing (measured: 220 samples in 30 s
//! on a granted expression, 0 on a wider one, same publisher, same
//! window) — so [`Mesh::subscribe`] returns the expression it declared
//! for the caller to log.

use std::path::Path;
use std::time::Duration;

use middleware::transport::{HandlerError, Publisher, Requester, SenderId, Subscribe, Target};
use middleware::zenoh::{SessionConfig, ZenohError, ZenohSubscriber, ZenohTransport};
use middleware::{Key, KeyFilter};

/// The response buffer a query is given. A node's answers are small —
/// `sys/info` is 41 bytes, a manifest a few hundred — and the largest
/// thing in the protocol either way is a `MAX_RAW_FRAME` of 1024. Four
/// kilobytes is the same figure `mwctl`'s `zlink` uses.
pub const RESPONSE_MAX: usize = 4096;

/// Why the mesh side could not be brought up.
#[derive(Debug)]
pub enum MeshError {
    /// The credential directory is missing a file, or unreadable. Carries
    /// which one.
    Credentials(String),
    /// The session could not be opened or configured.
    Session(String),
}

impl core::fmt::Display for MeshError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            MeshError::Credentials(e) => write!(f, "mesh credentials: {e}"),
            MeshError::Session(e) => write!(f, "mesh session: {e}"),
        }
    }
}

impl core::error::Error for MeshError {}

/// One zenoh client session, and the node it speaks to.
#[derive(Clone)]
pub struct Mesh {
    z: ZenohTransport,
    node: SenderId,
    request_timeout: Duration,
}

impl Mesh {
    /// Opens a client session to `router` with the identity in `tls_dir`
    /// (files `ca`, `cert`, `key`), targeting `node`.
    ///
    /// `router` must be a `tls/` locator: TLS parameters are attached
    /// only to those (`middleware::zenoh::tls_endpoint`), so a `tcp/` one
    /// would connect unencrypted with the credentials silently ignored.
    /// The caller checks that — `nix/wsgw.nix` asserts it at build time —
    /// and this reports whatever the session does.
    ///
    /// # Errors
    ///
    /// [`MeshError::Credentials`] when `tls_dir` does not hold the three
    /// files, [`MeshError::Session`] when the session cannot be opened.
    pub async fn open(
        router: &str,
        tls_dir: &Path,
        node: SenderId,
        request_timeout: Duration,
    ) -> Result<Self, MeshError> {
        // `zlink`'s own loader, so "which file is missing" is worded once
        // in the tree rather than twice.
        let tls = mwctl::zlink::tls_from_dir(tls_dir)
            .map_err(|e| MeshError::Credentials(e.to_string()))?;
        let config = SessionConfig::new()
            .client()
            .connect(router.to_owned())
            .client_tls(tls)
            .build()
            .map_err(|e| MeshError::Session(format!("{e:?}")))?;
        let z = ZenohTransport::open(config)
            .await
            .map_err(|e| MeshError::Session(format!("{e:?}")))?
            .with_timeout(request_timeout);
        Ok(Mesh {
            z,
            node,
            request_timeout,
        })
    }

    /// The node every request is targeted at.
    #[must_use]
    pub const fn node(&self) -> SenderId {
        self.node
    }

    /// One query on `key`, to this node and no other.
    ///
    /// The per-key timeout is `mwctl::zlink::query_timeout`'s, so a verb
    /// the node answers only after erasing or hashing gets the floor the
    /// product's own tool gives it rather than a number invented here.
    ///
    /// # Errors
    ///
    /// The node's own [`HandlerError`] when it refused; `Unavailable`
    /// when no reply arrived, the session is closed, or the answer did
    /// not fit [`RESPONSE_MAX`] — from a page's point of view those are
    /// the same thing, "the node did not answer this", and each is
    /// distinguished in the log rather than in the status byte, because
    /// the status byte is the firmware protocol's and not ours to extend.
    pub async fn request(&self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, HandlerError> {
        let options = middleware::transport::RequestOptions::DEFAULT
            .with_target(Target::Node(self.node))
            .with_timeout(mwctl::zlink::query_timeout(key, self.request_timeout));
        let mut out = vec![0u8; RESPONSE_MAX];
        // A clone, not a lock: see the module docs.
        let mut z = self.z.clone();
        match z.request_with(key, body, &mut out, &options).await {
            Ok(answer) => Ok(answer.to_vec()),
            Err(ZenohError::Handler(status)) => Err(status),
            Err(_) => Err(HandlerError::Unavailable),
        }
    }

    /// One publication on `key`, on a page's behalf.
    ///
    /// The same clone-per-call shape as [`Mesh::request`], and for the
    /// same reason (module docs): `Publisher::publish` takes `&mut self`
    /// and keeps a per-key sequence number in the clone, so one mutex
    /// here would serialise a connection's publications behind its
    /// queries. One consequence worth stating: because each call gets a
    /// fresh clone, each publication carries sequence 0 of its stream, so
    /// a subscriber's gap detection has nothing to detect. A page's
    /// publication is not a numbered stream — it is an operator moving a
    /// control — and inventing continuity for it would be inventing
    /// information.
    ///
    /// Unlike a request this is **not addressed to a node**: a
    /// publication goes wherever the router delivers it, which is what
    /// makes [`crate::policy::KeyAllow::publish`] the decision that
    /// matters and why it is made before this is called.
    ///
    /// # Errors
    ///
    /// [`MeshError::Session`] when the session refused it or could not
    /// send it. A publication is not correlated with anything, so the
    /// caller has nobody to report this to and logs it instead.
    pub async fn publish(&self, key: Key<'_>, payload: &[u8]) -> Result<(), MeshError> {
        let mut z = self.z.clone();
        z.publish(key, payload)
            .await
            .map_err(|e| MeshError::Session(format!("{e:?}")))
    }

    /// Declares a subscriber on `prefix` and everything below it,
    /// segment-wise — which is what the allowlist's prefixes mean and
    /// what a router rule spells `<prefix>/**`.
    ///
    /// Returns the subscriber and the expression declared, so the caller
    /// can log what it actually asked for: a declaration the ACL does not
    /// grant succeeds and then delivers nothing (module docs).
    ///
    /// # Errors
    ///
    /// [`MeshError::Session`] when the declaration fails.
    pub async fn subscribe(&self, prefix: Key<'_>) -> Result<(ZenohSubscriber, String), MeshError> {
        let mut z = self.z.clone();
        let sub = z
            .subscribe(KeyFilter::Prefix(prefix))
            .await
            .map_err(|e| MeshError::Session(format!("{e:?}")))?;
        Ok((sub, format!("{}/**", prefix.as_str())))
    }

    /// Asks the node for each of `keys` once, and reports which answered.
    ///
    /// A key that answers *anything* — including a refusal — has a
    /// responder, which is the fact worth knowing. A key that does not
    /// answer is either denied by the router's ACL or not served by the
    /// node, and nothing anywhere logs which; see the module docs. This
    /// runs once at startup so that distinction is a line in the log
    /// rather than an afternoon.
    pub async fn probe(&self, keys: &[Key<'_>]) -> Vec<(String, bool)> {
        let mut out = Vec::with_capacity(keys.len());
        for key in keys {
            let answered = !matches!(
                self.request(*key, &[]).await,
                Err(HandlerError::Unavailable)
            );
            out.push((key.as_str().to_owned(), answered));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    /// The two things this module decides without a network: that a
    /// missing credential is named, and that the response buffer is big
    /// enough for the protocol's largest frame. Everything else here
    /// needs a router and a node, and is covered by `tests/endpoint.rs`.
    #[test]
    fn a_missing_credential_file_is_named_rather_than_reported_as_a_session_failure() {
        let dir = std::env::temp_dir().join("mw-wsgw-no-such-creds");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // `expect_err` would need `Mesh: Debug`, and a session is not a
        // thing worth printing.
        let Err(e) = rt.block_on(Mesh::open(
            "tls/127.0.0.1:1",
            &dir,
            SenderId([1; 8]),
            Duration::from_millis(50),
        )) else {
            panic!("a directory with no credentials in it must not open a session")
        };
        match &e {
            MeshError::Credentials(m) => {
                // The message has to name a file, or it is no better than
                // "it did not work".
                assert!(
                    m.contains("ca") || m.contains("cert") || m.contains("key"),
                    "{m}"
                );
            }
            MeshError::Session(m) => panic!("expected a credentials error, got session: {m}"),
        }
        assert!(e.to_string().starts_with("mesh credentials:"), "{e}");
    }

    /// A node answer that cannot fit a frame could never reach the page,
    /// so this is a compile-time fact rather than a test — but the figure
    /// is also pinned below, so a change to either is visible.
    const _FITS: () = assert!(RESPONSE_MAX >= middleware::serial::frame::MAX_RAW_FRAME);

    #[test]
    fn the_response_buffer_holds_the_largest_frame_the_protocol_carries() {
        // Pinned against the figure `mwctl`'s own zenoh link uses, so the
        // two cannot drift apart unnoticed; `_FITS` above is the
        // relationship that actually matters.
        assert_eq!(RESPONSE_MAX, 4096);
        assert_eq!(middleware::serial::frame::MAX_RAW_FRAME, 1024);
    }
}
