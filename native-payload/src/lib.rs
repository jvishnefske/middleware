//! The payload side of a native payload's link (design.md, "Native
//! payloads (Linux)").
//!
//! `mw-posix-node` runs a native payload as a child process and speaks the
//! serial protocol's frames (`middleware::serial::frame`) on the child's
//! stdin and stdout. This crate is that link from inside the child:
//!
//! * [`stdio`] gives the two halves: an [`Outbound`] that publishes and
//!   answers, and an [`Inbound`] that yields what the node sends.
//! * [`Outbound`] is cheap to clone and safe to use from several threads
//!   (one frame is written whole, under a lock). It also implements the
//!   middleware's [`Publisher`], so code written against the transport
//!   traits publishes through the node unchanged.
//! * [`Inbound::next_event`] blocks for the next [`Event`]: a request to
//!   answer with [`Outbound::respond`], a publication from one of the
//!   node's links, or the end of the link. The link ends when the node
//!   stops the payload (or dies): finish what must be finished and exit.
//! * [`serve`] is the loop most payloads want: every request goes to a
//!   middleware [`Handler`], every publication to a closure, until the
//!   link ends.
//!
//! A payload may publish on any key but `sys/...` and `drv/...` (the node
//! drops those) and is asked every request on a key that is not `sys/...`
//! and that no WASM payload serves. One frame carries at most
//! [`MAX_BODY`] bytes less the key; larger bodies do not fit the link.
//! Write log lines to stderr: the node puts them on `sys/log`.
//!
//! The node sets `MW_NODE_ID` (16 hex digits), `MW_PAYLOAD_DATA` (a
//! directory that persists, and the working directory) and
//! `MW_PAYLOAD_VERSION`; see [`node_id`] and [`data_dir`].
#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use middleware::Key;
use middleware::serial::frame::{
    FRAME_OVERHEAD, Frame, MAX_RAW_FRAME, MAX_WIRE_FRAME, Split, Splitter, decode_wire, encode,
};
use middleware::transport::{Handler, HandlerError, Publisher, Request};

/// The most a frame's key and body take together.
pub const MAX_BODY: usize = MAX_RAW_FRAME - FRAME_OVERHEAD;

/// Why a frame could not be sent.
#[derive(Debug)]
pub enum Error {
    /// The key is not a valid middleware key.
    Key,
    /// The key and body do not fit one frame ([`MAX_BODY`]).
    TooLarge,
    /// The link is closed or failed.
    Io(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Key => f.write_str("not a valid key"),
            Error::TooLarge => write!(f, "key and body exceed one frame ({MAX_BODY} bytes)"),
            Error::Io(e) => write!(f, "link: {e}"),
        }
    }
}

impl std::error::Error for Error {}

/// What the node sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A request on `key`: answer it with [`Outbound::respond`] and `id`.
    Request {
        /// Echo it in the response.
        id: u8,
        /// The key asked.
        key: String,
        /// The request's bytes.
        body: Vec<u8>,
    },
    /// A publication from one of the node's links.
    Publication {
        /// Its key.
        key: String,
        /// Its bytes.
        body: Vec<u8>,
    },
    /// The link ended: the node stopped the payload.
    Closed,
}

/// The sending half: publications and responses. Clone it freely.
#[derive(Debug)]
pub struct Outbound<W>(Arc<Mutex<W>>);

impl<W> Clone for Outbound<W> {
    fn clone(&self) -> Self {
        Outbound(Arc::clone(&self.0))
    }
}

impl<W: Write> Outbound<W> {
    /// A sender over `to`.
    pub fn new(to: W) -> Self {
        Outbound(Arc::new(Mutex::new(to)))
    }

    fn send(&self, frame: &Frame<'_>) -> Result<(), Error> {
        let mut scratch = [0u8; MAX_RAW_FRAME];
        let mut out = [0u8; MAX_WIRE_FRAME];
        let n = encode(frame, &mut scratch, &mut out).map_err(|_| Error::TooLarge)?;
        let mut to = self.0.lock().unwrap_or_else(|e| e.into_inner());
        to.write_all(&out[..n])
            .and_then(|()| to.flush())
            .map_err(Error::Io)
    }

    /// Publishes `body` on `key`.
    pub fn publish(&self, key: &str, body: &[u8]) -> Result<(), Error> {
        let key = Key::new(key).map_err(|_| Error::Key)?;
        self.send(&Frame::Publish { key, payload: body })
    }

    /// Answers the request `id`.
    pub fn respond(&self, id: u8, result: Result<&[u8], HandlerError>) -> Result<(), Error> {
        match self.send(&Frame::Response { id, result }) {
            // An answer that does not fit is still an answer.
            Err(Error::TooLarge) => self.send(&Frame::Response {
                id,
                result: Err(HandlerError::BufferTooSmall),
            }),
            other => other,
        }
    }
}

impl<W: Write> Publisher for Outbound<W> {
    type Error = Error;

