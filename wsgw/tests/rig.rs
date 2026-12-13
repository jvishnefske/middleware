//! The rig's own smoke test: proof that `tests/support` brings up a real
//! external world, independent of the endpoint under test.
//!
//! Every `mw-wsgw` integration test rests on this rig, and the two gates
//! `docs/wsgw.md` §8 describes are *silent* — a router ACL denial and a
//! node that serves no responder for a key both look exactly like a query
//! that timed out. So a rig that is subtly wrong does not fail: it makes
//! every test above it time out for a reason nothing logs. This file
//! fails instead, with the step that broke.
//!
//! What is checked here, and why each one:
//!
//! 1. **the handshake.** A zenoh *client* session opens to
//!    `tls/127.0.0.1:<port>` with the operator credential. In client mode
//!    zenoh has no fallback, so `open` succeeding is a completed mutual
//!    TLS handshake against a router that checked the client certificate
//!    and whose own certificate verified against the loopback address.
//! 2. **the product's own tool answers.** `mwctl --zenoh … info` through
//!    the router, with its real output asserted. Shelling out to the
//!    binary an operator runs is the least mistakable proof available:
//!    a re-implementation here of what `mwctl` does could agree with this
//!    file and with nothing else.
//! 3. **the identity provider mints and introspects.** The five claims
//!    `docs/wsgw.md` §3 checks, read from a real introspection answer, for
//!    the verified operator and for the deliberately unverified intruder.
//! 4. **the ACL and the certificate check are actually on.** A credential
//!    with the operator's exact CN from an unrelated CA is refused. If
//!    this passed, every authorisation test above would be meaningless.
//! 5. **nothing is left behind.** No container, no `mw-posix-node`, no
//!    scratch directory.
//!
//! Skips loudly when docker is unreachable — see `support::docker`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::path::Path;
use std::time::Duration;

/// How long a *refusal* is given to happen before it is called a hang.
///
/// A refused handshake is fast, but zenoh retries its connect endpoints,
/// so the bound is on the whole attempt rather than on one round trip.
const REFUSAL_BUDGET: Duration = Duration::from_secs(45);

/// The ABI version the node reports and `mwctl` prints.
///
/// Pinned with its own assertion so that it cannot drift silently: the
/// `ABI:` line asserted below is built from this constant, so without
/// this check a bumped ABI would keep the test green while the asserted
/// text changed underneath it.
#[test]
fn the_abi_version_this_test_asserts_on_is_ten() {
    assert_eq!(middleware::wasm_abi::ABI_VERSION, 10);
}

/// The chip name `mwctl info` prints for a posix node is derived from the
/// build's architecture, so the test asserts on the constant rather than
/// on a literal — and pins the constant's *shape*, which is the part that
/// would be a surprise.
#[test]
fn the_posix_node_chip_name_is_this_platform() {
    let chip = mw_posix_node::service::CHIP;
    assert!(
        chip == "host" || chip.starts_with("linux-"),
        "the posix node's chip name is {chip:?}, which `mwctl info` would print verbatim"
    );
}

/// `Rig::wsgw_env` spells the endpoint's variable names as literals, so
/// that `tests/support` keeps compiling while `wsgw/src` is being edited.
/// This is the assertion that makes that safe: every literal it uses is
/// pinned here against the crate's own constant, so a rename in
/// `mw_wsgw::server` fails *this* test by name rather than silently
/// handing the endpoint an environment it ignores.
///
/// Needs no docker: the names are compile-time constants.
#[test]
fn the_rigs_endpoint_environment_uses_the_endpoints_own_variable_names() {
    use mw_wsgw::{auth, server as s};
    assert_eq!(auth::ENV_ISSUER, "MW_AUTH_ISSUER");
    assert_eq!(auth::ENV_CLIENTS, "MW_WSGW_CLIENTS");
    assert_eq!(auth::ENV_AUDIENCE, "MW_WSGW_AUDIENCE");
    assert_eq!(auth::ENV_ALLOW, "MW_WSGW_ALLOW");
    assert_eq!(s::ENV_INTROSPECT_CLIENT, "MW_WSGW_INTROSPECT_CLIENT");
    assert_eq!(s::ENV_ALLOW_TELEMETRY, "MW_WSGW_ALLOW_TELEMETRY");
    assert_eq!(s::ENV_ROUTER, "MW_ZENOH_ROUTER");
    assert_eq!(s::ENV_TLS_DIR, "MW_ZENOH_TLS_DIR");
    assert_eq!(s::ENV_NODE, "MW_WSGW_NODE");
    assert_eq!(s::ENV_AUTH_CA, "MW_AUTH_CA");
    // `MW_WSGW_ALLOW_KEYS` is the one §3 variable the rig leaves unset on
    // purpose: unset takes the endpoint's default key set, while
    // set-but-empty allows none. A rig that set it to "" would refuse
    // every key and look like a broken endpoint.
    assert_eq!(s::ENV_ALLOW_KEYS, "MW_WSGW_ALLOW_KEYS");
    assert_eq!(s::ENV_LISTEN, "MW_WSGW_LISTEN");
}

