//! Rung C6 acceptance: a signed payload on a **remote** `mw-posix-node`
//! through a mutual-TLS Zenoh router (`AL-FLT-*`).
//!
//! # Gating: these tests skip without docker, and that is a departure
//!
//! `tests/hil.rs`'s `hil_tc1_within_hil_tolerance` is an ungated `#[test]`
//! that *fails* without its prerequisites. That is right for C5: `socat`
//! and a cargo toolchain are on every machine that can build this
//! workspace, so a missing one is a broken machine. C6 needs a container
//! runtime, which plenty of perfectly good developer machines do not have,
//! so copying the C5 precedent would turn "no docker here" into a red test
//! suite. The docker-dependent tests below therefore **skip with a printed
//! reason** (`support::mesh_rig::docker`), and everything that does not
//! need docker — the PKI, the argv prefixes, the tolerance comparison,
//! credential validation, the evidence field names, the router config
//! derivation, the `mwctl` capability probe — is an ordinary always-run
//! test, so line coverage does not depend on docker being installed.
//!
//! # Serialisation
//!
//! Rig-owning tests take `support::serialise()` for their whole body. See
//! `support/mod.rs` for why nothing weaker is enough.
//!
//! # Cost
//!
//! A first run builds the middleware binaries (`mw-posix-node` and a
//! **zenoh-capable** `mwctl`) and the three payload images. After that
//! each rig is a container start plus a node start — bounded loops, tens
//! of seconds — and `fleet_c6_tc1_within_c6_tolerance` adds TC-1's 15 s of
//! wall clock.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use std::path::PathBuf;

use aluda_hil::link::{CtlLink, MESH_TIMEOUT_MS, SERIAL_TIMEOUT_MS};
use aluda_hil::{Binding, C5_HIL, C6_MESH, Ctl, HilError, MiddlewareTools};
use support::mesh_rig::{self, MeshRig, RigOptions};
use support::{pki, router_config};

/// The tools, built if needed, with a zenoh-capable `mwctl`.
fn tools() -> MiddlewareTools {
    let t = MiddlewareTools::resolve().expect("middleware checkout");
    t.ensure_zenoh_built()
        .expect("middleware binaries with --features zenoh");
    t
}

// ---------------------------------------------------------------- pure ---

/// AL-FLT-04. C6 widens the timing tolerances and leaves the trajectory
/// ones bit-equal to C5's.
///
/// Asserted as an equality on the trajectory rows and a strict inequality
/// on the timing ones, so neither "widen everything" nor "widen nothing"
/// passes.
#[test]
fn c6_tolerances_widen_timing_only() {
    // Trajectory: identical. A slower loop changes when the robot
    // arrives, not where.
    assert_eq!(C6_MESH.final_error_m, C5_HIL.final_error_m);
    assert_eq!(C6_MESH.path_length_m, C5_HIL.path_length_m);
    assert_eq!(C6_MESH.final_heading_rad, C5_HIL.final_heading_rad);

    // And those are the normative §7.5 numbers, pinned here so a change to
    // C5 cannot quietly drag C6 with it.
    assert_eq!(C5_HIL.final_error_m, 0.005);
    assert_eq!(C5_HIL.path_length_m, 0.010);
    assert_eq!(C5_HIL.final_heading_rad, 0.03);

    // Timing: strictly wider, and exactly these measured numbers
    // (crates/aluda-hil/src/verdict.rs records what they were measured
    // from).
    assert!(wider(
        C6_MESH.time_to_within_2cm_s,
        C5_HIL.time_to_within_2cm_s
    ));
    assert!(wider(C6_MESH.n_lim, C5_HIL.n_lim));
    assert!(wider(C6_MESH.wheel_limit_time_s, C5_HIL.wheel_limit_time_s));
    assert_eq!(C6_MESH.time_to_within_2cm_s, 0.25);
    assert_eq!(C6_MESH.n_lim, 15);
    assert_eq!(C6_MESH.wheel_limit_time_s, 0.15);

    // The widening is one number — ten controller intervals — applied to
    // every timing row, so the three cannot drift apart.
    let intervals = 10.0;
    let ts = aluda_hil::plant::TS.as_secs_f64();
    assert!(
        (C6_MESH.time_to_within_2cm_s - C5_HIL.time_to_within_2cm_s - intervals * ts).abs() < 1e-12
    );
    assert_eq!(C6_MESH.n_lim - C5_HIL.n_lim, 10);

    // `wheel_limit_time_s` stays consistent with `n_lim` at Ts = 10 ms,
    // exactly as §7.5 keeps 0.05 s consistent with 5.
    assert!((C6_MESH.wheel_limit_time_s - f64::from(C6_MESH.n_lim) * ts).abs() < 1e-12);
    assert!((C5_HIL.wheel_limit_time_s - f64::from(C5_HIL.n_lim) * ts).abs() < 1e-12);
}

/// The C5 argv, token for token.
///
/// This is the test that makes the transport refactor safe: C5's deploy is
/// an M5 artefact and a prefix that drifts by one token is a different
/// deploy. It pins the exact strings `rig.rs` used to build inline.
#[test]
fn c5_argv_is_unchanged() {
    let ctl = Ctl::new(
        PathBuf::from("/x/mwctl"),
        CtlLink::serial(std::path::Path::new("/tmp/run/host.pty")),
        None,
    );
    assert_eq!(
        ctl.argv(&["info"]),
        vec!["--port", "/tmp/run/host.pty", "--timeout", "2000", "info"]
    );
    assert_eq!(SERIAL_TIMEOUT_MS, 2000);
    assert_eq!(
        ctl.argv(&["trust", "claim", "--key", "/tmp/run/dev.key"]),
        vec![
            "--port",
            "/tmp/run/host.pty",
            "--timeout",
            "2000",
            "trust",
            "claim",
            "--key",
            "/tmp/run/dev.key"
        ]
    );
    // C5 names no node: a PTY reaches exactly one.
    assert_eq!(ctl.link().node_id(), None);
    assert_eq!(ctl.link().rung(), "C5");
    assert_eq!(ctl.link().transport(), "serial-pty");
    assert_eq!(ctl.link().router_endpoint(), None);
}