    async fn publish(&mut self, key: Key<'_>, payload: &[u8]) -> Result<(), Error> {
        self.send(&Frame::Publish { key, payload })
    }
}

/// The receiving half: what the node sends, in order.
pub struct Inbound<R> {
    from: R,
    splitter: Box<Splitter<MAX_WIRE_FRAME>>,
    buf: Vec<u8>,
    at: usize,
}

impl<R> std::fmt::Debug for Inbound<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbound").finish_non_exhaustive()
    }
}

impl<R: Read> Inbound<R> {
    /// A receiver over `from`.
    pub fn new(from: R) -> Self {
        Inbound {
            from,
            splitter: Box::new(Splitter::new()),
            buf: Vec::new(),
            at: 0,
        }
    }

    /// Waits for the next event. After [`Event::Closed`] every call
    /// returns it again. Bytes that are not a frame are skipped.
    pub fn next_event(&mut self) -> Event {
        loop {
            while let Some(&byte) = self.buf.get(self.at) {
                self.at += 1;
                if !matches!(self.splitter.push(byte), Split::Frame(_)) {
                    continue;
                }
                match decode_wire(self.splitter.frame()) {
                    Ok(Frame::Request { id, key, payload }) => {
                        return Event::Request {
                            id,
                            key: key.as_str().to_owned(),
                            body: payload.to_vec(),
                        };
                    }
                    Ok(Frame::Publish { key, payload }) => {
                        return Event::Publication {
                            key: key.as_str().to_owned(),
                            body: payload.to_vec(),
                        };
                    }
                    // The payload asks nothing of the node, so no response
                    // is expected; noise fails its CRC.
                    Ok(Frame::Response { .. }) | Err(_) => {}
                }
            }
            self.buf.resize(4096, 0);
            self.at = 0;
            match self.from.read(&mut self.buf) {
                Ok(0) | Err(_) => {
                    self.buf.clear();
                    return Event::Closed;
                }
                Ok(n) => self.buf.truncate(n),
            }
        }
    }
}

/// The link on this process's stdin and stdout, as the node set it up.
/// Call it once, and write nothing else to stdout.
pub fn stdio() -> (Outbound<io::Stdout>, Inbound<io::Stdin>) {
    (Outbound::new(io::stdout()), Inbound::new(io::stdin()))
}

/// Serves until the link ends: each request to `handler` (its answer, or
/// its error, goes back to the node), each publication to `publication`.
/// Returns when the node closes the link or a response cannot be written.
pub fn serve<R: Read, W: Write>(
    inbound: &mut Inbound<R>,
    outbound: &Outbound<W>,
    mut handler: impl Handler,
    mut publication: impl FnMut(&str, &[u8]),
) {
    let mut response = vec![0u8; MAX_RAW_FRAME];
    loop {
        match inbound.next_event() {
            Event::Closed => return,
            Event::Publication { key, body } => publication(&key, &body),
            Event::Request { id, key, body } => {
                let result = match Key::new(&key) {
                    Ok(k) => handler
                        .handle(&Request::new(k, &body), &mut response)
                        .and_then(|n| response.get(..n).ok_or(HandlerError::Internal)),
                    Err(_) => Err(HandlerError::InvalidRequest),
                };
                if outbound.respond(id, result).is_err() {
                    return;
                }
            }
        }
    }
}

/// The node's id (`MW_NODE_ID`, 16 hex digits), when run by a node.
pub fn node_id() -> Option<String> {
    std::env::var("MW_NODE_ID").ok().filter(|v| !v.is_empty())
}

