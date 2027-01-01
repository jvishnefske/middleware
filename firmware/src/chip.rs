//! Per-chip profiles and GPIO policy.
//!
//! A [`Profile`] collects everything the firmware needs to know about a chip
//! that is not a peripheral driver: the name reported in `sys/info`, whether
//! it has a USB-Serial-JTAG port, whether the image includes the WASM
//! payload runtime (`runtime`), the heap plan, the WASM memory limit in
//! bytes (`max_memory_bytes`), the largest payload image it accepts, the
//! console UART pins, whether the board has a camera port, and the board's
//! pin map (`board_pins::PinMap`, from the board-pins crate, which the web
//! editor also reads: `board_pins::boards::ESP32`, `ESP32S3`, `ESP32C3`,
//! `ESP8266`). The map holds three GPIO bitmasks and the PWM and I2C board
//! maps below:
//!
//! * the pins that exist on the chip;
//! * the reserved pins, which a payload may never touch: SPI flash and
//!   in-package or module PSRAM, the USB D-/D+ pair, and UART0 TX/RX (the
//!   protocol port);
//! * the input-only pins, without an output driver (ESP32 GPIO34–39).
//!
//! and a fourth, `strapping` (E14): pins whose level at reset selects the
//! boot mode or flash voltage (ESP32 GPIO0/2/5/12/15, ESP32-S3 0/3/45/46,
//! ESP32-C3 2/8/9, ESP8266 0/2/15). A payload may use them —
//! [`Profile::check_pin`] does not refuse them — but a host warns about an
//! assignment that drives one, as ESPHome does (`ignore_strapping_warning`).
//!
//! A fifth mask, `releasable` (E28), names the reserved pins that only
//! some modules wire to flash or PSRAM (ESP32 GPIO16/17, PSRAM on WROVER
//! modules; ESP32-S3 GPIO33–37, octal flash/PSRAM). A board without that
//! memory may open them to payloads with
//! [`crate::board::BoardBuilder::release`]; the chip profiles keep them
//! reserved.
//!
//! The chip profiles are the defaults; a board adapts one (name, pins,
//! image cap) through [`crate::board::Board`], which is what the shell runs
//! with and what `sys/board` describes ([`Profile::board_info`] of
//! [`crate::board::Board::profile`]).
//!
//! # Board pin map (ABI 3 PWM and I2C, R15 camera)
//!
//! The ESP32 build is the AI-Thinker ESP32-CAM's (the only ESP32 board
//! this firmware targets), so its PWM and I2C pins wire the camera
//! sensor's control lines (see the PWM table below): PWM (0,0) is GPIO 0,
//! the camera's XCLK, (0,1) GPIO 4, the flash LED; I2C bus 0 is SDA 26 /
//! SCL 27, the sensor's SCCB; the camera port is I2S0. The ESP32-S3 build
//! maps I2C bus 0 only (E24):
//!
//! | chip     | I2C bus 0 (SDA, SCL)   | camera     |
//! |----------|------------------------|------------|
//! | ESP32    | 26, 27 (SCCB)          | yes (I2S0) |
//! | ESP32-S3 | 5, 6                   | —          |
//! | ESP32-C3 | — (no payload runtime) | —          |
//! | ESP8266  | — (no payload runtime) | —          |
//!
//! The ESP32-S3's bus 0 pins are part of its pin map
//! (`board_pins::boards::ESP32S3`), chosen to be free on the boards this
//! build runs on; a different board changes that map. GPIO 5 and 6 are not strapping pins (the S3 straps
//! on 0, 3, 45 and 46), not flash or PSRAM (26–37), not USB (19/20) and not
//! the UART0 console (43/44). They are free headers on the
//! ESP32-S3-DevKitC-1, and free probe pins on the conagotchi badge (its
//! board map in `badge-core::board` uses 0, 9, 21, 46, 47 for buttons, 2,
//! 4, 45 for LEDs, 10–14 for the GC9A01 panel on SPI2, 39/40 for the link
//! UART and 41/42 for IR). The ESP32-C3 and ESP8266 run no payloads (no
//! `wasm` runtime: wasmi needs CAS atomics the C3 lacks, and the ESP8266
//! has too little DRAM), so they map nothing.
//!
//! I2C bus 1 and every I2C/camera request a chip's map leaves out are
//! `Unsupported` ([`Profile::i2c_pins`], [`Profile::camera`]). The mapped
//! pins are ordinary payload pins until a payload opens the peripheral (and
//! then claimed, see [`crate::periph::claims`]).
//!
//! [`FlashSettings`] decodes the SPI flash mode and clock from the image
//! header, which the shell logs at boot.
//!
//! [`Profile::check_pin`] applies the policy and returns the
//! [`AbiError`] a host import reports: `InvalidArgument` for a pin that does
//! not exist, `Unsupported` for a reserved pin or an output on an input-only
//! pin.
//!
//! # PWM and ADC pins (ABI 3, X9, X12)
//!
//! The ABI 3 peripherals have fixed pins, so they are part of the profile:
//!
//! * `pwm_pins` — the GPIO of each LEDC low-speed channel `2·timer +
//!   channel` (ABI timers 0–3, channels 0–1; [`Profile::pwm_pin`]). The
//!   ESP32-S3 pins avoid strapping, flash/PSRAM, USB, UART0, ADC1 and the
//!   default I2C pins, so a payload can use PWM, ADC and the console at
//!   once. The ESP32-CAM has four: the camera's XCLK (GPIO 0, a strapping
//!   pin, see the board pin map), the flash LED and two SD-card lines,
//!   all clear of the camera port, SCCB and ADC1:
//!
//!   | ABI (t,c) | (0,0) | (0,1) | (1,0) | (1,1) | (2,0) | (2,1) | (3,0) | (3,1) |
//!   |-----------|-------|-------|-------|-------|-------|-------|-------|-------|
//!   | ESP32     | 0     | 4     | 13    | 14    | —     | —     | —     | —     |
//!   | ESP32-S3  | 11    | 12    | 13    | 14    | 15    | 16    | 17    | 18    |
//!
//!   Empty on chips without the runtime (ESP32-C3, ESP8266); an unmapped
//!   `(t,c)` is `Unsupported`.
//! * `pwm_max_bits` — the widest LEDC duty the chip supports that the
//!   firmware uses (16 on ESP32, 14 on ESP32-S3; 0 without PWM), and
//!   `pwm_ref_tick` — whether the 1 MHz REF_TICK is available for
//!   frequencies too low for the APB clock (ESP32 only). See
//!   [`crate::periph::pwm`].
//! * `adc` — pins with an ADC1 channel (ESP32 GPIO32–39, ESP32-S3
//!   GPIO1–10; [`Profile::has_adc`]). ADC2 is never offered: it shares its
//!   controller with Wi-Fi.
//!
//! # Heap plan
//!
//! The heap holds WASM linear memory, the payload image while
//! it is compiled, the wasmi interpreter's module and instance data and,
//! on chips built with ESP-NOW (`espnow` feature: ESP32, ESP32-S3), the
//! Wi-Fi driver's buffers and tasks (`radio_heap`). It is built from two
//! regions: RAM reclaimed from the second-stage bootloader
//! (`heap_reclaimed`, the `dram2_seg` size `esp-bootloader-esp-idf` lays out
//! per chip, checked at compile time) plus a region in
//! ordinary `.bss` (`heap_main`).
//!
//! | chip     | reclaimed | main    | total   | memory  | max image | radio  |
//! |----------|-----------|---------|---------|---------|-----------|--------|
//! | ESP32    | 96.4 KiB  | 80 KiB  | 176 KiB | 64 KiB  | 24 KiB    | 48 KiB |
//! | ESP32-S3 | 64.0 KiB  | 152 KiB | 216 KiB | 64 KiB  | 32 KiB    | 48 KiB |
//! | ESP32-C3 | 64.8 KiB  | 176 KiB | 241 KiB | 128 KiB | 64 KiB    | 0      |
//! | ESP8266  | 0         | 0       | 0       | 0       | 124 KiB   | 0      |
//!
//! ESP-NOW (0.5) cost the ESP32 its second WASM page and part of its image
//! cap: the Wi-Fi driver adds about 30 KiB of static RAM (blob `.data` and
//! `.bss`, the radio task, its queues) and needs heap at run time, and the
//! ESP32's 192 KiB of main DRAM had no slack (`heap_main` 112 → 80 KiB,
//! memory 128 → 64 KiB, image 32 → 24 KiB, which still holds every
//! example payload, the largest 13 KiB). On the ESP32-S3, whose IRAM and
//! DRAM share one SRAM, the driver's RAM-resident code (`.rwtext.wifi`,
//! 31 KiB) also comes out of data RAM, about 58 KiB in all; keeping the
//! stack above the 31 KiB a payload load needs took `heap_main` 176 → 128
//! KiB, memory 128 → 64 KiB and image 80 → 32 KiB. Eager translation
//! (W10) then made a payload's whole bytecode resident from its start, and
//! the ESP32-S3 gave the main stack's surplus back: `heap_main` 128 → 152
//! KiB, leaving about 46 KiB of stack (the conagotchi badge's build checks
//! at least 40 KiB). The radio budget is the
//! driver's footprint with the reduced buffer counts of the radio shell
//! (6 static RX buffers of 1.6 KiB, no aggregation) plus margin; it is an
//! estimate until measured on hardware.
//!
//! The memory limit is a byte cap (`wasm_host::Limits::bytes`): a payload
//! with standard 64 KiB pages gets whole pages up to it, and one built with
//! 1-byte pages (custom-page-sizes, see `payloads/README.md`) may use any
//! size up to it. The caps are page multiples so 64 KiB-page payloads lose
//! nothing. `sys/info` does not carry the limit, so its wire format is
//! unchanged; the boot log reports it in bytes.
//!
//! The ESP8266 runs the protocol only: it has no WASM runtime, so it has no
//! payload heap and no linear memory. Its `max_image` is one slot of the
//! 256 KiB payload flash region at 0x100000 on the 4 MB module: the region
//! holds two 128 KiB slots (see [`crate::image`]), each a 4 KiB header
//! sector plus 124 KiB of image; images are stored, not run. The ESP32-C3 also builds
//! without the runtime (`runtime` is `false`, matching the absent `wasm`
//! cargo feature), though its heap plan is kept for when it gains one.
//!
//! The main regions are sized so the linker leaves a usable main stack
//! (after `.bss`, measured from `_stack_end`..`_stack_start`): ESP32 about
//! 26 KiB, ESP32-S3 about 46 KiB (both with ESP-NOW), ESP32-C3 about
//! 103 KiB. The ESP32-S3 had
//! 240 KiB main and 192 KiB memory until 0.4, which left 17 KiB of stack;
//! loading a payload (wasmi parse plus `init`, about 31 KiB deep) then
//! overflowed into the stack guard on hardware. On the Xtensa
//! chips the ABI 2 peripherals take about 14 KiB of `.bss` (two SPI DMA
//! buffers and the UART transmit buffer of `MAX_DMA` bytes each, the
//! 1 KiB UART receive ring, the event queue) plus esp-hal's RAM-resident
//! SPI/DMA/UART code; the ESP32-C3 builds without them.
//!
//! Each runtime profile leaves at least [`INTERPRETER_RESERVE`] bytes beyond
//! the linear memory, image and radio budget for wasmi, and at least one
//! 64 KiB page of linear memory (checked by a unit test); the heap check
//! applies only to profiles with `runtime` set. This static plan is a
//! floor, not a promise that every image up to `max_image` runs: what a
//! payload needs is `wasm_host::Limits::heap_needed` (wasmi's module
//! grows with the image, about 2.75 bytes per image byte plus 16 KiB on
//! these 32-bit chips), and the controller checks it against the heap
//! actually free before every start ([`crate::start`]). With 64 KiB of
//! linear memory that admits images up to about 7 KiB on the ESP32 and
//! 24 KiB on the ESP32-S3 if the radio uses its whole budget.
//!
//! Every profile's `max_image` fits one slot of the 256 KiB (`0x40000`)
//! payload partition, whose per-slot capacity is 124 KiB: the ESP32 family
//! uses the `payload` partition in `partitions.csv`, the ESP8266 the region
//! at 0x100000 (checked by a unit test).

