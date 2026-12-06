//! `mw-wsgw`: configuration from the environment, then serve.
//!
//! What the service *is* lives in [`mw_wsgw`]'s module docs and in
//! `docs/wsgw.md`. This file is deliberately thin: it reads the
//! environment, refuses a configuration that would accept nobody, opens
//! the mesh, says out loud what the two silent gates are doing, and hands
//! over.
//!
//! # Why it says so much on startup
//!
//! `docs/wsgw.md` §8: a key reaches a node only if the router's ACL
//! admits it **and** the node serves a responder for it, and *neither*
//! failure logs anything at either end — both look exactly like a query
//! that timed out. The same is true of a subscription:
//! `declare_subscriber` on an expression the ACL does not grant succeeds
//! and then delivers nothing (measured: 220 samples in 30 s on a granted
//! expression, 0 on a wider one, same publisher, same window). So this
//! probes the node once per key and logs the expressions it actually
//! declared, which turns "wrong port or baud rate" into a line naming the
//! key and the two things that could be refusing it.
//!
//! # Why it refuses to start rather than running uselessly
//!
//! An empty `MW_WSGW_CLIENTS` or `MW_WSGW_ALLOW` accepts nobody, and a
//! service that starts and then refuses every operator is worse than one
//! that will not start: it looks healthy. `nix/wsgw.nix` asserts the same
//! thing at build time; [`mw_wsgw::auth::Policy::from_env`] asserts it
//! here, because the environment is not only written by Nix.

#![forbid(unsafe_code)]

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use mw_wsgw::mesh::Mesh;
use mw_wsgw::metrics::Metrics;
use mw_wsgw::server::{self, Config, Keycloak, REQUEST_TIMEOUT, Shared};
use mw_wsgw::session::{Monotonic, Publication, Telemetry, log};

