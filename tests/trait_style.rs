//! Enforces `docs/trait-style.md` over the workspace's first-party public traits.
//!
//! A ratchet: `tests/trait_style_baseline.txt` lists today's violations. A new
//! violation fails, and so does a baseline line that no longer applies, so the
//! list only shrinks. Rewrite it after a deliberate change with
//! `MW_BLESS_TRAIT_STYLE=1 cargo test --test trait_style`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Directories never scanned: build output, vendored code, tooling, fixtures.
const SKIP_DIRS: &[&str] = &[
    "target",
    "vendor",
    "node_modules",
    ".git",
    "tests",
    "examples",
    "fixtures",
    "web",
    "result",
];

/// One public trait found in a source file.
struct TraitDef {
    file: String,
    name: String,
    body: String,
    documented: bool,
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if SKIP_DIRS.contains(&name.as_str()) || name.starts_with("result") {
                continue;
            }
            walk(&path, out);
        } else if name.ends_with(".rs") {
            out.push(path);
        }
    }
}

/// The text between the braces that open at `open` (index of `{`) and its match.
fn block(src: &str, open: usize) -> &str {
    let bytes = src.as_bytes();
    let mut depth = 0usize;
    for (i, b) in bytes.iter().enumerate().skip(open) {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &src[open + 1..i];
                }
            }
            _ => {}
        }
    }
    &src[open + 1..]
}

fn first_party_traits(root: &Path) -> Vec<TraitDef> {
    let mut files = Vec::new();
    walk(root, &mut files);
    files.sort();
    let mut traits = Vec::new();
    for path in files {
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let lines: Vec<&str> = src.lines().collect();
        let mut offset = 0usize;
        for (idx, line) in lines.iter().enumerate() {
            let line_start = offset;
            offset += line.len() + 1;
            let trimmed = line.trim_start();
            let rest = trimmed
                .strip_prefix("pub trait ")
                .or_else(|| trimmed.strip_prefix("pub unsafe trait "));
            let Some(rest) = rest else { continue };
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            let Some(brace) = src[line_start..].find('{') else {
                continue;
            };
            let open = line_start + brace;
            // A trait alias or marker with `;` before the brace is not a body.
            if src[line_start..open].contains(';') {
                continue;
            }
            let documented = lines[..idx]
                .iter()
                .rev()
                .take_while(|l| {
                    let l = l.trim_start();
                    l.starts_with("///") || l.starts_with("#[") || l.starts_with("//!")
                })
                .any(|l| l.trim_start().starts_with("///"));
            traits.push(TraitDef {
                file: rel.clone(),
                name,
                body: block(&src, open).to_owned(),
                documented,
            });
        }
    }
    traits
}

/// True when a `Result<_, E>` in `body` has a stringly or erased `E`: `String`,
/// `&str`, `()` or `Box<dyn ..>`. A concrete typed error (an enum the trait's
/// contract names, like `HandlerError`) or `Self::Error` is fine.
fn has_stringly_error(body: &str) -> bool {
    let mut rest = body;
    while let Some(at) = rest.find("Result<") {
        let args = &rest[at + "Result<".len()..];
        let mut depth = 1usize;
        let mut last_comma = None;
        let mut end = args.len();
        for (i, c) in args.char_indices() {
            match c {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = i;
                        break;
                    }
                }
                ',' if depth == 1 => last_comma = Some(i),
                _ => {}
            }
        }
        if let Some(comma) = last_comma {
            let err = args[comma + 1..end].trim();
            let erased = err == "String"
                || err == "()"
                || (err.starts_with('&') && err.ends_with("str"))
                || err.starts_with("Box<dyn");
            if erased {
                return true;
            }
        }
        rest = &args[end.min(args.len())..];
    }
    false
}

fn violations(traits: &[TraitDef]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut by_name: BTreeMap<&str, Vec<&TraitDef>> = BTreeMap::new();
    for t in traits {
        by_name.entry(&t.name).or_default().push(t);
    }
    for t in traits {
        let id = format!("{}::{}", t.file, t.name);
        let boxed = t.body.contains("BoxFuture")
            || t.body.contains("Pin<Box<dyn Future")
            || t.body.contains("async_trait");
        if boxed {
            out.insert(format!("R1 {id}"));
        }
        if has_stringly_error(&t.body) {
            out.insert(format!("R2 {id}"));
        }
        if by_name[t.name.as_str()].len() > 1 {
            out.insert(format!("R5 {id}"));
        }
        if !t.documented {
            out.insert(format!("R6 {id}"));
        }
    }
    out
}