/// The derivation of the router config from the committed one, with no
/// docker and no container: `support::router::derive` must substitute both
/// CNs, add both rules, and name them in both policies.
///
/// Always run, because it is the piece whose silent failure is worst — a
/// missed substitution leaves a router that completes every handshake and
/// denies every key.
#[test]
fn the_router_config_is_derived_from_the_committed_one() {
    let path = support::repo_root().join(support::router::CONFIG);
    let source =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let derived = support::router::derive(&source, "kd240-0123456789abcdef", "tool-wsgw-rig")
        .unwrap_or_else(|d| panic!("{d}"));

    // Both CNs substituted, and the committed ones gone.
    assert!(
        derived.contains("cert_common_names: [\"kd240-0123456789abcdef\"]"),
        "{derived}"
    );
    assert!(
        derived.contains("cert_common_names: [\"tool-wsgw-rig\"]"),
        "{derived}"
    );
    // The committed CNs are gone *as subjects*. Only as subjects: the
    // file's leading comment names `tool-ci` in prose, and a rig that
    // demanded the prose change too would fail on a documentation edit.
    assert!(
        !derived.contains("cert_common_names: [\"tool-ci\"]"),
        "the shipped operator CN is still a subject"
    );
    assert!(
        !derived.contains("cert_common_names: [\"kd240-0a1b2c3d4e5f6071\"]"),
        "the shipped node CN is still a subject"
    );

    // The added rules exist and are named in both policies, because a
    // rule no policy names has no effect at all.
    for rule in support::router::RIG_RULES {
        assert_eq!(
            derived.matches(rule).count(),
            3,
            "{rule} should appear once as a definition and once in each of the two \
             policies, in:\n{derived}"
        );
    }
    for key in support::router::RIG_KEYS {
        assert!(derived.contains(key), "{key} is not in:\n{derived}");
    }

    // And the properties the rig depends on are untouched.
    for required in [
        "enable_mtls: true",
        "default_permission: \"deny\"",
        "tls/0.0.0.0:7447",
        "/etc/mesh/tls/ca",
    ] {
        assert!(derived.contains(required), "{required} is gone");
    }
}

/// Drift in the committed config is reported, rather than substituted
/// into silently.
#[test]
fn a_config_without_the_rigs_anchors_is_reported_as_drift() {
    let no_subject = "enable_mtls: true default_permission: \"deny\" /etc/mesh/tls/ca \
                      tls/0.0.0.0:7447 rules: [\n";
    let drift = support::router::derive(no_subject, "kd240-0123456789abcdef", "tool-x")
        .expect_err("a config pinning no CN must not be accepted");
    assert!(
        drift.0.contains("cert_common_names: [\"kd240-"),
        "the drift message must name the missing anchor: {}",
        drift.0
    );
    assert!(
        drift.0.contains("deny every key"),
        "the drift message must say what the consequence would be: {}",
        drift.0
    );

    let not_mtls = "default_permission: \"deny\"";
    let drift = support::router::derive(not_mtls, "kd240-0123456789abcdef", "tool-x")
        .expect_err("a config that is not mutual TLS must not be accepted");
    assert!(drift.0.contains("enable_mtls: true"), "{}", drift.0);
}

/// A reserved port is a different port each time, and nothing is
/// listening on it.
#[test]
fn every_reserved_port_is_free_and_fresh() {
    let a = support::free_port().unwrap();
    let b = support::free_port().unwrap();
    assert_ne!(a, 0);
    assert_ne!(b, 0);
    // Not an assertion that a != b — the kernel may reuse a just-closed
    // ephemeral port — but it must be bindable, which is the claim.
    for p in [a, b] {
        let l = std::net::TcpListener::bind(("127.0.0.1", p))
            .unwrap_or_else(|e| panic!("the reserved port {p} is not bindable: {e}"));
        drop(l);
    }
}