/// The C6 argv names the mesh options and the node.
#[test]
fn c6_argv_names_the_mesh_options() {
    let ctl = Ctl::new(
        PathBuf::from("/x/mwctl"),
        CtlLink::mesh(
            "tls/127.0.0.1:7447",
            std::path::Path::new("/creds"),
            "0a1b2c3d4e5f6071",
        ),
        None,
    );
    assert_eq!(
        ctl.argv(&["info"]),
        vec![
            "--zenoh",
            "tls/127.0.0.1:7447",
            "--zenoh-tls-dir",
            "/creds",
            "--node",
            "0a1b2c3d4e5f6071",
            "--timeout",
            "8000",
            "info",
        ]
    );
    assert_eq!(MESH_TIMEOUT_MS, 8000);
    assert_eq!(ctl.link().rung(), "C6");
    assert_eq!(ctl.link().transport(), "zenoh-mtls");
    assert_eq!(ctl.link().router_endpoint(), Some("tls/127.0.0.1:7447"));
    assert_eq!(ctl.link().node_id(), Some("0a1b2c3d4e5f6071"));
}

/// The committed channel→key map, and the mesh map derived from it.
///
/// Pins `aluda_lower::payload_gen::CHANNEL_KEYS` so a change there is a
/// visible contract change rather than a silently different binding.
#[test]
fn binding_tracks_the_committed_channel_keys() {
    assert_eq!(
        aluda_lower::payload_gen::CHANNEL_KEYS,
        [
            ("pose", "robot/pose"),
            ("goal", "robot/goal"),
            ("wheels", "robot/wheels"),
        ]
    );
    let local = Binding::local();
    assert_eq!(local.pose(), "robot/pose");
    assert_eq!(local.goal(), "robot/goal");
    assert_eq!(local.wheels(), "robot/wheels");
    assert_eq!(
        local.specs(),
        vec![
            "pose=key:robot/pose",
            "goal=key:robot/goal",
            "wheels=key:robot/wheels"
        ]
    );
}

/// The mesh binding is the committed map under `app/`, which is the only
/// key space the node's gateway bridges onto the cluster.
#[test]
fn mesh_binding_is_the_committed_map_under_app() {
    let mesh = Binding::mesh();
    assert_eq!(mesh.pose(), "app/robot/pose");
    assert_eq!(mesh.goal(), "app/robot/goal");
    assert_eq!(mesh.wheels(), "app/robot/wheels");
    assert_eq!(
        mesh.specs(),
        vec![
            "pose=key:app/robot/pose",
            "goal=key:app/robot/goal",
            "wheels=key:app/robot/wheels"
        ]
    );
    // The two keys the gateway must subscribe to on the cluster side; the
    // wheels key travels the other way.
    assert_eq!(
        mesh.downlink_filters(),
        "app/robot/pose,app/robot/goal",
        "MW_GATEWAY_DOWNLINK takes at most 8 filters; these are the two"
    );
    assert_eq!(aluda_hil::binding::MESH_PREFIX, "app");
    // Every mesh key is under the prefix, and no local key is.
    for (_, key) in mesh.pairs() {
        assert!(key.starts_with("app/"), "{key} is not bridged");
    }
    for (_, key) in Binding::local().pairs() {
        assert!(
            !key.starts_with("app/"),
            "{key}: the C5 keys are deliberately not under app/"
        );
    }
}

