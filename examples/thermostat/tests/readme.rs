//! The README quotes this crate. Every Rust block in it is either an
//! excerpt, which must still be in the file it names, or marked as a
//! sketch that is not compiled.

const README: &str = include_str!("../../../README.md");
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

const EXCERPT: &str = "<!-- excerpt: ";
const SKETCH: &str = "<!-- sketch: not compiled -->";

/// The Rust blocks of the README: the line before each fence, and the body.
fn rust_blocks() -> Vec<(&'static str, String)> {
    let lines: Vec<&str> = README.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if lines[i] == "```rust" {
            let end = (i + 1..lines.len())
                .find(|&j| lines[j] == "```")
                .expect("a closing fence");
            let marker = if i == 0 { "" } else { lines[i - 1] };
            blocks.push((marker, lines[i + 1..end].join("\n")));
            i = end;
        }
        i += 1;
    }
    blocks
}

#[test]
fn every_rust_block_is_an_excerpt_of_its_file_or_a_marked_sketch() {
    let blocks = rust_blocks();
    let mut excerpts = 0;
    for (marker, body) in &blocks {
        if *marker == SKETCH {
            continue;
        }
        let path = marker
            .strip_prefix(EXCERPT)
            .and_then(|rest| rest.strip_suffix(" -->"))
            .unwrap_or_else(|| panic!("a Rust block follows {marker:?}, not a marker:\n{body}"));
        let source = std::fs::read_to_string(format!("{ROOT}/{path}"))
            .unwrap_or_else(|e| panic!("{path}: {e}"));
        assert!(
            source.contains(body.as_str()),
            "the README's excerpt of {path} is no longer in it:\n{body}"
        );
        excerpts += 1;
    }
    // The walkthrough quotes the messages, the handler, the loop and the
    // three wirings.
    assert_eq!(excerpts, 6);
    assert_eq!(blocks.len(), excerpts + 1, "one sketch");
}
