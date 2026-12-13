//! The durable key-value store's append-only log (`kv::file::log`): a log
//! image read back after a crash or from a damaged disk, under both
//! recovery modes.
//!
//! Oracles: records are reported at increasing offsets inside `keep`, and
//! `keep` never exceeds the image; the prefix `image[..keep]` parses
//! strictly to the same records; re-encoding those records after the header
//! reproduces `image[..keep]` byte for byte; strict parsing, when it
//! succeeds, agrees with truncating recovery.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use middleware::kv::file::Recovery;
use middleware::kv::file::log::{Located, encode, header, parse};

fuzz_target!(|image: &[u8]| {
    let truncating = parse(image, Recovery::TruncateAtFirstBad);
    let strict = parse(image, Recovery::Strict);
    if let Ok(s) = &strict {
        assert_eq!(
            Ok(s),
            truncating.as_ref(),
            "strict and truncating parses differ"
        );
    }
    let Ok(parsed) = truncating else {
        return;
    };
    assert!(parsed.keep <= image.len());
    let mut last: Option<u64> = None;
    for l in &parsed.records {
        assert!(
            last.is_none_or(|p| l.offset > p),
            "record offsets not increasing"
        );
        assert!(l.offset < parsed.keep as u64, "record beyond keep");
        last = Some(l.offset);
    }
    if !parsed.header_present {
        assert!(parsed.records.is_empty());
        assert_eq!(parsed.keep, 0);
        return;
    }

    let prefix = &image[..parsed.keep];
    let again = parse(prefix, Recovery::Strict).expect("the kept prefix parses strictly");
    assert_eq!(
        again.records, parsed.records,
        "kept prefix parses to other records"
    );
    assert_eq!(again.keep, parsed.keep);

    let mut rebuilt = header().to_vec();
    for Located { offset, record } in &parsed.records {
        assert_eq!(
            *offset,
            rebuilt.len() as u64,
            "record offset is not where it encodes"
        );
        encode(record, &mut rebuilt).expect("a parsed record re-encodes");
    }
    assert_eq!(
        rebuilt.as_slice(),
        prefix,
        "re-encoded records differ from the kept bytes"
    );
});