/// AL-FLT-09. A credentials directory missing `ca`, `cert` or `key`, or
/// holding a leaf without its issuing CA, is reported before any
/// connection is attempted.
///
/// "Before any connection" is what makes the message useful: the rig has
/// no router in this test at all, so an error here cannot have come from a
/// handshake.
#[test]
fn fleet_incomplete_credentials_are_caught_early() {
    let dir = scratch("creds");
    let pki = pki::mint(&dir, "tool-aluda-test", "kd240-0a1b2c3d4e5f6071").expect("PKI");
    let good = &pki.tool.dir;
    aluda_hil::mesh::Creds::validate(good).expect("a complete directory validates");

    for missing in ["ca", "cert", "key"] {
        let partial = dir.join(format!("partial-{missing}"));
        std::fs::create_dir_all(&partial).unwrap();
        for name in ["ca", "cert", "key"] {
            if name != missing {
                std::fs::copy(good.join(name), partial.join(name)).unwrap();
            }
        }
        let err = aluda_hil::mesh::Creds::validate(&partial).expect_err(missing);
        let text = err.to_string();
        assert!(
            matches!(err, HilError::Creds(..)),
            "{missing}: wrong variant: {err:?}"
        );
        assert!(
            text.contains(&format!("no {missing} file")),
            "{missing}: the message must name the missing file: {text}"
        );
        assert!(
            text.contains("mwctl key new --p256"),
            "{missing}: the message must name the remedy: {text}"
        );
    }

    // A leaf without its issuing CA: the router would say UnknownIssuer,
    // pages away from the cause.
    let bare = pki::without_intermediate(&pki.tool, &dir.join("bare-leaf")).expect("bare leaf");
    let err = aluda_hil::mesh::Creds::validate(&bare).expect_err("a leaf alone");
    let text = err.to_string();
    assert!(text.contains("certificate block(s)"), "{text}");
    assert!(text.contains("UnknownIssuer"), "{text}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// AL-FLT-10. A `mwctl` built without the Zenoh feature is detected before
/// a target is called reachable.
///
/// Three things are checked: the real binary passes the probe, a stand-in
/// that prints middleware's own refusal fails it, and the message the
/// probe matches on is still in middleware's source — so an upstream
/// reword turns this test red rather than turning the probe into a silent
/// pass.
#[test]
fn fleet_requires_a_zenoh_capable_mwctl() {
    let t = tools();

    // The message is still the one middleware prints. It is searched for in
    // every source file of the mwctl crate: middleware moves it between
    // files (it left main.rs for app.rs), and a move must not read as a
    // reword.
    let src_dir = t.repo.join("tools/mwctl/src");
    let printed_by = std::fs::read_dir(&src_dir)
        .unwrap_or_else(|e| panic!("{}: {e}", src_dir.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .find(|path| {
            std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("{}: {e}", path.display()))
                .contains(aluda_hil::mesh::NO_ZENOH_MESSAGE)
        });
    assert!(
        printed_by.is_some(),
        "no file in {} prints {:?}; the capability probe needs updating",
        src_dir.display(),
        aluda_hil::mesh::NO_ZENOH_MESSAGE
    );

    // The real binary has the feature, and the probe dialled nothing to
    // find out (there is no router in this test).
    aluda_hil::mesh::probe_zenoh_feature(&t.mwctl)
        .expect("the rig builds mwctl with --features zenoh");

    // A stand-in that behaves as the zenoh-less build does.
    let dir = scratch("nozenoh");
    let stub = dir.join("mwctl");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho 'mwctl: {}: cargo build -p mwctl --features zenoh' >&2\nexit 1\n",
            aluda_hil::mesh::NO_ZENOH_MESSAGE
        ),
    )
    .unwrap();
    make_executable(&stub);
    let err = aluda_hil::mesh::probe_zenoh_feature(&stub).expect_err("a zenoh-less mwctl");
    assert!(matches!(err, HilError::NoZenoh(_)), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("--features zenoh"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// AL-FLT-11. A mesh node id is discovered or configured, never defaulted.
///
/// `rig::NODE_ID` is justified for the C5 bench rig by "rigs never share a
/// Zenoh network, so collisions cannot happen". A real router invalidates
/// exactly that reasoning, so the mesh side must not reach for it.
#[test]
fn fleet_node_id_is_not_defaulted() {
    // The C5 constant is well formed, and is not what the mesh rig uses.
    aluda_hil::mesh::check_node_id(aluda_hil::rig::NODE_ID).expect("the C5 id is well formed");
    let a = mesh_rig::fresh_node_id();
    let b = mesh_rig::fresh_node_id();
    assert_ne!(a, aluda_hil::rig::NODE_ID, "the mesh rig must not reuse it");
    assert_ne!(a, b, "two rigs on one host must not share a node id");
    for id in [&a, &b] {
        aluda_hil::mesh::check_node_id(id).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(id.len(), 16);
    }

    // And nothing silently substitutes a default for a bad id.
    for bad in ["", "0a1b2c3d4e5f607", "0a1b2c3d4e5f60711", "KD240", "zzzz"] {
        let err = aluda_hil::mesh::check_node_id(bad).expect_err(bad);
        assert!(matches!(err, HilError::BadNodeId(_)), "{bad}: {err:?}");
        assert!(err.to_string().contains("never defaulted"), "{bad}: {err}");
    }

    // `aluda deploy --node` has no default value, so the id cannot be
    // omitted at the CLI either. It is not `required` only because the
    // `--port` form takes no node at all; a mesh deploy without one is
    // refused by `deploy_target` (`deploy_without_a_target_names_both_forms`),
    // and an empty selection by `Selection::parse` (AL-FLT-12).
    let cli =
        std::fs::read_to_string(aluda_hil::workspace_root().join("crates/aluda-cli/src/main.rs"))
            .expect("the CLI source");
    let deploy = cli
        .split_once("struct DeployArgs {")
        .map(|(_, rest)| rest)
        .expect("the arguments of the Deploy subcommand");
    // `node: Vec<String>` since M10, because the flag also builds a fleet
    // selection; no default is what keeps a single deploy's id
    // un-guessable either way.
    let node_arg = deploy
        .split_once("node: Vec<String>,")
        .map(|(head, _)| head)
        .expect("the --node argument");
    assert!(
        !node_arg.contains("default_value"),
        "aluda deploy --node must have no default: a defaulted node id is a routing key \
         chosen by nobody"
    );

    // And the fleet confirmation cannot be defaulted either: a
    // pre-confirmed member count would defeat the point of confirming it
    // (AL-FLT-13).
    let confirm = deploy
        .split_once("confirm_nodes: Option<usize>,")
        .map(|(head, _)| head)
        .expect("the --confirm-nodes argument");
    assert!(
        !confirm.contains("default_value"),
        "aluda deploy --confirm-nodes must have no default: the operator names the member \
         count so that editing the node list invalidates a stale confirmation"
    );
}

/// AL-SGN-05. The record says who signed and how the signer was named —
/// `--key`, `--pkcs11` or mwctl's default signer — with the public key
/// `mwctl` reported for it, and says that the attributable identity is
/// still the key the node pinned, not this block.
#[test]
fn evidence_records_who_signed() {
    let golden = aluda_hil::load_golden(
        &aluda_hil::workspace_root().join("golden/robot.toml"),
        "tc1_nominal",
    )
    .expect("the golden");
    let verdict = aluda_hil::judge(
        &aluda_hil::HilMetrics {
            final_error_m: golden.final_error_m,
            time_to_within_2cm_s: golden.time_to_within_2cm_s,
            path_length_m: golden.path_length_m,
            n_lim: golden.n_lim,
            wheel_limit_time_s: golden.wheel_limit_time_s,
            final_heading_rad: golden.final_heading_rad,
            min_distance_m: golden.min_distance_m,
        },
        &golden,
        &C6_MESH,
    );
    let build = |facts: &aluda_hil::RunFacts| {
        aluda_hil::evidence::build(
            "tc1_nominal",
            facts,
            &sample_image(),
            &golden,
            &C6_MESH,
            &verdict,
            &aluda_hil::HilStats::default(),
        )
    };

    let v = build(&sample_facts());
    let signer = &v["signer"];
    assert_eq!(signer["source"], "mwctl default signer", "{signer:#}");
    assert_eq!(signer["named"], "pkcs11:ops-signer (MW_SIGNER)");
    assert_eq!(signer["public_key"], "aa".repeat(32));
    assert!(
        signer["attributable_identity"]
            .as_str()
            .unwrap()
            .contains("trust.pinned_key"),
        "{signer:#}"
    );

    // An explicit key file whose public key was not read says so as null,
    // never as a guess.
    let mut facts = sample_facts();
    facts.signer = Some(aluda_hil::ctl::SignerFacts {
        source: "explicit --key",
        named: "/home/op/payload.key".to_owned(),
        public_key: None,
    });
    let v = build(&facts);
    assert_eq!(v["signer"]["source"], "explicit --key");
    assert!(v["signer"]["public_key"].is_null(), "{:#}", v["signer"]);

    // A run that named no signer (none recorded) has a null block.
    facts.signer = None;
    assert!(build(&facts)["signer"].is_null());
}

/// AL-FLT-05. The evidence record's C6 fields, and the honesty of their
/// names.
///
/// Built from synthetic facts so the field names are pinned without a
/// container; `fleet_c6_tc1_within_c6_tolerance` asserts the same names on
/// a real run.
#[test]
fn c6_evidence_record_fields() {
    let facts = sample_facts();
    let golden = aluda_hil::load_golden(
        &aluda_hil::workspace_root().join("golden/robot.toml"),
        "tc1_nominal",
    )
    .expect("the golden");
    let metrics = aluda_hil::HilMetrics {
        final_error_m: golden.final_error_m,
        time_to_within_2cm_s: golden.time_to_within_2cm_s,
        path_length_m: golden.path_length_m,
        n_lim: golden.n_lim,
        wheel_limit_time_s: golden.wheel_limit_time_s,
        final_heading_rad: golden.final_heading_rad,
        min_distance_m: golden.min_distance_m,
    };
    let verdict = aluda_hil::judge(&metrics, &golden, &C6_MESH);
    let stats = aluda_hil::HilStats::default();
    let v = aluda_hil::evidence::build(
        "tc1_nominal",
        &facts,
        &sample_image(),
        &golden,
        &C6_MESH,
        &verdict,
        &stats,
    );

    // The C6 fields.
    assert_eq!(v["rung"], "C6");
    assert_eq!(v["transport"], "zenoh-mtls");
    assert_eq!(v["router_endpoint"], "tls/router.example.com:7447");
    assert_eq!(v["node_id"], "0a1b2c3d4e5f6071");
    assert_eq!(v["node"]["node_id_reported"], "0a1b2c3d4e5f6071");
    assert_eq!(
        v["node"]["payload_sha256_confirmed"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(
        v["image"]["payload_wasm_sha256"].as_str().unwrap().len(),
        64
    );

    // The honesty requirement. The node cannot learn the operator CN, so
    // the record must not present it as one it authenticated.
    let operator = &v["operator"];
    assert!(
        operator.get("cn").is_none(),
        "a bare `cn` would read as an authenticated identity: {operator:#}"
    );
    assert_eq!(operator["cn_asserted"], "tool-example");
    assert_eq!(operator["cert_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(operator["authenticated_by_node"], false);
    assert!(
        operator["why"]
            .as_str()
            .unwrap()
            .contains("no authenticated principal"),
        "{operator:#}"
    );
    // The attributable identity is the key the node itself pinned.
    assert_eq!(v["trust"]["claimed"], true);
    assert!(
        v["trust"]["pinned_key"]
            .as_str()
            .unwrap()
            .contains("ed25519"),
        "{:#}",
        v["trust"]
    );

    // The tolerance block is named for the rung, not hardcoded to C5.
    assert!(v.get("tolerances_c5").is_none());
    assert_eq!(v["tolerances_c6"]["n_lim"], 15);
    assert_eq!(v["tolerances_c6"]["time_to_within_2cm_s"], 0.25);
    assert_eq!(aluda_hil::evidence::tolerance_key("C6"), "tolerances_c6");
    assert_eq!(aluda_hil::evidence::tolerance_key("C5"), "tolerances_c5");

    // And the HIL-12 fields the C5 record already carried are all still
    // there, so a C6 record is a superset.
    for field in [
        "test_case",
        "timestamp",
        "image",
        "binding",
        "abi_version",
        "node_id",
        "middleware",
        "golden",
        "hil04",
        "verdict",
        "rustc",
    ] {
        assert!(v.get(field).is_some(), "evidence field {field}");
    }
    assert_eq!(v["binding"]["channels"]["wheels"], "app/robot/wheels");

    // The evidence file names do not collide between rungs: they are
    // process-global paths under target/aluda-hil.
    assert_eq!(
        aluda_hil::evidence::file_name("C6", "tc1_nominal"),
        "evidence-c6-tc1_nominal.json"
    );
    assert_ne!(
        aluda_hil::evidence::file_name("C6", "tc1_nominal"),
        aluda_hil::evidence::file_name("C5", "tc1_nominal")
    );
}

/// The test PKI really is three layers, with the extensions the mesh's TLS
/// stack needs.
#[test]
fn pki_mints_a_three_layer_chain() {
    use x509_parser::prelude::FromDer as _;

    let dir = scratch("pki");
    let node_cn = "kd240-0a1b2c3d4e5f6071";
    let p = pki::mint(&dir, "tool-aluda-test", node_cn).expect("PKI");

    let der = |pem: &str| {
        x509_parser::pem::parse_x509_pem(pem.as_bytes())
            .expect("PEM")
            .1
            .contents
    };
    let root_der = der(&p.root_pem);
    let ca_der = der(&p.issuing_pem);
    let (_, root) = x509_parser::prelude::X509Certificate::from_der(&root_der).unwrap();
    let (_, ca) = x509_parser::prelude::X509Certificate::from_der(&ca_der).unwrap();

    // Root: self-signed, CA, one CA allowed below it.
    root.verify_signature(None).expect("self-signed root");
    let rbc = root.basic_constraints().unwrap().unwrap().value;
    assert!(rbc.ca && rbc.path_len_constraint == Some(1), "{rbc:?}");

    // Issuing CA: root-signed, CA, nothing below it.
    ca.verify_signature(Some(root.public_key()))
        .expect("the root signed the issuing CA");
    assert_ne!(ca.subject(), ca.issuer(), "not self-signed");
    let cbc = ca.basic_constraints().unwrap().unwrap().value;
    assert!(cbc.ca && cbc.path_len_constraint == Some(0), "{cbc:?}");

    for party in [&p.router, &p.tool, &p.node] {
        let chain = std::fs::read_to_string(party.dir.join("cert")).unwrap();
        assert_eq!(
            chain.matches("-----BEGIN CERTIFICATE-----").count(),
            2,
            "{}: the holder presents leaf then issuing CA",
            party.cn
        );
        // `ca` is the root, not the issuing CA: parties trust the root
        // alone.
        let ca_file = std::fs::read_to_string(party.dir.join("ca")).unwrap();
        assert_eq!(ca_file, p.root_pem, "{}: ca must be the root", party.cn);

        let leaf_der = der(&chain);
        let (_, leaf) = x509_parser::prelude::X509Certificate::from_der(&leaf_der).unwrap();
        leaf.verify_signature(Some(ca.public_key()))
            .unwrap_or_else(|e| panic!("{}: {e}", party.cn));
        let lbc = leaf.basic_constraints().unwrap();
        assert!(
            lbc.is_none_or(|b| !b.value.ca),
            "{}: a leaf is not a CA",
            party.cn
        );
        // With two CAs above it, the AKI is what names which one signed.
        assert!(
            leaf.get_extension_unique(
                &x509_parser::oid_registry::OID_X509_EXT_AUTHORITY_KEY_IDENTIFIER
            )
            .unwrap()
            .is_some(),
            "{}: no authorityKeyIdentifier",
            party.cn
        );
        // And this tool reads the CN out of exactly this file.
        let read = aluda_hil::mesh::read_operator_cert(&party.dir.join("cert")).unwrap();
        assert_eq!(read.cn_asserted, party.cn);
        assert_eq!(read.chain_depth, 2);
        assert_eq!(read.cert_sha256.len(), 64);
    }

    // The router's SANs: mandatory, because middleware sets
    // verify_name_on_connect=true on every tls/ endpoint and the rig
    // connects to an IP.
    let router_chain = std::fs::read_to_string(p.router.dir.join("cert")).unwrap();
    let router_der = der(&router_chain);
    let (_, router) = x509_parser::prelude::X509Certificate::from_der(&router_der).unwrap();
    let sans: Vec<String> = router
        .subject_alternative_name()
        .unwrap()
        .expect("the router leaf has SANs")
        .value
        .general_names
        .iter()
        .map(|n| format!("{n:?}"))
        .collect();
    assert!(
        sans.iter().any(|s| s.contains("localhost")),
        "DNS:localhost missing: {sans:?}"
    );
    assert!(
        sans.iter().any(|s| s.contains("IPAddress([127, 0, 0, 1])")),
        "IP:127.0.0.1 missing, so a connection to tls/127.0.0.1:<port> would fail name \
         verification: {sans:?}"
    );
    assert_eq!(p.node.cn, node_cn);

    let _ = std::fs::remove_dir_all(&dir);
}

/// The router configuration is middleware's own with this rig's CNs and
/// the plant loop's rules, and drift in the source is loud.
#[test]
fn router_config_is_derived_and_drift_is_loud() {
    let t = MiddlewareTools::resolve().expect("middleware checkout");
    let path = t.zenohd_config();
    let source =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));

    let out = router_config::derive(&source, "kd240-0a1b2c3d4e5f6071", "tool-aluda-xyz")
        .unwrap_or_else(|d| panic!("{}: {d}", path.display()));
    assert!(
        out.contains("cert_common_names: [\"kd240-0a1b2c3d4e5f6071\"]"),
        "{out}"
    );
    assert!(
        out.contains("cert_common_names: [\"tool-aluda-xyz\"]"),
        "{out}"
    );
    // The shipped CNs are gone: a leftover would be a subject that is not
    // this rig's.
    assert!(!out.contains("\"tool-ci\""), "the shipped tool CN survived");
    // The properties the rig depends on survive the substitution.
    for required in [
        "enable_mtls: true",
        "default_permission: \"deny\"",
        "tls/0.0.0.0:7447",
        "/etc/mesh/tls/ca",
    ] {
        assert!(out.contains(required), "{required} lost: {out}");
    }
    // The plant rules exist and both policies name them.
    for rule in router_config::RIG_RULES {
        assert!(
            out.contains(&format!("id: \"{rule}\"")),
            "{rule} not defined"
        );
        assert_eq!(
            out.matches(&format!("\"{rule}\"")).count(),
            3,
            "{rule} must be defined once and named by both policies"
        );
    }
    assert!(out.contains(router_config::PLANT_KEYS));
    // And the deploy keys the C6 sequence uses are still allowed to the
    // tool subject by the shipped rules, untouched by us.
    for key in [
        "@mw/node/*/sys/loader/begin",
        "@mw/node/*/sys/payload/bind",
        "@mw/node/*/sys/payload/start",
    ] {
        assert!(out.contains(key), "{key} is no longer allowed to a tool");
    }
    // `sys/trust/claim` stays denied: claiming is never a mesh operation.
    assert!(out.contains("@mw/node/*/sys/trust/claim"));

    // Drift: every anchor missing is an error that names it, never a
    // silent miss. A silent miss yields a router that completes the
    // handshake and then denies every key.
    for (broken, want) in [
        (
            source.replace("cert_common_names: [\"tool-", "x: [\""),
            "tool-",
        ),
        (source.replace("rules: [\n", "rules: [ "), "rules"),
        (
            source.replace("rules: [\"tool-query\"", "rules: [\"x\""),
            "policy",
        ),
        (
            source.replace("enable_mtls: true", "enable_mtls: false"),
            "enable_mtls",
        ),
    ] {
        let err = router_config::derive(&broken, "kd240-0000000000000000", "tool-x")
            .expect_err("drift must not pass silently");
        assert!(
            err.to_string().contains(want),
            "the error must name what drifted ({want}): {err}"
        );
    }
}

// -------------------------------------------------------------- docker ---

/// AL-FLT-01. `aluda deploy` reaches a remote node through an mTLS mesh
/// router and reports its ABI and the node id the node itself gave.
#[test]
fn fleet_remote_node_answers_through_the_router() {
    let _serial = support::serialise();
    let Some(docker) = mesh_rig::docker() else {
        return;
    };
    let t = tools();
    let rig = MeshRig::up(&docker, &t, &RigOptions::default()).expect("the C6 rig");
    let ctl = rig.operator_ctl(&t);
    let creds = aluda_hil::mesh::Creds::validate(&rig.tool_creds).expect("the operator's creds");
    let cert = aluda_hil::mesh::read_operator_cert(&creds.cert).expect("the operator's cert");
    assert_eq!(cert.cn_asserted, rig.pki.tool.cn);

    let node = aluda_hil::mesh::reach(&ctl, &creds, &cert).unwrap_or_else(|e| {
        rig.dump();
        panic!("reach: {e}");
    });
    // The node id is the node's own answer, not the one we asked with.
    assert_eq!(node.info.node_id, rig.node_id);
    assert_eq!(
        node.info.abi_version,
        u32::from(middleware::wasm_abi::ABI_VERSION),
        "the node's ABI must be the one docs/middleware-pin.md pins"
    );
    assert!(node.trust.claimed, "the rig claims over the local serial");
    assert!(node.trust.pinned_key.is_some());

    // Asking for a different id reaches nothing: one node answers, by id.
    let other = aluda_hil::Ctl::new(
        t.mwctl.clone(),
        CtlLink::mesh(&rig.endpoint, &rig.tool_creds, "0000000000000000"),
        None,
    );
    assert!(
        other.run(&["info"]).is_err(),
        "a query named at another node must not be answered by this one"
    );
}

/// AL-FLT-02. A signed payload uploads and starts on a remote node over
/// the mesh, and the node confirms the digest it is bound to.
#[test]
fn fleet_c6_uploads_and_starts_remotely() {
    let _serial = support::serialise();
    let Some(docker) = mesh_rig::docker() else {
        return;
    };
    let t = tools();
    let rig = MeshRig::up(&docker, &t, &RigOptions::default()).expect("the C6 rig");
    let ctl = rig.operator_ctl(&t);

    let images =
        aluda_sil::ensure_images(&aluda_hil::workspace_root().join("target/aluda-hil/images"))
            .expect("the payload images");
    let image_dir = images.join("default");
    let local_digest = aluda_hil::hex(&middleware::loader::sha256::ImageHash::digest(
        &std::fs::read(image_dir.join("payload.wasm")).expect("payload.wasm"),
    ));

    let binding = Binding::mesh();
    let now = 1;
    let plan = aluda_hil::DeployPlan {
        image_dir: &image_dir,
        binding: &binding,
        signer: &aluda_hil::ctl::Signer::KeyFile(rig.signing_key.clone()),
        binding_version: now,
        upload_version: now,
        // Never over the mesh.
        claim: false,
    };
    let mut none = || None;
    let info = aluda_hil::run_deploy(&ctl, &plan, &mut none).unwrap_or_else(|e| {
        rig.dump();
        panic!("the signed deploy over the mesh: {e}");
    });
    assert_eq!(info.node_id, rig.node_id);
    assert!(
        info.raw.contains("payload status:   running"),
        "the payload must be running: {}",
        info.raw
    );

    // The digest the node confirmed, beside the local file's.
    let node_binding = aluda_hil::mesh::read_binding(&ctl).expect("the node's binding record");
    assert_eq!(
        node_binding.image_sha256, local_digest,
        "the node must be bound to the image we signed"
    );
    assert_eq!(node_binding.version, now);

    // And `trust claim` is refused over the mesh, so the rig's out-of-band
    // claim was not an optional convenience.
    let err = ctl
        .run(&[
            "trust",
            "claim",
            "--key",
            &aluda_hil::ctl::path_str(&rig.signing_key),
        ])
        .expect_err("trust claim must be refused over zenoh");
    assert!(matches!(err, HilError::Mwctl { .. }), "{err:?}");
}

/// AL-FLT-03. TC-1 closes the loop on a remote node within the C6
/// tolerances, and the C6 evidence record is written.
///
/// This is the rung: one scenario source, one golden file, the same image
/// bytes as C1/C3/C5, and only the tolerance row changes.
#[test]
fn fleet_c6_tc1_within_c6_tolerance() {
    let _serial = support::serialise();
    let Some(docker) = mesh_rig::docker() else {
        return;
    };
    let t = tools();
    let rig = MeshRig::up(&docker, &t, &RigOptions::default()).expect("the C6 rig");

    let outcome = aluda_hil::deploy_remote(&rig.remote_deploy("tc1_nominal")).unwrap_or_else(|e| {
        rig.dump();
        panic!("the C6 run: {e}");
    });

    for r in &outcome.verdict.rows {
        eprintln!(
            "{}: golden {:?} measured {:?} delta {:?} tol {:?} pass {}",
            r.name, r.golden, r.measured, r.delta, r.tolerance, r.pass
        );
    }
    let s = &outcome.run.stats;
    eprintln!(
        "C6 HIL-04: latency mean {:.3} ms p95 {:.3} ms max {:.3} ms; lateness max {:.3} ms; \
         period mean {:.3} ms; stale {}; wheels {}",
        s.latency.mean_ms,
        s.latency.p95_ms,
        s.latency.max_ms,
        s.lateness.max_ms,
        s.period.mean_ms,
        s.stale_ticks,
        s.wheels_received
    );
    if !outcome.verdict.pass {
        rig.dump();
    }
    // Sampled after the run, so the 1-minute average covers its 15 s.
    let load = support::host::load_note();
    eprintln!("C6 HIL-04: {load}");
    let hint = support::host::TIMING_HINT;
    assert_eq!(outcome.rung, "C6");
    assert!(outcome.verdict.pass, "C6 verdict failed; {load}; {hint}");
    assert_eq!(s.malformed_wheels, 0);
    assert!(
        s.wheels_received >= 1400,
        "the payload answered {} of 1500 poses; the mesh dropped too many; {load}",
        s.wheels_received
    );

    // The measurements the C6 numbers were set from must still hold, or
    // the tolerances are no longer justified by what the rig does.
    assert!(
        f64::from(s.stale_ticks) * aluda_hil::plant::TS.as_secs_f64()
            <= C6_MESH.time_to_within_2cm_s - C5_HIL.time_to_within_2cm_s,
        "{} stale ticks is more time than C6 widened t2cm by; {load}; {hint}",
        s.stale_ticks
    );

    let evidence = &outcome.evidence_paths[1];
    assert!(
        evidence.file_name().and_then(|n| n.to_str()) == Some("evidence-c6-tc1_nominal.json"),
        "the C6 record must not share a path with the C5 one: {}",
        evidence.display()
    );
    let text = std::fs::read_to_string(evidence).expect("the evidence file");
    let v: serde_json::Value = text.parse().expect("evidence JSON");
    assert_eq!(v["rung"], "C6");
    assert_eq!(v["transport"], "zenoh-mtls");
    assert_eq!(v["router_endpoint"], rig.endpoint.as_str());
    assert_eq!(v["node"]["node_id_reported"], rig.node_id.as_str());
    assert_eq!(
        v["node"]["payload_sha256_confirmed"], v["image"]["payload_wasm_sha256"],
        "the node confirmed a different image than the one we signed"
    );
    assert_eq!(v["operator"]["cn_asserted"], rig.pki.tool.cn.as_str());
    assert_eq!(v["operator"]["authenticated_by_node"], false);
    assert!(v["operator"].get("cn").is_none());
    assert_eq!(v["trust"]["claimed"], true);
    assert_eq!(v["verdict"]["overall"], "pass");
    assert!(v.get("tolerances_c6").is_some());
    assert_eq!(v["binding"]["channels"]["pose"], "app/robot/pose");
}

/// AL-FLT-17. The fleet path on a real mesh: `deploy_fleet` over the
/// production [`aluda_hil::RemoteFleet`] deploys the signed image to a
/// **selection** of nodes and the evidence comes back from the member —
/// its own reported node id, its ABI, the digest the node itself
/// confirmed — tagged per member so a fleet leaves one record per node.
///
/// The rig has one node, so what this proves is the fleet *path*: the
/// production `FleetMember`, the per-member evidence tag, the roll-up
/// record, end to end through a real `zenohd` and a real `mw-posix-node`.
/// The multi-member behaviours — the operator's order, every member
/// attempted after a failure, the confirmed member count, the conjunction
/// verdict — are pinned offline against the `FleetMember` seam
/// (`aluda_hil::fleet`'s tests, AL-FLT-12..16), because what nobody can
/// fake here is a second enrolled node: the rig mints one node
/// certificate and one ACL subject, and a two-node rig is named as the
/// gap in `docs/fleet-rung.md` §12.7.
#[test]
fn fleet_c6_deploys_to_a_selection_and_evidence_comes_back() {
    let _serial = support::serialise();
    let Some(docker) = mesh_rig::docker() else {
        return;
    };
    let t = tools();
    let rig = MeshRig::up(&docker, &t, &RigOptions::default()).expect("the C6 rig");

    let selection =
        aluda_hil::Selection::parse(std::slice::from_ref(&rig.node_id)).expect("the rig's node id");
    let mut fleet = aluda_hil::RemoteFleet {
        template: rig.remote_deploy("tc1_nominal"),
    };
    let report = aluda_hil::deploy_fleet(
        &selection,
        aluda_hil::Confirmation::of(selection.len()),
        &mut fleet,
    )
    .unwrap_or_else(|e| {
        rig.dump();
        panic!("the fleet deploy: {e}");
    });

    for m in &report.members {
        eprintln!("member {}: {:?}", m.node_id, m.result);
    }
    if !report.pass() {
        rig.dump();
    }
    assert_eq!(report.rung, "C6");
    assert!(report.pass(), "the fleet verdict failed");
    assert_eq!(report.members.len(), 1);

    let member = report.members[0]
        .result
        .as_ref()
        .expect("the member deployed");
    assert_eq!(member.node_id_reported, rig.node_id);
    assert_eq!(
        member.abi_version,
        u32::from(middleware::wasm_abi::ABI_VERSION)
    );
    assert!(member.verdict_pass);

    // Tagged per member: twelve nodes must leave twelve records, not one.
    let name = member
        .evidence_path
        .file_name()
        .and_then(|n| n.to_str())
        .expect("the member's evidence file name");
    assert_eq!(
        name,
        format!("evidence-c6-tc1_nominal-{}.json", rig.node_id),
        "a fleet member's record must carry its node id, or members overwrite each other"
    );
    let text = std::fs::read_to_string(&member.evidence_path).expect("the member's record");
    let v: serde_json::Value = text.parse().expect("evidence JSON");
    assert_eq!(v["node"]["node_id_reported"], rig.node_id.as_str());

    // The digest in the roll-up is the one the NODE confirmed, not the
    // local file's: the member's own evidence, come back.
    assert_eq!(
        member.payload_sha256_confirmed.as_deref(),
        v["image"]["payload_wasm_sha256"].as_str(),
        "the node confirmed a different image than the one we signed"
    );

    let roll_up = report.to_json();
    assert_eq!(roll_up["overall"], "pass");
    assert_eq!(roll_up["selection"]["kind"], "explicit node-id list");
    assert_eq!(roll_up["members"][0]["node_id_asked"], rig.node_id.as_str());
    assert_eq!(
        roll_up["members"][0]["node_id_reported"],
        rig.node_id.as_str()
    );
    assert_eq!(
        roll_up["members"][0]["digest_absent_because"],
        serde_json::Value::Null,
        "this node served its binding, so there is nothing to explain"
    );
}

/// AL-FLT-06. Credentials from the wrong CA are refused with a diagnosable
/// error: the session does not open at all.
#[test]
fn fleet_wrong_ca_is_refused() {
    let _serial = support::serialise();
    let Some(docker) = mesh_rig::docker() else {
        return;
    };
    let t = tools();
    // No node: this failure is between the operator and the router.
    let rig = MeshRig::up(
        &docker,
        &t,
        &RigOptions {
            start_node: false,
            claim: false,
            acl_tool_cn: None,
        },
    )
    .expect("the C6 rig");

    // A second, unrelated hierarchy, with the *same* CN: right name,
    // wrong root.
    let rogue_dir = rig.dir.join("rogue");
    let rogue = pki::mint(
        &rogue_dir,
        &rig.pki.tool.cn,
        &format!("kd240-{}", rig.node_id),
    )
    .expect("the rogue PKI");
    assert_eq!(rogue.tool.cn, rig.pki.tool.cn, "same CN, other CA");

    let creds = aluda_hil::mesh::Creds::validate(&rogue.tool.dir).expect("well-formed creds");
    let session = aluda_hil::mesh::MeshSession::open(&rig.endpoint, &creds);
    let err = match session {
        Ok(_) => panic!("a certificate from another CA must not open a session"),
        Err(e) => e,
    };
    assert!(
        matches!(err, HilError::RouterUnreachable { .. }),
        "wrong variant: {err:?}"
    );
    let text = err.to_string();
    assert!(text.contains(&rig.endpoint), "{text}");
    assert!(
        text.contains("the root this router's certificate chains to"),
        "the message must name the CA as a cause: {text}"
    );

    // And the classifier agrees, rather than blaming the node.
    let classified =
        aluda_hil::mesh::classify_reach(&rig.endpoint, &creds, &rig.node_id, &rogue.tool.cn);
    assert!(
        matches!(classified, HilError::RouterUnreachable { .. }),
        "a wrong CA must not be reported as a denial or as an offline node: {classified:?}"
    );
}

/// AL-FLT-07. A certificate CN the router's ACL does not list is reported
/// as **denied**, not as an offline node.
///
/// The operator's certificate is signed by the router's own root, so the
/// handshake succeeds; the ACL then denies every key. Zenoh 1.10 drops a
/// denied message silently, so the two cases are told apart by the echo
/// probe (`mesh` module docs): the node is up and answering in this test,
/// and the error still has to be a denial.
#[test]
fn fleet_unenrolled_operator_is_denied() {
    let _serial = support::serialise();
    let Some(docker) = mesh_rig::docker() else {
        return;
    };
    let t = tools();
    let rig = MeshRig::up(
        &docker,
        &t,
        &RigOptions {
            start_node: true,
            claim: true,
            // The ACL names somebody else's tool CN.
            acl_tool_cn: Some("tool-somebody-else".to_owned()),
        },
    )
    .expect("the C6 rig");

    // Not a vacuous test: the node is up and answering on its own local
    // port, so "offline" is excluded as a cause before the mesh is asked.
    let mut none = || None;
    rig.serial_ctl(&t)
        .poll_info(&mut none)
        .expect("the node answers on its local serial port");

    let creds = aluda_hil::mesh::Creds::validate(&rig.tool_creds).expect("the operator's creds");
    let cert = aluda_hil::mesh::read_operator_cert(&creds.cert).expect("the operator's cert");
    assert_ne!(
        cert.cn_asserted, "tool-somebody-else",
        "the operator must present the CN the ACL does NOT list"
    );
    let ctl = rig.operator_ctl(&t);
    let err = aluda_hil::mesh::reach(&ctl, &creds, &cert)
        .expect_err("an unlisted CN must not reach the node");
    if !matches!(err, HilError::OperatorDenied { .. }) {
        rig.dump();
    }
    assert!(
        matches!(err, HilError::OperatorDenied { .. }),
        "an unlisted CN must be reported as denied, not as an offline node: {err:?}"
    );
    let text = err.to_string();
    assert!(text.contains(&cert.cn_asserted), "name the CN: {text}");
    assert!(text.contains("access-control list"), "{text}");
    assert!(
        text.contains("not the node being offline"),
        "the message must separate itself from the offline case: {text}"
    );
}

/// AL-FLT-08. An absent node fails with a clear timeout naming the node
/// id, after the probe has established that the mesh itself works for this
/// identity.
#[test]
fn fleet_offline_node_reports_clearly() {
    let _serial = support::serialise();
    let Some(docker) = mesh_rig::docker() else {
        return;
    };
    let t = tools();
    let rig = MeshRig::up(
        &docker,
        &t,
        &RigOptions {
            start_node: false,
            claim: false,
            acl_tool_cn: None,
        },
    )
    .expect("the C6 rig");

    let creds = aluda_hil::mesh::Creds::validate(&rig.tool_creds).expect("the operator's creds");
    let cert = aluda_hil::mesh::read_operator_cert(&creds.cert).expect("the operator's cert");
    let ctl = rig.operator_ctl(&t);
    let err = aluda_hil::mesh::reach(&ctl, &creds, &cert).expect_err("there is no node");
    if !matches!(err, HilError::NodeSilent { .. }) {
        rig.dump();
    }
    assert!(
        matches!(err, HilError::NodeSilent { .. }),
        "an absent node must be reported as absent, not as a denial: {err:?}"
    );
    let text = err.to_string();
    assert!(text.contains(&rig.node_id), "name the node id: {text}");
    assert!(text.contains(&rig.endpoint), "name the router: {text}");
    assert!(
        text.contains("can publish and subscribe through the router"),
        "the message must say why this is not a denial: {text}"
    );
}

// ------------------------------------------------------------- helpers ---

/// `a > b`, behind a function call.
///
/// The comparison is between two `const`s, which clippy would rather see
/// in a `const` block; the point of asserting it at run time is to fail a
/// *future* edit of either profile loudly in the test report, not to prove
/// something about today's constants at compile time.
fn wider<T: PartialOrd>(a: T, b: T) -> bool {
    a > b
}

fn scratch(what: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir =
        std::env::temp_dir().join(format!("aluda-c6-{what}-{}-{nanos:09}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn make_executable(path: &std::path::Path) {
    // `std::os::unix::fs::PermissionsExt` without unsafe: set the mode
    // through the permissions API.
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = std::fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).expect("chmod");
}

fn sample_image() -> aluda_hil::ImageFacts {
    aluda_hil::ImageFacts {
        set: "default".to_owned(),
        dir: PathBuf::from("/images/default"),
        sha256: "11".repeat(32),
    }
}

fn sample_facts() -> aluda_hil::RunFacts {
    aluda_hil::RunFacts {
        rung: "C6",
        transport: "zenoh-mtls",
        router_endpoint: Some("tls/router.example.com:7447".to_owned()),
        node_id: "0a1b2c3d4e5f6071".to_owned(),
        abi_version: u32::from(middleware::wasm_abi::ABI_VERSION),
        payload_sha256_confirmed: Some("11".repeat(32)),
        trust: Some(aluda_hil::ctl::NodeTrust {
            claimed: true,
            pinned_key: Some("aa bb cc (ed25519)".to_owned()),
        }),
        binding_version: 7,
        upload_version: 7,
        binding: Binding::mesh(),
        operator: Some(aluda_hil::mesh::OperatorCert {
            cn_asserted: "tool-example".to_owned(),
            cert_sha256: "22".repeat(32),
            chain_depth: 2,
        }),
        signer: Some(aluda_hil::ctl::SignerFacts {
            source: "mwctl default signer",
            named: "pkcs11:ops-signer (MW_SIGNER)".to_owned(),
            public_key: Some("aa".repeat(32)),
        }),
        tools: MiddlewareTools::resolve().expect("middleware checkout"),
    }
}
