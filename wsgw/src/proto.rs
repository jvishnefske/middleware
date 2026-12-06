//! The v1 session envelope: the only text this socket ever carries
//! (brief §2).
//!
//! The page opens the session with one envelope, the gateway answers with
//! one, and from then on every message is a binary
//! `middleware::serial::frame` run ([`crate::frames`]):
//!
//! ```text
//! client -> {"v":1,"hello":{"node":"<16 hex>"}}
//! server -> {"v":1,"ready":{"node":"<16 hex>","abi":10,"keys":["sys/info", ...]}}
//!           ... binary serial frames both ways from here ...
//! server -> {"v":1,"error":{"code":"...","message":"..."}}   then close
//! ```
//!
//! # Why an envelope at all
//!
//! The frame protocol has no session layer: it cannot say *which node*
//! this socket is about, and the page needs to be told which keys it may
//! ask for before it builds a pane out of them. Those two facts are the
//! whole content of the handshake. Everything else — the upload sequence,
//! the correlation ids, the chunking — is the product's own frame
//! protocol and is deliberately not restated here.
//!
//! # Why it is versioned, and refused rather than guessed
//!
//! A page is deployed separately from the gateway, so the two *will*
//! disagree about the protocol one day. A client offering a `v` this
//! gateway does not implement is closed with `1002` and
//! [`codes::UNSUPPORTED_VERSION`] **before any frame is read**: a
//! best-effort guess at an envelope from the future is how a
//! security boundary ends up doing something nobody specified. Only
//! `v: 1` exists ([`VERSION`]).
//!
//! # Bounds
//!
//! An envelope longer than [`MAX_ENVELOPE_BYTES`] is refused unparsed.
//! The handshake's content is a node id and nothing else, so 4 KiB is
//! already three orders of magnitude of slack; what the bound buys is
//! that a socket cannot make the gateway run a JSON parser over 64 KiB
//! of anything before it has said who it is.

use serde::Serialize;

/// The only envelope version that exists.
pub const VERSION: u32 = 1;

/// The longest envelope parsed, in bytes (module docs).
pub const MAX_ENVELOPE_BYTES: usize = 4096;

/// What a [`Rejection`] carries as its `code`: the label the page is sent,
/// the log line records and the close frame names.
///
/// Kebab-case, like every other decision label in this crate
/// ([`crate::auth::Decision::as_str`], [`crate::policy::Refusal::as_str`]),
/// so one vocabulary covers the metrics, the logs and the wire.
pub mod codes {
    /// Longer than [`super::MAX_ENVELOPE_BYTES`]; nothing was parsed.
    pub const TOO_LONG: &str = "envelope-too-long";
    /// Not JSON, or JSON that is not an object.
    pub const MALFORMED: &str = "malformed";
    /// No `v` member, or one that is not a non-negative integer. Told
    /// apart from [`UNSUPPORTED_VERSION`] because "I do not speak v2" and
    /// "this is not an envelope" are different things to put in a log.
    pub const NO_VERSION: &str = "no-version";
    /// A `v` this gateway does not implement (brief §2: close `1002`).
    pub const UNSUPPORTED_VERSION: &str = "unsupported-version";
    /// A v1 envelope carrying no message this gateway knows.
    pub const UNKNOWN_MESSAGE: &str = "unknown-message";
    /// A `hello` whose node id is not 16 lowercase hex digits.
    pub const BAD_NODE: &str = "bad-node";
}

/// Everything a page may send as an envelope. One message, because the
/// handshake has one question in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMsg {
    /// "This session is about this node."
    Hello {
        /// The node id, 16 lowercase hex digits ([`parse_client`] has
        /// already checked it).
        node: String,
    },
}

