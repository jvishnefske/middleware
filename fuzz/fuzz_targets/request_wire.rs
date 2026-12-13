//! The request/response wire formats: the key-value protocol
//! (`kv::wire::{Request, Response}`, including scan pages) and the
//! ESP-NOW RPC frame (`rpc::Message`).
//!
//! Oracles: anything that decodes re-encodes, and the re-encoding decodes to
//! the same value; a scan page yields exactly the entries its header counts,
//! and the same entries written again with `PageWriter` decode to the same
//! page entries.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use middleware::kv::wire::{PageEntry, PageWriter, Request, Response};
use middleware::rpc;

fuzz_target!(|data: &[u8]| {
    kv_request(data);
    kv_response(data);
    rpc_message(data);
});

fn kv_request(data: &[u8]) {
    let Ok(req) = Request::decode(data) else {
        return;
    };
    let mut out = vec![0u8; data.len() + 16];
    let n = req.encode(&mut out).expect("a decoded request re-encodes");
    assert_eq!(
        Request::decode(&out[..n]),
        Ok(req),
        "request round trip changed it"
    );
}

fn kv_response(data: &[u8]) {
    let Ok(resp) = Response::decode(data) else {
        return;
    };
    let mut out = vec![0u8; data.len() + 16];
    let n = resp
        .encode(&mut out)
        .expect("a decoded response re-encodes");
    assert_eq!(
        Response::decode(&out[..n]),
        Ok(resp),
        "response round trip changed it"
    );

    if let Response::Page(page) = resp {
        let entries: Vec<PageEntry<'_>> = page.entries().collect();
        assert_eq!(entries.len(), usize::from(page.count), "page entry count");
        let mut buf = vec![0u8; data.len() + 16];
        let mut w = PageWriter::new(&mut buf).expect("room for the page header");
        for e in &entries {
            w.push(e.key, e.revision, e.value)
                .expect("the entries fit again");
        }
        let len = w.finish(page.complete);
        let Ok(Response::Page(again)) = Response::decode(&buf[..len]) else {
            panic!("PageWriter output is not a page");
        };
        assert_eq!(again.complete, page.complete);
        assert!(
            again.entries().eq(entries.iter().copied()),
            "page entries changed"
        );
    }
}

fn rpc_message(data: &[u8]) {
    let Ok(m) = rpc::Message::decode(data) else {
        return;
    };
    assert!(rpc::is_rpc(data));
    let mut out = [0u8; rpc::MAX_FRAME];
    let n = m
        .encode(&mut out)
        .expect("a decoded rpc message re-encodes");
    let again = rpc::Message::decode(&out[..n]).expect("re-encoded rpc message decodes");
    assert_eq!(again, m, "rpc round trip changed the message");
    assert_eq!(again.id(), m.id());
    assert_eq!(again.to(), m.to());
}
