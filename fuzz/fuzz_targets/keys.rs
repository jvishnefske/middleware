//! Keys and the Zenoh attachment and key-expression formats: `Key::new`,
//! `zenoh_wire::{parse_node_key, parse_service_key}` on arbitrary text, and
//! `zenoh_wire::{decode_pub, decode_query, decode_trace, decode_reply}` on
//! arbitrary attachment bytes.
//!
//! Oracles: a valid key obeys the documented grammar (1..=MAX_KEY_LEN bytes
//! of `[A-Za-z0-9_.-]` in non-empty `/`-separated segments); a parsed node
//! key prints back (`node_key_buf`) to the same text; a parsed service key
//! is the service prefix, a valid kind and a valid instance; a decoded query
//! header re-encodes (`encode_query`) to bytes that decode to the same header.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use middleware::dedup::Sequence;
use middleware::key::{Key, MAX_KEY_LEN};
use middleware::zenoh_wire::{
    decode_pub, decode_query, decode_reply, decode_trace, encode_pub, encode_query, encode_reply,
    is_valid_instance, node_key_buf, parse_node_key, parse_service_key,
};

fuzz_target!(|data: &[u8]| {
    attachments(data);
    if let Ok(text) = core::str::from_utf8(data) {
        key_grammar(text);
        node_key(text);
        service_key(text);
    }
});

fn key_grammar(text: &str) {
    let Ok(key) = Key::new(text) else {
        return;
    };
    assert_eq!(key.as_str(), text);
    assert!(!text.is_empty() && text.len() <= MAX_KEY_LEN);
    for segment in text.split('/') {
        assert!(!segment.is_empty(), "empty segment in a valid key");
        assert!(
            segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')),
            "byte outside the key alphabet"
        );
    }
}

fn node_key(text: &str) {
    let Some((id, key)) = parse_node_key(text) else {
        return;
    };
    let printed = node_key_buf(id, key).expect("a parsed node key fits the buffer");
    assert_eq!(printed.as_str(), text, "node key does not print back");
}

fn service_key(text: &str) {
    let Some((kind, instance)) = parse_service_key(text) else {
        return;
    };
    assert!(is_valid_instance(instance));
    assert!(Key::new(kind.as_str()).is_ok());
    assert!(text.ends_with(instance));
    assert!(text.contains(kind.as_str()));
}

fn attachments(data: &[u8]) {
    if let Some(p) = decode_pub(data)
        && let Some(stream) = p.stream
        && decode_trace(data).is_none()
    {
        let again = encode_pub(p.sender, Sequence::new(p.seq), stream);
        assert_eq!(decode_pub(&again), Some(p), "pub header round trip");
    }
    if let Some(q) = decode_query(data) {
        let again = encode_query(q.sender, q.deadline_ms, q.trace, q.request_id);
        assert_eq!(decode_query(&again), Some(q), "query header round trip");
        assert_eq!(decode_trace(&again), q.trace);
    }
    if let Some(id) = decode_reply(data) {
        assert_eq!(&encode_reply(id)[..], data, "reply attachment round trip");
    }
}
