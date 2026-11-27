//! The ESP base firmware: its pure core and (feature `shell`) its
//! imperative shell.
//!
//! Everything outside `shell` is deterministic decision logic with no
//! hardware access, so it is unit tested on the host (`cargo test --lib`,
//! no chip feature):
//!
//! * [`board`] — board profiles: a chip [`chip::Profile`] adapted to a
//!   board (`sys/info` name and firmware version, reserved and released
//!   pins, presence button, safe-mode pin, image cap, fuel per call), with
//!   `const fn` builders a board crate uses, and the boot decision whether
//!   the stored payload autostarts (safe mode).
//! * [`chip`] — per-chip profiles: name, heap plan, WASM memory limit,
//!   largest payload image, and the GPIO tables that decide which pins a
//!   payload may touch (flash/PSRAM, USB D+/D-, and console UART pins are
//!   refused), plus the fixed PWM and ADC1 pins.
//! * [`camera`] — the R15 camera capture decisions: the ESP32 I2S
//!   camera-mode sample layout ([`camera::extract`]) and the JPEG frame
//!   assembler that finds `FF D8` … `FF D9` across DMA buffers.
//! * [`image`] — layout of the payload flash partition: two slots, each a
//!   header sector (magic, length, CRC-32, generation) followed by the
//!   image, the boot-slot choice by generation, erase spans, and a
//!   word aligner that turns in-order loader chunks into 4-byte aligned flash
//!   writes.
//! * [`store`] — [`store::PayloadStore`], the loader's storage effects
//!   (erase, ordered writes, activate) into the inactive slot and boot-time
//!   slot selection and verification over any `embedded-storage` NOR flash;
//!   tested against a RAM flash model with power-loss injection.
//! * [`dispatch`] — request dispatch: `(State, request) -> (State, reply,
//!   Action)`, built on [`middleware::loader::Loader`], plus the payload
//!   lifecycle transitions, the signed-commit and key-claim decisions
//!   (feature `trust`, on by default) and publication routing.
//! * [`trust_store`] — the pinned signing key and `min_version` on the
//!   `trust` partition: two alternately written sectors, magic, format
//!   version and CRC-32, safe against power loss at any flash operation.
//! * [`presence`] — the BOOT-button hold detector that asserts physical
//!   presence for the re-key window.
//! * [`perf`] — the payload loop's time accounting: wall time and fuel per
//!   payload operation, waits, yields and the radio task's time, folded into
//!   a reporting window and logged as two `sys/log` lines.
//! * [`ledstrip`] — the ABI 7 LED strips: the WS2812 pulse encoder (G, R,
//!   B bytes to RMT pulse codes), the chain length that fits RMT channel
//!   RAM, the transmit deadline and latch wait, and the strip table.
//! * [`periph`] — the ABI 2 and ABI 3 peripheral decisions: pin claims,
//!   the timer deadline table, the DMA channel state machine, the UART
//!   receive ring, the PWM table, and the events ISRs and completions push.
//! * [`radio`] — the ESP-NOW policy: the fixed channel, the `app` key
//!   filter for what goes over the air, queue depths and drop counters,
//!   the request responder's cache size and the unicast peer table.
//! * [`ota`] — over-the-air payload updates: which requests a radio peer
//!   may make (claimed devices only, update keys only, signed commits) and
//!   which requester owns a loader transfer.
//! * [`route`] — the ABI 4 DMA routes: source-route pacing and the
//!   in-place ESP-NOW chunk frame, the sink route's bus transfers, the
//!   route table (handles, keys, owned bus and D/C pin) and the source
//!   table the radio task polls.
//! * [`serve`] — requests on keys the payload serves (ABI 5): `sys` keys
//!   to the dispatcher, served keys to a running payload, `Unavailable`
//!   for a stopped or trapped one, the kept table and when it is cleared.
//! * [`start`] — the heap check before a payload starts: free heap must
//!   cover the payload's bound (`wasm_host::Limits::heap_needed`) plus
//!   a margin.
//!
//! The imperative shell (`shell`, `src/shell/`) is only compiled with a
//! chip feature (`esp32`, `esp32s3`, `esp32c3`, each of which enables
//! `shell`). It owns the UARTs, USB-Serial-JTAG, flash and GPIO, performs
//! the [`dispatch::Action`]s and runs the payload. It is a library module
//! so a board crate can run it with its own [`board::Board`]
//! (`shell::run`); the `esp-base` binary (`src/main.rs`) is the same call
//! with the chip default.
//!
//! The pure core forbids `unsafe` (`#![forbid(unsafe_code)]` without
//! `shell`). With `shell` the crate denies it instead, as the binary did
//! before the shell moved here, because the shell keeps the one audited
//! exception it already had: `shell::adc` re-takes an ADC1 pin singleton
//! with `steal` under a local `#[allow(unsafe_code)]` (see its docs). No
//! other module may use `unsafe`.
#![no_std]
#![cfg_attr(not(feature = "shell"), forbid(unsafe_code))]
#![cfg_attr(feature = "shell", deny(unsafe_code))]
#![deny(
    clippy::mem_forget,
    reason = "mem::forget is generally not safe to do with esp_hal types, especially those \
    holding buffers for the duration of a data transfer."
)]

pub mod binding_store;
#[cfg(all(
    feature = "shell",
    not(any(feature = "esp32", feature = "esp32s3", feature = "esp32c3"))
))]
compile_error!("the shell needs exactly one chip feature: esp32, esp32s3 or esp32c3");

#[cfg(any(
    all(feature = "esp32", feature = "esp32s3"),
    all(feature = "esp32", feature = "esp32c3"),
    all(feature = "esp32s3", feature = "esp32c3"),
))]
compile_error!("enable exactly one chip feature: esp32, esp32s3 or esp32c3");

#[cfg(feature = "shell")]
extern crate alloc;

pub mod binding_store;
pub mod board;
pub mod camera;
pub mod chip;
pub mod dispatch;
pub mod image;
pub mod ledstrip;
pub mod ota;
pub mod perf;
pub mod periph;
pub mod presence;
pub mod radio;
#[cfg(test)]
mod ram_flash;
pub mod route;
pub mod serve;
#[cfg(feature = "shell")]
pub mod shell;
pub mod start;
pub mod store;
pub mod store_single;
pub mod trust_store;
