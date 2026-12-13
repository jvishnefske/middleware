# Fuzzing

Coverage-guided fuzz targets ([cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz),
libFuzzer) for the library's byte and text parsers. The crate in this
directory is its own workspace and builds the library with
`std,kv-file,zenoh-lite`.

| Target | Entry points | Oracles beyond "no panic" |
|---|---|---|
| `dns_message` | `dns::wire::{Message, Response}::parse`, the question/record iterators, `Response::instances`, `Name::write_text`, `Txt`; `ServiceType::new` + `encode_query` | iterators yield exactly the header's counts; both parsers agree; a built query parses back to its one question |
| `zenoh_lite_codec` | `zenoh_lite::codec::transport::Batch` (every transport and network message), `NetworkMessage::decode` | a batch walk advances, stays in bounds and stops after an error; write then decode returns the same message; writing is a fixed point |
| `serial_frame` | `serial::frame::{Splitter, decode_wire, decode}`, `serial::cobs`, `udp::decode` | COBS round trip with no zero byte and the size bound; parsed frames survive `encode_raw` and the full wire path (encode, split, `decode_wire`) unchanged |
| `request_wire` | `kv::wire::{Request, Response}::decode` (scan pages too), `rpc::Message::decode` | decode, encode, decode is the identity; a page yields its counted entries and rebuilds with `PageWriter` |
| `kv_log` | `kv::file::log::parse` in both recovery modes | strict agrees with truncating recovery; the kept prefix parses strictly to the same records and re-encodes byte for byte |
| `keys` | `key::Key::new`, `zenoh_wire::{parse_node_key, parse_service_key, decode_pub, decode_query, decode_trace, decode_reply}` | a valid key obeys the documented grammar; node keys print back; attachment headers round-trip through their encoders |

Seeds are in `corpus/<target>/seed-*`, made with the library's own encoders
(and, for the Zenoh codec, the samples its unit tests check against
`zenoh-codec`). Inputs libFuzzer adds locally are ignored by git.

## Running locally

```sh
rustup toolchain install nightly --profile minimal
cargo install cargo-fuzz --locked
cargo +nightly fuzz list
cargo +nightly fuzz run zenoh_lite_codec -- -max_total_time=60
```

A crash is written to `fuzz/artifacts/<target>/`; replay it with
`cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<file>`, and add
the minimized input as a unit test next to the fix.

## CI

`.github/workflows/fuzz.yml` runs every target for 60 s on pull requests and
pushes to `main`, for 10 minutes each in a daily scheduled run, and for a
chosen time from `workflow_dispatch`. The corpus is kept in the Actions
cache between runs, and crash inputs are uploaded as an artifact.