use board_pins::{PinError, PinMap, bit, boards};
use middleware::loader::manifest::{
    FrameSources, Groups, I2cBuses, Limits, Link, LinkKind, Manifest, SpiBuses, SpiSink,
};
use middleware::loader::{BOARD_PWM_REF_TICK, BOARD_RUNTIME, BOARD_USB_JTAG, BoardInfo};
use middleware::wasm_abi::AbiError;

pub use board_pins::Direction;

/// Size of one standard (64 KiB) WASM linear-memory page, used to express
/// the per-chip byte caps.
pub const WASM_PAGE: u32 = 64 * 1024;

/// Heap kept free for the wasmi engine, compiled module and instance on top
/// of linear memory and the image buffer.
pub const INTERPRETER_RESERVE: usize = 40 * 1024;

/// Supported chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chip {
    /// ESP32 (Xtensa LX6, dual core).
    Esp32,
    /// ESP32-S3 (Xtensa LX7, dual core, USB-Serial-JTAG).
    Esp32s3,
    /// ESP32-C3 (RISC-V, single core, USB-Serial-JTAG).
    Esp32c3,
    /// ESP8266 (Xtensa LX106, single core, no WASM runtime).
    Esp8266,
}

/// Static description of a chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    /// The chip.
    pub chip: Chip,
    /// Name reported in `sys/info` (matches the cargo feature and
    /// `espflash --chip`).
    pub name: &'static str,
    /// Whether the chip has a USB-Serial-JTAG port the protocol also serves.
    pub usb_serial_jtag: bool,
    /// Whether the image includes the WASM payload runtime (the `wasm`
    /// cargo feature). Without it payloads can be stored but not run, and
    /// the heap fields and `max_memory_bytes` describe no live allocation.
    pub runtime: bool,
    /// Heap bytes in RAM reclaimed from the bootloader.
    pub heap_reclaimed: usize,
    /// Heap bytes in ordinary `.bss`.
    pub heap_main: usize,
    /// WASM linear-memory limit in bytes, whatever the payload's page size.
    pub max_memory_bytes: u32,
    /// Heap bytes left for the Wi-Fi driver (esp-radio, ESP-NOW), 0 on a
    /// chip built without the `espnow` feature.
    pub radio_heap: usize,
    /// Largest payload image accepted, in bytes (also capped by the flash
    /// partition).
    pub max_image: u32,
    /// UART0 TX pin (protocol port behind the bridge chip).
    pub uart0_tx: u8,
    /// UART0 RX pin.
    pub uart0_rx: u8,
    /// GPIO of each PWM output, indexed by LEDC low-speed channel
    /// `2·timer + channel` (the pin map's PWM table); empty without PWM.
    pub pwm_pins: &'static [u8],
    /// Widest PWM duty resolution in bits (0 without PWM).
    pub pwm_max_bits: u8,
    /// Whether PWM timers can fall back to the 1 MHz REF_TICK.
    pub pwm_ref_tick: bool,
    strapping: u64,
    /// Reserved pins a board may release (see the module docs).
    releasable: u64,
    /// The board's pins: which exist, are reserved or input only, the ADC
    /// inputs, and the PWM and I2C maps (see the board pin map).
    pins: PinMap,
    /// Whether the board has a camera port (I2S0 parallel capture, R15).
    camera: bool,
}