/// A fresh node id is 16 lowercase hex digits, which is the only shape
/// `mw-pki` issues a `kd240-` CN for.
#[test]
fn a_fresh_node_id_is_sixteen_lowercase_hex_digits() {
    let id = support::fresh_node_id().unwrap();
    assert_eq!(id.len(), 16, "{id}");
    assert!(
        id.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "{id}"
    );
    assert_ne!(
        id,
        support::fresh_node_id().unwrap(),
        "two rigs on one machine would share a routing key"
    );
}

/// Names drawn by many threads are all distinct **with the clock frozen**,
/// which is the case the clock cannot cover: a test binary's rigs start on
/// parallel threads and nothing stops two of them reading one nanosecond.
/// Before the name carried a process-wide counter, every name below would
/// have been the same string. Needs no docker.
#[test]
fn names_drawn_by_many_threads_at_one_instant_are_all_distinct() {
    const THREADS: usize = 16;
    const PER_THREAD: usize = 1_000;
    /// One reading for every call: the clock never ticks.
    const FROZEN: u32 = 980_062_304;

    let gate = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
    let drawn: Vec<_> = (0..THREADS)
        .map(|_| {
            let gate = std::sync::Arc::clone(&gate);
            std::thread::spawn(move || {
                // Everyone leaves at once, as a test binary's rigs do.
                gate.wait();
                (0..PER_THREAD)
                    .map(|_| support::unique_name_at(support::router::CONTAINER_PREFIX, FROZEN))
                    .collect::<Vec<_>>()
            })
        })
        .collect();

    let mut seen = std::collections::HashSet::new();
    for thread in drawn {
        for name in thread.join().expect("a naming thread panicked") {
            assert!(
                !seen.contains(&name),
                "{name} was handed out twice: two rigs in one test process would fight over \
                 one container name (or one scratch directory)"
            );
            seen.insert(name);
        }
    }
    assert_eq!(seen.len(), THREADS * PER_THREAD);
}

/// A name is `<prefix>-<pid>-<nanos>-<n>`: the pid is there so a leftover
/// is attributable to the process that leaked it, and nothing in it is a
/// character docker refuses in a container name or zenoh refuses in a TLS
/// path. Two consecutive real names differ. Needs no docker.
#[test]
fn a_name_carries_the_pid_and_only_safe_characters() {
    let prefix = support::router::CONTAINER_PREFIX;
    let a = support::unique_name(prefix);
    let b = support::unique_name(prefix);
    assert_ne!(a, b);
    for name in [&a, &b] {
        let rest = name
            .strip_prefix(&format!("{prefix}-{}-", std::process::id()))
            .unwrap_or_else(|| panic!("{name} does not start with the prefix and this pid"));
        let (nanos, n) = rest
            .split_once('-')
            .unwrap_or_else(|| panic!("{name} has no counter after the nanoseconds"));
        assert_eq!(nanos.len(), 9, "{name}");
        assert!(nanos.chars().all(|c| c.is_ascii_digit()), "{name}");
        assert!(
            !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()),
            "{name}"
        );
        assert!(
            name.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{name}"
        );
    }
}

/// Two scratch directories made back to back are two directories — the
/// same generator, used for the place a rig keeps its PKI. Needs no
/// docker.
#[test]
fn two_scratch_directories_are_never_the_same_one() {
    let a = support::Scratch::new().unwrap();
    let b = support::Scratch::new().unwrap();
    assert_ne!(a.path(), b.path());
    assert!(a.path().is_dir() && b.path().is_dir());
}

/// The router image is in the daemon's store once `ensure_image` has
/// answered, so that no `docker run` in this process is ever the one to
/// pull it — six rigs each pulling it is what put six creates on the
/// daemon in one instant (`support::router::ensure_image`). Asking again
/// is the same answer.
#[test]
fn the_router_image_is_present_before_any_container_is_created() {
    let Some(docker) = support::docker() else {
        return;
    };
    support::router::ensure_image(&docker).unwrap_or_else(|e| panic!("{e}"));
    support::router::ensure_image(&docker).unwrap_or_else(|e| panic!("{e}"));
    let inspect = docker
        .cmd()
        .args(["image", "inspect", "--format", "{{.Id}}"])
        .arg(support::router::IMAGE)
        .output()
        .expect("docker image inspect");
    assert!(
        inspect.status.success(),
        "ensure_image answered Ok and {} is still not in the store:\n{}",
        support::router::IMAGE,
        String::from_utf8_lossy(&inspect.stderr)
    );
}

