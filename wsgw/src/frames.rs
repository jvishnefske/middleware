//! Cutting a request out of the byte stream, and answering it (brief §2).
//!
//! After the handshake every WebSocket message is **binary** and carries
//! COBS-delimited `middleware::serial::frame` runs — byte for byte what a
//! UART carries. That is the one load-bearing choice of the design: the
//! page reuses `web/src/device/client.ts` and `web/src/device/upload.ts`
//! unchanged behind a `PortLike` adapter, so there is exactly one
//! implementation of the upload sequence in the product.
//!
//! A WebSocket message is not a frame boundary. TCP may deliver a chunk
//! that holds half a frame, three frames, or the tail of one and the head
//! of the next, so a [`Cutter`] is driven over whatever arrives and
//! yields a [`Cut`] per completed run.
//!
//! # What this parses, and what it deliberately does not
//!
//! Only enough to read a key and a correlation id. The signature bytes
//! inside a `sys/loader/commit` or `sys/payload/bind` body pass through
//! opaque: this endpoint holds no key of the signing kind and must never
//! become a second authority over what a node runs
//! ([`crate`] docs). [`crate::policy`] decides what the key may be;
//! this module decides only what the bytes *are*.
//!
//! # A bad run must not desynchronise the stream
//!
//! This is the property that matters, and the one with a test of its
//! own. `Splitter` discards an over-long run up to the next `0x00`
//! delimiter, so the next real frame still decodes; a run that fails its
//! CRC is dropped the same way. Each is counted
//! (`wsgw_frames_rejected_total`, brief §7) and the connection survives,
//! because the alternative — closing on the first corrupt byte — would
//! make a lossy link look like an authorisation failure.

use middleware::Key;
use middleware::serial::frame::{
    self, Frame, FrameError, MAX_RAW_FRAME, MAX_WIRE_FRAME, Split, Splitter,
};
use middleware::transport::HandlerError;

/// Why a completed run was dropped. The labels are
/// `wsgw_frames_rejected_total{reason=...}` (brief §7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// Longer than [`MAX_WIRE_FRAME`], so it was never a frame of this
    /// protocol. Dropped up to the next delimiter.
    TooLong,
    /// A run of the right length that is not a frame: bad COBS, a bad
    /// CRC, inconsistent lengths, an unknown kind byte, or key bytes that
    /// are not a valid [`Key`]. One reason rather than six, because a
    /// page cannot act on the difference and a log line that says which
    /// is a log line that describes the attacker's probe back to them.
    Undecodable,
    /// A [`Frame::Response`] arriving **from** the page. The page is the
    /// requester here; an answer from it is nobody's answer, and
    /// accepting one would be the one shape of frame that could let a
    /// page impersonate a node's reply on this socket.
    NotARequest,
}

impl Reject {
    /// Every variant, for iterating the metric's label values.
    pub const ALL: [Reject; 3] = [Reject::TooLong, Reject::Undecodable, Reject::NotARequest];

    /// The label a metric and a log line carry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Reject::TooLong => "too-long",
            Reject::Undecodable => "undecodable",
            Reject::NotARequest => "not-a-request",
        }
    }

    const fn index(self) -> usize {
        match self {
            Reject::TooLong => 0,
            Reject::Undecodable => 1,
            Reject::NotARequest => 2,
        }
    }
}

/// One completed run from the page.
///
/// The key is a `String` and the body a `Vec<u8>` rather than borrows of
/// the [`Cutter`]'s buffer: the next byte pushed overwrites that buffer,
/// and the session hands both to an `async` mesh query that outlives the
/// call. The caller turns the key back into a [`Key`] with `Key::new`
/// (which is also where a key too long for a frame would have been
/// refused already, by `decode`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cut {
    /// A request to forward to the node, correlated by `id`.
    Request {
        /// The correlation id the answer must carry back.
        id: u8,
        /// The key asked for; [`crate::policy`] decides whether it may be.
        key: String,
        /// The request body, opaque here.
        body: Vec<u8>,
    },
    /// A publication from the page.
    Publish {
        /// The topic.
        key: String,
        /// The published bytes, opaque here.
        payload: Vec<u8>,
    },
    /// A run that was dropped, and why. Already counted by the
    /// [`Cutter`]; handed up so the session can log it with the
    /// connection id.
    Rejected(Reject),
}