/// ESP32: GPIO0–19, 21–23, 25–27, 32–39. Flash on 6–11, PSRAM (WROVER) or
/// flash (PICO) on 16/17, UART0 on 1 (TX) / 3 (RX). 34–39 are input only.
pub const ESP32: Profile = Profile {
    chip: Chip::Esp32,
    name: "esp32",
    usb_serial_jtag: false,
    runtime: true,
    heap_reclaimed: 98_768,
    heap_main: 80 * 1024,
    max_memory_bytes: WASM_PAGE,
    radio_heap: 48 * 1024,
    max_image: 24 * 1024,
    uart0_tx: 1,
    uart0_rx: 3,
    pwm_pins: boards::ESP32.pwm_table(),
    pwm_max_bits: 16,
    pwm_ref_tick: true,
    strapping: bit(0) | bit(2) | bit(5) | bit(12) | bit(15),
    releasable: bit(16) | bit(17),
    pins: boards::ESP32,
    camera: true,
};

/// ESP32-S3: GPIO0–21, 26–48. Flash/PSRAM on 26–32, octal flash/PSRAM on
/// 33–37, USB D-/D+ on 19/20, UART0 on 43 (TX) / 44 (RX). I2C bus 0 on
/// GPIO 5 (SDA) / 6 (SCL) (see the board pin map).
pub const ESP32S3: Profile = Profile {
    chip: Chip::Esp32s3,
    name: "esp32s3",
    usb_serial_jtag: true,
    runtime: true,
    // esp-bootloader-esp-idf 0.7 reclaims 0x3FCD_B700..0x3FCE_B710; the
    // 0.6 layout ran to 0x3FCE_D710 (73_744 bytes), 8 KiB too far.
    heap_reclaimed: 65_552,
    heap_main: 152 * 1024,
    max_memory_bytes: WASM_PAGE,
    radio_heap: 48 * 1024,
    max_image: 32 * 1024,
    uart0_tx: 43,
    uart0_rx: 44,
    pwm_pins: boards::ESP32S3.pwm_table(),
    pwm_max_bits: 14,
    pwm_ref_tick: false,
    strapping: bit(0) | bit(3) | bit(45) | bit(46),
    releasable: board_pins::span(33, 37),
    pins: boards::ESP32S3,
    camera: false,
};

/// ESP32-C3: GPIO0–21. Flash on 12–17, USB D-/D+ on 18/19, UART0 on 21
/// (TX) / 20 (RX).
pub const ESP32C3: Profile = Profile {
    chip: Chip::Esp32c3,
    name: "esp32c3",
    usb_serial_jtag: true,
    runtime: false,
    heap_reclaimed: 66_320,
    heap_main: 176 * 1024,
    max_memory_bytes: 2 * WASM_PAGE,
    radio_heap: 0,
    max_image: 64 * 1024,
    uart0_tx: 21,
    uart0_rx: 20,
    pwm_pins: boards::ESP32C3.pwm_table(),
    pwm_max_bits: 0,
    pwm_ref_tick: false,
    strapping: bit(2) | bit(8) | bit(9),
    releasable: 0,
    pins: boards::ESP32C3,
    camera: false,
};