/// When `docker run` is refused because the name it was given is taken,
/// the container holding that name is removed as the error propagates.
///
/// This is the refusal the rig once flaked on, set up on purpose with a
/// container that was *created* under the name and never started. A rig's
/// names are its own (`support::unique_name`), so whatever is registered
/// under one is this rig's to remove; without the removal every such
/// failure would leak a container nothing else knows the id of.
#[test]
fn a_name_conflict_on_docker_run_leaves_no_container_behind() {
    let Some(docker) = support::docker() else {
        return;
    };
    support::router::ensure_image(&docker).unwrap_or_else(|e| panic!("{e}"));
    let scratch = support::Scratch::new().unwrap();
    let pki =
        support::pki::mint(scratch.path(), "tool-wsgw-rig", "kd240-0123456789abcdef").unwrap();

    // Take the name first.
    let name = support::unique_name(support::router::CONTAINER_PREFIX);
    let held = docker
        .cmd()
        .args(["create", "--pull", "never", "--name", &name])
        .arg(support::router::IMAGE)
        .output()
        .expect("docker create");
    assert!(
        held.status.success(),
        "docker create --name {name}: {}",
        String::from_utf8_lossy(&held.stderr)
    );

    let refused = support::router::Router::up_named(
        &docker,
        &pki,
        scratch.path(),
        &support::repo_root().join(support::router::CONFIG),
        &pki.tool.cn,
        &name,
    )
    .err();

    // Looked at, then cleared, then asserted on: a failing assertion here
    // must not itself be what leaves the container on the machine.
    let left = docker
        .cmd()
        .args(["ps", "-a", "--filter", &format!("name={name}"), "-q"])
        .output()
        .expect("docker ps");
    let left = String::from_utf8_lossy(&left.stdout).trim().to_owned();
    if !left.is_empty() {
        let _ = docker.cmd().args(["rm", "-f", &name]).output();
    }

    let refused = refused.expect("docker run was given a name already in use and started anyway");
    assert!(
        refused.contains("is already in use"),
        "the router failed to start, but not on the name conflict this test set up:\n{refused}"
    );
    assert!(
        left.is_empty(),
        "a refused docker run left the container holding {name} behind: {left}"
    );
}

/// The minted PKI has the three details that are load-bearing, checked on
/// the files themselves: no docker needed.
#[test]
fn the_minted_pki_has_the_three_load_bearing_details() {
    let scratch = support::Scratch::new().unwrap();
    let pki =
        support::pki::mint(scratch.path(), "tool-wsgw-rig", "kd240-0123456789abcdef").unwrap();

    for party in [&pki.router, &pki.tool, &pki.node] {
        // The layout `mwctl::zlink::tls_from_dir` requires.
        let tls = mwctl::zlink::tls_from_dir(&party.dir)
            .unwrap_or_else(|e| panic!("{}: {e}", party.dir.display()));
        assert!(tls.ca.is_file() && tls.cert.is_file() && tls.key.is_file());

        // Leaf then issuing CA, concatenated: two certificates in `cert`.
        let cert = std::fs::read_to_string(&tls.cert).unwrap();
        assert_eq!(
            cert.matches("-----BEGIN CERTIFICATE-----").count(),
            2,
            "{} holds a bare leaf, which a router holding only the root refuses",
            tls.cert.display()
        );
        // `ca` is the root alone, and holds no private key anywhere.
        let ca = std::fs::read_to_string(&tls.ca).unwrap();
        assert_eq!(ca, pki.root_pem);
        assert!(!ca.contains("PRIVATE KEY"), "a private key is in `ca`");
        assert!(!cert.contains("PRIVATE KEY"), "a private key is in `cert`");
        assert!(
            cert.ends_with(&pki.issuing_pem),
            "`cert` does not end with the issuing CA"
        );
    }
    assert_eq!(pki.router.cn, support::pki::ROUTER_CN);
    assert_eq!(pki.tool.cn, "tool-wsgw-rig");
    assert_eq!(pki.node.cn, "kd240-0123456789abcdef");

    // The router's IP SAN, which `verify_name_on_connect=true` checks.
    // Read out of the DER rather than trusted: the whole handshake turns
    // on this one extension being present.
    let der = std::fs::read_to_string(pki.router.dir.join("cert")).unwrap();
    assert!(
        der_of(&der)
            .windows(4)
            .any(|w| w == [0x7f, 0x00, 0x00, 0x01]),
        "the router certificate carries no IP:127.0.0.1 SAN, so a client connecting by \
         address would refuse it"
    );

    // And the bare-leaf shape the negative case uses really is bare.
    let bare = support::pki::without_intermediate(&pki.tool, &scratch.path().join("bare")).unwrap();
    let cert = std::fs::read_to_string(bare.join("cert")).unwrap();
    assert_eq!(cert.matches("-----BEGIN CERTIFICATE-----").count(), 1);
}