#[test]
fn first_party_traits_follow_the_trait_style() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let found = violations(&first_party_traits(root));
    let baseline_path = root.join("tests/trait_style_baseline.txt");

    if std::env::var_os("MW_BLESS_TRAIT_STYLE").is_some() {
        let mut text = String::from(
            "# Known violations of docs/trait-style.md. Only ever shrinks.\n\
             # Format: <rule> <file>::<Trait>. Regenerate: MW_BLESS_TRAIT_STYLE=1 cargo test --test trait_style\n",
        );
        for line in &found {
            text.push_str(line);
            text.push('\n');
        }
        fs::write(&baseline_path, text).expect("write baseline");
        return;
    }

    let baseline: BTreeSet<String> = fs::read_to_string(&baseline_path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(str::to_owned)
        .collect();

    let new: Vec<_> = found.difference(&baseline).collect();
    let fixed: Vec<_> = baseline.difference(&found).collect();
    assert!(
        new.is_empty(),
        "new trait-style violations (see docs/trait-style.md):\n  {}",
        new.iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );
    assert!(
        fixed.is_empty(),
        "these baseline entries are fixed; remove them from tests/trait_style_baseline.txt \
         (MW_BLESS_TRAIT_STYLE=1 cargo test --test trait_style):\n  {}",
        fixed
            .iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join("\n  ")
    );
}

#[cfg(test)]
mod checker {
    use super::*;

    fn def(file: &str, name: &str, body: &str, documented: bool) -> TraitDef {
        TraitDef {
            file: file.into(),
            name: name.into(),
            body: body.into(),
            documented,
        }
    }

    #[test]
    fn a_boxed_future_is_r1() {
        let v = violations(&[def(
            "a.rs",
            "T",
            "fn f(&mut self) -> BoxFuture<'_, ()>;",
            true,
        )]);
        assert!(v.contains("R1 a.rs::T"), "{v:?}");
    }

    #[test]
    fn a_stringly_or_erased_error_is_r2() {
        let v = violations(&[def(
            "a.rs",
            "T",
            "fn f(&mut self) -> Result<(), String>;",
            true,
        )]);
        assert!(v.contains("R2 a.rs::T"), "{v:?}");
        let ok = violations(&[def(
            "a.rs",
            "T",
            "type Error: core::fmt::Debug; fn f(&mut self) -> Result<(), Self::Error>;",
            true,
        )]);
        assert!(ok.is_empty(), "{ok:?}");
        let typed = violations(&[def(
            "a.rs",
            "T",
            "fn f(&mut self) -> Result<usize, HandlerError>;",
            true,
        )]);
        assert!(typed.is_empty(), "{typed:?}");
        let unit = violations(&[def("a.rs", "T", "fn f(&mut self) -> Result<(), ()>;", true)]);
        assert!(unit.contains("R2 a.rs::T"), "{unit:?}");
        let boxed = violations(&[def(
            "a.rs",
            "T",
            "fn f() -> Result<(), Box<dyn std::error::Error>>;",
            true,
        )]);
        assert!(boxed.contains("R2 a.rs::T"), "{boxed:?}");
        let borrowed = violations(&[def(
            "a.rs",
            "T",
            "fn f() -> Result<(), &'static str>;",
            true,
        )]);
        assert!(borrowed.contains("R2 a.rs::T"), "{borrowed:?}");
    }

    #[test]
    fn the_same_name_in_two_files_is_r5_in_both() {
        let v = violations(&[
            def("a.rs", "Clock", "", true),
            def("b.rs", "Clock", "", true),
        ]);
        assert!(
            v.contains("R5 a.rs::Clock") && v.contains("R5 b.rs::Clock"),
            "{v:?}"
        );
    }

    #[test]
    fn an_undocumented_trait_is_r6() {
        let v = violations(&[def("a.rs", "T", "", false)]);
        assert!(v.contains("R6 a.rs::T"), "{v:?}");
    }

    #[test]
    fn the_parser_finds_a_trait_and_its_doc() {
        let dir = std::env::temp_dir().join(format!("mw-trait-style-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir");
        fs::write(
            dir.join("x.rs"),
            "/// Documented.\npub trait A {\n    fn f(&self);\n}\npub trait B { async fn g(&mut self); }\n",
        )
        .expect("write");
        let found = first_party_traits(&dir);
        fs::remove_dir_all(&dir).ok();
        let a = found.iter().find(|t| t.name == "A").expect("A");
        let b = found.iter().find(|t| t.name == "B").expect("B");
        assert!(a.documented && !b.documented);
        assert!(b.body.contains("async fn g"));
    }
}