/// ESP8266: GPIO0–16. Flash on 6–11, UART0 on 1 (TX) / 3 (RX) behind the
/// CH340 bridge. No WASM runtime, so no payload heap or linear memory; the
/// payload flash region is 256 KiB at 0x100000 on the 4 MB module, two
/// 128 KiB slots of one 4 KiB header sector plus up to 124 KiB of image.
pub const ESP8266: Profile = Profile {
    chip: Chip::Esp8266,
    name: "esp8266",
    usb_serial_jtag: false,
    runtime: false,
    heap_reclaimed: 0,
    heap_main: 0,
    max_memory_bytes: 0,
    radio_heap: 0,
    max_image: 124 * 1024,
    uart0_tx: 1,
    uart0_rx: 3,
    pwm_pins: boards::ESP8266.pwm_table(),
    pwm_max_bits: 0,
    pwm_ref_tick: false,
    strapping: bit(0) | bit(2) | bit(15),
    releasable: 0,
    pins: boards::ESP8266,
    camera: false,
};

impl Chip {
    /// The chip's profile.
    pub const fn profile(self) -> &'static Profile {
        match self {
            Chip::Esp32 => &ESP32,
            Chip::Esp32s3 => &ESP32S3,
            Chip::Esp32c3 => &ESP32C3,
            Chip::Esp8266 => &ESP8266,
        }
    }
}

impl Profile {
    /// This profile with [`Profile::runtime`] set to `runtime`: an image
    /// built with a runtime the chip profile lacks (the ESP32-C3's
    /// `wasm-micro` build) describes itself with it.
    pub const fn with_runtime(self, runtime: bool) -> Self {
        Profile { runtime, ..self }
    }

    /// Total heap in bytes.
    pub const fn heap_total(&self) -> usize {
        self.heap_reclaimed + self.heap_main
    }

    /// The board's pin map.
    pub const fn pins(&self) -> &PinMap {
        &self.pins
    }

    /// Whether `pin` exists on the chip.
    pub const fn exists(&self, pin: u8) -> bool {
        self.pins.exists(pin)
    }

    /// Whether `pin` is reserved for flash, PSRAM, USB or the console UART.
    pub const fn is_reserved(&self, pin: u8) -> bool {
        self.pins.is_reserved(pin)
    }

    /// Whether `pin` is reserved only for module flash or PSRAM that some
    /// boards lack, so a board may release it
    /// ([`crate::board::BoardBuilder::release`]).
    pub const fn is_releasable(&self, pin: u8) -> bool {
        self.releasable & bit(pin) != 0
    }

    /// The same profile with `pin` (below 64) reserved or not; the pin map
    /// and so [`Profile::check_pin`], [`Profile::payload_pins`] and
    /// [`Profile::board_info`] follow.
    pub(crate) const fn with_reserved(mut self, pin: u8, reserved: bool) -> Profile {
        self.pins = self.pins.with_reserved(pin, reserved);
        self
    }

    /// Whether `pin` is a strapping pin (usable, but read at reset).
    pub const fn is_strapping(&self, pin: u8) -> bool {
        self.strapping & bit(pin) != 0
    }

    /// Whether `pin` has no output driver.
    pub const fn is_input_only(&self, pin: u8) -> bool {
        self.pins.is_input_only(pin)
    }

    /// I2C buses the board wires (`0..n`, the pin map's I2C table).
    pub fn i2c_buses(&self) -> u8 {
        (0..8u8).take_while(|b| self.i2c_pins(*b).is_ok()).count() as u8
    }

    /// The `sys/manifest` of this chip (MF3), next to what `EspDevice`
    /// implements: GPIO with interrupts, timers, SPI bus 0 with DMA, UART1,
    /// the PWM and ADC pins the pin map lists, its I2C buses, requests on
    /// payload keys, SPI sink routes and, with `espnow` (`radio`), the
    /// test-pattern source route (RGB565, and the JPEG fixtures with
    /// `cam-fixtures`) and on a board with a camera port the camera (JPEG).
    /// No sampled sources. Links: UART0, the USB-Serial-JTAG port where the
    /// chip has one, ESP-NOW with `radio`. A firmware without the runtime
    /// (`runtime` false, or a profile without it) offers payloads nothing
    /// ([`Manifest::without_runtime`]).
    pub fn manifest(&self, runtime: bool, radio: bool, jpeg_fixtures: bool) -> Manifest {
        use middleware::wasm_abi::route::{MAX_DIM, PixelFormat, SourceKind};
        let i2c = self.i2c_buses();
        let pick = |on: bool, g: Groups| if on { g } else { Groups::NONE };
        let groups = Groups::GPIO
            .with(Groups::IRQ)
            .with(Groups::TIMERS)
            .with(Groups::SPI)
            .with(Groups::UART)
            .with(Groups::DMA)
            .with(Groups::ROUTES)
            .with(Groups::SERVE)
            .with(Groups::CHANNELS)
            .with(pick(!self.pwm_pins.is_empty(), Groups::PWM))
            .with(pick(self.pins.adc_mask() != 0, Groups::ADC))
            .with(pick(i2c > 0, Groups::I2C));
        let mut m = Manifest::new(middleware::wasm_abi::ABI_VERSION)
            .with_groups(groups)
            .with_spi(SpiBuses { buses: 1 })
            .with_sink_spi(SpiSink {
                max_frame: middleware::stream::MAX_FRAME_BYTES,
            })
            .with_link(Link {
                id: 0,
                kind: LinkKind::SERIAL,
            })
            .with_limits(Limits::ABI);
        if i2c > 0 {
            m = m.with_i2c(I2cBuses {
                buses: i2c,
                min_hz: *middleware::wasm_abi::periph::I2C_FREQ_HZ.start() as u32,
                max_hz: *middleware::wasm_abi::periph::I2C_FREQ_HZ.end() as u32,
            });
        }
        if self.usb_serial_jtag {
            m = m.with_link(Link {
                id: 1,
                kind: LinkKind::USB,
            });
        }
        if radio {
            let camera = self.camera;
            m = m
                .with_frames(FrameSources {
                    kinds: 1 << SourceKind::TestPattern as u8
                        | if camera {
                            1 << SourceKind::Camera as u8
                        } else {
                            0
                        },
                    formats: 1 << PixelFormat::Rgb565Be as u8
                        | if camera || jpeg_fixtures {
                            1 << PixelFormat::Jpeg as u8
                        } else {
                            0
                        },
                    max_width: MAX_DIM,
                    max_height: MAX_DIM,
                })
                .with_link(Link {
                    id: 2,
                    kind: LinkKind::ESPNOW,
                });
        }
        if runtime && self.runtime {
            m
        } else {
            m.without_runtime()
        }
    }