/// A foreign credential carries the right CN and a root of its own.
#[test]
fn the_foreign_credential_has_the_right_cn_and_the_wrong_root() {
    let scratch = support::Scratch::new().unwrap();
    let pki =
        support::pki::mint(scratch.path(), "tool-wsgw-rig", "kd240-0123456789abcdef").unwrap();
    let rogue = support::pki::foreign(&scratch.path().join("foreign"), &pki.tool.cn).unwrap();
    assert_eq!(
        rogue.cn, pki.tool.cn,
        "the CN must match, or it proves nothing"
    );
    let ca = std::fs::read_to_string(rogue.dir.join("ca")).unwrap();
    assert_ne!(ca, pki.root_pem, "the foreign CA is the rig's own root");
    assert!(!ca.contains("PRIVATE KEY"));
}

/// Concatenated PEM blocks, decoded to one byte string, so an extension's
/// bytes can be looked for without a DER parser.
fn der_of(pem: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut inside = false;
    let mut b64 = String::new();
    for line in pem.lines() {
        if line.starts_with("-----BEGIN") {
            inside = true;
        } else if line.starts_with("-----END") {
            inside = false;
            out.extend(base64_decode(&b64));
            b64.clear();
        } else if inside {
            b64.push_str(line.trim());
        }
    }
    out
}

/// Just enough base64 for [`der_of`]. Hand-rolled rather than pulling a
/// crate in for one test helper.
fn base64_decode(s: &str) -> Vec<u8> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut acc: u32 = 0;
    let mut bits = 0;
    let mut out = Vec::new();
    for c in s.bytes() {
        let Some(v) = ALPHABET.iter().position(|a| *a == c) else {
            continue; // '=' and anything else
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
    }
    out
}

// ----------------------------------------------------------- the real rig