fn main() -> ExitCode {
    // A multi-threaded runtime: a connection's requests are concurrent
    // up to `Limits::IN_FLIGHT` and a chunked upload is 504 round trips,
    // so the one thing this must not be is single-threaded.
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(e) => {
            log("start-failed", &[("error", e.to_string().into())]);
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // One JSON line like every other, and one sentence a reader
            // can act on: every message `Config::from_env` produces names
            // the variable and what it is for.
            log("start-failed", &[("error", e.as_str().into())]);
            eprintln!("mw-wsgw: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Configure, open the mesh, probe it, serve.
///
/// # Errors
///
/// A sentence naming what was missing or what refused, suitable for an
/// operator reading `journalctl` with no other context.
async fn run() -> Result<(), String> {
    let config = Config::from_env(|name| std::env::var(name).ok())?;
    let metrics = Arc::new(Metrics::new(config.allow.keys().map(str::to_owned)));
    // One clock for the process: a ticket's `session_deadline` is a
    // reading of it, so every connection has to share the origin.
    let clock = Monotonic::new();
    let idp = Arc::new(Keycloak::new(
        &config.policy.issuer,
        config.introspect_id.clone(),
        config.introspect_secret.clone(),
    )?);

    // The configuration, logged in full -- and it holds no secret that
    // can be printed (`auth::Secret`), so logging it in full is safe.
    log(
        "configured",
        &[
            ("listen", config.listen.as_str().into()),
            ("issuer", config.policy.issuer.as_str().into()),
            ("introspect", idp.url().into()),
            ("introspect_client", config.introspect_id.as_str().into()),
            ("audience", config.policy.audience.as_str().into()),
            ("clients", config.policy.clients.clone().into()),
            ("operators", config.policy.allow.len().into()),
            ("node", config.node.as_str().into()),
            ("router", config.router.as_str().into()),
            ("keys", config.allow.keys().collect::<Vec<_>>().into()),
            (
                "telemetry",
                config.allow.telemetry().collect::<Vec<_>>().into(),
            ),
        ],
    );

    let mesh = Arc::new(
        Mesh::open(
            &config.router,
            &config.tls_dir,
            config.node_id,
            REQUEST_TIMEOUT,
        )
        .await
        .map_err(|e| {
            format!(
                "the mesh session did not open ({e}); \
                 MW_ZENOH_ROUTER must be a tls/ locator and MW_ZENOH_TLS_DIR must hold \
                 ca, cert and key, with cert the leaf followed by its issuing CA"
            )
        })?,
    );

    // §8, the first silent gate: ask the node for every key a page may
    // reach and say which answered. A key that answers *anything*,
    // including a refusal, has a responder; one that does not is either
    // denied by the router's ACL or not served by the node, and nothing
    // anywhere logs which.
    let keys: Vec<middleware::Key<'_>> = config
        .allow
        .keys()
        .filter_map(|k| middleware::Key::new(k).ok())
        .collect();
    let probed = mesh.probe(&keys).await;
    let answered = probed.iter().filter(|(_, ok)| *ok).count();
    for (key, ok) in &probed {
        log(
            "probe",
            &[
                ("node", config.node.as_str().into()),
                ("key", key.as_str().into()),
                ("answered", (*ok).into()),
                (
                    "note",
                    if *ok {
                        serde_json::Value::Null
                    } else {
                        "no responder: either the router's ACL refuses this key for this \
                         endpoint's certificate, or the node serves no responder for it \
                         (MW_GATEWAY_SYS_ALLOW)"
                            .into()
                    },
                ),
            ],
        );
    }
    log(
        "probe-done",
        &[("answered", answered.into()), ("of", probed.len().into())],
    );

    // §8, the second silent gate: the exact expressions, logged, because
    // a declaration the ACL does not grant succeeds and then delivers
    // nothing. The prefixes are declared per connection (so a page that
    // is not watching telemetry costs no subscription), and what is
    // logged here is what each of them will ask for.
    let prefixes: Vec<String> = config.allow.telemetry().map(str::to_owned).collect();
    for prefix in &prefixes {
        log(
            "telemetry-declared",
            &[
                ("prefix", prefix.as_str().into()),
                ("expression", format!("{prefix}/**").into()),
                (
                    "note",
                    "the router's ACL must grant this expression to this endpoint's \
                     certificate as well; a declaration it does not grant succeeds and \
                     then delivers nothing"
                        .into(),
                ),
            ],
        );
    }
    if prefixes.is_empty() {
        log(
            "telemetry-declared",
            &[(
                "note",
                "MW_WSGW_ALLOW_TELEMETRY is empty, so no page will receive telemetry; \
                 that is the default on purpose (docs/wsgw.md section 5)"
                    .into(),
            )],
        );
    }

    let subscriptions = if prefixes.is_empty() {
        None
    } else {
        Some(subscriptions(Arc::clone(&mesh), prefixes))
    };

    let app = Arc::new(Shared::new(
        &config,
        Arc::clone(&metrics),
        clock,
        Arc::clone(&mesh),
        idp,
        subscriptions,
    ));
    app.mesh_open.store(true, Ordering::Relaxed);

    let listener = tokio::net::TcpListener::bind(&config.listen)
        .await
        .map_err(|e| {
            format!(
                "{} could not be bound ({e}); MW_WSGW_LISTEN is host:port",
                config.listen
            )
        })?;
    let addr = server::bound(&listener)?;
    log("serving", &[("listen", addr.to_string().into())]);
    server::serve(listener, app, shutdown()).await?;
    log("stopped", &[]);
    Ok(())
}

/// One connection's telemetry pump: one subscriber per configured prefix,
/// each feeding the session's bounded queue.
///
/// Per connection rather than one set of subscriptions fanned out, so a
/// page that is not watching telemetry costs the router nothing, and so
/// that one slow page's dropped samples are its own
/// (`wsgw_telemetry_dropped_total` moving means *a* page was behind, and
/// a shared ring would have made it everybody's).
fn subscriptions(mesh: Arc<Mesh>, prefixes: Vec<String>) -> server::Subscriptions {
    Arc::new(move |sink: Telemetry| {
        for prefix in prefixes.clone() {
            let mesh = Arc::clone(&mesh);
            // One task per prefix. Each holds a clone of the sink, so the
            // last one to notice the session has ended is the one that
            // closes the channel.
            let sink = sink.clone();
            tokio::spawn(async move {
                let Ok(key) = middleware::Key::new(&prefix) else {
                    return;
                };
                let (mut sub, declared) = match mesh.subscribe(key).await {
                    Ok(pair) => pair,
                    Err(e) => {
                        log(
                            "subscribe-failed",
                            &[
                                ("prefix", prefix.as_str().into()),
                                ("error", e.to_string().into()),
                            ],
                        );
                        return;
                    }
                };
                log("subscribed", &[("expression", declared.as_str().into())]);
                // Sized for the largest sample the transport can carry a
                // key and a payload in, so a wide key does not silently
                // truncate a narrow payload.
                let mut buf = vec![0u8; mw_wsgw::mesh::RESPONSE_MAX];
                loop {
                    if sink.is_closed() {
                        return;
                    }
                    match middleware::transport::Subscriber::recv(&mut sub, &mut buf).await {
                        Ok(sample) => {
                            let publication = Publication {
                                key: sample.key.as_str().to_owned(),
                                payload: sample.payload.to_vec(),
                            };
                            // `offer` never waits: a full queue drops the
                            // newest sample and counts it, because
                            // waiting on zenoh's FIFO would stall every
                            // other subscriber on that link.
                            sink.offer(publication);
                        }
                        Err(e) => {
                            log(
                                "subscription-ended",
                                &[
                                    ("expression", declared.as_str().into()),
                                    ("error", format!("{e:?}").into()),
                                ],
                            );
                            return;
                        }
                    }
                }
            });
        }
    })
}

/// `SIGTERM` or `SIGINT`, whichever comes first.
///
/// A graceful shutdown rather than an exit: an in-flight `POST` gets its
/// answer, and a page mid-upload gets a close frame it can report instead
/// of a reset connection. systemd sends `SIGTERM` (`nix/wsgw.nix`), and a
/// terminal sends `SIGINT`.
async fn shutdown() {
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            // No signal handler is not a reason to exit; the other one
            // (or the runtime ending) is still a way out.
            Err(_) => std::future::pending().await,
        }
    };
    let int = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    tokio::select! {
        () = term => log("signal", &[("signal", "SIGTERM".into())]),
        () = int => log("signal", &[("signal", "SIGINT".into())]),
    }
}