    /// The `sys/board` description of this profile (S8), for a firmware
    /// implementing ABI `abi_version`.
    pub fn board_info(&self, abi_version: u16) -> BoardInfo<'static> {
        let flag = |on: bool, f: u8| if on { f } else { 0 };
        BoardInfo {
            abi_version,
            max_image: self.max_image,
            max_memory: self.max_memory_bytes,
            gpio: self.pins.gpio_mask(),
            reserved: self.pins.reserved_mask(),
            input_only: self.pins.input_only_mask(),
            strapping: self.strapping,
            adc: self.pins.adc_mask(),
            pwm_max_bits: self.pwm_max_bits,
            flags: flag(self.runtime, BOARD_RUNTIME)
                | flag(self.usb_serial_jtag, BOARD_USB_JTAG)
                | flag(self.pwm_ref_tick, BOARD_PWM_REF_TICK),
            uart_tx: self.uart0_tx,
            uart_rx: self.uart0_rx,
            pwm_pins: self.pwm_pins,
        }
    }

    /// Whether `pin` exists and has an output driver (ESP32 GPIO34–39 do
    /// not; esp-hal panics when one is routed to an output signal).
    pub const fn can_output(&self, pin: u8) -> bool {
        self.pins.can_output(pin)
    }

    /// Whether a payload may use `pin` in `direction`: `InvalidArgument`
    /// for a pin the chip lacks, `Unsupported` for a reserved pin or an
    /// output on an input-only pin.
    pub const fn check_pin(&self, pin: u8, direction: Direction) -> Result<(), AbiError> {
        match self.pins.check(pin, direction) {
            Ok(()) => Ok(()),
            Err(PinError::NoSuchPin) => Err(AbiError::InvalidArgument),
            Err(PinError::Reserved | PinError::InputOnly) => Err(AbiError::Unsupported),
        }
    }

    /// Whether `pin` has an ADC1 channel a payload may read.
    pub fn has_adc(&self, pin: u8) -> bool {
        self.pins.adc_channel(pin).is_ok()
    }

    /// The GPIO of PWM output `channel` of ABI timer `timer`, if the chip
    /// maps it (timers 0–3, channels 0–1).
    pub fn pwm_pin(&self, timer: u8, channel: u8) -> Option<u8> {
        self.pins.pwm_pin(timer, channel)
    }

    /// I2C `bus`'s (SDA, SCL) pins (board pin map); `Unsupported` for a bus
    /// the board does not wire.
    pub fn i2c_pins(&self, bus: u8) -> Result<(u8, u8), AbiError> {
        self.pins.i2c_pins(bus).ok_or(AbiError::Unsupported)
    }

    /// Whether the board has a camera port for `SourceKind::Camera`.
    pub const fn camera(&self) -> bool {
        self.camera
    }

    /// Pins a payload may use at all (exist and not reserved), ascending.
    pub fn payload_pins(&self) -> impl Iterator<Item = u8> + '_ {
        self.pins.payload_pins()
    }
}

/// SPI flash read mode, from an ESP image header (byte 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashMode {
    /// Quad I/O: four lines for address and data.
    Qio,
    /// Quad output: four lines for data.
    Qout,
    /// Dual I/O: two lines for address and data (espflash's default).
    Dio,
    /// Dual output: two lines for data.
    Dout,
}

/// The SPI flash mode and clock the second-stage bootloader set up, as
/// written by `espflash` into the image header at flash offset 0 (the
/// bootloader's own header; espflash writes the app's with the same
/// values). The application runs from flash through the instruction cache
/// with these settings: every cache miss costs one flash read at this
/// speed, so they bound how fast code executes from flash (`perf:` lines,
/// `design.md`, "Interpreter speed").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlashSettings {
    /// Read mode.
    pub mode: FlashMode,
    /// SPI clock in MHz.
    pub mhz: u8,
}

impl FlashSettings {
    /// Decodes the first four bytes of an ESP image header: magic `0xE9`,
    /// segment count, flash mode, then flash size (high nibble) and
    /// frequency (low nibble, the ESP32 / ESP32-S3 / ESP32-C3 encoding).
    /// `None` for a missing magic or an unknown mode or frequency.
    pub const fn from_header(h: [u8; 4]) -> Option<FlashSettings> {
        if h[0] != 0xE9 {
            return None;
        }
        let mode = match h[2] {
            0 => FlashMode::Qio,
            1 => FlashMode::Qout,
            2 => FlashMode::Dio,
            3 => FlashMode::Dout,
            _ => return None,
        };
        let mhz = match h[3] & 0x0F {
            0x0 => 40,
            0x1 => 26,
            0x2 => 20,
            0xF => 80,
            _ => return None,
        };
        Some(FlashSettings { mode, mhz })
    }
}

impl core::fmt::Display for FlashSettings {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mode = match self.mode {
            FlashMode::Qio => "QIO",
            FlashMode::Qout => "QOUT",
            FlashMode::Dio => "DIO",
            FlashMode::Dout => "DOUT",
        };
        write!(f, "{mode} {} MHz", self.mhz)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [&Profile; 4] = [&ESP32, &ESP32S3, &ESP32C3, &ESP8266];

    #[test]
    fn console_uart_pins_are_reserved() {
        for p in ALL {
            assert!(p.exists(p.uart0_tx) && p.exists(p.uart0_rx), "{}", p.name);
            assert_eq!(
                p.check_pin(p.uart0_tx, Direction::Output),
                Err(AbiError::Unsupported)
            );
            assert_eq!(
                p.check_pin(p.uart0_rx, Direction::Input),
                Err(AbiError::Unsupported)
            );
        }
    }