/// The whole external world, end to end.
///
/// One test rather than five, because bringing the rig up is the
/// expensive part (a container start, a node start and a python process)
/// and five tests would do it five times — and `cargo test` runs them
/// concurrently, which would put five routers and five nodes on this
/// machine at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rig_brings_up_a_real_router_node_and_identity_provider() {
    let Some(rig) = support::rig() else { return };

    // Remembered now, so that the last assertions can look for them after
    // the rig is dropped.
    let container = rig.router.container().to_owned();
    let node_pid = rig.node.pid();
    let scratch = rig.scratch().to_path_buf();
    let node_id = rig.node_id().to_owned();

    // --- 1. the operator credential completes a mutual-TLS handshake ---
    //
    // A `client` session has no fallback: if the router refused the
    // certificate, or if its own certificate did not verify against
    // 127.0.0.1, `open` fails outright.
    let tls = mwctl::zlink::tls_from_dir(rig.operator_creds())
        .unwrap_or_else(|e| panic!("the operator credentials: {e}"));
    let config = middleware::zenoh::SessionConfig::new()
        .client()
        .connect(rig.endpoint())
        .client_tls(tls)
        .build()
        .unwrap_or_else(|e| panic!("the operator session config: {e:?}"));
    let session = match zenoh::open(config).await {
        Ok(s) => s,
        Err(e) => {
            rig.dump();
            panic!(
                "the operator credential did not complete a mutual-TLS handshake with \
                 {}: {e}",
                rig.endpoint()
            );
        }
    };
    let routers: Vec<_> = session.info().routers_zid().await.collect();
    assert_eq!(
        routers.len(),
        1,
        "the operator session should see exactly the rig's one router, saw {routers:?}"
    );
    session
        .close()
        .await
        .unwrap_or_else(|e| panic!("closing the operator session: {e}"));

    // --- 2. the product's own tool answers through the router ---
    let info = rig.run_mwctl(&["info"]).unwrap_or_else(|e| {
        rig.dump();
        panic!("{e}");
    });
    // The real output, asserted line for line as `mwctl::report::format_info`
    // produces it — not a `contains("chip")` smoke check.
    let want_chip = format!("chip:             {}\n", mw_posix_node::service::CHIP);
    let want_abi = format!("ABI:              v{}\n", middleware::wasm_abi::ABI_VERSION);
    let want_node = format!("node:             {node_id}\n");
    for want in [&want_chip, &want_abi, &want_node] {
        assert!(
            info.contains(want.as_str()),
            "`mwctl info` through the rig's router should contain {want:?}, and said:\n{info}"
        );
    }
    // The node is a posix node with a WASM runtime and an empty payload
    // store, which is the state a fresh rig must be in: a test that
    // deploys has to start from `empty`, not from a previous run's image.
    assert!(
        info.contains("runtime:          WASM (payloads run)\n"),
        "{info}"
    );
    assert!(info.contains("payload status:   empty\n"), "{info}");

    // --- 2a. the endpoint's own configuration, complete ---
    //
    // `wsgw_env` is what the endpoint's tests will start the server with,
    // so a pair missing from it is a check that silently never fires — a
    // missing `MW_WSGW_AUDIENCE` makes check 6 refuse everything, and a
    // missing `MW_WSGW_NODE` leaves the endpoint with no node to serve.
    let env = rig.wsgw_env().unwrap_or_else(|e| panic!("{e}"));
    let mut names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "MW_AUTH_CA",
            "MW_AUTH_ISSUER",
            "MW_WSGW_ALLOW",
            "MW_WSGW_ALLOW_TELEMETRY",
            "MW_WSGW_AUDIENCE",
            "MW_WSGW_CLIENTS",
            "MW_WSGW_INTROSPECT_CLIENT",
            "MW_WSGW_NODE",
            "MW_ZENOH_ROUTER",
            "MW_ZENOH_TLS_DIR",
        ],
        "docs/wsgw.md §3's table, less MW_WSGW_LISTEN (the caller's) and \
         MW_WSGW_ALLOW_KEYS (deliberately unset, so the endpoint takes its default)"
    );
    for (k, v) in &env {
        assert!(
            !v.is_empty(),
            "{k} is empty, which for most of §3 means 'allow nobody'"
        );
    }
    // And the values that must agree with the rest of the rig do.
    let value = |name: &str| {
        env.iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    };
    assert_eq!(value("MW_WSGW_NODE"), node_id);
    assert_eq!(value("MW_ZENOH_ROUTER"), rig.endpoint());
    assert_eq!(value("MW_AUTH_ISSUER"), rig.issuer());
    assert!(
        rig.issuer().starts_with("https://"),
        "the provider serves HTTPS only: {}",
        rig.issuer()
    );
    assert_eq!(value("MW_AUTH_CA"), rig.idp.ca.to_string_lossy());
    assert_eq!(
        value("MW_ZENOH_TLS_DIR"),
        rig.operator_creds().to_string_lossy()
    );

    // The second silent gate: `sys/payload/binding` is served, because
    // the rig puts it in `MW_GATEWAY_SYS_ALLOW` (docs/wsgw.md §8).
    rig.run_mwctl(&["binding"]).unwrap_or_else(|e| {
        rig.dump();
        panic!("sys/payload/binding is not served by the rig's node: {e}");
    });

    // --- 3. the identity provider mints and introspects ---
    let token = rig
        .operator_token()
        .unwrap_or_else(|e| panic!("the operator's device-code login: {e}"));
    assert!(!token.is_empty());
    let claims = rig
        .idp
        .introspect(&token)
        .unwrap_or_else(|e| panic!("introspecting the operator's token: {e}"));
    assert_eq!(claims.get("active").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(
        claims.get("iss").and_then(|v| v.as_str()),
        Some(rig.issuer()),
        "the issuer a token carries is the one mw-wsgw pins (docs/wsgw.md §3, check 4)"
    );
    assert_eq!(
        claims.get("azp").and_then(|v| v.as_str()),
        Some(support::idp::CLIENT_ID),
        "`azp` names the client that asked, and MW_WSGW_CLIENTS lists it"
    );
    let aud: Vec<&str> = claims
        .get("aud")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    assert!(
        aud.contains(&support::idp::AUDIENCE),
        "`aud` must name {:?} or check 6 refuses every token; it was {aud:?}",
        support::idp::AUDIENCE
    );
    assert_eq!(
        claims.get("email").and_then(|v| v.as_str()),
        Some(support::idp::OPERATOR_EMAIL)
    );
    assert_eq!(
        claims.get("email_verified").and_then(|v| v.as_bool()),
        Some(true),
        "the operator must get past check 7"
    );

    // The intruder: a perfectly good token for an address never verified.
    let intruder = rig
        .intruder_token()
        .unwrap_or_else(|e| panic!("the intruder's device-code login: {e}"));
    assert_ne!(intruder, token);
    let claims = rig
        .idp
        .introspect(&intruder)
        .unwrap_or_else(|e| panic!("introspecting the intruder's token: {e}"));
    assert_eq!(
        claims.get("active").and_then(|v| v.as_bool()),
        Some(true),
        "the intruder's token is active; it is the address that is unverified"
    );
    assert_eq!(
        claims.get("email").and_then(|v| v.as_str()),
        Some(support::idp::INTRUDER_EMAIL)
    );
    assert_eq!(
        claims.get("email_verified").and_then(|v| v.as_bool()),
        Some(false),
        "there would be nothing for `403 email-unverified` to refuse"
    );

    // A token the provider never minted is not active.
    let claims = rig
        .idp
        .introspect("not-a-token")
        .unwrap_or_else(|e| panic!("introspecting an invented token: {e}"));
    assert_eq!(claims.get("active").and_then(|v| v.as_bool()), Some(false));

    // --- 4. a foreign CA with the right CN is refused ---
    assert_eq!(
        rig.foreign_operator.cn, rig.pki.tool.cn,
        "the foreign credential must carry the admitted CN, or its refusal proves nothing"
    );
    let refused = refuse(&rig, &rig.foreign_operator.dir);
    assert!(
        refused,
        "a credential with the admitted CN {:?} from an unrelated CA reached the node; \
         the router is not checking client certificates, so every authorisation test \
         above this one is meaningless.\n--- router log ---\n{}",
        rig.foreign_operator.cn,
        rig.router.logs()
    );
    // And so is no certificate at all.
    let bare = rig.scratch().join("no-cert");
    std::fs::create_dir_all(&bare).unwrap();
    let no_cert = rig
        .tools
        .mwctl_cmd(rig.endpoint(), &bare, &node_id)
        .arg("info")
        .output();
    assert!(
        !no_cert.is_ok_and(|o| o.status.success()),
        "a connection with no client certificate reached the node"
    );

    // --- 5. nothing is left behind ---
    drop(rig);
    let docker = support::docker().expect("docker answered a moment ago");
    let left = docker
        .cmd()
        .args(["ps", "-a", "--filter", &format!("name={container}"), "-q"])
        .output()
        .expect("docker ps");
    assert!(
        String::from_utf8_lossy(&left.stdout).trim().is_empty(),
        "the rig left the container {container} behind: {}",
        String::from_utf8_lossy(&left.stdout)
    );
    assert!(
        !Path::new(&format!("/proc/{node_pid}")).exists(),
        "the rig left mw-posix-node (pid {node_pid}) running"
    );
    assert!(
        !scratch.exists(),
        "the rig left its scratch directory {} behind",
        scratch.display()
    );
}

/// Runs `mwctl info` as `creds` and reports whether it was refused.
///
/// Bounded by [`REFUSAL_BUDGET`] rather than left to run: a refusal that
/// hangs is a different defect from a refusal that does not happen, and
/// the two must not be confused.
fn refuse(rig: &support::Rig, creds: &Path) -> bool {
    let mut child = match rig
        .mwctl_as(creds)
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        // It could not even be started: not a refusal by the router.
        Err(e) => panic!("{}: {e}", rig.tools.mwctl.display()),
    };
    let deadline = std::time::Instant::now() + REFUSAL_BUDGET;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return !status.success(),
            Ok(None) => {}
            Err(e) => panic!("waiting for mwctl: {e}"),
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "`mwctl info` with a foreign credential neither succeeded nor was refused \
                 within {REFUSAL_BUDGET:?}; a refusal that hangs is not a refusal"
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