/// Everything the gateway may send as an envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMsg {
    /// The handshake answer: which node this is, which ABI it reports,
    /// and the exact keys this page may ask for
    /// ([`crate::policy::KeyAllow::keys`]).
    Ready {
        /// The node id, as the page named it.
        node: String,
        /// The node's wasm ABI version, so the page can tell a node too
        /// old for its deploy pane before it uploads 200 KiB to it.
        abi: u32,
        /// The allowlist, verbatim. The page is told what it may ask
        /// for; it is not left to discover it one refusal at a time.
        keys: Vec<String>,
        /// The telemetry prefixes this page may subscribe to
        /// ([`crate::policy::KeyAllow::telemetry`]), for the same reason:
        /// a Scope pane that knows it will be told nothing can say so,
        /// rather than drawing an empty plot and waiting.
        telemetry: Vec<String>,
    },
    /// The last thing a refused or closing session is sent.
    Error {
        /// One of [`codes`], or a session-level label from the brief
        /// (`rate-limited`, `idle`, an [`crate::auth::Decision`]).
        code: String,
        /// One sentence for a human. Never a token, and never a
        /// quotation of anything the client sent (brief §4).
        message: String,
    },
}

/// Why an envelope was refused: a stable `code` for the page, the metrics
/// and the close frame, and a sentence for a human.
///
/// The message never quotes the envelope. A refusal that echoes its input
/// is a refusal that will one day echo a token into a log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// One of [`codes`].
    pub code: &'static str,
    /// One sentence, safe to log and to show.
    pub message: String,
}

impl Rejection {
    fn new(code: &'static str, message: &str) -> Rejection {
        Rejection {
            code,
            message: message.to_owned(),
        }
    }

    /// The RFC 6455 close code this refusal closes with.
    ///
    /// `1009` (message too big) for [`codes::TOO_LONG`], because that is
    /// what it is and a page can act on it; `1002` (protocol error) for
    /// everything else, which is the code brief §2 names for an
    /// unsupported version. Not `1008` (policy violation): nothing here
    /// is a policy decision — those are [`crate::auth::Decision`]s and
    /// [`crate::policy::Refusal`]s, refused before the upgrade or per
    /// frame.
    #[must_use]
    pub fn close_code(&self) -> u16 {
        if self.code == codes::TOO_LONG {
            1009
        } else {
            1002
        }
    }

    /// This refusal as the `error` envelope sent before the close.
    #[must_use]
    pub fn to_server(&self) -> ServerMsg {
        ServerMsg::Error {
            code: self.code.to_owned(),
            message: self.message.clone(),
        }
    }
}

impl core::fmt::Display for Rejection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// Parses one text message from a page.
///
/// # Errors
///
/// A [`Rejection`] whose `code` is one of [`codes`], in the order they are
/// checked: too long, not JSON, no version, a version this gateway does
/// not implement, no message it knows, a node id it will not accept.
pub fn parse_client(text: &str) -> Result<ClientMsg, Rejection> {
    if text.len() > MAX_ENVELOPE_BYTES {
        return Err(Rejection::new(
            codes::TOO_LONG,
            &format!("an envelope may be at most {MAX_ENVELOPE_BYTES} bytes"),
        ));
    }
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|_| Rejection::new(codes::MALFORMED, "the envelope is not JSON"))?;
    let object = value
        .as_object()
        .ok_or_else(|| Rejection::new(codes::MALFORMED, "the envelope is not a JSON object"))?;
    // `as_u64` and not `as_i64`: a negative version is no more a version
    // than a string is, and both land on the same refusal.
    let version = object
        .get("v")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| {
            Rejection::new(
                codes::NO_VERSION,
                "the envelope has no v: every message is versioned",
            )
        })?;
    if version != u64::from(VERSION) {
        return Err(Rejection::new(
            codes::UNSUPPORTED_VERSION,
            &format!("this gateway speaks envelope v{VERSION} only"),
        ));
    }
    // Unknown members are ignored, so a v1 page may add a hint a later
    // gateway reads. The envelope carries no authority -- the bearer
    // check (brief §4) and the key allowlist do -- so there is nothing
    // here for a smuggled member to subvert.
    let hello = object.get("hello").ok_or_else(|| {
        Rejection::new(
            codes::UNKNOWN_MESSAGE,
            "a v1 session opens with hello and nothing else",
        )
    })?;
    let node = hello
        .as_object()
        .and_then(|h| h.get("node"))
        .and_then(serde_json::Value::as_str)
        .filter(|n| is_node(n))
        .ok_or_else(|| {
            Rejection::new(
                codes::BAD_NODE,
                "hello needs a node: 16 lowercase hex digits",
            )
        })?;
    Ok(ClientMsg::Hello {
        node: node.to_owned(),
    })
}