    #[test]
    fn flash_psram_and_usb_pins_are_refused() {
        for pin in 6..=11 {
            assert_eq!(
                ESP32.check_pin(pin, Direction::Input),
                Err(AbiError::Unsupported)
            );
        }
        assert_eq!(
            ESP32.check_pin(16, Direction::Output),
            Err(AbiError::Unsupported)
        );
        assert_eq!(
            ESP32.check_pin(17, Direction::Output),
            Err(AbiError::Unsupported)
        );
        for pin in (26..=37).chain([19, 20]) {
            assert_eq!(
                ESP32S3.check_pin(pin, Direction::Output),
                Err(AbiError::Unsupported)
            );
        }
        for pin in 12..=19 {
            assert_eq!(
                ESP32C3.check_pin(pin, Direction::Output),
                Err(AbiError::Unsupported)
            );
        }
        for pin in 6..=11 {
            assert_eq!(
                ESP8266.check_pin(pin, Direction::Input),
                Err(AbiError::Unsupported)
            );
        }
    }

    #[test]
    fn missing_pins_are_invalid() {
        for pin in [20, 24, 28, 31, 40, 63, 64, 255] {
            assert_eq!(
                ESP32.check_pin(pin, Direction::Input),
                Err(AbiError::InvalidArgument)
            );
        }
        for pin in [22, 25, 49, 64] {
            assert_eq!(
                ESP32S3.check_pin(pin, Direction::Input),
                Err(AbiError::InvalidArgument)
            );
        }
        for pin in [22, 30, 64] {
            assert_eq!(
                ESP32C3.check_pin(pin, Direction::Input),
                Err(AbiError::InvalidArgument)
            );
        }
        for pin in [17, 20, 64] {
            assert_eq!(
                ESP8266.check_pin(pin, Direction::Input),
                Err(AbiError::InvalidArgument)
            );
        }
    }

    #[test]
    fn esp32_input_only_pins_refuse_output() {
        for pin in 34..=39 {
            assert_eq!(ESP32.check_pin(pin, Direction::Input), Ok(()));
            assert_eq!(
                ESP32.check_pin(pin, Direction::Output),
                Err(AbiError::Unsupported)
            );
            assert!(!ESP32.can_output(pin), "esp32 {pin}");
        }
        assert!(ESP32.can_output(33));
        assert!(ESP32S3.can_output(39));
        assert!(!ESP32S3.can_output(22), "missing pin");
    }

    #[test]
    fn general_purpose_pins_are_allowed() {
        for pin in [
            0, 2, 4, 5, 12, 13, 14, 15, 18, 19, 21, 22, 23, 25, 26, 27, 32, 33,
        ] {
            assert_eq!(
                ESP32.check_pin(pin, Direction::Output),
                Ok(()),
                "esp32 {pin}"
            );
        }
        for pin in (0..=18).chain([21, 38, 39, 40, 41, 42, 45, 46, 47, 48]) {
            assert_eq!(
                ESP32S3.check_pin(pin, Direction::Output),
                Ok(()),
                "esp32s3 {pin}"
            );
        }
        for pin in 0..=11 {
            assert_eq!(
                ESP32C3.check_pin(pin, Direction::Output),
                Ok(()),
                "esp32c3 {pin}"
            );
        }
        assert_eq!(ESP32C3.payload_pins().count(), 12);
        for pin in [0, 2, 4, 5, 12, 13, 14, 15, 16] {
            assert_eq!(
                ESP8266.check_pin(pin, Direction::Output),
                Ok(()),
                "esp8266 {pin}"
            );
        }
        assert_eq!(ESP8266.payload_pins().count(), 9);
        assert!(ESP32S3.payload_pins().all(|p| !ESP32S3.is_reserved(p)));
    }

    #[test]
    fn e28_releasable_pins_are_reserved_module_memory_pins() {
        for p in ALL {
            for pin in 0..64 {
                if p.is_releasable(pin) {
                    assert!(p.is_reserved(pin), "{} {pin}", p.name);
                }
            }
        }
        assert!((33..=37).all(|pin| ESP32S3.is_releasable(pin)));
        assert!((26..=32).all(|pin| !ESP32S3.is_releasable(pin)));
        assert!(ESP32.is_releasable(16) && ESP32.is_releasable(17) && !ESP32.is_releasable(6));
        assert!((0..64).all(|pin| !ESP32C3.is_releasable(pin) && !ESP8266.is_releasable(pin)));
        // A released pin is a payload pin, and sys/board follows.
        let open = ESP32S3.with_reserved(35, false);
        assert_eq!(open.check_pin(35, Direction::Output), Ok(()));
        assert!(open.payload_pins().any(|p| p == 35));
        assert_eq!(open.board_info(7).reserved & bit(35), 0);
        let kept = ESP32S3.with_reserved(41, true);
        assert_eq!(
            kept.check_pin(41, Direction::Output),
            Err(AbiError::Unsupported)
        );
        assert_ne!(kept.board_info(7).reserved & bit(41), 0);
    }

    #[test]
    fn r15_board_pin_map_wires_the_esp32_cam_sensor() {
        assert_eq!(ESP32.pwm_pin(0, 0), Some(0), "XCLK");
        assert_eq!(ESP32.pwm_pin(0, 1), Some(4), "flash LED");
        assert_eq!(ESP32.pwm_pin(1, 0), Some(13));
        assert_eq!(ESP32.pwm_pin(1, 1), Some(14));
        assert_eq!(ESP32.pwm_pin(0, 2), None);
        assert_eq!(ESP32.pwm_pin(2, 0), None);
        assert_eq!(ESP32.i2c_pins(0), Ok((26, 27)), "SCCB");
        assert_eq!(ESP32.i2c_pins(1), Err(AbiError::Unsupported));
        assert!(ESP32.camera());
        for p in [&ESP32S3, &ESP32C3, &ESP8266] {
            assert!(!p.camera(), "{}", p.name);
        }
        for p in [&ESP32C3, &ESP8266] {
            assert_eq!(p.i2c_pins(0), Err(AbiError::Unsupported), "{}", p.name);
        }
        // Every mapped pin is a payload pin that can drive, clear of the
        // camera port and SCCB.
        let cam = middleware::wasm_abi::route::CameraPins::AI_THINKER.all();
        for &pin in ESP32.pwm_pins {
            assert_eq!(ESP32.check_pin(pin, Direction::Output), Ok(()), "pwm {pin}");
            assert!(!cam.contains(&pin) && pin != 26 && pin != 27, "pwm {pin}");
        }
        let (sda, scl) = ESP32.i2c_pins(0).expect("mapped");
        assert_eq!(ESP32.check_pin(sda, Direction::Output), Ok(()));
        assert_eq!(ESP32.check_pin(scl, Direction::Output), Ok(()));
        // The AI-Thinker camera port is all payload input pins.
        for pin in middleware::wasm_abi::route::CameraPins::AI_THINKER.all() {
            assert_eq!(
                ESP32.check_pin(pin, Direction::Input),
                Ok(()),
                "camera {pin}"
            );
        }
    }

