//! LED strips for payloads (ABI 7): WS2812 frames on RMT channel 0.
//!
//! [`LedStrip::new`] takes the RMT peripheral and channel 0–3 singletons at
//! boot, configures channel 0 for transmit without a pin at
//! [`RMT_HZ`](crate::ledstrip::RMT_HZ) (80 MHz, refused if the chip cannot
//! reach it exactly), idle output low, no carrier, and [`MEM_BLOCKS`]
//! memory blocks. The device connects [`SIGNAL`] (`RMT_SIG_0`) to the data
//! pin through the pin bank (`PinBank::route_out`), like the SPI and UART
//! signals, so the pin stays in the bank and is released with it.
//!
//! [`LEDS`] is `crate::ledstrip::capacity` of `MEM_BLOCKS` blocks of
//! `esp_hal::rmt::CHANNEL_RAM_SIZE` codes (8 LEDs on the ESP32-S3 with 48
//! words per block, 10 on the ESP32 with 64), and [`LIMITS`] is one strip of
//! that length. A longer chain is refused at `ledstrip_open`.
//!
//! [`LedStrip::send`]:
//!
//! 1. encodes the frame (`crate::ledstrip::encode_into`) straight into a
//!    fixed `[PulseCode; CODES]` buffer;
//! 2. if the previous frame left the wire less than `RESET_US` (300 µs)
//!    ago, busy-waits out the rest of the latch gap
//!    (`crate::ledstrip::latch_wait`, at most `RESET_US`);
//! 3. calls [`TxChannel::transmit`] and returns `Transport` on an RMT
//!    transmit error (underrun).
//!
//! The time between frames is measured with esp-hal's system timer,
//! truncated to a wrapping 32-bit microsecond count.

use crate::ledstrip::{Limits, Micros, RMT_HZ, capacity, encode_into, latch_wait};
use esp_hal::Blocking;
use esp_hal::gpio::{Level, OutputSignal};
use esp_hal::rmt::{CHANNEL_RAM_SIZE, PulseCode, Rmt, RmtConfig, TxChannel, TxConfig};
use esp_hal::time::{Instant, Rate};
use static_cell::StaticCell;
use wasm_host::AbiError;

use super::board::RmtPeripherals;

/// RMT memory blocks given to channel 0 (channels 1–3 lend their blocks to
/// channel 0, which the firmware does not otherwise use).
pub const MEM_BLOCKS: u8 = 4;

/// Pulse codes channel 0's RAM holds.
const CODES: usize = MEM_BLOCKS as usize * CHANNEL_RAM_SIZE;

/// Longest chain one frame can carry.
pub const LEDS: usize = capacity(MEM_BLOCKS as usize, CHANNEL_RAM_SIZE);

/// What the board drives: one strip (RMT channel 0) of [`LEDS`] LEDs.
pub const LIMITS: Limits = match Limits::new(1, LEDS) {
    Some(l) => l,
    None => panic!("RMT channel RAM holds no LED"),
};

/// The GPIO-matrix output signal of RMT channel 0.
pub const SIGNAL: OutputSignal = OutputSignal::RMT_SIG_0;

/// Owns the boot-time RMT controller so [`TxChannel<'static, Blocking>`]
/// can borrow it for the life of the firmware.
static RMT: StaticCell<Rmt<'static, Blocking>> = StaticCell::new();

/// Microseconds since boot, wrapping at 2³².
fn now() -> Micros {
    Micros(Instant::now().duration_since_epoch().as_micros() as u32)
}

/// Busy-waits `us` microseconds (callers pass at most `RESET_US`).
fn wait_us(us: u32) {
    if us == 0 {
        return;
    }
    let start = Instant::now();
    while start.elapsed().as_micros() < u64::from(us) {}
}

/// RMT channel 0 as a WS2812 transmitter.
pub struct LedStrip {
    channel: TxChannel<'static, Blocking>,
    codes: [PulseCode; CODES],
    /// When the previous frame left the wire.
    last_end: Option<Micros>,
}

impl LedStrip {
    /// Configures RMT channel 0 for transmit without a pin; `None` if the
    /// RMT cannot run at 80 MHz, was already initialised, or the channel
    /// configuration is rejected.
    pub fn new(p: RmtPeripherals) -> Option<Self> {
        let rmt = Rmt::new(p.rmt, RmtConfig::default()).ok()?;
        let rmt = RMT.try_init(rmt)?;
        let config = TxConfig::default()
            .with_tick_rate(Rate::from_hz(RMT_HZ))
            .with_idle_level(Level::Low);
        let channel = rmt.tx_channel((p.ch0, p.ch1, p.ch2, p.ch3), config).ok()?;
        if channel.tick_rate() != Rate::from_hz(RMT_HZ) {
            return None;
        }
        Some(LedStrip {
            channel,
            codes: [PulseCode::default(); CODES],
            last_end: None,
        })
    }

    /// Sends one frame of G, R, B bytes and returns once it is on the wire.
    /// `InvalidArgument` for a frame longer than [`LEDS`] (the device's
    /// strip table refuses those first), `Transport` if the RMT reports an
    /// error.
    pub fn send(&mut self, grb: &[u8]) -> Result<(), AbiError> {
        let n = encode_into(grb, &mut self.codes, PulseCode::from)
            .map_err(|_| AbiError::InvalidArgument)?;
        let frame = self.codes.get(..n).ok_or(AbiError::InvalidArgument)?;
        wait_us(latch_wait(self.last_end, now()));
        let result = self
            .channel
            .transmit(frame)
            .map_err(|_| AbiError::Transport);
        self.last_end = Some(now());
        result
    }
}