/// Whether `s` is a node id this gateway will route to.
///
/// `mwctl::zlink::parse_node` is the authority on what a node id *is* —
/// it is the same function that turns the string into the `SenderId` the
/// mesh query is addressed to, so anything it refuses could not be
/// reached anyway. The lowercase rule is this module's own, and is about
/// spelling rather than identity: `parse_node` accepts `A1` and `a1`
/// alike (`u8::from_str_radix`), and two spellings of one node would be
/// two connection-log subjects, two metric label values and two cache
/// keys for the same device.
fn is_node(s: &str) -> bool {
    s.bytes()
        .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
        && mwctl::zlink::parse_node(s).is_some()
}

/// A `ready` envelope on the wire, in the brief's member order. A derived
/// `Serialize` on a struct writes its fields in declaration order, where
/// `serde_json::json!` would sort them: the brief shows `v` first and the
/// page's own tests read better against the shape that was specified.
#[derive(Serialize)]
struct ReadyEnvelope<'a> {
    v: u32,
    ready: ReadyBody<'a>,
}

#[derive(Serialize)]
struct ReadyBody<'a> {
    node: &'a str,
    abi: u32,
    keys: &'a [String],
    telemetry: &'a [String],
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    v: u32,
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
}

/// The envelope that cannot be built, used only if `serde_json` ever
/// fails to serialise the structs above — which it cannot: they hold no
/// map keys, no non-finite floats and no borrowed invalid UTF-8.
/// [`encode_server`] returns a `String` rather than a `Result` because
/// the caller has nothing useful to do with that impossibility, and a
/// panic in an authorisation boundary is worse than a valid envelope.
const ENCODE_FAILED: &str =
    r#"{"v":1,"error":{"code":"internal","message":"the envelope could not be encoded"}}"#;