    #[test]
    fn e24_esp32s3_maps_i2c_bus_0_to_gpio_5_and_6() {
        assert_eq!(ESP32S3.i2c_pins(0), Ok((5, 6)));
        assert_eq!(ESP32S3.i2c_pins(1), Err(AbiError::Unsupported), "bus 1");
        assert_eq!(
            ESP32C3.i2c_pins(0),
            Err(AbiError::Unsupported),
            "no runtime"
        );
        assert_eq!(ESP32C3.i2c_pins(1), Err(AbiError::Unsupported));
        // Both lines are payload pins that can drive (open drain) and
        // read: not reserved, not strapping (0, 3, 45, 46), not the
        // console, flash/PSRAM or USB.
        let (sda, scl) = ESP32S3.i2c_pins(0).expect("mapped");
        for pin in [sda, scl] {
            assert_eq!(ESP32S3.check_pin(pin, Direction::Output), Ok(()), "{pin}");
            assert_eq!(ESP32S3.check_pin(pin, Direction::Input), Ok(()), "{pin}");
            assert!(![0, 3, 45, 46].contains(&pin), "strapping {pin}");
        }
        assert_ne!(sda, scl);
        // Every chip that maps a bus runs payloads.
        for p in ALL {
            if p.i2c_pins(0).is_ok() {
                assert!(p.runtime, "{}", p.name);
            }
        }
    }

    #[test]
    fn heap_leaves_room_for_payload() {
        // ESP32-C3 counts too: its `wasm-micro` build runs payloads.
        let c3_micro = ESP32C3.with_runtime(true);
        for p in ALL
            .into_iter()
            .filter(|p| p.runtime)
            .chain(core::iter::once(&c3_micro))
        {
            let need = p.max_memory_bytes as usize
                + p.max_image as usize
                + INTERPRETER_RESERVE
                + p.radio_heap;
            assert!(
                p.heap_total() >= need,
                "{}: {} < {}",
                p.name,
                p.heap_total(),
                need
            );
            assert!(p.max_memory_bytes >= WASM_PAGE, "{}", p.name);
            // Page multiples, so a 64 KiB-page payload can use all of it.
            assert_eq!(p.max_memory_bytes % WASM_PAGE, 0, "{}", p.name);
        }
    }

    #[test]
    fn reclaimed_heap_matches_the_bootloader_layout() {
        // esp-bootloader-esp-idf 0.7 `reclaimed_memory()`; the chip builds
        // also check this at compile time against RECLAIMED_MEMORY_SIZE.
        assert_eq!(ESP32.heap_reclaimed, 0x4000_0000 - 0x3FFE_7E30);
        assert_eq!(ESP32S3.heap_reclaimed, 0x3FCE_B710 - 0x3FCD_B700);
        assert_eq!(ESP32C3.heap_reclaimed, 0x3FCD_E710 - 0x3FCC_E400);
        assert_eq!(ESP8266.heap_reclaimed, 0);
    }

    #[test]
    fn heapless_profiles_have_no_linear_memory() {
        // ESP32-C3 has no runtime but keeps its heap plan, so the check is
        // on heapless profiles rather than all non-runtime ones.
        for p in ALL.into_iter().filter(|p| p.heap_total() == 0) {
            assert!(!p.runtime, "{}", p.name);
            assert_eq!(p.max_memory_bytes, 0, "{}", p.name);
        }
        assert_eq!(ESP8266.heap_total(), 0);
    }

    #[test]
    fn max_image_fits_one_payload_slot() {
        // 256 KiB payload partition (ESP32 family) and ESP8266 region.
        let slot = crate::image::Region::new(0x4_0000).capacity();
        assert_eq!(slot, 124 * 1024);
        for p in ALL {
            assert!(
                p.max_image <= slot,
                "{}: {} > {}",
                p.name,
                p.max_image,
                slot
            );
        }
        assert_eq!(ESP8266.max_image, slot, "the ESP8266 accepts a whole slot");
    }

