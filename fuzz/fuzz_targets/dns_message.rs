//! DNS / mDNS messages (`dns::wire`): `Message::parse` and
//! `Response::parse` on arbitrary datagrams, then every accessor a resolver
//! uses on a parsed message.
//!
//! Oracles: a parsed message yields exactly the question and record counts
//! its header declared (the iterators re-walk what `parse` validated), the
//! two entry points agree, and a query built by `encode_query` for any
//! valid service type parses back to that one question.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use middleware::dns::wire::{Instance, Message, Rdata, Response, ServiceType, encode_query};

fuzz_target!(|data: &[u8]| {
    check_packet(data);
    check_query_builder(data);
});

fn check_packet(data: &[u8]) {
    let parsed = Message::parse(data);
    let as_response = Response::parse(data);
    match (parsed, as_response) {
        (Ok(m), Ok(r)) => {
            assert_eq!(m.is_response(), r.is_some());
            walk(data, &m);
            if let Some(r) = r {
                let service = ServiceType::new("_mw._udp.local").expect("valid service type");
                for instance in r.instances(service) {
                    let name = match instance {
                        Instance::Resolved(s) => s.name,
                        Instance::Unresolved(n) | Instance::Gone(n) => n,
                    };
                    let mut text = [0u8; 1024];
                    let _ = name.write_text(&mut text);
                }
            }
        }
        (Err(a), Err(b)) => assert_eq!(a, b),
        (a, b) => panic!("Message::parse {a:?} disagrees with Response::parse {b:?}"),
    }
}

/// The big-endian header count at `at` (the header was validated by parse).
fn count(packet: &[u8], at: usize) -> usize {
    usize::from(u16::from_be_bytes([packet[at], packet[at + 1]]))
}

fn walk(packet: &[u8], m: &Message<'_>) {
    let declared_questions = count(packet, 4);
    let declared_records: usize = [6, 8, 10].iter().map(|&at| count(packet, at)).sum();
    let mut text = [0u8; 1024];
    let mut questions = 0usize;
    for q in m.questions() {
        questions += 1;
        let _ = q.name.write_text(&mut text);
        assert!(q.name.labels().all(|l| !l.is_empty() && l.len() <= 63));
    }
    assert_eq!(questions, declared_questions);
    let mut records = 0usize;
    for r in m.records() {
        records += 1;
        let _ = r.name.write_text(&mut text);
        match r.data {
            Rdata::Ptr(n) => {
                let _ = n.write_text(&mut text);
            }
            Rdata::Srv(s) => {
                let _ = s.target.write_text(&mut text);
            }
            Rdata::Txt(t) => {
                let total: usize = t.entries().map(|e| e.len() + 1).sum();
                assert!(total <= t.as_bytes().len());
                let _ = t.get(b"key");
            }
            _ => {}
        }
    }
    assert_eq!(records, declared_records);
}

fn check_query_builder(data: &[u8]) {
    let Some((&id_lo, rest)) = data.split_first() else {
        return;
    };
    let Ok(text) = core::str::from_utf8(rest) else {
        return;
    };
    let Ok(service) = ServiceType::new(text) else {
        return;
    };
    let mut out = [0u8; 512];
    let n = encode_query(u16::from(id_lo), service, &mut out).expect("a valid service type fits");
    let m = Message::parse(&out[..n]).expect("encode_query output parses");
    assert_eq!(m.id(), u16::from(id_lo));
    assert!(!m.is_response());
    let mut questions = m.questions();
    let q = questions.next().expect("one question");
    assert!(q.name.is_service(&service));
    assert!(questions.next().is_none());
}
