//! The board's Zenoh 1.x codec (`zenoh_lite::codec`): a received TCP batch
//! walked item by item (`transport::Batch`, which reads every transport and
//! network message kind), and `NetworkMessage::decode` on its own.
//!
//! Oracles: a batch walk ends after at most one item per byte, never moves
//! its cursor backwards or past the batch, and stops after an error; a
//! decoded network message that the codec can write again decodes to the
//! same message and the same length (write is the inverse of read, up to
//! the option bits an `Interest` derives from its wire expression), and
//! writing that message again gives the same bytes.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use middleware::zenoh_lite::codec::Writer;
use middleware::zenoh_lite::codec::network::NetworkMessage;
use middleware::zenoh_lite::codec::transport::{Batch, Item};

fuzz_target!(|data: &[u8]| {
    walk_batch(data);
    round_trip_network(data);
});

fn walk_batch(data: &[u8]) {
    let mut batch = Batch::new(data);
    let mut items = 0usize;
    let mut last = 0usize;
    let mut failed = false;
    while let Some(item) = batch.next() {
        assert!(!failed, "the walk yielded an item after an error");
        items += 1;
        assert!(items <= data.len(), "more items than bytes");
        let pos = batch.cursor().pos();
        assert!(pos >= last, "cursor moved backwards");
        assert!(pos <= data.len(), "cursor past the batch");
        match item {
            Ok(Item::Network(m)) => round_trip_message(&m),
            Ok(_) => assert!(pos > last, "an item consumed no bytes"),
            Err(_) => failed = true,
        }
        last = pos;
    }
}

fn round_trip_network(data: &[u8]) {
    if let Ok((m, used)) = NetworkMessage::decode(data) {
        assert!(used >= 1 && used <= data.len());
        round_trip_message(&m);
    }
}

fn round_trip_message(m: &NetworkMessage<'_>) {
    let mut buf = [0u8; 4096];
    let mut w = Writer::new(&mut buf);
    if m.write(&mut w).is_err() {
        // OAM is never written, and a message may not fit the buffer.
        return;
    }
    let written = w.written();
    let (again, used) = NetworkMessage::decode(written).expect("written message decodes");
    assert_eq!(
        used,
        written.len(),
        "decode did not consume the written message"
    );
    assert_eq!(
        normalized(again),
        normalized(*m),
        "write then decode changed the message"
    );
    // And the written form is a fixed point.
    let mut buf2 = [0u8; 4096];
    let mut w2 = Writer::new(&mut buf2);
    again
        .write(&mut w2)
        .expect("a decoded message writes again");
    assert_eq!(w2.written(), written, "writing is not deterministic");
}

/// An `Interest`'s restricted, named and mapping option bits are derived
/// from its wire expression when it is written (see `Interest::options`),
/// so the read value is compared as it would be written.
fn normalized(m: NetworkMessage<'_>) -> NetworkMessage<'_> {
    match m {
        NetworkMessage::Interest(mut i) => {
            i.options = i.wire_options();
            NetworkMessage::Interest(i)
        }
        other => other,
    }
}
