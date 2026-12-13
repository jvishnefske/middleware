//! The serial and UDP framing (`serial::frame`, `serial::cobs`, `udp`):
//! a received byte stream split at delimiters and every frame COBS-decoded
//! and parsed, as the serial link does; raw frames parsed as UDP datagrams;
//! and COBS on arbitrary bytes.
//!
//! Oracles: COBS `decode_in_place(encode(x)) == x` with no zero byte in the
//! encoding and the documented size bound; the splitter never hands out a
//! frame holding a delimiter; `udp::decode` is `frame::decode`; a parsed
//! frame re-encodes (`encode_raw`) to bytes that parse to the same frame,
//! and through `encode`, the splitter and `decode_wire` to the same frame
//! again, split as exactly one frame.
#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;
use middleware::serial::cobs;
use middleware::serial::frame::{
    self, Frame, MAX_RAW_FRAME, MAX_WIRE_FRAME, Split, Splitter, decode_wire, encode, encode_raw,
};
use middleware::udp;

fuzz_target!(|data: &[u8]| {
    cobs_round_trip(data);
    stream(data);
    datagram(data);
});

fn cobs_round_trip(data: &[u8]) {
    let mut enc = vec![0u8; cobs::max_encoded_len(data.len())];
    let n = cobs::encode(data, &mut enc).expect("max_encoded_len is enough");
    assert!(n <= cobs::max_encoded_len(data.len()));
    assert!(!enc[..n].contains(&0), "COBS output holds a zero byte");
    let m = cobs::decode_in_place(&mut enc[..n]).expect("encoded bytes decode");
    assert_eq!(&enc[..m], data);

    // Arbitrary bytes: decoding never grows the frame.
    let mut raw = data.to_vec();
    if let Some(m) = cobs::decode_in_place(&mut raw) {
        assert!(m <= data.len());
    }
}

fn stream(data: &[u8]) {
    let mut splitter: Splitter<MAX_WIRE_FRAME> = Splitter::new();
    for &b in data {
        match splitter.push(b) {
            Split::Frame(n) => {
                let bytes = splitter.frame();
                assert_eq!(bytes.len(), n);
                assert!(!bytes.contains(&0), "a delimiter inside a frame");
                if let Ok(f) = decode_wire(bytes) {
                    check_frame(&f);
                }
            }
            Split::Pending | Split::Overflow => {}
        }
    }
}

fn datagram(data: &[u8]) {
    let a = udp::decode(data);
    let b = frame::decode(data);
    assert_eq!(a, b, "udp::decode differs from frame::decode");
    if let Ok(f) = a {
        check_frame(&f);
        let mut out = [0u8; MAX_RAW_FRAME];
        let n = udp::encode(&f, &mut out).expect("a parsed frame re-encodes");
        assert_eq!(frame::decode(&out[..n]), Ok(f));
    }
}

fn check_frame(f: &Frame<'_>) {
    let mut raw = [0u8; MAX_RAW_FRAME];
    let n = encode_raw(f, &mut raw).expect("a parsed frame re-encodes");
    assert_eq!(
        frame::decode(&raw[..n]).as_ref(),
        Ok(f),
        "encode_raw then decode changed the frame"
    );

    let mut scratch = [0u8; MAX_RAW_FRAME];
    let mut wire = [0u8; MAX_WIRE_FRAME];
    let m = encode(f, &mut scratch, &mut wire).expect("a parsed frame encodes for the wire");
    assert_eq!(wire[m - 1], 0, "missing delimiter");
    let mut splitter: Splitter<MAX_WIRE_FRAME> = Splitter::new();
    let mut seen = 0;
    for &b in &wire[..m] {
        if let Split::Frame(k) = splitter.push(b) {
            seen += 1;
            assert_eq!(k, m - 1);
            let again = decode_wire(splitter.frame()).expect("wire frame decodes");
            assert_eq!(&again, f, "the wire round trip changed the frame");
        }
    }
    assert_eq!(seen, 1, "one encoded frame must split as exactly one frame");
}