    #[test]
    fn x12_adc1_pins_per_chip() {
        let adc = |p: &Profile| {
            (0u8..64)
                .filter(|&n| p.has_adc(n))
                .collect::<heapless::Vec<u8, 64>>()
        };
        assert_eq!(adc(&ESP32), [32, 33, 34, 35, 36, 37, 38, 39]);
        assert_eq!(adc(&ESP32S3), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert!(adc(&ESP32C3).is_empty() && adc(&ESP8266).is_empty());
        for p in ALL {
            assert!(
                (0u8..64)
                    .filter(|&n| p.has_adc(n))
                    .all(|n| p.check_pin(n, Direction::Input).is_ok()),
                "{}",
                p.name
            );
        }
        assert!(!ESP32.has_adc(64) && !ESP32.has_adc(255));
    }

    #[test]
    fn mf3_manifests_agree_with_the_profiles() {
        use middleware::loader::Caps;
        use middleware::wasm_abi::route::{ImuConfig, SampleSource, SourceKind};
        for p in [ESP32, ESP32S3, ESP32C3] {
            let m = p.manifest(true, true, false);
            // Every listed bus has pins, the next one has none.
            let buses = m.i2c.map_or(0, |i| i.buses);
            assert!((0..buses).all(|b| p.i2c_pins(b).is_ok()), "{}", p.name);
            assert!(p.i2c_pins(buses).is_err(), "{}", p.name);
            if p.runtime {
                assert_eq!(m.groups.contains(Groups::PWM), !p.pwm_pins.is_empty());
                assert_eq!(
                    m.groups.contains(Groups::ADC),
                    p.payload_pins().any(|q| p.has_adc(q))
                );
                assert_eq!(m.frames.unwrap().has(SourceKind::Camera), p.camera());
            } else {
                assert_eq!((m.groups, m.frames), (Groups::NONE, None), "{}", p.name);
            }
            assert_eq!(
                m.links().iter().any(|l| l.kind == LinkKind::USB),
                p.usb_serial_jtag
            );
            // EspDevice keeps the default route_samples (InvalidArgument):
            // no sampled source is listed.
            let imu = SampleSource::Imu(ImuConfig::new(100, 2, false, 10).unwrap());
            assert!(!m.accepts_samples(&imu));
            let caps = if p.runtime { Caps::SERVE } else { Caps::NONE };
            assert_eq!(m.caps(), caps, "{}", p.name);
            assert_eq!(p.manifest(false, true, false).caps(), Caps::NONE);
            // Without the radio there is no source route and no ESP-NOW.
            let quiet = p.manifest(true, false, false);
            assert!(quiet.frames.is_none());
            assert!(quiet.links().iter().all(|l| l.kind != LinkKind::ESPNOW));
        }
        let jpeg = 1 << middleware::wasm_abi::route::PixelFormat::Jpeg as u8;
        assert_eq!(
            ESP32S3.manifest(true, true, false).frames.unwrap().formats & jpeg,
            0
        );
        assert_ne!(
            ESP32S3.manifest(true, true, true).frames.unwrap().formats & jpeg,
            0
        );
    }

    #[test]
    fn profiles_match_chips() {
        let chips = [Chip::Esp32, Chip::Esp32s3, Chip::Esp32c3, Chip::Esp8266];
        for (chip, p) in chips.into_iter().zip(ALL) {
            assert_eq!(chip.profile().chip, chip);
            assert_eq!(p.chip, chip);
        }
        let usb: [bool; 4] = ALL.map(|p| p.usb_serial_jtag);
        assert_eq!(usb, [false, true, true, false]);
        let runtime: [bool; 4] = ALL.map(|p| p.runtime);
        assert_eq!(runtime, [true, true, false, false]);
        // PWM only where payloads run.
        let pwm: [(usize, u8, bool); 4] =
            ALL.map(|p| (p.pwm_pins.len(), p.pwm_max_bits, p.pwm_ref_tick));
        assert_eq!(
            pwm,
            [(4, 16, true), (8, 14, false), (0, 0, false), (0, 0, false)]
        );
    }

    #[test]
    fn e14_strapping_pins_per_chip_are_allowed() {
        let strap = |p: &Profile| {
            (0u8..64)
                .filter(|&n| p.is_strapping(n))
                .collect::<heapless::Vec<u8, 64>>()
        };
        assert_eq!(strap(&ESP32), [0, 2, 5, 12, 15]);
        assert_eq!(strap(&ESP32S3), [0, 3, 45, 46]);
        assert_eq!(strap(&ESP32C3), [2, 8, 9]);
        assert_eq!(strap(&ESP8266), [0, 2, 15]);
        for p in ALL {
            for n in strap(p) {
                assert_eq!(p.check_pin(n, Direction::Output), Ok(()), "{} {n}", p.name);
            }
        }
        assert!(!ESP32.is_strapping(64) && !ESP32.is_strapping(255));
    }

    #[test]
    fn s8_board_info_matches_profile() {
        use middleware::loader::{BOARD_INFO_MAX, BoardInfo};
        for p in ALL {
            let b = p.board_info(3);
            let mut buf = [0u8; BOARD_INFO_MAX];
            let n = b.encode(&mut buf).unwrap();
            assert_eq!(BoardInfo::decode(&buf[..n]), Some(b), "{}", p.name);
            assert_eq!(
                (b.max_image, b.uart_tx, b.uart_rx),
                (p.max_image, p.uart0_tx, p.uart0_rx)
            );
            assert_eq!(b.pwm_pins, p.pwm_pins);
            assert!((0u8..64).all(|n| (b.gpio >> n & 1 == 1) == p.exists(n)));
        }
        let flags: [u8; 4] = ALL.map(|p| p.board_info(3).flags);
        assert_eq!(flags, [0b101, 0b011, 0b010, 0]);
        // The protocol crate's golden fixture is the ESP32-S3.
        assert_eq!(ESP32S3.board_info(3).strapping, 0x0000_6000_0000_0009);
        assert_eq!(ESP32S3.board_info(3).reserved, 0x0000_183F_FC18_0000);
    }

    #[test]
    fn flash_settings_decode_the_image_header() {
        // espflash defaults (DIO, 40 MHz, 8 MB: size nibble 3).
        let dio40 = FlashSettings::from_header([0xE9, 3, 2, 0x30]).expect("valid");
        assert_eq!(
            dio40,
            FlashSettings {
                mode: FlashMode::Dio,
                mhz: 40
            }
        );
        extern crate std;
        assert_eq!(std::format!("{dio40}"), "DIO 40 MHz");
        let qio80 = FlashSettings::from_header([0xE9, 5, 0, 0x2F]).expect("valid");
        assert_eq!(std::format!("{qio80}"), "QIO 80 MHz");
        assert_eq!(
            FlashSettings::from_header([0xE9, 1, 1, 0x01]).map(|s| (s.mode, s.mhz)),
            Some((FlashMode::Qout, 26))
        );
        assert_eq!(
            FlashSettings::from_header([0xE9, 1, 3, 0x02]).map(|s| (s.mode, s.mhz)),
            Some((FlashMode::Dout, 20))
        );
        assert_eq!(FlashSettings::from_header([0xFF; 4]), None, "erased flash");
        assert_eq!(
            FlashSettings::from_header([0xE9, 1, 4, 0]),
            None,
            "unknown mode"
        );
        assert_eq!(
            FlashSettings::from_header([0xE9, 1, 2, 0x05]),
            None,
            "unknown frequency"
        );
    }
}
