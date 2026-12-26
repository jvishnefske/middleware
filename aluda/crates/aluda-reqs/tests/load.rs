//! `load` reads only below its root, and `run` keeps `mbse`'s output and
//! exit-code contract.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::path::{Path, PathBuf};

use aluda_reqs::{LoadError, load, run};

const DOC: &str = r#"{
  "elements": [
    {"id": "c1", "kind": "component", "name": "Sensor"},
    {"id": "t1", "kind": "test"}
  ],
  "requirements": [{"id": "R1", "text": "The system shall sense."}],
  "traces": [
    {"source": "c1", "kind": "satisfies", "requirement": "R1"},
    {"source": "t1", "kind": "verifies", "requirement": "R1"}
  ]
}"#;

struct Tree {
    _dir: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
}

fn tree() -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().canonicalize().unwrap();
    let root = top.join("models");
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(root.join("nested").join("good.json"), DOC).unwrap();
    let outside = top.join("outside.json");
    fs::write(&outside, DOC).unwrap();
    Tree {
        _dir: dir,
        root,
        outside,
    }
}

fn outside(result: Result<impl Sized, LoadError>) -> bool {
    matches!(result, Err(LoadError::OutsideRoot { .. }))
}

#[test]
fn a_path_inside_the_root_loads_relative_or_absolute() {
    let t = tree();
    assert!(load(Path::new("nested/good.json"), &t.root).is_ok());
    assert!(load(&t.root.join("nested").join("good.json"), &t.root).is_ok());
}

/// AL-REQ-09: a document path that resolves outside the root is never opened.
#[test]
fn a_path_out_of_the_root_is_refused() {
    let t = tree();
    assert!(outside(load(Path::new("../outside.json"), &t.root)));
    assert!(outside(load(&t.outside, &t.root)));
}

#[test]
fn a_sibling_sharing_the_prefix_is_outside() {
    let t = tree();
    let sibling = t.root.with_file_name("models-evil");
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("x.json"), DOC).unwrap();
    assert!(outside(load(&sibling.join("x.json"), &t.root)));
}

#[cfg(unix)]
#[test]
fn a_symlink_out_of_the_root_is_refused() {
    let t = tree();
    std::os::unix::fs::symlink(&t.outside, t.root.join("link.json")).unwrap();
    assert!(outside(load(Path::new("link.json"), &t.root)));
}

#[test]
fn the_root_itself_is_not_a_document() {
    let t = tree();
    assert!(outside(load(Path::new("."), &t.root)));
}

/// AL-REQ-10: warnings pass unless strict; errors fail; an unreadable
/// document is told apart from a failing one.
#[test]
fn exit_codes_follow_the_mbse_contract() {
    let t = tree();
    fs::write(
        t.root.join("warn.json"),
        r#"{"requirements": [{"id": "R9", "text": "unbuilt"}]}"#,
    )
    .unwrap();
    fs::write(
        t.root.join("bad.json"),
        r#"{"requirements": [{"id": "R1", "text": "t"}], "traces": [{"source": "ghost", "kind": "satisfies", "requirement": "R1"}]}"#,
    )
    .unwrap();

    assert_eq!(run(Path::new("nested/good.json"), &t.root, false).code, 0);
    assert_eq!(run(Path::new("warn.json"), &t.root, false).code, 0);
    assert_eq!(run(Path::new("warn.json"), &t.root, true).code, 1);
    assert_eq!(run(Path::new("bad.json"), &t.root, false).code, 1);
    let missing = run(Path::new("missing.json"), &t.root, false);
    assert_eq!(missing.code, 2);
    assert!(missing.stderr.starts_with("error: "), "{}", missing.stderr);
    let out = run(Path::new("../outside.json"), &t.root, false);
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("outside"), "{}", out.stderr);
}

/// The worked example from model-based's README reports exactly what
/// `mbse example.json` does.
#[test]
fn the_worked_example_reports_what_mbse_reports() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let report = run(Path::new("example.json"), &fixtures, false);
    assert_eq!(report.code, 0, "{}", report.stderr);
    assert_eq!(
        report.stdout,
        "WARNING: unsatisfied: R2: no element satisfies it and it has no children to inherit from\n\
         WARNING: untraced-element: bus: interface satisfies no requirement\n\
         WARNING: untraced-element: spare: component satisfies no requirement\n\
         WARNING: unverified: R1.2: nothing verifies it\n\
         WARNING: unverified: R2: nothing verifies it\n\
         \n\
         5 elements, 4 requirements: 0 error(s), 5 warning(s)\n"
    );
}
