//! The deploy seam, without any hardware: the verb sequence both rungs
//! run, the `mwctl` text both rungs parse, and the preflight that refuses
//! before it dials.
//!
//! None of this needs a node, a router or docker. It needs only a
//! stand-in for `mwctl` — a shell script that records its argv and answers
//! as the real tool does — which is what makes the *sequence* testable at
//! all: on a real rig the sequence is entangled with a node's behaviour,
//! and the one thing a refactor of the transport seam could silently break
//! is the order and the shape of the verbs.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use aluda_hil::ctl::{
    self, Ctl, DeployPlan, NODE_STATUS_KEY, Signer, parse_binding, parse_info, parse_node_status,
    parse_trust, run_deploy,
};
use aluda_hil::link::CtlLink;
use aluda_hil::{Binding, HilError};

/// Serialises every test that writes an executable stand-in and then runs
/// it. Each such test has its own scratch directory, so this is not about
/// path collisions — it is `ETXTBSY`.
///
/// Linux refuses to `exec` a file that any process holds open for
/// writing. `cargo test` runs these tests on parallel threads of one
/// process, and a spawn is `fork` + `exec`: if thread A is inside
/// `fs::write` on its stand-in while thread B forks, B's child inherits
/// A's write descriptor, and the `exec` of A's stand-in then fails with
/// "Text file busy" — even though the two touch different files, and even
/// though A closed its descriptor before spawning. Writing to a temporary
/// name and renaming does not help: the inherited descriptor refers to the
/// inode, which `rename` preserves.
///
/// It is a race, so it is intermittent: it first appeared only when the
/// suite was run against a different middleware checkout, not in dozens of
/// runs before that. Holding this lock across each test's whole body — the
/// write *and* every spawn — is what removes the overlap. These tests
/// finish in about ten milliseconds in total, so serialising them costs
/// nothing. Do not narrow it to just the write: the forking side has to
/// hold it too, or the overlap comes back.
fn exec_stub_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a real `mwctl info` prints (`mwctl::report::format_info`), with
/// `payload status:` set to `status`.
fn info_text(node: &str, status: &str) -> String {
    format!(
        "chip:             linux-x86_64\n\
         firmware:         mw-posix-node 26.11.21\n\
         node:             {node}\n\
         runtime:          WASM (payloads run)\n\
         ABI:              v10\n\
         payload capacity: 262144 bytes\n\
         payload status:   {status}\n"
    )
}

fn scratch(what: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!(
        "aluda-deploy-{what}-{}-{nanos:09}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// A stand-in for `mwctl` that appends its argv to `<dir>/argv` (one
/// invocation per line) and answers `info` with `info_text`.
///
/// Written as a shell script rather than a Rust binary so the test needs
/// no extra build target; the rig calls `mwctl` as a subprocess either
/// way, which is the whole point of `docs/fleet-rung.md` §5.1.
fn fake_mwctl(dir: &Path, status: &str, node: &str) -> PathBuf {
    let path = dir.join("mwctl");
    let argv = dir.join("argv");
    std::fs::write(
        &path,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> {argv}\n\
             for a in \"$@\"; do\n\
             \x20 if [ \"$a\" = info ]; then\n\
             \x20   cat <<'EOF'\n{info}EOF\n\
             \x20   exit 0\n\
             \x20 fi\n\
             done\n\
             exit 0\n",
            argv = argv.display(),
            info = info_text(node, status),
        ),
    )
    .expect("write the stand-in");
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = std::fs::metadata(&path).expect("metadata").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).expect("chmod");
    path
}