/// Cuts frames out of a byte stream, counting what it drops.
///
/// Holds one `Splitter<MAX_WIRE_FRAME>` — a little over 1 KiB — per
/// connection, which is the whole per-connection inbound buffer
/// ([`crate::limits::Limits::MAX_FRAME_BYTES`]).
pub struct Cutter {
    split: Splitter<MAX_WIRE_FRAME>,
    rejected: [u64; 3],
}

impl Default for Cutter {
    fn default() -> Self {
        Cutter::new()
    }
}

impl Cutter {
    /// An empty cutter, mid-stream at byte zero.
    #[must_use]
    pub const fn new() -> Cutter {
        Cutter {
            split: Splitter::new(),
            rejected: [0; 3],
        }
    }

    /// Feeds one byte. `Some` exactly when a run completed on it.
    pub fn push(&mut self, byte: u8) -> Option<Cut> {
        match self.split.push(byte) {
            Split::Pending => None,
            Split::Overflow => Some(self.count(Reject::TooLong)),
            Split::Frame(_) => {
                // Decoded into owned values first: the borrow of the
                // splitter's buffer ends here, and the next byte pushed
                // would overwrite it anyway.
                let outcome: Result<Cut, Reject> = match frame::decode_wire(self.split.frame()) {
                    Ok(Frame::Request { id, key, payload }) => Ok(Cut::Request {
                        id,
                        key: key.as_str().to_owned(),
                        body: payload.to_vec(),
                    }),
                    Ok(Frame::Publish { key, payload }) => Ok(Cut::Publish {
                        key: key.as_str().to_owned(),
                        payload: payload.to_vec(),
                    }),
                    Ok(Frame::Response { .. }) => Err(Reject::NotARequest),
                    // A run that fits the wire buffer can still decode
                    // to more than `MAX_RAW_FRAME` of COBS payload; that
                    // is the same complaint as an over-long run.
                    Err(FrameError::TooLarge) => Err(Reject::TooLong),
                    Err(_) => Err(Reject::Undecodable),
                };
                Some(match outcome {
                    Ok(cut) => cut,
                    Err(reject) => self.count(reject),
                })
            }
        }
    }

    /// Feeds one WebSocket message's bytes, calling `on_cut` for each run
    /// that completes inside it.
    ///
    /// A chunk may complete none, one or several, and a run may span any
    /// number of chunks: the cutter keeps the partial run and nothing is
    /// lost at a message boundary.
    pub fn feed(&mut self, chunk: &[u8], mut on_cut: impl FnMut(Cut)) {
        for &byte in chunk {
            if let Some(cut) = self.push(byte) {
                on_cut(cut);
            }
        }
    }

    /// Runs dropped on this connection, all reasons.
    #[must_use]
    pub fn rejected(&self) -> u64 {
        self.rejected.iter().sum()
    }

    /// Runs dropped for `reason`.
    #[must_use]
    pub fn rejected_for(&self, reason: Reject) -> u64 {
        self.rejected.get(reason.index()).copied().unwrap_or(0)
    }

    fn count(&mut self, reason: Reject) -> Cut {
        if let Some(n) = self.rejected.get_mut(reason.index()) {
            // Saturating: a counter that wraps is worse than one that
            // stops, and this one is read by a scrape.
            *n = n.saturating_add(1);
        }
        Cut::Rejected(reason)
    }
}

/// The wire bytes of `frame`: raw, CRC'd, COBS-stuffed and delimited.
///
/// # Errors
///
/// [`FrameError::TooLarge`] when the frame does not fit one run.
fn wire(frame: &Frame<'_>) -> Result<Vec<u8>, FrameError> {
    let mut scratch = [0u8; MAX_RAW_FRAME];
    let mut out = [0u8; MAX_WIRE_FRAME];
    let n = frame::encode(frame, &mut scratch, &mut out)?;
    Ok(out.get(..n).ok_or(FrameError::TooLarge)?.to_vec())
}

