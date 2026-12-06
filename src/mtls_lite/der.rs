//! The DER this module reads and writes: definite lengths up to 64 KiB,
//! one-byte tags. Enough for an X.509 certificate and a PKCS#10 request,
//! nothing more; anything else is an error, never a panic.

use heapless::Vec;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DerError {
    /// The input ends inside an element.
    Truncated,
    /// A length this reader does not take (indefinite, or over 64 KiB).
    BadLength,
    /// Not the element expected here.
    Unexpected,
    /// The output buffer is full.
    Full,
}

pub const SEQUENCE: u8 = 0x30;
pub const SET: u8 = 0x31;
pub const INTEGER: u8 = 0x02;
pub const BIT_STRING: u8 = 0x03;
pub const OCTET_STRING: u8 = 0x04;
pub const OID: u8 = 0x06;
pub const UTF8_STRING: u8 = 0x0c;
pub const PRINTABLE_STRING: u8 = 0x13;
pub const IA5_STRING: u8 = 0x16;
pub const BOOLEAN: u8 = 0x01;

/// One element: its tag, its content and all of its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub content: &'a [u8],
    pub raw: &'a [u8],
}

/// The first element of `input`, and what follows it.
pub fn read(input: &[u8]) -> Result<(Tlv<'_>, &[u8]), DerError> {
    let (&tag, rest) = input.split_first().ok_or(DerError::Truncated)?;
    let (&first, rest) = rest.split_first().ok_or(DerError::Truncated)?;
    let (len, rest) = match first {
        n if n < 0x80 => (n as usize, rest),
        0x81 => {
            let (&n, rest) = rest.split_first().ok_or(DerError::Truncated)?;
            if n < 0x80 {
                return Err(DerError::BadLength); // not the shortest form
            }
            (n as usize, rest)
        }
        0x82 => {
            let b = rest.get(..2).ok_or(DerError::Truncated)?;
            let n = u16::from_be_bytes([b[0], b[1]]) as usize;
            if n < 0x100 {
                return Err(DerError::BadLength);
            }
            (n, &rest[2..])
        }
        _ => return Err(DerError::BadLength),
    };
    let content = rest.get(..len).ok_or(DerError::Truncated)?;
    let header = input.len() - rest.len();
    Ok((
        Tlv {
            tag,
            content,
            raw: &input[..header + len],
        },
        &rest[len..],
    ))
}

/// The first element, which must carry `tag`.
pub fn expect(input: &[u8], tag: u8) -> Result<(Tlv<'_>, &[u8]), DerError> {
    let (t, rest) = read(input)?;
    if t.tag != tag {
        return Err(DerError::Unexpected);
    }
    Ok((t, rest))
}

/// Every element of a constructed value, in order.
pub struct Elements<'a>(pub &'a [u8]);

impl<'a> Iterator for Elements<'a> {
    type Item = Result<Tlv<'a>, DerError>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        match read(self.0) {
            Ok((t, rest)) => {
                self.0 = rest;
                Some(Ok(t))
            }
            Err(e) => {
                self.0 = &[];
                Some(Err(e))
            }
        }
    }
}

/// A BIT STRING's bits, which must be whole bytes (no unused bits).
pub fn bits<'a>(t: &Tlv<'a>) -> Result<&'a [u8], DerError> {
    if t.tag != BIT_STRING {
        return Err(DerError::Unexpected);
    }
    match t.content.split_first() {
        Some((0, b)) => Ok(b),
        _ => Err(DerError::Unexpected),
    }
}

/// Appends a tag, a length and `content` to `out`.
pub fn push<const N: usize>(out: &mut Vec<u8, N>, tag: u8, content: &[u8]) -> Result<(), DerError> {
    let n = content.len();
    out.push(tag).map_err(|_| DerError::Full)?;
    if n < 0x80 {
        out.push(n as u8).map_err(|_| DerError::Full)?;
    } else if n < 0x100 {
        out.extend_from_slice(&[0x81, n as u8])
            .map_err(|_| DerError::Full)?;
    } else if n <= 0xffff {
        out.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8])
            .map_err(|_| DerError::Full)?;
    } else {
        return Err(DerError::BadLength);
    }
    out.extend_from_slice(content).map_err(|_| DerError::Full)
}

/// `tag` around `content`, as a new buffer.
pub fn wrap<const N: usize>(tag: u8, content: &[u8]) -> Result<Vec<u8, N>, DerError> {
    let mut v = Vec::new();
    push(&mut v, tag, content)?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_short_and_long_round_trip() {
        for n in [0usize, 1, 127, 128, 255, 256, 1000] {
            let content = [0xab_u8; 1000];
            let v: Vec<u8, 1100> = wrap(SEQUENCE, &content[..n]).unwrap();
            let (t, rest) = read(&v).unwrap();
            assert_eq!(
                (t.tag, t.content.len(), rest.len(), t.raw.len()),
                (SEQUENCE, n, 0, v.len())
            );
        }
    }

    #[test]
    fn malformed_input_is_an_error() {
        assert_eq!(read(&[]), Err(DerError::Truncated));
        assert_eq!(read(&[0x30]), Err(DerError::Truncated));
        assert_eq!(read(&[0x30, 0x05, 1, 2]), Err(DerError::Truncated));
        assert_eq!(read(&[0x30, 0x80]), Err(DerError::BadLength), "indefinite");
        assert_eq!(
            read(&[0x30, 0x81, 0x05, 1, 2, 3, 4, 5]),
            Err(DerError::BadLength),
            "not shortest"
        );
        assert_eq!(read(&[0x30, 0x84, 0, 0, 0, 1, 0]), Err(DerError::BadLength));
        assert_eq!(expect(&[0x31, 0x00], SEQUENCE), Err(DerError::Unexpected));
        assert_eq!(
            bits(&read(&[0x03, 0x02, 0x01, 0xff]).unwrap().0),
            Err(DerError::Unexpected),
            "unused bits"
        );
        let mut small: Vec<u8, 4> = Vec::new();
        assert_eq!(push(&mut small, OCTET_STRING, &[0; 8]), Err(DerError::Full));
    }
}