fn recorded(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("argv"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The shared deploy sequence: `key new` → `info` → `trust claim` →
/// `bind` → `upload --key --start` → `info` until running.
///
/// Pinned verb by verb, for both rungs, because this is the sequence the
/// C5 rung had inline before it was factored out — and because C6's only
/// difference from it must be the claim and the keys, nothing else.
#[test]
fn deploy_sequence_is_key_claim_bind_upload_then_running() {
    let _exec = exec_stub_lock();
    let dir = scratch("sequence");
    let mwctl = fake_mwctl(&dir, "running", "a1da000000000001");
    let image_dir = dir.join("images/default");
    std::fs::create_dir_all(&image_dir).unwrap();
    std::fs::write(image_dir.join("payload.wasm"), b"\0asm").unwrap();
    let key = dir.join("dev.key");
    let signer = Signer::KeyFile(key.clone());

    // ---- C5, over a PTY, with the claim.
    let ctl = Ctl::new(
        mwctl.clone(),
        CtlLink::serial(Path::new("/tmp/host.pty")),
        None,
    );
    let local = Binding::local();
    let plan = DeployPlan {
        image_dir: &image_dir,
        binding: &local,
        signer: &signer,
        binding_version: 7,
        upload_version: 8,
        claim: true,
    };
    let mut none = || None;
    ctl.run_global(&["key", "new", &ctl::path_str(&key)])
        .unwrap();
    let info = run_deploy(&ctl, &plan, &mut none).expect("the sequence");
    assert_eq!(info.node_id, "a1da000000000001");
    assert_eq!(info.abi_version, 10);

    let wasm = ctl::path_str(&image_dir.join("payload.wasm"));
    let k = ctl::path_str(&key);
    let port = "--port /tmp/host.pty --timeout 2000";
    assert_eq!(
        recorded(&dir),
        vec![
            format!("key new {k}"),
            format!("{port} info"),
            format!("{port} trust claim --key {k}"),
            format!(
                "{port} bind {wasm} pose=key:robot/pose goal=key:robot/goal \
                 wheels=key:robot/wheels --key {k} --version 7"
            ),
            format!("{port} upload {wasm} --key {k} --version 8 --start"),
            format!("{port} info"),
        ]
    );

    // ---- C6, over the mesh, with no claim at all.
    std::fs::remove_file(dir.join("argv")).unwrap();
    let mesh_ctl = Ctl::new(
        mwctl,
        CtlLink::mesh("tls/router.example.com:7447", &dir, "0a1b2c3d4e5f6071"),
        None,
    );
    let mesh = Binding::mesh();
    let mesh_plan = DeployPlan {
        binding: &mesh,
        claim: false,
        ..plan
    };
    run_deploy(&mesh_ctl, &mesh_plan, &mut none).expect("the sequence");
    let z = format!(
        "--zenoh tls/router.example.com:7447 --zenoh-tls-dir {} --node 0a1b2c3d4e5f6071 \
         --timeout 8000",
        dir.display()
    );
    assert_eq!(
        recorded(&dir),
        vec![
            format!("{z} info"),
            format!(
                "{z} bind {wasm} pose=key:app/robot/pose goal=key:app/robot/goal \
                 wheels=key:app/robot/wheels --key {k} --version 7"
            ),
            format!("{z} upload {wasm} --key {k} --version 8 --start"),
            format!("{z} info"),
        ]
    );
    // The load-bearing absence: claiming is never attempted over the mesh.
    assert!(
        !recorded(&dir).iter().any(|l| l.contains("trust claim")),
        "a C6 deploy must not claim over the mesh"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// AL-SGN-04. Whatever names the signer is passed through unchanged
/// wherever a key flag goes — `trust claim`, `bind` and `upload` — and
/// nothing else in the sequence moves: `--pkcs11 <LABEL>` as
/// `--pkcs11 <LABEL>`, and mwctl's default signer as no flag at all, so
/// `mwctl` resolves `MW_SIGNER` or its config file from the environment
/// it inherits.
#[test]
fn deploy_sequence_passes_the_signer_through() {
    let _exec = exec_stub_lock();
    let dir = scratch("signer");
    let mwctl = fake_mwctl(&dir, "running", "a1da000000000001");
    let image_dir = dir.join("images/default");
    std::fs::create_dir_all(&image_dir).unwrap();
    std::fs::write(image_dir.join("payload.wasm"), b"\0asm").unwrap();
    let wasm = ctl::path_str(&image_dir.join("payload.wasm"));
    let port = "--port /tmp/host.pty --timeout 2000";
    let ctl = Ctl::new(mwctl, CtlLink::serial(Path::new("/tmp/host.pty")), None);
    let local = Binding::local();
    let mut none = || None;

    for (signer, flag) in [
        (
            Signer::Pkcs11("ops-signer".to_owned()),
            " --pkcs11 ops-signer",
        ),
        (Signer::MwctlDefault, ""),
    ] {
        let _ = std::fs::remove_file(dir.join("argv"));
        let plan = DeployPlan {
            image_dir: &image_dir,
            binding: &local,
            signer: &signer,
            binding_version: 7,
            upload_version: 8,
            claim: true,
        };
        run_deploy(&ctl, &plan, &mut none).expect("the sequence");
        assert_eq!(
            recorded(&dir),
            vec![
                format!("{port} info"),
                format!("{port} trust claim{flag}"),
                format!(
                    "{port} bind {wasm} pose=key:robot/pose goal=key:robot/goal \
                     wheels=key:robot/wheels{flag} --version 7"
                ),
                format!("{port} upload {wasm}{flag} --version 8 --start"),
                format!("{port} info"),
            ],
            "{signer:?}"
        );
    }
    // The flags each signer contributes, and how a record names it.
    assert_eq!(
        Signer::KeyFile("/k".into()).flags(),
        vec!["--key".to_owned(), "/k".to_owned()]
    );
    assert_eq!(Signer::KeyFile("/k".into()).source(), "explicit --key");
    assert_eq!(
        Signer::Pkcs11("ops".to_owned()).flags(),
        vec!["--pkcs11".to_owned(), "ops".to_owned()]
    );
    assert_eq!(
        Signer::Pkcs11("ops".to_owned()).source(),
        "explicit --pkcs11"
    );
    assert!(Signer::MwctlDefault.flags().is_empty());
    assert_eq!(Signer::MwctlDefault.source(), "mwctl default signer");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A trapped payload ends the wait at once rather than at the poll budget.
#[test]
fn a_trapped_payload_is_reported_without_waiting_out_the_budget() {
    let _exec = exec_stub_lock();
    let dir = scratch("trapped");
    let mwctl = fake_mwctl(&dir, "trapped", "a1da000000000001");
    let ctl = Ctl::new(mwctl, CtlLink::serial(Path::new("/tmp/host.pty")), None);
    let mut none = || None;

    let started = std::time::Instant::now();
    let err = ctl
        .poll_status("running", &mut none)
        .expect_err("a trapped payload never recovers by waiting");
    let waited = started.elapsed();

    assert!(matches!(err, HilError::Deploy(_)), "{err:?}");
    assert!(
        err.to_string().contains("payload trapped after start"),
        "{err}"
    );
    assert!(
        waited < ctl::POLL_BUDGET / 2,
        "waited {waited:?} of a {:?} budget; a trap must not be waited out",
        ctl::POLL_BUDGET
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The health check ends the wait, and names what it said.
#[test]
fn a_node_that_is_gone_ends_the_wait() {
    let _exec = exec_stub_lock();
    let dir = scratch("gone");
    let mwctl = fake_mwctl(&dir, "stopped", "a1da000000000001");
    let ctl = Ctl::new(mwctl, CtlLink::serial(Path::new("/tmp/host.pty")), None);
    let mut dead = || Some("exit status: 1".to_owned());
    let err = ctl
        .poll_info(&mut dead)
        .expect_err("a dead node ends the wait");
    assert!(err.to_string().contains("exit status: 1"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A failing `mwctl` carries its argv, its status and its output, and the
/// node log tail when the rig has one.
#[test]
fn a_failed_mwctl_step_carries_its_output_and_the_node_log() {
    let _exec = exec_stub_lock();
    let dir = scratch("failed");
    let mwctl = dir.join("mwctl");
    std::fs::write(
        &mwctl,
        "#!/bin/sh\necho 'to stdout'\necho 'to stderr' >&2\nexit 3\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = std::fs::metadata(&mwctl).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mwctl, perms).unwrap();
    let log = dir.join("node.log");
    std::fs::write(&log, "line one\nline two\n").unwrap();

    let ctl = Ctl::new(
        mwctl.clone(),
        CtlLink::serial(Path::new("/tmp/host.pty")),
        Some(log),
    );
    let err = ctl.run(&["info"]).expect_err("exit 3");
    match &err {
        HilError::Mwctl {
            args,
            status,
            output,
        } => {
            assert_eq!(args, "--port /tmp/host.pty --timeout 2000 info");
            assert!(status.contains('3'), "{status}");
            assert!(output.contains("to stdout"), "{output}");
            assert!(output.contains("to stderr"), "{output}");
            assert!(output.contains("line two"), "{output}");
        }
        other => panic!("wrong variant: {other:?}"),
    }

    // No local log: no empty "node.log tail" section in the message.
    let remote = Ctl::new(
        mwctl,
        CtlLink::mesh("tls/r.example.com:7447", &dir, "0a1b2c3d4e5f6071"),
        None,
    );
    let err = remote.run(&["info"]).expect_err("exit 3");
    assert!(
        !err.to_string().contains("node.log"),
        "a remote node's log is not ours to read: {err}"
    );
    assert_eq!(remote.log_tail(), None);

    // A binary that does not exist is a spawn failure, not a tool failure.
    let missing = Ctl::new(
        dir.join("not-a-binary"),
        CtlLink::serial(Path::new("/tmp/host.pty")),
        None,
    );
    assert!(matches!(
        missing.run(&["info"]).expect_err("no such binary"),
        HilError::Spawn("mwctl", _)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

/// The `mwctl` text the rig parses, in the shapes the tool prints it.
///
/// These are middleware's output formats, matched by prefix, so the
/// negative cases matter as much as the positive ones: a parse that
/// silently returned a default would put a wrong fact in an evidence
/// record.
#[test]
fn mwctl_text_parses_as_the_tool_prints_it() {
    // sys/info.
    let parsed = parse_info(&info_text("0a1b2c3d4e5f6071", "running")).unwrap();
    assert_eq!(parsed.node_id, "0a1b2c3d4e5f6071");
    assert_eq!(parsed.abi_version, 10);
    // The mismatch form `mwctl` prints when its own ABI differs.
    let mismatched = parse_info("node:   abc\nABI:   v9 (mwctl expects v10)\n").unwrap();
    assert_eq!(mismatched.abi_version, 9);
    assert!(parse_info("ABI: v10\n").is_err(), "no node id");
    assert!(parse_info("node: abc\n").is_err(), "no ABI");
    assert!(parse_info("node: abc\nABI: vXX\n").is_err(), "bad ABI");

    // sys/payload/binding — the digest the node confirmed.
    let digest = "ab".repeat(32);
    let b = parse_binding(&format!(
        "image:   {digest}\nversion: 1764000000\npose     key app/robot/pose\n"
    ))
    .unwrap();
    assert_eq!(b.image_sha256, digest);
    assert_eq!(b.version, 1_764_000_000);
    assert_eq!(parse_binding("version: 1\n"), None, "no image line");
    assert_eq!(parse_binding("image:   beef\nversion: 1\n"), None, "short");
    assert_eq!(
        parse_binding(&format!("image:   {digest}\n")),
        None,
        "no version"
    );
    // Uppercase hex is accepted and normalised, because the record's
    // digest is compared against one this crate computed in lowercase.
    let upper = parse_binding(&format!("image:   {}\nversion: 2\n", "AB".repeat(32))).unwrap();
    assert_eq!(upper.image_sha256, digest);

    // sys/node/status — the node's own record, which is what C6 reads.
    assert_eq!(NODE_STATUS_KEY, "sys/node/status");
    let claimed = parse_node_status(
        "id=0a1b2c3d4e5f6071\nhost=mw-robot-pi\nclaim=Claimed\npinned=1122334455667788\n\
         pending=\norigin=\nup=94\n",
    )
    .unwrap();
    assert!(claimed.claimed);
    assert_eq!(claimed.pinned_key.as_deref(), Some("1122334455667788"));
    let unclaimed =
        parse_node_status("id=x\nhost=h\nclaim=Unclaimed\npinned=\npending=\norigin=\n").unwrap();
    assert!(!unclaimed.claimed);
    assert_eq!(unclaimed.pinned_key, None);
    // A key waiting for root to accept it is NOT claimed: nothing is
    // pinned until then.
    let pending =
        parse_node_status("id=x\nhost=h\nclaim=Pending\npinned=\npending=99aabbcc\norigin=ssh\n")
            .unwrap();
    assert!(!pending.claimed, "a pending key pins nothing");
    assert_eq!(parse_node_status("id=x\nhost=h\n"), None, "no claim line");

    // trust info, over a local link.
    let t = parse_trust(
        "trust:            claimed\nlast version:     3\npinned key:       aa bb (ed25519)\n",
    )
    .unwrap();
    assert!(t.claimed);
    assert_eq!(t.pinned_key.as_deref(), Some("aa bb (ed25519)"));
    let u = parse_trust("trust:            unclaimed (any upload is accepted)\n").unwrap();
    assert!(!u.claimed);
    assert_eq!(parse_trust("chip: x\n"), None);
}

/// A C6 session will not open against a port nobody is listening on, and
/// the classifier blames the router rather than the node.
///
/// No container needed: a reserved-and-dropped loopback port is a router
/// that is not there, which is one of the three mesh failures.
#[test]
fn a_router_that_is_not_there_is_reported_as_unreachable() {
    let dir = scratch("noreouter");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .expect("a loopback port");
    let endpoint = format!("tls/127.0.0.1:{port}");

    // Credentials have to be well formed first, or this would be testing
    // the credential check instead.
    let pem_cert = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    std::fs::write(dir.join("ca"), pem_cert).unwrap();
    std::fs::write(dir.join("cert"), format!("{pem_cert}{pem_cert}")).unwrap();
    std::fs::write(
        dir.join("key"),
        "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
    )
    .unwrap();
    let creds = aluda_hil::mesh::Creds::validate(&dir).expect("well-formed credentials");

    match aluda_hil::mesh::MeshSession::open(&endpoint, &creds) {
        Ok(_) => panic!("nothing is listening on {endpoint}"),
        Err(e) => {
            assert!(
                matches!(e, HilError::RouterUnreachable { .. }),
                "wrong variant: {e:?}"
            );
            let text = e.to_string();
            assert!(text.contains(&endpoint), "{text}");
            assert!(text.contains("MW_ZENOH_ROUTER"), "{text}");
        }
    }
    let classified =
        aluda_hil::mesh::classify_reach(&endpoint, &creds, "0a1b2c3d4e5f6071", "tool-x");
    assert!(
        matches!(classified, HilError::RouterUnreachable { .. }),
        "a router that is not there must not be reported as a denial or an offline node: \
         {classified:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// `aluda deploy`'s preflight refuses a malformed node id before it does
/// anything else — before it builds a tool, reads a credential or opens a
/// socket.
#[test]
fn deploy_remote_refuses_a_malformed_node_id_first() {
    let opts = aluda_hil::RemoteDeploy {
        // Fifteen digits.
        node_id: "0a1b2c3d4e5f607".to_owned(),
        router: "tls/router.example.com:7447".to_owned(),
        // Deliberately absent: if the order were wrong, this would be the
        // error instead.
        creds: PathBuf::from("/nonexistent/creds"),
        signer: Signer::KeyFile(PathBuf::from("/nonexistent/key")),
        scenario: "tc1_nominal".to_owned(),
        images: Some(PathBuf::from("/nonexistent/images")),
        evidence_out: None,
        evidence_tag: None,
    };
    let err = aluda_hil::deploy_remote(&opts).expect_err("a 15-digit node id");
    assert!(
        matches!(err, HilError::BadNodeId(_)),
        "the node id is checked first: {err:?}"
    );
}

/// Every error this crate can report says what to do about it.
///
/// An error that only names a symptom costs an operator a debugging
/// session; `docs/fleet-rung.md` §6 lists the mesh failures with their
/// remedies, and these messages are where that list is enforced.
#[test]
fn every_error_names_a_remedy() {
    let cases: Vec<(HilError, &str)> = vec![
        (
            HilError::NoZenoh(PathBuf::from("/x/mwctl")),
            "--features zenoh",
        ),
        (HilError::BadNodeId("zz".to_owned()), "never defaulted"),
        (
            HilError::RouterUnreachable {
                endpoint: "tls/r.example.com:7447".to_owned(),
                detail: "unable to connect".to_owned(),
            },
            "MW_ZENOH_ROUTER",
        ),
        (
            HilError::OperatorDenied {
                cn: "tool-x".to_owned(),
                endpoint: "tls/r.example.com:7447".to_owned(),
            },
            "mwctl enroll --profile tool",
        ),
        (
            HilError::NodeSilent {
                node_id: "0a1b2c3d4e5f6071".to_owned(),
                endpoint: "tls/r.example.com:7447".to_owned(),
            },
            "mwctl scout",
        ),
        (
            HilError::Unclaimed("0a1b2c3d4e5f6071".to_owned()),
            "mw-posix-node trust accept",
        ),
        (
            HilError::NodeIdMismatch {
                asked: "aaaaaaaaaaaaaaaa".to_owned(),
                answered: "bbbbbbbbbbbbbbbb".to_owned(),
            },
            "two nodes share an id",
        ),
        (
            HilError::Creds(PathBuf::from("/creds"), "no ca file".to_owned()),
            "/creds",
        ),
        (
            HilError::NoSigner(String::new()),
            "MW_SIGNER=pkcs11:<LABEL>",
        ),
        (
            HilError::SignerUnsupported(PathBuf::from("/bin/mwctl")),
            "cargo build -p mwctl",
        ),
    ];
    for (err, remedy) in cases {
        let text = err.to_string();
        assert!(
            text.contains(remedy),
            "{err:?} does not name {remedy:?}: {text}"
        );
    }

    // And the C5-era variants still render.
    for err in [
        HilError::LinkClosed,
        HilError::Deploy("x".to_owned()),
        HilError::Zenoh("x".to_owned()),
        HilError::Build("x".to_owned()),
        HilError::MissingTool(PathBuf::from("/x"), "a checkout".to_owned()),
        HilError::UnknownScenario("nope".to_owned()),
        HilError::GoalDrove(2),
        HilError::Golden("x".to_owned()),
        HilError::Spawn("socat", "x".to_owned()),
        HilError::LinkIo(std::io::Error::other("x")),
        HilError::Io(PathBuf::from("/x"), std::io::Error::other("x")),
    ] {
        assert!(!err.to_string().is_empty(), "{err:?} renders empty");
    }
}

/// The evidence record round-trips through the filesystem, and the rung
/// decides its path.
#[test]
fn an_evidence_record_is_written_where_its_rung_says() {
    let _exec = exec_stub_lock();
    let dir = scratch("evidence");
    let value = serde_json::json!({ "record": "aluda HIL-12 evidence", "rung": "C6" });
    let path = dir
        .join("nested")
        .join(aluda_hil::evidence::file_name("C6", "tc1_nominal"));
    aluda_hil::evidence::write(&path, &value).expect("write");
    let text = std::fs::read_to_string(&path).expect("read back");
    assert!(text.ends_with('\n'), "records end in a newline");
    let back: serde_json::Value = text.parse().expect("valid JSON");
    assert_eq!(back["rung"], "C6");
    assert_eq!(
        path.file_name().and_then(|n| n.to_str()),
        Some("evidence-c6-tc1_nominal.json")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