/// The answer to the request with correlation id `id`: the node's reply
/// bytes, or the error it answered with.
///
/// The id is echoed and never reassigned. The page allocated it and the
/// page correlates on it; a gateway that renumbered would break
/// `DeviceClient`'s outstanding-request table for no gain.
///
/// # Errors
///
/// [`FrameError::TooLarge`] when the reply does not fit one frame. The
/// session answers such a request with `HandlerError::BufferTooSmall`
/// rather than dropping it, so the page's request does not simply hang.
pub fn response(id: u8, result: Result<&[u8], HandlerError>) -> Result<Vec<u8>, FrameError> {
    wire(&Frame::Response { id, result })
}

/// A node publication, injected towards the page on `key`.
///
/// # Errors
///
/// [`FrameError::TooLarge`] when the publication does not fit one frame,
/// and [`FrameError::InvalidKey`] when the key is longer than the one
/// byte of key length a frame carries. Either is dropped and counted as
/// telemetry (brief §3): a publication is not correlated with anything,
/// so there is nobody to report it to.
pub fn publication(key: Key<'_>, payload: &[u8]) -> Result<Vec<u8>, FrameError> {
    wire(&Frame::Publish { key, payload })
}

#[cfg(test)]
mod tests {
    use super::*;
    use middleware::loader::{CHUNK_MAX, keys as loader_keys};

    const NODE_KEY: Key<'static> = Key::from_static("sys/info");

    fn request_wire(id: u8, key: Key<'static>, body: &[u8]) -> Vec<u8> {
        wire(&Frame::Request {
            id,
            key,
            payload: body,
        })
        .expect("encodes")
    }

    fn cuts(c: &mut Cutter, chunk: &[u8]) -> Vec<Cut> {
        let mut out = Vec::new();
        c.feed(chunk, |cut| out.push(cut));
        out
    }

    /// What the page's end of the socket makes of a frame the gateway
    /// wrote, as owned values (a decoded `Frame` borrows the buffer it
    /// was decoded in place from).
    #[derive(Debug, PartialEq, Eq)]
    enum Decoded {
        Response {
            id: u8,
            result: Result<Vec<u8>, HandlerError>,
        },
        Publish {
            key: String,
            payload: Vec<u8>,
        },
        Other,
    }

    /// Decodes wire bytes the way the page's end does: the trailing
    /// delimiter is the frame separator, not part of the frame.
    fn decode_back(bytes: &[u8]) -> Result<Decoded, FrameError> {
        let n = bytes.len().saturating_sub(1);
        let mut buf = bytes.get(..n).unwrap_or_default().to_vec();
        Ok(match frame::decode_wire(&mut buf)? {
            Frame::Response { id, result } => Decoded::Response {
                id,
                result: result.map(<[u8]>::to_vec),
            },
            Frame::Publish { key, payload } => Decoded::Publish {
                key: key.as_str().to_owned(),
                payload: payload.to_vec(),
            },
            Frame::Request { .. } => Decoded::Other,
        })
    }

    #[test]
    fn a_request_is_cut_out_of_a_stream_split_at_every_boundary() {
        let w = request_wire(7, NODE_KEY, b"\x00\x01body\x00");
        let want = Cut::Request {
            id: 7,
            key: "sys/info".to_owned(),
            body: b"\x00\x01body\x00".to_vec(),
        };
        for at in 0..=w.len() {
            let mut c = Cutter::new();
            let mut got = cuts(&mut c, w.get(..at).expect("in range"));
            got.extend(cuts(&mut c, w.get(at..).expect("in range")));
            assert_eq!(got, vec![want.clone()], "split at {at} of {}", w.len());
            assert_eq!(c.rejected(), 0, "split at {at}");
        }
        // Two frames in one chunk come out as two cuts, in order.
        let mut both = w.clone();
        both.extend(request_wire(8, loader_keys::MANIFEST, b""));
        let mut c = Cutter::new();
        assert_eq!(
            cuts(&mut c, &both),
            vec![
                want,
                Cut::Request {
                    id: 8,
                    key: "sys/manifest".to_owned(),
                    body: Vec::new(),
                }
            ]
        );
    }

