//! `mwctl`: host CLI for the ESP base firmware's serial protocol.
//!
//! Functional core, imperative shell:
//!
//! * [`cli`] — pure argument parsing into a [`cli::Cli`] value, and the help
//!   text.
//! * [`app`] — the whole command surface behind [`cli_main`]: every parsed
//!   command run over the chosen transport, with the typed exit statuses.
//!   The standalone `mwctl` binary is one call to it, and a multicall
//!   binary carries the same commands as `mw ctl ...`.
//! * [`plan`] — the upload request sequence (`sys/loader/begin`, chunks,
//!   `sys/loader/commit`) built from the image with the
//!   [`middleware::loader`] encoders, including the `--corrupt-chunk` test
//!   hook.
//! * [`sign`] — key seeds, public keys and signed commits: SHA-256 of the
//!   image and an Ed25519 signature over the device's 54-byte message.
//! * [`signer`] — the signer named once (`MW_SIGNER`, else `signer` in
//!   `config.toml`) for every command that signs, and the explanation of a
//!   claimed board's refusal from the key it pinned.
//! * [`link`] — the [`link::Transport`] byte-stream trait and
//!   [`link::Link`]: frames requests with [`middleware::serial::frame`],
//!   cuts the reply stream with its `Splitter` (resynchronising on garbage
//!   such as a 74880-baud ROM banner that has no delimiter before the next
//!   frame), matches responses by correlation id, and retries timed-out
//!   attempts with a fresh id.
//! * [`udp`] — [`udp::UdpLink`], an [`link::Endpoint`] over UDP with one
//!   raw serial frame per datagram (`--udp HOST[:PORT]`, the Colorlight
//!   5A-75B gateware), retrying like the serial link.
//! * [`bridge`] — the serial framing to the USB↔ESP-NOW bridge (an
//!   ESP8266, `tools/espnow-bridge`): COBS + CRC-16 frames carrying raw
//!   ESP-NOW frames with their MACs, `Hello`, `Stats` and send results.
//! * [`air`] — [`air::AirLink`], an [`link::Endpoint`] that reaches a device
//!   over ESP-NOW through the bridge with `middleware::rpc` requests:
//!   unicast, retransmitted with the same id, small chunks.
//! * [`ecp5`] — the Colorlight 5A-75B's upload: the module compiled on
//!   the host into the image its gateware installs (`wasm-hdl-ref`).
//! * [`device`] — the protocol operations (`info`, `upload` signed or not,
//!   `trust info`, `trust claim`, `start`, `stop`, monitor events) over any
//!   transport.
//! * [`fw`] — RP2350 A/B firmware updates (`fw info|update|confirm|abort|reboot`):
//!   the image file (UF2 or raw binary, checked as the device checks it),
//!   firmware commit signatures, and the `sys/fw/*` requests.
//! * [`scout`] — `mwctl scout`: Zenoh scouting, router admin spaces and
//!   `sys/info` merged into one table of the nodes on the local network.
//! * [`reflash`] — `mwctl reflash`: an application image to the nRF52
//!   bootloader over its VCOM port (the MWFW header and the ready/done
//!   replies; one slot, no A/B).
//! * [`wire`] — `mwctl wire`: a boolean wiring (digital inputs to channels,
//!   functions of channels, channels to digital outputs) from statements
//!   or JSON to a payload, checked against a chip's pin map (`wire-core`).
//! * [`ready`] — `mwctl probe`: whether the board on the port is ready to
//!   update (a base firmware answers) or ready to flash, and by which
//!   bootloader, from `sys/info`, an Espressif ROM `SYNC` and the port's
//!   USB id.
//! * [`csr`] — `mwctl key csr`: a PKCS#10 certificate request for a key in
//!   a file or a token, signed through [`middleware::secure_chip`] so the
//!   private key is never read.
//! * [`enroll`] — `mwctl enroll` (feature `auth`): that request, a bearer
//!   token from [`auth`], the admin server's `/api/enroll`, and the
//!   certificate written beside the key.
//! * [`report`] — human-readable formatting of device info, firmware
//!   update state and publications.
//! * [`error`] — [`error::Error`], with context-specific explanations of
//!   device status codes.
//!
//! Built for `wasm32-wasip1` the same binary runs in the web page
//! (`web/src/mwctl`): `src/webport.rs` replaces [`port`] with the page's Web
//! Serial port behind host imports, and there are no PKCS#11 tokens.
//!
//! The shell is [`app`] with [`port`] (the `serialport` crate opens the one
//! serial port it is given and drives the control lines) and prints; the
//! binary (`src/main.rs`) only hands `cli_main` the process's arguments.
//! The core is unit tested against an in-memory fake
//! device that runs the real [`middleware::loader::Loader`] state machine
//! and the device's trust rules.
// The one `unsafe` in mwctl is `webport`'s Web Serial host-import block,
// compiled only for the browser build; every other build forbids unsafe
// outright.
#![cfg_attr(not(target_family = "wasm"), forbid(unsafe_code))]

pub mod air;
pub mod app;
#[cfg(feature = "auth")]
pub mod auth;
pub mod bindspec;
pub mod bridge;
pub mod cli;
pub mod csr;
pub mod device;
pub mod ecp5;
#[cfg(feature = "auth")]
pub mod enroll;
pub mod error;
pub mod ev;
pub mod fw;
pub mod link;
pub mod native;
pub mod os;
#[cfg(not(target_family = "wasm"))]
pub mod pkcs11;
pub mod plan;
#[cfg(not(target_family = "wasm"))]
pub mod port;
pub mod ready;
pub mod reflash;
pub mod report;
pub mod scout;
pub mod sign;
pub mod signer;
pub mod udp;
// The browser build's serial port: the page's Web Serial port behind host
// imports. The only `unsafe` in mwctl is that module's import block.
#[cfg(target_family = "wasm")]
pub(crate) mod webport;
pub mod wire;
#[cfg(feature = "zenoh")]
pub mod zlink;

pub use app::cli_main;

#[cfg(test)]
mod fake;