/// The payload's own directory (`MW_PAYLOAD_DATA`), which persists across
/// restarts and installs, when run by a node.
pub fn data_dir() -> Option<PathBuf> {
    std::env::var_os("MW_PAYLOAD_DATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use middleware::transport::handler_fn;

    /// A `Write` the test reads back.
    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// A `Write` that always fails.
    struct Broken;

    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn wire(frame: &Frame<'_>) -> Vec<u8> {
        let mut scratch = [0u8; MAX_RAW_FRAME];
        let mut out = [0u8; MAX_WIRE_FRAME];
        let n = encode(frame, &mut scratch, &mut out).unwrap();
        out[..n].to_vec()
    }

    /// The frames in `bytes`, as events seen from the other end.
    fn frames(bytes: &[u8]) -> Vec<String> {
        let mut s: Box<Splitter<MAX_WIRE_FRAME>> = Box::new(Splitter::new());
        let mut seen = Vec::new();
        for &b in bytes {
            if matches!(s.push(b), Split::Frame(_)) {
                seen.push(match decode_wire(s.frame()).unwrap() {
                    Frame::Publish { key, payload } => {
                        format!("pub {} {}", key.as_str(), String::from_utf8_lossy(payload))
                    }
                    Frame::Response { id, result } => match result {
                        Ok(b) => format!("ok {id} {}", String::from_utf8_lossy(b)),
                        Err(e) => format!("err {id} {e:?}"),
                    },
                    Frame::Request { .. } => "request".to_owned(),
                });
            }
        }
        seen
    }

    const K: Key<'static> = Key::from_static("app/x/get");

    #[test]
    fn np9_publications_and_responses_are_frames_the_node_reads() {
        let sink = Sink::default();
        let out = Outbound::new(sink.clone());
        out.publish("app/x/status", b"up").unwrap();
        out.clone().respond(7, Ok(b"pong")).unwrap();
        out.respond(8, Err(HandlerError::NotFound)).unwrap();
        // An answer too large for a frame is answered as such.
        out.respond(9, Ok(&[b'x'; MAX_RAW_FRAME])).unwrap();
        assert_eq!(
            frames(&sink.0.lock().unwrap()),
            [
                "pub app/x/status up",
                "ok 7 pong",
                "err 8 NotFound",
                "err 9 BufferTooSmall"
            ]
        );
        assert!(matches!(out.publish("not a key", b""), Err(Error::Key)));
        assert!(matches!(
            out.publish("app/x/big", &[0; MAX_RAW_FRAME]),
            Err(Error::TooLarge)
        ));
        let broken = Outbound::new(Broken);
        let e = broken.publish("app/x/status", b"up").unwrap_err();
        assert!(matches!(e, Error::Io(_)), "{e}");
        for e in [Error::Key, Error::TooLarge, e] {
            assert!(!e.to_string().is_empty());
        }
    }

    #[test]
    fn np9_the_publisher_trait_publishes_through_the_link() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};
        let sink = Sink::default();
        let mut out = Outbound::new(sink.clone());
        let mut fut = std::pin::pin!(Publisher::publish(&mut out, K, b"v"));
        let done = fut.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        assert!(matches!(done, Poll::Ready(Ok(()))));
        assert_eq!(frames(&sink.0.lock().unwrap()), ["pub app/x/get v"]);
    }

    #[test]
    fn np9_inbound_yields_requests_and_publications_and_skips_noise() {
        let mut bytes = b"boot noise\0".to_vec();
        bytes.extend(wire(&Frame::Request {
            id: 3,
            key: K,
            payload: b"q",
        }));
        // A response is not for the payload; skipped.
        bytes.extend(wire(&Frame::Response {
            id: 1,
            result: Ok(b""),
        }));
        bytes.extend(wire(&Frame::Publish {
            key: K,
            payload: b"p",
        }));
        let mut inbound = Inbound::new(&bytes[..]);
        assert!(format!("{inbound:?}").contains("Inbound"));
        assert_eq!(
            inbound.next_event(),
            Event::Request {
                id: 3,
                key: "app/x/get".into(),
                body: b"q".to_vec()
            }
        );
        assert_eq!(
            inbound.next_event(),
            Event::Publication {
                key: "app/x/get".into(),
                body: b"p".to_vec()
            }
        );
        assert_eq!(inbound.next_event(), Event::Closed);
        assert_eq!(inbound.next_event(), Event::Closed);
    }

    #[test]
    fn np9_serve_answers_with_the_handler_until_the_link_ends() {
        let mut bytes = Vec::new();
        for (id, key, body) in [(1, "app/x/get", &b"a"[..]), (2, "app/x/none", b"")] {
            bytes.extend(wire(&Frame::Request {
                id,
                key: Key::new(key).unwrap(),
                payload: body,
            }));
        }
        bytes.extend(wire(&Frame::Publish {
            key: K,
            payload: b"seen",
        }));
        let sink = Sink::default();
        let out = Outbound::new(sink.clone());
        let mut published = Vec::new();
        serve(
            &mut Inbound::new(&bytes[..]),
            &out,
            handler_fn(|req, response| {
                if req.key != K {
                    return Err(HandlerError::NotFound);
                }
                response[..req.body.len()].copy_from_slice(req.body);
                response[req.body.len()] = b'!';
                Ok(req.body.len() + 1)
            }),
            |key, body| published.push((key.to_owned(), body.to_vec())),
        );
        assert_eq!(
            frames(&sink.0.lock().unwrap()),
            ["ok 1 a!", "err 2 NotFound"]
        );
        assert_eq!(published, [("app/x/get".to_owned(), b"seen".to_vec())]);
        // A handler that claims more than the buffer holds is an error, and
        // a link that cannot be written ends the loop.
        let one = wire(&Frame::Request {
            id: 5,
            key: K,
            payload: b"",
        });
        let sink = Sink::default();
        serve(
            &mut Inbound::new(&one[..]),
            &Outbound::new(sink.clone()),
            handler_fn(|_, _| Ok(usize::MAX)),
            |_, _| {},
        );
        assert_eq!(frames(&sink.0.lock().unwrap()), ["err 5 Internal"]);
        let twice = [one.clone(), one].concat();
        let mut calls = 0;
        serve(
            &mut Inbound::new(&twice[..]),
            &Outbound::new(Broken),
            handler_fn(|_, _| {
                calls += 1;
                Ok(0)
            }),
            |_, _| {},
        );
        assert_eq!(calls, 1);
    }
}