    #[test]
    fn a_publication_from_the_page_is_cut_as_one() {
        let w = publication(Key::from_static("app/goal"), b"\x01\x02").expect("encodes");
        // The same bytes a node's publication is injected to the page as.
        assert_eq!(
            decode_back(&w),
            Ok(Decoded::Publish {
                key: "app/goal".to_owned(),
                payload: vec![1, 2],
            })
        );
        let mut c = Cutter::new();
        assert_eq!(
            cuts(&mut c, &w),
            vec![Cut::Publish {
                key: "app/goal".to_owned(),
                payload: vec![1, 2],
            }]
        );
        assert_eq!(c.rejected(), 0);
    }

    #[test]
    fn a_response_is_built_under_the_same_id_and_decodes_back() {
        let w = response(42, Ok(b"\x00pong\x00")).expect("encodes");
        assert_eq!(
            decode_back(&w),
            Ok(Decoded::Response {
                id: 42,
                result: Ok(b"\x00pong\x00".to_vec()),
            })
        );
        // The handler's error survives as the same variant, so the page
        // sees the node's refusal and not a generic failure.
        for e in [
            HandlerError::Denied,
            HandlerError::NotFound,
            HandlerError::Unavailable,
            HandlerError::DeadlineExceeded,
        ] {
            let w = response(3, Err(e)).expect("encodes");
            assert_eq!(
                decode_back(&w),
                Ok(Decoded::Response {
                    id: 3,
                    result: Err(e)
                })
            );
        }
        // An id of 0 is an id: `Frame::Publish` is what carries none.
        let w = response(0, Ok(b"")).expect("encodes");
        assert_eq!(
            decode_back(&w),
            Ok(Decoded::Response {
                id: 0,
                result: Ok(Vec::new()),
            })
        );
        // The delimiter is there, exactly once, at the end.
        assert_eq!(w.last(), Some(&0));
        assert_eq!(w.iter().filter(|b| **b == 0).count(), 1);
    }

    #[test]
    fn a_reply_too_long_for_one_frame_is_refused_rather_than_truncated() {
        let big = vec![1u8; MAX_RAW_FRAME];
        assert_eq!(response(1, Ok(&big)), Err(FrameError::TooLarge));
        assert_eq!(
            publication(Key::from_static("app/x"), &big),
            Err(FrameError::TooLarge)
        );
        // And the largest reply that does fit, still fits.
        let ok = vec![1u8; MAX_RAW_FRAME - 5];
        assert!(response(1, Ok(&ok)).is_ok(), "header and CRC are 5 bytes");
    }

    #[test]
    fn an_over_long_run_is_counted_and_skipped_and_the_next_frame_still_decodes() {
        let mut stream = vec![0x41u8; MAX_WIRE_FRAME + 1];
        stream.push(0);
        let good = request_wire(9, NODE_KEY, b"after");
        stream.extend_from_slice(&good);
        let mut c = Cutter::new();
        assert_eq!(
            cuts(&mut c, &stream),
            vec![
                Cut::Rejected(Reject::TooLong),
                Cut::Request {
                    id: 9,
                    key: "sys/info".to_owned(),
                    body: b"after".to_vec(),
                }
            ],
            "a bad run must not desynchronise the stream"
        );
        assert_eq!(c.rejected(), 1);
        assert_eq!(c.rejected_for(Reject::TooLong), 1);
        assert_eq!(c.rejected_for(Reject::Undecodable), 0);
        assert_eq!(c.rejected_for(Reject::NotARequest), 0);
    }

