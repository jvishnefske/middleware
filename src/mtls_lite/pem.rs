//! PEM (RFC 7468): base64 between BEGIN and END lines, 64 characters a
//! line on output; whitespace and CR ignored on input.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `label` around the base64 of `data`, into `out`; the length, or None
/// when `out` is too small.
pub fn encode(label: &str, data: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut n = 0;
    let mut put = |b: &[u8]| -> Option<()> {
        out.get_mut(n..n + b.len())?.copy_from_slice(b);
        n += b.len();
        Some(())
    };
    put(b"-----BEGIN ")?;
    put(label.as_bytes())?;
    put(b"-----\n")?;
    let mut col = 0;
    for chunk in data.chunks(3) {
        let v = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        let c = |i: u32| ALPHABET[(v >> (18 - 6 * i) & 63) as usize];
        let quad = [
            c(0),
            c(1),
            if chunk.len() > 1 { c(2) } else { b'=' },
            if chunk.len() > 2 { c(3) } else { b'=' },
        ];
        put(&quad)?;
        col += 4;
        if col == 64 {
            put(b"\n")?;
            col = 0;
        }
    }
    if col != 0 {
        put(b"\n")?;
    }
    put(b"-----END ")?;
    put(label.as_bytes())?;
    put(b"-----\n")?;
    Some(n)
}

fn value(c: u8) -> Option<u32> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    } as u32)
}

/// Decodes base64 text (whitespace ignored, padding required) into `out`.
pub fn decode_base64(text: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut quad = [0u32; 4];
    let (mut q, mut n, mut pad) = (0, 0, 0);
    for &c in text {
        if c.is_ascii_whitespace() {
            continue;
        }
        if pad > 0 && c != b'=' {
            return None; // data after padding
        }
        quad[q] = if c == b'=' {
            pad += 1;
            if q < 2 {
                return None;
            }
            0
        } else {
            value(c)?
        };
        q += 1;
        if q == 4 {
            let v = quad[0] << 18 | quad[1] << 12 | quad[2] << 6 | quad[3];
            let bytes = [(v >> 16) as u8, (v >> 8) as u8, v as u8];
            let take = 3 - pad;
            out.get_mut(n..n + take)?.copy_from_slice(&bytes[..take]);
            n += take;
            q = 0;
        }
    }
    (q == 0).then_some(n)
}

/// The base64 of each block labelled `label` in `text`, in order (other
/// labels are skipped).
pub fn blocks<'a>(text: &'a [u8], label: &'a str) -> impl Iterator<Item = &'a [u8]> + 'a {
    let mut rest = text;
    core::iter::from_fn(move || {
        let begin = find(rest, b"-----BEGIN ")?;
        let after = &rest[begin + 11..];
        let close = find(after, b"-----")?;
        let this = &after[..close];
        let body = &after[close + 5..];
        let end = find(body, b"-----END ")?;
        let block = &body[..end];
        rest = &body[end + 9..];
        if this == label.as_bytes() {
            Some(Some(block))
        } else {
            Some(None)
        }
    })
    .flatten()
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_decodes_with_rfc4648_vectors() {
        for (plain, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            let mut out = [0u8; 16];
            let n = decode_base64(enc.as_bytes(), &mut out).unwrap();
            assert_eq!(&out[..n], plain.as_bytes());
        }
        let data: [u8; 100] = core::array::from_fn(|i| i as u8);
        let mut pem = [0u8; 300];
        let n = encode("TEST", &data, &mut pem).unwrap();
        let text = core::str::from_utf8(&pem[..n]).unwrap();
        assert!(
            text.starts_with("-----BEGIN TEST-----\n") && text.ends_with("-----END TEST-----\n")
        );
        assert!(text.lines().all(|l| l.len() <= 64));
        let b: heapless::Vec<&[u8], 2> = blocks(&pem[..n], "TEST").collect();
        let mut back = [0u8; 120];
        let m = decode_base64(b[0], &mut back).unwrap();
        assert_eq!(&back[..m], &data[..]);
        assert!(encode("TEST", &data, &mut [0u8; 50]).is_none());
    }

    #[test]
    fn bad_base64_is_refused() {
        let mut out = [0u8; 16];
        for bad in ["Zg=", "Z===", "Zg==Zg==", "Z!==", "Zm9"] {
            assert_eq!(decode_base64(bad.as_bytes(), &mut out), None, "{bad}");
        }
    }

    #[test]
    fn blocks_pick_their_label_in_order() {
        let t = b"x\n-----BEGIN CERTIFICATE-----\nQUFB\n-----END CERTIFICATE-----\n-----BEGIN KEY-----\nQkJC\n-----END KEY-----\n-----BEGIN CERTIFICATE-----\nQ0ND\n-----END CERTIFICATE-----\n";
        let got: heapless::Vec<&[u8], 4> = blocks(t, "CERTIFICATE").collect();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].trim_ascii(), b"QUFB");
        assert_eq!(got[1].trim_ascii(), b"Q0ND");
    }
}