/// `m` as the text message the gateway sends.
#[must_use]
pub fn encode_server(m: &ServerMsg) -> String {
    match m {
        ServerMsg::Ready {
            node,
            abi,
            keys,
            telemetry,
        } => serde_json::to_string(&ReadyEnvelope {
            v: VERSION,
            ready: ReadyBody {
                node,
                abi: *abi,
                keys,
                telemetry,
            },
        }),
        ServerMsg::Error { code, message } => serde_json::to_string(&ErrorEnvelope {
            v: VERSION,
            error: ErrorBody { code, message },
        }),
    }
    .unwrap_or_else(|_| ENCODE_FAILED.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NODE: &str = "310441d265f82484";

    fn code(text: &str) -> &'static str {
        parse_client(text).expect_err("refused").code
    }

    #[test]
    fn the_handshake_is_the_two_lines_the_brief_shows() {
        assert_eq!(VERSION, 1);
        assert_eq!(
            parse_client(&format!(r#"{{"v":1,"hello":{{"node":"{NODE}"}}}}"#)),
            Ok(ClientMsg::Hello {
                node: NODE.to_owned()
            })
        );
        assert_eq!(
            encode_server(&ServerMsg::Ready {
                node: NODE.to_owned(),
                abi: 10,
                keys: vec!["sys/info".to_owned(), "sys/loader/begin".to_owned()],
                telemetry: vec!["app/robot".to_owned()],
            }),
            format!(
                r#"{{"v":1,"ready":{{"node":"{NODE}","abi":10,"keys":["sys/info","sys/loader/begin"],"telemetry":["app/robot"]}}}}"#
            )
        );
        assert_eq!(
            encode_server(&ServerMsg::Error {
                code: "idle".to_owned(),
                message: "no message for 60 s".to_owned(),
            }),
            r#"{"v":1,"error":{"code":"idle","message":"no message for 60 s"}}"#
        );
        // An empty allowlist is still a list, not a missing member: a
        // page must be able to tell "you may ask for nothing" apart from
        // "this gateway did not say". The same for telemetry, which is
        // empty by default (`policy`'s module docs say why).
        assert_eq!(
            encode_server(&ServerMsg::Ready {
                node: NODE.to_owned(),
                abi: 10,
                keys: Vec::new(),
                telemetry: Vec::new(),
            }),
            format!(r#"{{"v":1,"ready":{{"node":"{NODE}","abi":10,"keys":[],"telemetry":[]}}}}"#)
        );
    }

    #[test]
    fn a_rejection_round_trips_into_the_error_envelope_it_closes_with() {
        let r = parse_client("{").expect_err("refused");
        assert_eq!(r.code, codes::MALFORMED);
        assert_eq!(r.to_string(), "malformed: the envelope is not JSON");
        assert_eq!(
            encode_server(&r.to_server()),
            r#"{"v":1,"error":{"code":"malformed","message":"the envelope is not JSON"}}"#
        );
        assert_eq!(r.close_code(), 1002);
    }

    #[test]
    fn every_refusal_has_its_own_code() {
        // Not JSON, and JSON that is not an object.
        assert_eq!(code("{"), codes::MALFORMED);
        assert_eq!(code(""), codes::MALFORMED);
        assert_eq!(code("[1,2]"), codes::MALFORMED);
        assert_eq!(code("\"hello\""), codes::MALFORMED);
        // Missing or unusable `v`.
        assert_eq!(
            code(r#"{"hello":{"node":"310441d265f82484"}}"#),
            codes::NO_VERSION
        );
        assert_eq!(code(r#"{"v":"1","hello":{}}"#), codes::NO_VERSION);
        assert_eq!(code(r#"{"v":-1,"hello":{}}"#), codes::NO_VERSION);
        assert_eq!(code(r#"{"v":1.5,"hello":{}}"#), codes::NO_VERSION);
        assert_eq!(code(r#"{"v":null,"hello":{}}"#), codes::NO_VERSION);
        // A version this gateway does not implement -- told apart from
        // malformed, because the page can act on it (brief §2).
        assert_eq!(
            code(r#"{"v":2,"hello":{"node":"310441d265f82484"}}"#),
            codes::UNSUPPORTED_VERSION
        );
        assert_eq!(code(r#"{"v":0,"hello":{}}"#), codes::UNSUPPORTED_VERSION);
        assert_eq!(code(r#"{"v":99}"#), codes::UNSUPPORTED_VERSION);
        // A v1 envelope with no message this gateway knows.
        assert_eq!(code(r#"{"v":1}"#), codes::UNKNOWN_MESSAGE);
        assert_eq!(code(r#"{"v":1,"goodbye":{}}"#), codes::UNKNOWN_MESSAGE);
        // A hello whose node is not one.
        assert_eq!(code(r#"{"v":1,"hello":{}}"#), codes::BAD_NODE);
        assert_eq!(code(r#"{"v":1,"hello":null}"#), codes::BAD_NODE);
        assert_eq!(code(r#"{"v":1,"hello":{"node":42}}"#), codes::BAD_NODE);
    }

    #[test]
    fn the_version_is_checked_before_the_message_and_the_message_before_the_node() {
        // The order matters: a v2 page sending a v2 message must be told
        // its version is unsupported, not that its message is unknown.
        assert_eq!(
            code(r#"{"v":2,"handshake":{}}"#),
            codes::UNSUPPORTED_VERSION
        );
        assert_eq!(
            code(r#"{"v":2,"hello":{"node":"nonsense"}}"#),
            codes::UNSUPPORTED_VERSION
        );
        assert_eq!(
            code(r#"{"v":1,"goodbye":{"node":"nonsense"}}"#),
            codes::UNKNOWN_MESSAGE
        );
    }

    #[test]
    fn a_node_id_is_sixteen_lowercase_hex_digits_and_nothing_else() {
        assert!(parse_client(&format!(r#"{{"v":1,"hello":{{"node":"{NODE}"}}}}"#)).is_ok());
        assert_eq!(
            parse_client(r#"{"v":1,"hello":{"node":"0000000000000000"}}"#),
            Ok(ClientMsg::Hello {
                node: "0000000000000000".to_owned()
            })
        );
        for bad in [
            "310441D265F82484",  // uppercase hex: one node, one spelling
            "310441d265f8248",   // 15 digits
            "310441d265f824845", // 17
            "",                  // none
            "310441d265f8248g",  // not hex
            "310441d265f824 4",  // a space
            "-10441d265f82484",  // a sign
            "0x0441d265f82484",  // a prefix
        ] {
            let text = format!(r#"{{"v":1,"hello":{{"node":"{bad}"}}}}"#);
            assert_eq!(code(&text), codes::BAD_NODE, "{bad:?}");
        }
        // The rule this delegates to, pinned: `parse_node` is what turns
        // the string into the address the mesh query carries, so a change
        // in what it accepts has to show up here.
        assert!(mwctl::zlink::parse_node(NODE).is_some());
        assert!(mwctl::zlink::parse_node("310441d265f8248").is_none());
        assert!(
            mwctl::zlink::parse_node("310441D265F82484").is_some(),
            "parse_node accepts uppercase; the lowercase rule is this module's"
        );
    }

    #[test]
    fn an_envelope_at_the_limit_is_parsed_and_one_byte_more_is_not() {
        // Padded with a member a v1 gateway ignores, which is also how
        // this pins that unknown members are ignored rather than refused.
        let head = format!(r#"{{"v":1,"hello":{{"node":"{NODE}"}},"pad":""#);
        let tail = r#""}"#;
        let pad = MAX_ENVELOPE_BYTES - head.len() - tail.len();
        let at = format!("{head}{}{tail}", "x".repeat(pad));
        assert_eq!(at.len(), MAX_ENVELOPE_BYTES);
        assert_eq!(
            parse_client(&at),
            Ok(ClientMsg::Hello {
                node: NODE.to_owned()
            })
        );
        let over = format!("{head}{}{tail}", "x".repeat(pad + 1));
        assert_eq!(over.len(), MAX_ENVELOPE_BYTES + 1);
        let r = parse_client(&over).expect_err("refused");
        assert_eq!(r.code, codes::TOO_LONG);
        assert_eq!(r.close_code(), 1009, "message too big, not protocol error");
        assert!(r.message.contains("4096"), "{}", r.message);
        // Nothing of the envelope is quoted back, at any size.
        assert!(!r.message.contains('x'), "{}", r.message);
    }

    #[test]
    fn no_refusal_quotes_what_the_page_sent() {
        // A token in the wrong place is still a token (brief §4: never in
        // a log, at any level).
        let token = "eyJhbGciOiJSUzI1NiJ9.a-secret-token";
        for text in [
            format!(r#"{{"v":1,"hello":{{"node":"{token}"}}}}"#),
            format!(r#"{{"v":2,"hello":{{"node":"{token}"}}}}"#),
            format!(r#"{{"hello":"{token}"}}"#),
            format!(r#"{{"v":1,"{token}":{{}}}}"#),
            token.to_owned(),
        ] {
            let r = parse_client(&text).expect_err("refused");
            assert!(!r.message.contains("secret"), "{r}");
            assert!(!r.to_string().contains("secret"), "{r}");
            assert!(!format!("{r:?}").contains("secret"), "nor in Debug: {r:?}");
        }
    }
}