    #[test]
    fn an_undecodable_run_is_counted_and_skipped_the_same_way() {
        // A valid COBS run that is not a frame, then a real one.
        let mut stream = vec![0x02, 0x41, 0x00];
        let good = request_wire(5, NODE_KEY, b"ok");
        stream.extend_from_slice(&good);
        // And a run whose CRC is wrong: one byte of a real frame flipped
        // (not to zero, which would be a delimiter).
        let mut corrupt = good.clone();
        let mid = corrupt.len() / 2;
        if let Some(b) = corrupt.get_mut(mid) {
            *b ^= 0x40;
        }
        stream.extend_from_slice(&corrupt);
        stream.extend_from_slice(&request_wire(6, NODE_KEY, b"still"));

        let mut c = Cutter::new();
        let got = cuts(&mut c, &stream);
        assert_eq!(
            got,
            vec![
                Cut::Rejected(Reject::Undecodable),
                Cut::Request {
                    id: 5,
                    key: "sys/info".to_owned(),
                    body: b"ok".to_vec(),
                },
                Cut::Rejected(Reject::Undecodable),
                Cut::Request {
                    id: 6,
                    key: "sys/info".to_owned(),
                    body: b"still".to_vec(),
                },
            ]
        );
        assert_eq!(c.rejected_for(Reject::Undecodable), 2);
        assert_eq!(c.rejected(), 2);
        // Empty runs (two delimiters in a row, a keepalive of zeroes) are
        // not frames and are not failures either.
        let mut c = Cutter::new();
        assert_eq!(cuts(&mut c, &[0, 0, 0]), Vec::new());
        assert_eq!(c.rejected(), 0);
    }

    #[test]
    fn a_response_from_the_page_is_not_a_request() {
        let w = response(3, Ok(b"i am a node, honestly")).expect("encodes");
        let mut c = Cutter::new();
        assert_eq!(
            cuts(&mut c, &w),
            vec![Cut::Rejected(Reject::NotARequest)],
            "the page is the requester; an answer from it is nobody's answer"
        );
        assert_eq!(c.rejected_for(Reject::NotARequest), 1);
        assert_eq!(c.rejected_for(Reject::Undecodable), 0);
        assert_eq!(
            Reject::ALL.map(Reject::as_str),
            ["too-long", "undecodable", "not-a-request"]
        );
    }

    #[test]
    fn a_maximal_loader_chunk_is_always_one_frame() {
        // Pinned: the brief's arithmetic in §3 is that a chunk is
        // "≈520 bytes raw and well inside both bounds", which holds only
        // for this value.
        assert_eq!(CHUNK_MAX, 512);
        assert_eq!(loader_keys::CHUNK.as_str(), "sys/loader/chunk");
        let body = vec![0xa5u8; CHUNK_MAX];
        let w = request_wire(1, loader_keys::CHUNK, &body);
        assert!(
            w.len() <= MAX_WIRE_FRAME,
            "a maximal chunk is one frame: {} of {MAX_WIRE_FRAME}",
            w.len()
        );
        // Raw is the 512-byte body, a 16-byte key and 5 bytes of header
        // and CRC; COBS adds one byte per 254 and one delimiter.
        assert_eq!(w.len(), 512 + 16 + 5 + 3 + 1);
        let mut c = Cutter::new();
        assert_eq!(
            cuts(&mut c, &w),
            vec![Cut::Request {
                id: 1,
                key: "sys/loader/chunk".to_owned(),
                body,
            }]
        );
        assert_eq!(c.rejected(), 0);
    }

    #[test]
    fn a_frame_split_across_chunks_survives_an_empty_chunk() {
        let w = request_wire(2, NODE_KEY, b"split");
        let mut c = Cutter::new();
        let half = w.len() / 2;
        assert_eq!(cuts(&mut c, w.get(..half).expect("in range")), Vec::new());
        assert_eq!(cuts(&mut c, &[]), Vec::new());
        assert_eq!(
            cuts(&mut c, w.get(half..).expect("in range")),
            vec![Cut::Request {
                id: 2,
                key: "sys/info".to_owned(),
                body: b"split".to_vec(),
            }]
        );
    }
}
