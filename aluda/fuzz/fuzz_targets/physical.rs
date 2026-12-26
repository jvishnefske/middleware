//! The rung C4 physical-model loader (`aluda_rung::physical::parse_physical`)
//! on arbitrary text, then the target verdict (`judge_target`) for every
//! model it accepts, against measured facts taken from the input too.
//!
//! Oracles: the model is absent exactly when an error diagnostic is present,
//! every span lies inside the source on character boundaries, and the
//! verdict passes exactly when no row failed.
#![no_main]
#![forbid(unsafe_code)]

use aluda_model::Severity;
use aluda_rung::physical::{RowStatus, TargetFacts, judge_target, parse_physical};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    // The last 24 bytes (when there are that many) are measured facts; the
    // rest is the model text.
    let (text, facts) = data.split_at(data.len().saturating_sub(24));
    let Ok(src) = core::str::from_utf8(text) else {
        return;
    };
    let (model, diags) = parse_physical(src);
    let has_error = diags.iter().any(|d| d.severity == Severity::Error);
    assert_eq!(
        model.is_none(),
        has_error,
        "model presence disagrees with the diagnostics: {diags:?}"
    );
    for d in &diags {
        if let Some(span) = &d.span {
            assert!(
                span.start <= span.end && span.end <= src.len(),
                "span outside the source: {d:?}"
            );
            assert!(
                src.is_char_boundary(span.start) && src.is_char_boundary(span.end),
                "span splits a character: {d:?}"
            );
        }
    }
    let Some(model) = model else {
        return;
    };
    let word = |i: usize| -> u32 {
        let mut b = [0u8; 4];
        for (k, slot) in b.iter_mut().enumerate() {
            *slot = facts.get(i * 4 + k).copied().unwrap_or(0);
        }
        u32::from_le_bytes(b)
    };
    let backend = if word(0) & 1 == 0 { "wasmi" } else { "micro" };
    let facts = TargetFacts {
        backend,
        image_bytes: word(1),
        heap_needed_bytes: word(2),
        memory_reach_bytes: word(3),
        max_call_fuel: u64::from(word(4)) << 8,
    };
    let verdict = judge_target(&model, &facts, word(5) % 100_000, u64::from(word(5)) * 1000);
    // Documented: a verdict passes when no row failed; unknown rows are
    // listed, not failed.
    let failed = verdict.rows.iter().any(|r| r.status == RowStatus::Fail);
    assert_eq!(
        verdict.pass, !failed,
        "verdict disagrees with its rows: {verdict:?}"
    );
    assert_eq!(
        verdict.unknowns().len(),
        verdict
            .rows
            .iter()
            .filter(|r| matches!(r.status, RowStatus::Unknown(_)))
            .count()
    );
});
