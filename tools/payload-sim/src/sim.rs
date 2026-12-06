//! Functional core of the simulator: command-line parsing, stdin line
//! parsing, and [`SimDevice`], an in-memory board that records every host
//! call as a printable event line instead of touching hardware.
//!
//! [`SimDevice`] also provides the ABI 2 peripherals (requirement D10) as
//! virtual hardware, modelled in [`periph`]: timers driven by the
//! simulator clock ([`SimDevice::advance_to`]), GPIO edge interrupts raised
//! by `!gpio` commands, an SPI loopback device and a UART terminal fed by
//! `!uart` commands. Like the firmware's ISRs, these only push [`Event`]s
//! into a bounded [`EventQueue`]; the shell pops them with
//! [`SimDevice::pop_event`] and hands them to `Payload::dispatch`. DMA
//! completions are deferred: a transfer started during one loop iteration
//! raises its `DmaDone` when the shell calls [`SimDevice::complete_dma`] at
//! the start of the next.
//!
//! The ABI 3 peripherals (requirement X7) are synchronous and raise no
//! events: PWM records each channel's duty (printed as an event line), ADC
//! pins read values set by
//! `!adc` commands, and each I2C bus carries a register device at
//! [`periph::I2C_DEVICE_ADDR`] whose registers `!i2c` commands can preset.
//! Bus 0 also carries an OV2640's SCCB
//! registers ([`periph::ov2640`]), so a camera payload's sensor set-up
//! runs; [`SimDevice::sensor_summary`] reports what it wrote. There is no
//! image sensor model: the camera source route is `Unsupported`.
//!
//! The sampled sources (SC6): `route_source` with `SourceKind::Imu` or
//! `SourceKind::Microphone` runs the deterministic fake IMU (a tilt about
//! X) or fake microphone (a tone and a chirp) of
//! `middleware::stream::samples::fake`, one sample batch per message;
//! the fake IMU owns [`FAKE_IMU_ADDR`] and the microphone
//! [`FAKE_CODEC_ADDR`] on I2C bus 0 while they stream.
//!
//! The ABI 4 DMA routes (requirement R10) run in [`route`]: a test-pattern
//! source route publishes each due frame as chunks (one printed summary
//! line per frame), and a sink route consumes the messages on its key,
//! steps a [`middleware::stream::Sink`], and sends the preamble and the
//! forwarded chunk data to a virtual GC9A01-like [`panel::Panel`] on its
//! SPI bus. With [`SimDevice::with_panel_dc`] (`--panel-dc`) the panel
//! also sits on the payload's own bus 0: every accepted `spi_transfer` on
//! bus 0 feeds the panel the clocked bytes, with the D/C level read from
//! that pin (see [`SimDevice::spi_transfer`](Device::spi_transfer)).
//! Route progress raises `RouteFrames` / `RouteDropped` events
//! through the same queue as the other peripherals. Every publication, the
//! payload's own and a source route's chunks, is also queued in an outbox
//! ([`SimDevice::take_outbox`]) that the shell hands to a `--peer` payload
//! over a [`bus::Bus`].
//!
//! ABI 5: the board has a node id ([`SimDevice::with_node`], `--node`;
//! `node_id` returns it) and accepts every key a payload serves, printing
//! `serve <key>`. A `!req <key> [<hex>]` line ([`Command::Req`]) is a
//! request the shell hands to the payload serving the key
//! (`Payload::request`, a [`REQ_REPLY_CAP`]-byte reply buffer and a
//! [`REQ_DEADLINE_MS`] deadline); [`render_reply`] prints the outcome as
//! `reply <key> <hex>` or `reply <key> error <HandlerError>`.
//!
//! ABI 6: the board is a fake two-port device (links 0 and 1, like the
//! Colorlight 5A-75B) with a real [`BridgeTable`]. `route_bridge` prints
//! `bridge<handle> link<src> <key> -> link<dst>`; stdin message lines
//! arrive on link 0, and `!link <n> <key> [<text>]` ([`Command::Link`])
//! delivers one on link `n`. Each arrival is matched against the rules
//! first ([`SimDevice::link_receive`], printing `link<dst> tx <key>
//! <payload>` per forwarded copy), then offered to the payload as usual.
//! ABI 7: LED strips (requirement LS6) are synchronous and raise no
//! events: [`ledstrip::LedStrips`] records each strip's LEDs, every write
//! prints the colours it set, and [`SimDevice::ledstrip_summary`] reports
//! each open strip's LEDs at the end of a run. A strip's data pin passes
//! the `gpio_output` checks (a pin past [`PINS`] is `Unsupported`, a sink
//! route's D/C pin `InvalidArgument`); while the strip is open the pin is
//! no plain GPIO, so every `gpio_*` call on it and a sink route naming it
//! as D/C pin are `InvalidArgument`, as on the firmware. Closing the strip
//! returns the pin to idle.

pub mod bus;
pub mod ledstrip;
pub mod panel;
pub mod periph;
pub mod route;

use std::fmt::Write as _;

use middleware::stream::{Action, FrameSource, Sink};
use middleware::wasm_abi::bridge::{self, Bridge, BridgeTable};
use middleware::wasm_abi::events::{EventQueue, MAX_EVENTS};
use middleware::{HandlerError, Key, SenderId};
use wasm_host::{
    AbiError, Device, DmaChannel, Edge, Event, EventKind, I2cConfig, I2cDevice, LedStripSpec,
    Limits, Pull, PwmSpec, RouteStat, SampleSource, SinkConfig, Source, SourceConfig, SpiConfig,
    TimerSpec, UartConfig,
};

use ledstrip::{LedStrips, render_rgb};
use panel::Panel;
use periph::{Adc, I2c, Pwm, Spi, Timers, Uart};
use route::{Route, Routes, SampleRoute, SinkRoute, SourceRoute};

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// Path of the `.wasm` payload.
    pub file: String,
    /// Stop after this many ticks; `None` runs until stdin closes.
    pub ticks: Option<u32>,
    /// Runtime limits (`--fuel`, `--pages`, `--memory-bytes`).
    pub limits: Limits,
    /// Use virtual time: stdin is processed first, then the clock jumps
    /// straight to each due tick or timer.
    pub virtual_time: bool,
    /// Stop once the clock would pass this many milliseconds.
    pub until_ms: Option<u64>,
    /// Bytes the SPI device returns instead of looping back (`--spi-pattern`).
    pub spi_pattern: Option<Vec<u8>>,
    /// A second payload sharing an in-memory bus with the first (`--peer`).
    pub peer: Option<String>,
    /// Per-mille message loss on that bus (`--loss`, `0..=1000`).
    pub loss: u16,
    /// Seed of the loss generator (`--seed`).
    pub seed: u64,
    /// Where to write the panel framebuffer as a PPM image at the end
    /// (`--dump-panel`).
    pub dump_panel: Option<String>,
    /// GPIO pin whose output level is the panel's D/C line for the
    /// payload's own SPI transfers on bus 0 (`--panel-dc`); `None` keeps
    /// the panel fed by sink routes only.
    pub panel_dc: Option<u8>,
    /// The first board's node id (`--node`, 16 hex digits); a `--peer`
    /// board's is the same with the last byte plus one.
    pub node: SenderId,
    /// A channel binding record (`--bind`, `middleware::loader::binding`)
    /// the first payload's channels are resolved against (ABI 8); applied
    /// whatever image it names.
    pub bind: Option<String>,
}

/// The first board's node id when `--node` is not given.
pub const DEFAULT_NODE: SenderId = SenderId([0, 0, 0, 0, 0, 0, 0, 1]);

/// Reply buffer `!req` offers the payload.
pub const REQ_REPLY_CAP: usize = middleware::wasm_abi::serve::MAX_REPLY;

/// Deadline `!req` requests carry, in milliseconds.
pub const REQ_DEADLINE_MS: u32 = 1000;

/// What the simulated board offers payloads (`sys/manifest`, MF3): every
/// ABI 6 group (`SimDevice` implements them all), both I2C buses, one SPI
/// bus with sink routes, the test-pattern source (RGB565 and the JPEG
/// fixtures) but no camera, the fake IMU and microphone at every rate,
/// range, mode and gain the ABI allows, and two links (stdin/stdout and
/// the bridged second link).
pub const MANIFEST: middleware::loader::manifest::Manifest = {
    use middleware::loader::manifest::*;
    use middleware::wasm_abi::periph::{I2C_BUSES, I2C_FREQ_HZ, SPI_BUSES};
    use middleware::wasm_abi::route::{MAX_DIM, MAX_MIC_GAIN_DB, PixelFormat, SourceKind};
    Manifest::new(middleware::wasm_abi::ABI_VERSION)
        .with_groups(Groups(
            Groups::CHANNELS.0 | (Groups::CHANNELS.0 - 1), // gpio .. channels
        ))
        .with_i2c(I2cBuses {
            buses: I2C_BUSES as u8,
            min_hz: *I2C_FREQ_HZ.start() as u32,
            max_hz: *I2C_FREQ_HZ.end() as u32,
        })
        .with_spi(SpiBuses {
            buses: SPI_BUSES as u8,
        })
        .with_imu(ImuSource::ALL)
        .with_mic(MicSource {
            rates: 0b1111,
            modes: 0b111,
            max_gain_db: MAX_MIC_GAIN_DB,
        })
        .with_frames(FrameSources {
            kinds: 1 << SourceKind::TestPattern as u8,
            formats: 1 << PixelFormat::Rgb565Be as u8 | 1 << PixelFormat::Jpeg as u8,
            max_width: MAX_DIM,
            max_height: MAX_DIM,
        })
        .with_sink_spi(SpiSink {
            max_frame: middleware::stream::MAX_FRAME_BYTES,
        })
        .with_link(Link {
            id: 0,
            kind: LinkKind::SERIAL,
        })
        .with_link(Link {
            id: 1,
            kind: LinkKind::SERIAL,
        })
        .with_limits(Limits::ABI)
};

/// I2C address (bus 0) of the fake IMU, the FXOS8700CQ's: a route from it
/// makes a payload's transfer there `Busy` (SC3).
pub const FAKE_IMU_ADDR: u8 = 0x1f;

/// I2C address (bus 0) of the fake microphone's codec, the WM8960's.
pub const FAKE_CODEC_ADDR: u8 = 0x1a;

/// The peer board's node: `node` with its last byte plus one (wrapping).
pub fn peer_node(node: SenderId) -> SenderId {
    let mut id = node.0;
    id[7] = id[7].wrapping_add(1);
    SenderId(id)
}

/// Prints a request's outcome: `reply <key> <hex>` (`-` for an empty
/// reply) or `reply <key> error <HandlerError>`.
pub fn render_reply(key: &str, outcome: Result<&[u8], HandlerError>) -> String {
    match outcome {
        Ok([]) => format!("reply {key} -"),
        Ok(bytes) => {
            let mut s = format!("reply {key} ");
            for b in bytes {
                let _ = write!(s, "{b:02x}");
            }
            s
        }
        Err(e) => format!("reply {key} error {e:?}"),
    }
}

/// Usage text printed on argument errors.
pub const USAGE: &str = "usage: payload-sim <file.wasm> [--ticks N] [--fuel F] [--pages P | --memory-bytes B] [--virtual]\n\
                         [--until-ms T] [--spi-pattern HEX] [--peer <other.wasm>] [--loss PERMILLE]\n\
                         [--seed S] [--dump-panel <file.ppm>] [--panel-dc <pin>] [--node HEX16] [--bind <binding.bin>]\n\
stdin lines `<key> <text>` are delivered to the payload;\n\
`!gpio <pin> <0|1>` sets an input level, `!uart <text>` types at the UART1 terminal,\n\
`!adc <pin> <0..4095>` sets an analog input,\n\
`!i2c <bus> <reg> <value>` presets a register of the I2C device at 0x50 (hex 0x.. or decimal),\n\
`!req <key> [<hex>]` sends a request to the payload serving <key>,\n\
`!link <0|1> <key> [<text>]` is a publication arriving on that link (stdin lines arrive on link 0);\n\
bridge rules (ABI 6 route_bridge) forward matching arrivals to the other link;\n\
--memory-bytes 16384 is the Colorlight 5A-75B (ecp5) profile: its gateware core has 16 KiB of\n\
linear memory, so declare 1-byte pages, e.g. (memory (export \"memory\") 4096 4096 (pagesize 1))";

/// Parses the arguments after the program name.
pub fn parse_args<S: AsRef<str>>(args: &[S]) -> Result<Options, String> {
    let mut file = None;
    let mut opts = Options {
        file: String::new(),
        ticks: None,
        limits: Limits::default(),
        virtual_time: false,
        until_ms: None,
        spi_pattern: None,
        peer: None,
        loss: 0,
        seed: 1,
        dump_panel: None,
        panel_dc: None,
        node: DEFAULT_NODE,
        bind: None,
    };
    let mut it = args.iter().map(AsRef::as_ref);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg {
            "--ticks" => opts.ticks = Some(number(value("--ticks")?)?),
            "--fuel" => opts.limits.fuel_per_call = number(value("--fuel")?)?,
            "--pages" => {
                opts.limits.max_memory_bytes =
                    Limits::pages(number(value("--pages")?)?).max_memory_bytes
            }
            "--memory-bytes" => opts.limits.max_memory_bytes = number(value("--memory-bytes")?)?,
            "--virtual" => opts.virtual_time = true,
            "--until-ms" => opts.until_ms = Some(number(value("--until-ms")?)?),
            "--spi-pattern" => opts.spi_pattern = Some(hex(value("--spi-pattern")?)?),
            "--peer" => opts.peer = Some(value("--peer")?.to_string()),
            "--bind" => opts.bind = Some(value("--bind")?.to_string()),
            "--loss" => {
                opts.loss = number(value("--loss")?)?;
                if opts.loss > bus::MAX_LOSS {
                    return Err(format!("--loss is per mille, at most {}", bus::MAX_LOSS));
                }
            }
            "--seed" => opts.seed = number(value("--seed")?)?,
            "--dump-panel" => opts.dump_panel = Some(value("--dump-panel")?.to_string()),
            "--panel-dc" => {
                let pin: u8 = number(value("--panel-dc")?)?;
                if usize::from(pin) >= PINS {
                    return Err(format!("--panel-dc pin must be below {PINS}"));
                }
                opts.panel_dc = Some(pin);
            }
            "--node" => {
                let v = value("--node")?;
                let id: [u8; 8] = hex(v)?
                    .try_into()
                    .map_err(|_| format!("--node needs 16 hex digits: {v}"))?;
                opts.node = SenderId(id);
            }
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            path if file.is_none() => file = Some(path.to_string()),
            extra => return Err(format!("unexpected argument {extra}")),
        }
    }
    opts.file = file.ok_or("missing <file.wasm>")?;
    Ok(opts)
}

fn number<T: std::str::FromStr>(s: &str) -> Result<T, String> {
    s.parse().map_err(|_| format!("not a number: {s}"))
}

/// Parses one byte written in hex (`0x5a`, `0X5A`) or decimal (`90`).
pub fn byte(s: &str) -> Result<u8, String> {
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(digits) => u8::from_str_radix(digits, 16).ok(),
        None => s.parse().ok(),
    };
    parsed.ok_or_else(|| format!("not a byte (0..255 or 0x00..0xff): {s}"))
}

/// Parses a non-empty hex byte string (optional `0x` prefix).
pub fn hex(s: &str) -> Result<Vec<u8>, String> {
    let digits = s.strip_prefix("0x").unwrap_or(s);
    if digits.is_empty() || !digits.len().is_multiple_of(2) {
        return Err(format!("not a hex byte string: {s}"));
    }
    (0..digits.len())
        .step_by(2)
        .map(|i| {
            digits
                .get(i..i + 2)
                .and_then(|d| u8::from_str_radix(d, 16).ok())
                .ok_or_else(|| format!("not a hex byte string: {s}"))
        })
        .collect()
}

/// A simulator command typed on stdin (lines starting with `!`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `!gpio <pin> <0|1>`: drive an input pin from outside.
    Gpio {
        /// Pin number.
        pin: u8,
        /// New level.
        high: bool,
    },
    /// `!uart <text>`: bytes arriving on UART1.
    Uart(Vec<u8>),
    /// `!adc <pin> <value>`: the value an analog pin reads.
    Adc {
        /// Pin number.
        pin: u8,
        /// Raw reading, `0..=ADC_MAX`.
        value: u16,
    },
    /// `!i2c <bus> <reg> <value>`: what a register of the I2C register
    /// device on `bus` holds.
    I2c {
        /// Bus number.
        bus: u8,
        /// Register number.
        reg: u8,
        /// Register contents.
        value: u8,
    },
    /// `!req <key> [<hex>]`: a request for the payload serving `key`
    /// (ABI 5), handled by the shell rather than the board.
    Req {
        /// The request key.
        key: String,
        /// The request body (empty when no hex is given).
        body: Vec<u8>,
    },
    /// `!link <n> <key> [<text>]`: a publication arriving on link `n` (ABI
    /// 6), matched against the bridge rules, then offered to the payload.
    Link {
        /// The link it arrived on (0 or 1).
        link: u8,
        /// The key.
        key: String,
        /// The payload (the text after the key, may be empty).
        data: Vec<u8>,
    },
}

/// Parses a command line; `Ok(None)` when the line is not a command.
pub fn parse_command(line: &str) -> Result<Option<Command>, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    let Some(rest) = line.strip_prefix('!') else {
        return Ok(None);
    };
    let (name, args) = rest.split_once(' ').unwrap_or((rest, ""));
    match name {
        "gpio" => {
            let mut it = args.split_whitespace();
            let pin = it.next().ok_or("!gpio needs <pin> <0|1>")?;
            let level = it.next().ok_or("!gpio needs <pin> <0|1>")?;
            if it.next().is_some() {
                return Err("!gpio takes <pin> <0|1>".to_string());
            }
            let high = match level {
                "0" => false,
                "1" => true,
                _ => return Err(format!("bad level {level:?}, expected 0 or 1")),
            };
            Ok(Some(Command::Gpio {
                pin: number(pin)?,
                high,
            }))
        }
        "adc" => {
            let usage = "!adc needs <pin> <0..4095>";
            let mut it = args.split_whitespace();
            let (pin, value) = (it.next().ok_or(usage)?, it.next().ok_or(usage)?);
            if it.next().is_some() {
                return Err(usage.to_string());
            }
            Ok(Some(Command::Adc {
                pin: number(pin)?,
                value: number(value)?,
            }))
        }
        "i2c" => {
            let usage = "!i2c needs <bus> <reg> <value>";
            let mut it = args.split_whitespace();
            let (bus, reg, value) = (
                it.next().ok_or(usage)?,
                it.next().ok_or(usage)?,
                it.next().ok_or(usage)?,
            );
            if it.next().is_some() {
                return Err(usage.to_string());
            }
            Ok(Some(Command::I2c {
                bus: byte(bus)?,
                reg: byte(reg)?,
                value: byte(value)?,
            }))
        }
        "req" => {
            let usage = "!req needs <key> [<hex>]";
            let mut it = args.split_whitespace();
            let key = it.next().ok_or(usage)?;
            Key::new(key).map_err(|e| format!("bad key {key:?}: {e:?}"))?;
            let body = it.next().map(hex).transpose()?.unwrap_or_default();
            if it.next().is_some() {
                return Err(usage.to_string());
            }
            Ok(Some(Command::Req {
                key: key.to_string(),
                body,
            }))
        }
        "link" => {
            let usage = "!link needs <0|1> <key> [<text>]";
            let (n, rest) = args.split_once(' ').ok_or(usage)?;
            let link = match n {
                "0" => 0,
                "1" => 1,
                _ => return Err(usage.to_string()),
            };
            let (key, data) = rest.split_once(' ').unwrap_or((rest, ""));
            Key::new(key).map_err(|e| format!("bad key {key:?}: {e:?}"))?;
            Ok(Some(Command::Link {
                link,
                key: key.to_string(),
                data: data.as_bytes().to_vec(),
            }))
        }
        "uart" if !args.is_empty() => Ok(Some(Command::Uart(args.as_bytes().to_vec()))),
        "uart" => Err("!uart needs <text>".to_string()),
        other => Err(format!("unknown command !{other}")),
    }
}

/// Splits a stdin line into a key and its text payload. Blank lines yield
/// `Ok(None)`; the payload is everything after the first space (may be empty).
pub fn parse_line(line: &str) -> Result<Option<(Key<'_>, &[u8])>, String> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.trim().is_empty() {
        return Ok(None);
    }
    let (key, text) = line.split_once(' ').unwrap_or((line, ""));
    let key = Key::new(key).map_err(|e| format!("bad key {key:?}: {e:?}"))?;
    Ok(Some((key, text.as_bytes())))
}

/// Longest SPI transmit buffer [`render_spi`] prints in full.
pub const SPI_RENDER_MAX: usize = 32;

/// Leading bytes [`render_spi`] prints of a longer buffer.
pub const SPI_RENDER_HEAD: usize = 16;

/// Renders an SPI transmit buffer: up to [`SPI_RENDER_MAX`] bytes like
/// [`render`]; a longer one as its first [`SPI_RENDER_HEAD`] bytes in hex
/// followed by `…` (e.g. `0x2c00…`), so streaming large transfers keeps
/// the event lines short.
pub fn render_spi(tx: &[u8]) -> String {
    match tx.get(..SPI_RENDER_HEAD) {
        Some(head) if tx.len() > SPI_RENDER_MAX => {
            let mut out = head.iter().fold(String::from("0x"), |mut out, b| {
                let _ = write!(out, "{b:02x}");
                out
            });
            out.push('…');
            out
        }
        _ => render(tx),
    }
}

/// Renders message bytes: as text when printable UTF-8, otherwise hex.
pub fn render(data: &[u8]) -> String {
    match std::str::from_utf8(data) {
        Ok(s) if !s.chars().any(char::is_control) => s.to_string(),
        _ => data.iter().fold(String::from("0x"), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        }),
    }
}

/// How a simulated pin is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Unused,
    Output(bool),
    Input(Pull),
}

/// Number of simulated GPIO pins; higher pins are `Unsupported`.
///
/// 144 covers every board the payloads target: the ESP32 parts (up to 48
/// GPIOs) and STM32F4 boards numbered `port * 16 + n` for ports A–I
/// (PE0 = 64, PI15 = 143).
pub const PINS: usize = 144;

/// In-memory board. The shell moves the clock with
/// [`SimDevice::advance_to`] before each call and drains
/// [`SimDevice::events`] after it.
pub struct SimDevice {
    /// Event lines produced since the last drain.
    pub events: Vec<String>,
    /// Name printed after the timestamp (`--peer` runs label both boards).
    label: Option<String>,
    /// Publications not yet handed to the shell.
    outbox: Vec<(String, Vec<u8>)>,
    routes: Routes,
    panel: Panel,
    /// D/C pin for payload SPI transfers on bus 0 to reach the panel.
    panel_dc: Option<u8>,
    now_us: u64,
    pins: [Mode; PINS],
    /// Level driven from outside (`!gpio`); overrides the pull when set.
    external: [Option<bool>; PINS],
    edges: [Edge; PINS],
    queue: EventQueue<MAX_EVENTS>,
    timers: Timers,
    spi: Spi,
    uart: Uart,
    pwm: Pwm,
    adc: Adc,
    i2c: I2c,
    /// What `node_id` returns.
    node: SenderId,
    /// ABI 6 forwarding rules between links 0 and 1.
    bridges: BridgeTable,
    strips: LedStrips,
}

impl Default for SimDevice {
    fn default() -> Self {
        SimDevice::new(None)
    }
}

impl SimDevice {
    /// A board whose SPI device returns `spi_pattern` (repeated) instead of
    /// looping back.
    pub fn new(spi_pattern: Option<Vec<u8>>) -> Self {
        SimDevice {
            events: Vec::new(),
            label: None,
            outbox: Vec::new(),
            routes: Routes::default(),
            panel: Panel::new(),
            panel_dc: None,
            now_us: 0,
            pins: [Mode::Unused; PINS],
            external: [None; PINS],
            edges: [Edge::Off; PINS],
            queue: EventQueue::new(),
            timers: Timers::default(),
            spi: Spi::new(spi_pattern),
            uart: Uart::default(),
            pwm: Pwm::default(),
            adc: Adc::default(),
            i2c: I2c::default(),
            node: DEFAULT_NODE,
            bridges: BridgeTable::new(),
            strips: LedStrips::default(),
        }
    }

    /// The same board with node id `node` (ABI 5 `node_id`).
    pub fn with_node(self, node: SenderId) -> Self {
        SimDevice { node, ..self }
    }

    /// The same board with event lines labelled `label`.
    pub fn with_label(self, label: &str) -> Self {
        SimDevice {
            label: Some(label.to_string()),
            ..self
        }
    }

    /// The same board with the panel also on the payload's SPI bus 0,
    /// `pin` being its D/C line (`--panel-dc`); see
    /// [`SimDevice::spi_transfer`](Device::spi_transfer).
    pub fn with_panel_dc(self, pin: u8) -> Self {
        SimDevice {
            panel_dc: Some(pin),
            ..self
        }
    }

    /// The D/C level for a payload transfer on `bus`: `Some` only for bus
    /// 0 on a board with a panel D/C pin that is configured as an output.
    fn panel_level(&self, bus: u8) -> Option<bool> {
        let pin = self.panel_dc.filter(|_| bus == 0)?;
        match self.pins.get(usize::from(pin))? {
            Mode::Output(level) => Some(*level),
            _ => None,
        }
    }

    /// Moves the clock to `now_us` (never backwards), queues every timer
    /// event due by then, and publishes the source-route frames due by
    /// then.
    pub fn advance_to(&mut self, now_us: u64) {
        self.now_us = self.now_us.max(now_us);
        for event in self.timers.fire(self.now_us) {
            self.queue.push(event);
        }
        for frame in self.routes.due_frames(self.now_us) {
            let skipped = if frame.skipped > 0 {
                format!(", {} skipped", frame.skipped)
            } else {
                String::new()
            };
            self.event(format!(
                "route{} frame {} -> {} ({} chunks{skipped})",
                frame.handle,
                frame.number,
                frame.key,
                frame.chunks.len()
            ));
            for chunk in frame.chunks {
                self.outbox.push((frame.key.clone(), chunk));
            }
            self.route_event(EventKind::RouteFrames, frame.handle, 1);
            if frame.skipped > 0 {
                let n = i32::try_from(frame.skipped).unwrap_or(i32::MAX);
                self.route_event(EventKind::RouteDropped, frame.handle, n);
            }
        }
        for batch in self.routes.due_batches(self.now_us) {
            let skipped = if batch.skipped > 0 {
                format!(", {} skipped", batch.skipped)
            } else {
                String::new()
            };
            self.event(format!(
                "route{} batch {} -> {} ({} B{skipped})",
                batch.handle,
                batch.number,
                batch.key,
                batch.data.len()
            ));
            self.outbox.push((batch.key, batch.data));
            self.route_event(EventKind::RouteFrames, batch.handle, 1);
            if batch.skipped > 0 {
                let n = i32::try_from(batch.skipped).unwrap_or(i32::MAX);
                self.route_event(EventKind::RouteDropped, batch.handle, n);
            }
        }
    }

    /// When the next timer is due, in microseconds.
    #[cfg(test)]
    pub fn next_timer_us(&self) -> Option<u64> {
        self.timers.next_due()
    }

    /// When the next timer or source-route frame is due, in microseconds.
    pub fn next_due_us(&self) -> Option<u64> {
        [self.timers.next_due(), self.routes.next_due()]
            .into_iter()
            .flatten()
            .min()
    }

    /// The publications (key, data) made since the last call, oldest first.
    pub fn take_outbox(&mut self) -> Vec<(String, Vec<u8>)> {
        std::mem::take(&mut self.outbox)
    }

    /// The virtual panel sink routes draw on.
    pub fn panel(&self) -> &Panel {
        &self.panel
    }

    /// The OV2640 model's state once a payload has written to it: one line
    /// with its write and soft-reset counts, then one per bank with the
    /// registers that differ from their defaults (`reg=value` in hex).
    /// Empty if nothing was written.
    pub fn sensor_summary(&self) -> Vec<String> {
        let cam = self.i2c.ov2640();
        if cam.writes() == 0 {
            return Vec::new();
        }
        let regs = |bank| {
            cam.changed(bank)
                .iter()
                .map(|(r, v)| format!(" {r:02x}={v:02x}"))
                .collect::<String>()
        };
        vec![
            format!("ov2640 writes {} resets {}", cam.writes(), cam.resets()),
            format!("ov2640 dsp{}", regs(periph::ov2640::Bank::Dsp)),
            format!("ov2640 sensor{}", regs(periph::ov2640::Bank::Sensor)),
        ]
    }

    /// One line per open LED strip with the colour each LED last received:
    /// `ledstrip<h> pin <p>: #rrggbb ...`, nearest the pin first.
    pub fn ledstrip_summary(&self) -> Vec<String> {
        self.strips
            .iter()
            .map(|(h, spec, grb)| format!("ledstrip{h} pin {}: {}", spec.pin, render_rgb(grb)))
            .collect()
    }

    /// The G, R, B bytes every LED of strip `handle` last received.
    #[cfg(test)]
    pub fn ledstrip_colours(&self, handle: u8) -> Option<&[u8]> {
        self.strips.colours(handle)
    }

    /// One line per running route with its counters.
    pub fn route_summary(&self) -> Vec<String> {
        self.routes
            .iter()
            .map(|(h, r)| {
                let (kind, key) = match r {
                    Route::Source(s) => ("source", &s.key),
                    Route::Samples(s) => ("samples", &s.key),
                    Route::Sink(s) => ("sink", &s.key),
                };
                let s = self.routes.stats(h).unwrap_or_default();
                format!(
                    "route{h} {kind} {key}: frames {} dropped {} chunks {} chunks dropped {}",
                    s.frames, s.frames_dropped, s.chunks, s.chunks_dropped
                )
            })
            .collect()
    }

    /// Offers a received message to the sink routes. Returns `true` if a
    /// sink route consumed it (then it must not reach `on_message`):
    /// a frame start sends the preamble, then forwarded data goes to the
    /// panel with D/C high; completed and abandoned frames raise route
    /// events and print one line each.
    pub fn route_receive(&mut self, key: &str, data: &[u8]) -> bool {
        let Some((handle, sink)) = self.routes.sink_for(key) else {
            return false;
        };
        let before = sink.sink;
        let preamble = sink.cfg.preamble;
        let (step, forwarded) = sink.receive(data);
        let after = sink.sink;
        if step.action == Action::StartFrame {
            for segment in preamble.segments() {
                self.panel.write(segment.dc, segment.bytes);
            }
        }
        self.panel.write(true, forwarded);
        if step.aborted {
            if let Sink::Receiving { seq, .. } = before {
                self.event(format!("route{handle} frame {seq} dropped"));
            }
            self.route_event(EventKind::RouteDropped, handle, 1);
        }
        if step.completed {
            if let Sink::Idle { last: Some(seq) } = after {
                self.event(format!("route{handle} frame {seq} drawn"));
            }
            self.route_event(EventKind::RouteFrames, handle, 1);
        }
        true
    }

    /// A publication arriving on `link` (ABI 6): forwards it on every
    /// destination link a bridge rule names, printing `link<n> tx <key>
    /// <payload>` for each, and counts it on the matching rules. Returns
    /// the destination link mask.
    pub fn link_receive(&mut self, link: u8, key: Key<'_>, data: &[u8]) -> u8 {
        let f = self.bridges.route(link, key);
        for dst in 0..8u8 {
            if f.links & (1 << dst) != 0 {
                self.event(format!("link{dst} tx {key} {}", render(data)));
            }
        }
        self.bridges.account(f, f.links);
        f.links
    }

    fn route_event(&mut self, kind: EventKind, handle: u8, value: i32) {
        self.queue.push(Event {
            kind,
            source: i32::from(handle),
            value,
            time_us: self.now_us as u32,
        });
    }

    /// Completes the SPI and UART transfers started earlier, queueing their
    /// `DmaDone` events.
    pub fn complete_dma(&mut self) {
        let now = self.now_us as u32;
        for event in [self.spi.complete(now), self.uart.complete(now)]
            .into_iter()
            .flatten()
        {
            self.queue.push(event);
        }
    }

    /// The oldest queued event.
    pub fn pop_event(&mut self) -> Option<Event> {
        self.queue.pop()
    }

    /// Whether events are queued or a transfer awaits completion.
    pub fn busy(&self) -> bool {
        !self.queue.is_empty() || self.spi.in_flight() || self.uart.in_flight()
    }

    /// Applies a stdin command: `!gpio` drives an input and raises an edge
    /// event when it matches the pin's interrupt setting; `!uart` buffers
    /// received bytes and raises a `UartRx` event; `!adc` sets the value an
    /// analog pin reads; `!i2c` presets a register of a bus's I2C register
    /// device.
    pub fn apply(&mut self, command: Command) -> Result<(), String> {
        match command {
            Command::Gpio { pin, high } => {
                let i = usize::from(pin);
                let before = self.input_level(pin);
                let slot = self
                    .external
                    .get_mut(i)
                    .ok_or_else(|| format!("no pin {pin}"))?;
                *slot = Some(high);
                self.event(format!("gpio {pin} <- {}", if high { 1 } else { 0 }));
                let edge = self.edges.get(i).copied().unwrap_or(Edge::Off);
                if before != Some(high) && edge.matches(high) {
                    self.queue.push(Event {
                        kind: EventKind::Gpio,
                        source: i32::from(pin),
                        value: i32::from(high),
                        time_us: self.now_us as u32,
                    });
                }
                Ok(())
            }
            Command::Uart(bytes) => {
                let event = self.uart.receive(&bytes, self.now_us as u32)?;
                self.event(format!("uart1 rx {}", render(&bytes)));
                self.queue.push(event);
                Ok(())
            }
            Command::Adc { pin, value } => {
                self.adc.set(pin, value)?;
                self.event(format!("adc {pin} <- {value}"));
                Ok(())
            }
            Command::Req { key, .. } => Err(format!("!req {key}: requests go to the payload")),
            Command::Link { key, .. } => Err(format!("!link {key}: arrivals go through the shell")),
            Command::I2c { bus, reg, value } => {
                self.i2c.preset(bus, reg, value)?;
                self.event(format!(
                    "i2c{bus} {:#04x} reg {reg:#04x} <- {value:#04x}",
                    periph::I2C_DEVICE_ADDR
                ));
                Ok(())
            }
        }
    }

    /// The level an input pin reads: the external level, else its pull.
    fn input_level(&self, pin: u8) -> Option<bool> {
        let i = usize::from(pin);
        match self.pins.get(i)? {
            Mode::Input(pull) => Some(
                self.external
                    .get(i)
                    .copied()
                    .flatten()
                    .unwrap_or(*pull == Pull::Up),
            ),
            _ => None,
        }
    }

    fn pin(&mut self, pin: u8) -> Result<&mut Mode, AbiError> {
        self.pins
            .get_mut(usize::from(pin))
            .ok_or(AbiError::Unsupported)
    }

    fn set_edge(&mut self, pin: u8, edge: Edge) {
        if let Some(e) = self.edges.get_mut(usize::from(pin)) {
            *e = edge;
        }
        if edge == Edge::Off {
            self.queue.purge(EventKind::Gpio, i32::from(pin));
        }
    }

    /// Records a printable event line stamped with the current time (and
    /// the board's label, if any).
    pub fn note(&mut self, line: String) {
        let ms = self.now_us / 1000;
        self.events.push(match &self.label {
            Some(label) => format!("[{ms:>6} ms] {label}: {line}"),
            None => format!("[{ms:>6} ms] {line}"),
        });
    }

    /// `Busy` if a sink route owns `pin` as its D/C pin,
    /// `InvalidArgument` if an LED strip drives it.
    fn pin_free(&self, pin: u8) -> Result<(), AbiError> {
        if self.routes.owns_pin(pin) {
            Err(AbiError::Busy)
        } else {
            self.strip_free(pin)
        }
    }

    /// `InvalidArgument` if an open LED strip drives `pin`.
    fn strip_free(&self, pin: u8) -> Result<(), AbiError> {
        if self.strips.owns_pin(pin) {
            Err(AbiError::InvalidArgument)
        } else {
            Ok(())
        }
    }

    fn event(&mut self, line: String) {
        self.note(line);
    }
}

impl Device for SimDevice {
    fn log(&mut self, line: &str) {
        self.event(format!("log {line}"));
    }

    fn publish(&mut self, key: Key<'_>, data: &[u8]) -> Result<(), AbiError> {
        self.event(format!("publish {key} {}", render(data)));
        self.outbox.push((key.as_str().to_string(), data.to_vec()));
        Ok(())
    }

    fn now_ms(&mut self) -> u32 {
        (self.now_us / 1000) as u32
    }

    fn gpio_output(&mut self, pin: u8) -> Result<(), AbiError> {
        self.pin_free(pin)?;
        *self.pin(pin)? = Mode::Output(false);
        self.set_edge(pin, Edge::Off);
        self.event(format!("gpio {pin} output"));
        Ok(())
    }

    fn gpio_input(&mut self, pin: u8, pull: Pull) -> Result<(), AbiError> {
        self.pin_free(pin)?;
        *self.pin(pin)? = Mode::Input(pull);
        self.event(format!("gpio {pin} input {pull:?}"));
        Ok(())
    }

    fn gpio_write(&mut self, pin: u8, high: bool) -> Result<(), AbiError> {
        self.pin_free(pin)?;
        let mode = self.pin(pin)?;
        if !matches!(mode, Mode::Output(_)) {
            return Err(AbiError::InvalidArgument);
        }
        *mode = Mode::Output(high);
        self.event(format!(
            "gpio {pin} = {}",
            if high { "high" } else { "low" }
        ));
        Ok(())
    }

    /// Outputs read back their level; inputs read the level set by `!gpio`,
    /// or their pull (up = high) until one is set.
    fn gpio_read(&mut self, pin: u8) -> Result<bool, AbiError> {
        self.strip_free(pin)?;
        match *self.pin(pin)? {
            Mode::Output(level) => Ok(level),
            Mode::Input(_) => self.input_level(pin).ok_or(AbiError::InvalidArgument),
            Mode::Unused => Err(AbiError::InvalidArgument),
        }
    }

    fn now_us(&mut self) -> u32 {
        self.now_us as u32
    }

    fn irq_overflow(&mut self) -> u32 {
        self.queue.take_overflow()
    }

    /// Only input pins take interrupts; [`Edge::Off`] purges pending edges.
    fn gpio_irq(&mut self, pin: u8, edge: Edge) -> Result<(), AbiError> {
        self.strip_free(pin)?;
        if !matches!(*self.pin(pin)?, Mode::Input(_)) {
            return Err(AbiError::InvalidArgument);
        }
        self.set_edge(pin, edge);
        self.event(format!("gpio {pin} irq {edge:?}"));
        Ok(())
    }

    /// (Re)starting a timer purges its pending events.
    fn timer_start(&mut self, spec: TimerSpec) -> Result<(), AbiError> {
        self.timers.start(spec, self.now_us)?;
        self.queue.purge(EventKind::Timer, i32::from(spec.id));
        Ok(())
    }

    fn timer_stop(&mut self, id: u8) -> Result<(), AbiError> {
        self.timers.stop(id)?;
        self.queue.purge(EventKind::Timer, i32::from(id));
        Ok(())
    }

    fn spi_open(&mut self, cfg: SpiConfig) -> Result<(), AbiError> {
        self.spi.open(cfg);
        self.event(format!(
            "spi{} open {} kHz mode {}",
            cfg.bus, cfg.freq_khz, cfg.mode
        ));
        Ok(())
    }

    /// `Busy` while a sink route owns the bus. Prints
    /// `spi<bus> tx <bytes> (<len> bytes)`, the bytes shortened by
    /// [`render_spi`] past [`SPI_RENDER_MAX`].
    ///
    /// With a panel D/C pin ([`SimDevice::with_panel_dc`]), an accepted
    /// transfer on bus 0 also goes to the panel: the `len` clocked bytes
    /// (`tx` padded with `0x00`, as the bus sends them) at the pin's
    /// current output level (low = command, high = data). If the pin is
    /// not configured as a GPIO output, the panel is not fed, since its
    /// D/C line would be undriven.
    fn spi_transfer(&mut self, bus: u8, tx: &[u8], len: usize) -> Result<(), AbiError> {
        if self.routes.owns_bus(bus) {
            return Err(AbiError::Busy);
        }
        self.spi.transfer(bus, tx, len)?;
        if let Some(level) = self.panel_level(bus) {
            let clocked: Vec<u8> = tx
                .iter()
                .copied()
                .chain(std::iter::repeat(0))
                .take(len)
                .collect();
            self.panel.write(level, &clocked);
        }
        self.event(format!("spi{bus} tx {} ({len} bytes)", render_spi(tx)));
        Ok(())
    }

    /// SPI drains the last completed transfer; UART TX has no receive data.
    fn dma_read(&mut self, channel: DmaChannel, out: &mut [u8]) -> Result<usize, AbiError> {
        match channel {
            DmaChannel::Spi0 => self.spi.read(out),
            DmaChannel::Uart1Tx => Ok(0),
        }
    }

    fn uart_open(&mut self, cfg: UartConfig) -> Result<(), AbiError> {
        self.uart.open(cfg);
        self.event(format!("uart{} open {} baud", cfg.port, cfg.baud));
        Ok(())
    }

    fn uart_write(&mut self, port: u8, data: &[u8]) -> Result<(), AbiError> {
        self.uart.write(port, data)?;
        self.event(format!("uart{port} tx {}", render(data)));
        Ok(())
    }

    fn uart_read(&mut self, port: u8, out: &mut [u8]) -> Result<usize, AbiError> {
        self.uart.read(port, out)
    }

    fn pwm_open(&mut self, spec: PwmSpec) -> Result<(), AbiError> {
        self.pwm.open(spec)?;
        self.event(format!("pwm{} open {} Hz", spec.timer, spec.freq_hz));
        Ok(())
    }

    fn pwm_set(&mut self, timer: u8, channel: u8, duty: u16) -> Result<(), AbiError> {
        self.pwm.set(timer, channel, duty)?;
        self.event(format!("pwm{timer}.{channel} duty {duty}"));
        Ok(())
    }

    fn pwm_stop(&mut self, timer: u8) -> Result<(), AbiError> {
        self.pwm.stop(timer)?;
        self.event(format!("pwm{timer} stop"));
        Ok(())
    }

    /// Reads are silent (a payload may poll every tick).
    fn adc_read(&mut self, pin: u8) -> Result<u16, AbiError> {
        self.adc.read(pin)
    }

    fn i2c_open(&mut self, cfg: I2cConfig) -> Result<(), AbiError> {
        self.i2c.open(cfg)?;
        self.event(format!("i2c{} open {} Hz", cfg.bus, cfg.freq_hz));
        Ok(())
    }

    fn i2c_transfer(
        &mut self,
        bus: u8,
        addr: u8,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), AbiError> {
        let result = self.i2c.transfer(bus, addr, tx, rx);
        let shown = |b: &[u8]| {
            if b.is_empty() {
                "-".to_string()
            } else {
                render(b)
            }
        };
        let outcome = match result {
            Ok(()) => format!("r {}", shown(rx)),
            Err(e) => format!("{e:?}"),
        };
        self.event(format!("i2c{bus} {addr:#04x} w {} {outcome}", shown(tx)));
        result
    }

    /// Only the test pattern; the camera is `Unsupported` (the OV2640
    /// model has registers but no image sensor). RGB565 configs
    /// stream the generated pattern, JPEG configs the baked 240×240 or
    /// 120×120 frames (other JPEG sizes are `InvalidArgument`). The first
    /// frame is due one period from now.
    fn route_source(
        &mut self,
        source: Source,
        key: Key<'_>,
        cfg: SourceConfig,
    ) -> Result<u8, AbiError> {
        if source != Source::TestPattern {
            return Err(AbiError::Unsupported);
        }
        let frames = FrameSource::test_pattern(&cfg)?;
        let handle = self.routes.add(Route::Source(SourceRoute {
            key: key.as_str().to_string(),
            cfg,
            source: frames,
            frame: 0,
            due_us: self.now_us + u64::from(cfg.period_ms) * 1000,
            stats: Default::default(),
        }))?;
        self.event(format!(
            "route{handle} source {:?} {}x{} {:?} every {} ms on {key} ({} B chunks)",
            source.kind(),
            cfg.width,
            cfg.height,
            cfg.format,
            cfg.period_ms,
            cfg.chunk_data
        ));
        Ok(handle)
    }

    /// The fake IMU and microphone (SC6) of
    /// [`middleware::stream::samples::fake`], every config the ABI allows;
    /// the first batch is due when its last unit has been taken.
    fn route_samples(&mut self, source: SampleSource, key: Key<'_>) -> Result<u8, AbiError> {
        let handle = self.routes.add(Route::Samples(SampleRoute {
            key: key.as_str().to_string(),
            fake: middleware::stream::samples::fake::FakeRoute::new(source, self.now_us),
            stats: Default::default(),
        }))?;
        self.event(format!(
            "route{handle} source {:?} {} per batch every {} us on {key}",
            source.kind(),
            source.samples(),
            source.period_us()
        ));
        Ok(handle)
    }

    /// The fake IMU sits at the FXOS8700CQ's address and the fake
    /// microphone's codec at the WM8960's, both on bus 0, as on the
    /// RT1050-EVKB: a payload's transfer to them is `Busy` while their
    /// route runs.
    fn sample_device(&self, source: &SampleSource) -> Option<I2cDevice> {
        Some(match source {
            SampleSource::Imu(_) => I2cDevice {
                bus: 0,
                addr: FAKE_IMU_ADDR,
            },
            SampleSource::Microphone(_) => I2cDevice {
                bus: 0,
                addr: FAKE_CODEC_ADDR,
            },
        })
    }

    /// `Busy` unless `bus` is open and no other sink owns it; `Unsupported`
    /// for a D/C pin past [`PINS`]. The D/C pin becomes an output.
    fn route_sink(&mut self, key: Key<'_>, bus: u8, cfg: &SinkConfig) -> Result<u8, AbiError> {
        if !self.spi.is_open(bus) || self.routes.owns_bus(bus) || self.spi.in_flight() {
            return Err(AbiError::Busy);
        }
        self.pin_free(cfg.dc_pin)?;
        *self.pin(cfg.dc_pin)? = Mode::Output(true);
        self.set_edge(cfg.dc_pin, Edge::Off);
        let handle = self.routes.add(Route::Sink(SinkRoute {
            key: key.as_str().to_string(),
            bus,
            cfg: *cfg,
            sink: Sink::new(),
            stats: Default::default(),
        }))?;
        self.event(format!(
            "route{handle} sink {key} -> spi{bus} dc {} ({} B frames, {} B preamble)",
            cfg.dc_pin,
            cfg.frame_len,
            cfg.preamble.byte_len()
        ));
        Ok(handle)
    }

    fn route_stop(&mut self, handle: u8) -> Result<(), AbiError> {
        if bridge::handle_index(handle).is_some() {
            self.bridges.remove(handle)?;
            self.event(format!("bridge{handle} stop"));
            return Ok(());
        }
        self.routes.stop(handle)?;
        for kind in [
            EventKind::RouteFrames,
            EventKind::RouteDropped,
            EventKind::RouteStopped,
        ] {
            self.queue.purge(kind, i32::from(handle));
        }
        self.event(format!("route{handle} stop"));
        Ok(())
    }

    fn route_stat(&mut self, handle: u8, stat: RouteStat) -> Result<u32, AbiError> {
        if bridge::handle_index(handle).is_some() {
            let s = self.bridges.get(handle).ok_or(AbiError::Busy)?.stats;
            return Ok(match stat {
                RouteStat::Frames | RouteStat::Chunks => s.forwarded,
                RouteStat::FramesDropped | RouteStat::ChunksDropped => s.dropped,
            });
        }
        Ok(stat.of(&self.routes.stats(handle)?))
    }

    fn route_bridge(&mut self, b: &Bridge<'_>) -> Result<u8, AbiError> {
        if b.src > 1 || b.dst > 1 {
            return Err(AbiError::Unsupported);
        }
        let handle = self.bridges.add(b)?;
        let key = match b.filter {
            middleware::Filter::Exact(k) => k.as_str().to_string(),
            middleware::Filter::Prefix(k) => format!("{k}/**"),
        };
        self.event(format!(
            "bridge{handle} link{} {key} -> link{}",
            b.src, b.dst
        ));
        Ok(handle)
    }

    fn serve(&mut self, key: Key<'_>) -> Result<(), AbiError> {
        self.event(format!("serve {key}"));
        Ok(())
    }

    fn node_id(&mut self) -> Result<SenderId, AbiError> {
        Ok(self.node)
    }

    /// ABI 10: the bytes `sys/manifest` replies with, for this node.
    fn manifest(&mut self, out: &mut [u8]) -> Result<usize, AbiError> {
        MANIFEST
            .with_node(self.node)
            .encode(out)
            .ok_or(AbiError::NoResources)
    }

    /// The pin is checked like [`Device::gpio_output`], except that a sink
    /// route's D/C pin is `InvalidArgument`; reopening a strip's own pin
    /// resizes it. The pin stops being plain GPIO (its mode becomes unused
    /// and its interrupt off). Prints
    /// `ledstrip<h> open pin <p> <n> leds`.
    fn ledstrip_open(&mut self, spec: LedStripSpec) -> Result<u8, AbiError> {
        self.pin(spec.pin)?;
        if self.routes.owns_pin(spec.pin) {
            return Err(AbiError::InvalidArgument);
        }
        let handle = self.strips.open(spec)?;
        *self.pin(spec.pin)? = Mode::Unused;
        self.set_edge(spec.pin, Edge::Off);
        self.event(format!(
            "ledstrip{handle} open pin {} {} leds",
            spec.pin,
            spec.count.get()
        ));
        Ok(handle)
    }

    /// Records the frame and prints `ledstrip<h> <#rrggbb> ...`, one colour
    /// per LED written (RGB order, converted from the G, R, B wire bytes).
    fn ledstrip_write(&mut self, handle: u8, grb: &[u8]) -> Result<(), AbiError> {
        self.strips.write(handle, grb)?;
        self.event(format!("ledstrip{handle} {}", render_rgb(grb)));
        Ok(())
    }

    /// Frees the handle and returns the pin to idle; prints
    /// `ledstrip<h> close`.
    fn ledstrip_close(&mut self, handle: u8) -> Result<(), AbiError> {
        let pin = self.strips.close(handle)?;
        *self.pin(pin)? = Mode::Unused;
        self.event(format!("ledstrip{handle} close"));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_host::CameraPins;

    /// The SC6 fixture shared with the browser simulator's tests.
    const SENSOR_STREAM: &str = include_str!("../../../web/test/fixtures/sensor_stream.wat");

    fn i32_at(data: &[u8]) -> Vec<i32> {
        data.as_chunks::<4>()
            .0
            .iter()
            .map(|&b| i32::from_le_bytes(b))
            .collect()
    }

    /// MF3: the manifest lists what `SimDevice` accepts: every listed
    /// sample config starts a route, the buses it lists open and the next
    /// one does not, the camera and a third link are refused.
    #[test]
    fn mf3_the_manifest_agrees_with_the_simulated_board() {
        use middleware::wasm_abi::bridge::Bridge;
        use middleware::wasm_abi::route::{
            AudioMode, IMU_RANGES_G, IMU_RATES_HZ, ImuConfig, MIC_RATES_HZ, MicConfig, SourceKind,
        };
        let m = MANIFEST;
        let key = Key::from_static("s");
        for rate in IMU_RATES_HZ {
            for range in IMU_RANGES_G {
                let cfg = ImuConfig::new(rate, range, true, 10).unwrap();
                assert!(m.imu.unwrap().accepts(&cfg));
                assert!(
                    SimDevice::new(None)
                        .route_samples(SampleSource::Imu(cfg), key)
                        .is_ok()
                );
            }
        }
        for rate in MIC_RATES_HZ {
            let cfg = MicConfig::new(rate, 30, AudioMode::Levels, 4, 1024).unwrap();
            assert!(m.mic.unwrap().accepts(&cfg));
            assert!(
                SimDevice::new(None)
                    .route_samples(SampleSource::Microphone(cfg), key)
                    .is_ok()
            );
        }
        let mut d = SimDevice::new(None);
        let buses = m.i2c.unwrap().buses;
        for bus in 0..buses {
            assert!(
                d.i2c_open(I2cConfig {
                    bus,
                    freq_hz: 100_000
                })
                .is_ok()
            );
        }
        assert!(
            d.i2c_open(I2cConfig {
                bus: buses,
                freq_hz: 100_000
            })
            .is_err()
        );
        let frames = m.frames.unwrap();
        assert!(!frames.has(SourceKind::Camera));
        let cfg = SourceConfig::parse(&[8, 0, 8, 0, 0, 0, 100, 0, 64, 0]).unwrap();
        assert!(frames.accepts(SourceKind::TestPattern, &cfg));
        assert!(d.route_source(Source::TestPattern, key, cfg).is_ok());
        assert_eq!(
            d.route_source(Source::Camera(CameraPins::AI_THINKER), key, cfg),
            Err(AbiError::Unsupported)
        );
        let links = m.links().len() as u8;
        let filter = middleware::Filter::Exact(key);
        assert!(
            d.route_bridge(&Bridge {
                src: 0,
                dst: links - 1,
                filter
            })
            .is_ok()
        );
        assert!(
            d.route_bridge(&Bridge {
                src: 0,
                dst: links,
                filter
            })
            .is_err()
        );
        assert_eq!(
            m.caps(),
            middleware::loader::Caps::SERVE
                .with(middleware::loader::Caps::BRIDGE)
                .with(middleware::loader::Caps::SOURCE_IMU)
                .with(middleware::loader::Caps::SOURCE_MICROPHONE)
        );
    }

    #[test]
    fn sc6_a_payload_streams_the_fake_imu_and_microphone() {
        use middleware::stream::samples::{self, Gap, SensorKind, fake};
        let wasm = wat::parse_str(SENSOR_STREAM).unwrap();
        let mut p =
            wasm_host::Payload::load(&wasm, SimDevice::new(None), Limits::default()).unwrap();
        let mut published = p.device().take_outbox();
        for ms in (10..=1000).step_by(10) {
            p.device().advance_to(ms * 1000);
            while let Some(e) = p.device().pop_event() {
                p.dispatch(e).unwrap();
            }
            published.extend(p.device().take_outbox());
        }
        let on = |key: &str| -> Vec<Vec<u8>> {
            published
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, d)| d.clone())
                .collect()
        };
        assert_eq!(
            on("app/started")
                .iter()
                .map(|d| i32_at(d))
                .collect::<Vec<_>>(),
            [vec![0, 1]]
        );
        // Both routes publish every 100 ms; the sixth RouteFrames (at 300
        // ms, three per route) stops the IMU.
        assert_eq!(
            on("app/stopped")
                .iter()
                .map(|d| i32_at(d))
                .collect::<Vec<_>>(),
            [vec![0]]
        );
        let imu: Vec<_> = on("app/imu")
            .iter()
            .map(|d| samples::decode(d).unwrap().header)
            .collect();
        assert_eq!(imu.len(), 3, "stopped after three batches");
        for (n, h) in imu.iter().enumerate() {
            assert_eq!(
                (h.kind, h.channels, h.count, h.rate_hz),
                (SensorKind::Imu, 3, 5, 50)
            );
            assert_eq!(
                (h.first_index, h.timestamp_us),
                (5 * n as u64, 100_000 * n as u64)
            );
        }
        assert_eq!(samples::gap(&imu[0], &imu[1]), Gap::None);
        let first = on("app/imu")[0].clone();
        let b = samples::decode(&first).unwrap();
        assert!(
            b.i16_values()
                .take(3)
                .eq(fake::imu_sample(0, 50, 2).into_iter().take(3))
        );
        let mic = on("app/mic");
        assert_eq!(mic.len(), 10, "the microphone keeps streaming");
        let last = samples::decode(mic.last().unwrap()).unwrap();
        assert_eq!(
            (last.header.kind, last.header.first_index),
            (SensorKind::Microphone, 18)
        );
        assert!(
            last.levels()
                .all(|(rms, peak)| rms > 10_000 && peak > 16_000)
        );
        // The fake IMU sits where the EVKB's FXOS8700CQ does.
        assert_eq!(
            p.device().sample_device(&SampleSource::Imu(
                wasm_host::ImuConfig::new(50, 2, false, 5).unwrap()
            )),
            Some(I2cDevice {
                bus: 0,
                addr: FAKE_IMU_ADDR
            })
        );
    }

    #[test]
    fn abi5_req_commands_node_option_and_reply_lines() {
        assert_eq!(
            parse_command("!req unit/x/phase/A.B 0101000000000000"),
            Ok(Some(Command::Req {
                key: "unit/x/phase/A.B".to_string(),
                body: vec![1, 1, 0, 0, 0, 0, 0, 0]
            }))
        );
        assert_eq!(
            parse_command("!req a/b"),
            Ok(Some(Command::Req {
                key: "a/b".to_string(),
                body: vec![]
            }))
        );
        assert!(parse_command("!req").is_err());
        assert!(parse_command("!req a/b 0").is_err());
        assert!(parse_command("!req a/b 00 11").is_err());
        assert!(parse_command("!req bad//key").is_err());
        let o = parse_args(&["p.wasm", "--node", "246f28aa01fe0000"]).unwrap();
        assert_eq!(o.node, SenderId([0x24, 0x6f, 0x28, 0xaa, 0x01, 0xfe, 0, 0]));
        assert!(parse_args(&["p.wasm", "--node", "24"]).is_err());
        assert_eq!(parse_args(&["p.wasm"]).unwrap().node, DEFAULT_NODE);
        assert_eq!(peer_node(DEFAULT_NODE), SenderId([0, 0, 0, 0, 0, 0, 0, 2]));
        assert_eq!(render_reply("k", Ok(&[1, 0xab])), "reply k 01ab");
        assert_eq!(render_reply("k", Ok(&[])), "reply k -");
        assert_eq!(
            render_reply("k", Err(HandlerError::NotFound)),
            "reply k error NotFound"
        );
        let mut d = SimDevice::default().with_node(SenderId([7; 8]));
        assert_eq!(d.node_id(), Ok(SenderId([7; 8])));
        let mut out = [0u8; middleware::loader::manifest::MANIFEST_MAX];
        let n = d.manifest(&mut out).expect("ABI 10 manifest");
        let m = middleware::loader::manifest::Manifest::decode(&out[..n]).expect("decodes");
        assert_eq!(m, MANIFEST.with_node(SenderId([7; 8])));
        assert_eq!(d.serve(Key::new("a/b").unwrap()), Ok(()));
        assert!(d.events[0].ends_with("serve a/b"));
        assert!(
            d.apply(Command::Req {
                key: "a/b".into(),
                body: vec![]
            })
            .is_err()
        );
    }

    #[test]
    fn parses_arguments() {
        let o = parse_args(&[
            "p.wasm",
            "--ticks",
            "3",
            "--fuel",
            "99",
            "--pages",
            "4",
            "--virtual",
        ])
        .unwrap();
        assert_eq!(o.file, "p.wasm");
        assert_eq!(o.ticks, Some(3));
        assert_eq!(o.limits, Limits::pages(4).with_fuel(99));
        assert!(o.virtual_time);
        assert!(parse_args::<&str>(&[]).is_err());
        assert!(parse_args(&["a", "b"]).is_err());
        assert!(parse_args(&["a", "--ticks"]).is_err());
        assert!(parse_args(&["a", "--ticks", "x"]).is_err());
        assert!(parse_args(&["a", "--bogus"]).is_err());
        let o = parse_args(&["a", "--until-ms", "50", "--spi-pattern", "0xa55a"]).unwrap();
        assert_eq!(o.until_ms, Some(50));
        assert_eq!(o.spi_pattern, Some(vec![0xA5, 0x5A]));
        assert!(parse_args(&["a", "--spi-pattern", "abc"]).is_err());
        assert!(parse_args(&["a", "--spi-pattern", "zz"]).is_err());
        let o = parse_args(&[
            "a",
            "--peer",
            "b.wasm",
            "--loss",
            "250",
            "--seed",
            "9",
            "--dump-panel",
            "p.ppm",
        ])
        .unwrap();
        assert_eq!(o.peer.as_deref(), Some("b.wasm"));
        assert_eq!((o.loss, o.seed), (250, 9));
        assert_eq!(o.dump_panel.as_deref(), Some("p.ppm"));
        assert!(parse_args(&["a", "--loss", "1001"]).is_err());
        assert!(parse_args(&["a", "--peer"]).is_err());
        assert_eq!(o.panel_dc, None);
        let o = parse_args(&["a", "--panel-dc", "13"]).unwrap();
        assert_eq!(o.panel_dc, Some(13));
        assert!(parse_args(&["a", "--panel-dc"]).is_err());
        assert!(parse_args(&["a", "--panel-dc", "x"]).is_err());
        assert!(parse_args(&["a", "--panel-dc", "144"]).is_err());
        assert!(parse_args(&["a", "--panel-dc", "300"]).is_err());
    }

    #[test]
    fn parses_commands() {
        assert_eq!(
            parse_command("!gpio 4 1\n"),
            Ok(Some(Command::Gpio { pin: 4, high: true }))
        );
        assert_eq!(
            parse_command("!uart hi there"),
            Ok(Some(Command::Uart(b"hi there".to_vec())))
        );
        assert_eq!(parse_command("in/a x"), Ok(None));
        assert!(parse_command("!gpio 4 2").is_err());
        assert!(parse_command("!gpio 4").is_err());
        assert!(parse_command("!gpio x 1").is_err());
        assert!(parse_command("!uart").is_err());
        assert_eq!(
            parse_command("!adc 3 1234"),
            Ok(Some(Command::Adc {
                pin: 3,
                value: 1234
            }))
        );
        assert!(parse_command("!adc 3").is_err());
        assert!(parse_command("!adc 3 4 5").is_err());
        assert!(parse_command("!adc 3 x").is_err());
        assert_eq!(
            parse_command("!i2c 0 0x00 0x5a"),
            Ok(Some(Command::I2c {
                bus: 0,
                reg: 0,
                value: 0x5A
            }))
        );
        assert_eq!(
            parse_command("!i2c 1 16 0XFF\r\n"),
            Ok(Some(Command::I2c {
                bus: 1,
                reg: 16,
                value: 255
            })),
            "decimal and upper-case hex"
        );
        assert!(parse_command("!i2c 0 0").is_err(), "missing value");
        assert!(parse_command("!i2c 0 0 1 2").is_err(), "extra argument");
        assert!(parse_command("!i2c 0 0 256").is_err(), "above a byte");
        assert!(parse_command("!i2c 0 0x100 1").is_err(), "above a byte");
        assert!(parse_command("!i2c 0 0x 1").is_err(), "no hex digits");
        assert!(parse_command("!i2c 0 -1 1").is_err(), "negative");
        assert!(parse_command("!i2c x 0 1").is_err());
        assert!(parse_command("!i2c").is_err());
        assert!(parse_command("!nope").is_err());
    }

    #[test]
    fn gpio_edges_raise_matching_events_only() {
        let mut d = SimDevice::default();
        d.gpio_input(4, Pull::Down).unwrap();
        assert_eq!(d.gpio_irq(9, Edge::Rising), Err(AbiError::InvalidArgument));
        assert_eq!(d.gpio_irq(200, Edge::Rising), Err(AbiError::Unsupported));
        d.gpio_irq(4, Edge::Rising).unwrap();
        d.apply(Command::Gpio { pin: 4, high: true }).unwrap();
        d.apply(Command::Gpio { pin: 4, high: true }).unwrap(); // no change
        d.apply(Command::Gpio {
            pin: 4,
            high: false,
        })
        .unwrap(); // falling
        assert_eq!(d.gpio_read(4), Ok(false));
        let e = d.pop_event().unwrap();
        assert_eq!((e.kind, e.source, e.value), (EventKind::Gpio, 4, 1));
        assert_eq!(d.pop_event(), None);
        d.apply(Command::Gpio { pin: 4, high: true }).unwrap();
        d.gpio_irq(4, Edge::Off).unwrap();
        assert_eq!(d.pop_event(), None, "disabling purges pending edges");
    }

    #[test]
    fn overflow_is_reported_and_reset() {
        let mut d = SimDevice::default();
        d.gpio_input(4, Pull::Down).unwrap();
        d.gpio_irq(4, Edge::Any).unwrap();
        for i in 0..MAX_EVENTS + 3 {
            d.apply(Command::Gpio {
                pin: 4,
                high: i % 2 == 0,
            })
            .unwrap();
        }
        assert_eq!(d.irq_overflow(), 3);
        assert_eq!(d.irq_overflow(), 0);
    }

    #[test]
    fn timers_follow_the_clock_and_dma_completes_later() {
        let mut d = SimDevice::default();
        d.timer_start(TimerSpec {
            id: 1,
            period_us: 500,
            periodic: true,
        })
        .unwrap();
        assert_eq!(d.next_timer_us(), Some(500));
        d.advance_to(1600);
        let e = d.pop_event().unwrap();
        assert_eq!(
            (e.kind, e.source, e.value, e.time_us),
            (EventKind::Timer, 1, 3, 1500)
        );
        d.advance_to(2000);
        d.timer_stop(1).unwrap();
        assert!(!d.busy(), "stopping purges the pending event");

        d.spi_open(SpiConfig {
            bus: 0,
            sck: 1,
            mosi: Some(2),
            miso: Some(3),
            cs: None,
            freq_khz: 1,
            mode: 0,
        })
        .unwrap();
        d.spi_transfer(0, b"ab", 2).unwrap();
        assert!(d.busy() && d.pop_event().is_none());
        d.complete_dma();
        let e = d.pop_event().unwrap();
        assert_eq!((e.kind, e.source, e.value), (EventKind::DmaDone, 0, 2));
        let mut out = [0; 4];
        assert_eq!(d.dma_read(DmaChannel::Spi0, &mut out), Ok(2));
        assert_eq!(&out[..2], b"ab");
    }

    #[test]
    fn parses_lines() {
        let (k, d) = parse_line("in/a hello world\n").unwrap().unwrap();
        assert_eq!((k.as_str(), d), ("in/a", &b"hello world"[..]));
        let (k, d) = parse_line("k").unwrap().unwrap();
        assert_eq!((k.as_str(), d), ("k", &b""[..]));
        assert_eq!(parse_line("  \n"), Ok(None));
        assert!(parse_line("bad//key x").is_err());
    }

    #[test]
    fn renders_text_or_hex() {
        assert_eq!(render(b"hi"), "hi");
        assert_eq!(render(&[0, 255]), "0x00ff");
    }

    #[test]
    fn long_spi_transfers_render_their_head_only() {
        assert_eq!(render_spi(b"hi"), "hi");
        let short = [0xAB; SPI_RENDER_MAX];
        assert_eq!(render_spi(&short), render(&short));
        let long: Vec<u8> = (0..=255).cycle().take(3840).collect();
        assert_eq!(render_spi(&long), "0x000102030405060708090a0b0c0d0e0f…");
        let mut d = SimDevice::default();
        d.spi_open(spi_cfg()).unwrap();
        d.spi_transfer(0, &long, long.len()).unwrap();
        assert!(
            d.events
                .last()
                .unwrap()
                .ends_with("spi0 tx 0x000102030405060708090a0b0c0d0e0f… (3840 bytes)")
        );
    }

    fn spi_cfg() -> SpiConfig {
        SpiConfig {
            bus: 0,
            sck: 12,
            mosi: Some(11),
            miso: None,
            cs: Some(10),
            freq_khz: 40_000,
            mode: 0,
        }
    }

    const DC: u8 = 13;

    /// Sends one payload transfer with D/C at `level` and completes it.
    fn send(d: &mut SimDevice, level: bool, tx: &[u8], len: usize) {
        d.gpio_write(DC, level).unwrap();
        d.spi_transfer(0, tx, len).unwrap();
        d.complete_dma();
        while d.pop_event().is_some() {}
    }

    /// A 2×1 window at (3, 4) and RAMWR, as payload SPI transfers.
    fn window_and_ramwr(d: &mut SimDevice) {
        d.spi_open(spi_cfg()).unwrap();
        d.gpio_output(DC).unwrap();
        send(d, false, &[panel::CASET], 1);
        send(d, true, &[0, 3, 0, 4], 4);
        send(d, false, &[panel::RASET], 1);
        send(d, true, &[0, 4, 0, 4], 4);
        send(d, false, &[panel::RAMWR], 1);
    }

    #[test]
    fn panel_dc_payload_spi_draws_on_the_panel() {
        let mut d = SimDevice::default().with_panel_dc(DC);
        window_and_ramwr(&mut d);
        send(&mut d, true, &[0xF8, 0x00, 0x07, 0xE0], 4);
        assert_eq!(d.panel().pixel(3, 4), Some(0xF800));
        assert_eq!(d.panel().pixel(4, 4), Some(0x07E0));
        assert_eq!(d.panel().pixel_writes(), 2);
        assert!(!d.panel().written(5, 4));
    }

    #[test]
    fn panel_dc_padding_bytes_are_pixel_data() {
        let mut d = SimDevice::default().with_panel_dc(DC);
        window_and_ramwr(&mut d);
        // One byte sent, four clocked: 0xFF00 then 0x0000.
        send(&mut d, true, &[0xFF], 4);
        assert_eq!(d.panel().pixel(3, 4), Some(0xFF00));
        assert_eq!(d.panel().pixel(4, 4), Some(0x0000));
        assert_eq!(d.panel().pixel_writes(), 2);
    }

    #[test]
    fn panel_dc_pin_not_an_output_does_not_feed_the_panel() {
        let mut d = SimDevice::default().with_panel_dc(DC);
        d.spi_open(spi_cfg()).unwrap();
        for (tx, len) in [
            (&[panel::RAMWR][..], 1),
            (&[0xF8, 0x00][..], 2),
            (&[][..], 4),
        ] {
            d.spi_transfer(0, tx, len).unwrap();
            d.complete_dma();
        }
        d.gpio_input(DC, Pull::Up).unwrap();
        d.spi_transfer(0, &[0xF8, 0x00], 2).unwrap();
        assert_eq!(d.panel().pixel_writes(), 0);
        assert!(!d.panel().written(0, 0));
    }

    #[test]
    fn without_panel_dc_payload_spi_leaves_the_panel_alone() {
        let mut d = SimDevice::default();
        window_and_ramwr(&mut d);
        send(&mut d, true, &[0xF8, 0x00, 0x07, 0xE0], 4);
        assert_eq!(d.panel().pixel_writes(), 0);
        assert!(!d.panel().written(3, 4));
    }

    #[test]
    fn gpio_simulation() {
        let mut d = SimDevice::default();
        assert_eq!(d.gpio_write(2, true), Err(AbiError::InvalidArgument));
        d.gpio_output(2).unwrap();
        d.gpio_write(2, true).unwrap();
        assert_eq!(d.gpio_read(2), Ok(true));
        d.gpio_input(3, Pull::Up).unwrap();
        assert_eq!(d.gpio_read(3), Ok(true));
        assert_eq!(d.gpio_output(200), Err(AbiError::Unsupported));
        assert_eq!(d.events.len(), 3);
        assert!(d.events[1].ends_with("gpio 2 = high"));
    }

    fn strip(pin: u8, count: i32) -> LedStripSpec {
        LedStripSpec::parse(i32::from(pin), count).unwrap()
    }

    #[test]
    fn ledstrips_record_frames_and_hold_their_pin() {
        let mut d = SimDevice::default();
        d.gpio_input(5, Pull::Up).unwrap();
        d.gpio_irq(5, Edge::Rising).unwrap();
        assert_eq!(d.ledstrip_open(strip(5, 3)), Ok(0));
        assert!(
            d.events
                .last()
                .unwrap()
                .ends_with("ledstrip0 open pin 5 3 leds")
        );
        d.ledstrip_write(0, &[0, 0xff, 0, 0xff, 0, 0]).unwrap();
        assert!(
            d.events
                .last()
                .unwrap()
                .ends_with("ledstrip0 #ff0000 #00ff00")
        );
        assert_eq!(
            d.ledstrip_colours(0),
            Some(&[0, 0xff, 0, 0xff, 0, 0, 0, 0, 0][..])
        );
        assert_eq!(
            d.ledstrip_write(0, &[0; 12]),
            Err(AbiError::InvalidArgument),
            "longer than the strip"
        );
        assert_eq!(d.ledstrip_write(1, &[0; 3]), Err(AbiError::Busy));
        // The pin is the strip's, not GPIO, until closed.
        assert_eq!(d.gpio_output(5), Err(AbiError::InvalidArgument));
        assert_eq!(d.gpio_input(5, Pull::Up), Err(AbiError::InvalidArgument));
        assert_eq!(d.gpio_write(5, true), Err(AbiError::InvalidArgument));
        assert_eq!(d.gpio_read(5), Err(AbiError::InvalidArgument));
        assert_eq!(d.gpio_irq(5, Edge::Rising), Err(AbiError::InvalidArgument));
        assert_eq!(d.ledstrip_open(strip(5, 1)), Ok(0), "reopen resizes");
        assert_eq!(d.ledstrip_open(strip(6, 1)), Ok(1));
        assert_eq!(d.ledstrip_open(strip(7, 1)), Err(AbiError::NoResources));
        assert_eq!(d.ledstrip_open(strip(200, 1)), Err(AbiError::Unsupported));
        assert_eq!(
            d.ledstrip_summary(),
            ["ledstrip0 pin 5: #ff0000", "ledstrip1 pin 6: #000000"]
        );
        d.ledstrip_close(0).unwrap();
        assert!(d.events.last().unwrap().ends_with("ledstrip0 close"));
        assert_eq!(d.ledstrip_close(0), Err(AbiError::Busy));
        assert_eq!(d.gpio_read(5), Err(AbiError::InvalidArgument), "idle");
        d.gpio_output(5).unwrap();
        assert_eq!(d.ledstrip_summary().len(), 1);
    }

    #[test]
    fn ledstrips_and_sink_routes_do_not_share_pins() {
        let mut d = SimDevice::default();
        d.spi_open(spi_cfg()).unwrap();
        let cfg = SinkConfig::new(9, 64).unwrap();
        let key = Key::new("px").unwrap();
        d.route_sink(key, 0, &cfg).unwrap();
        assert_eq!(d.ledstrip_open(strip(9, 1)), Err(AbiError::InvalidArgument));
        d.ledstrip_open(strip(10, 1)).unwrap();
        let cfg = SinkConfig::new(10, 64).unwrap();
        d.route_stop(0).unwrap();
        assert_eq!(d.route_sink(key, 0, &cfg), Err(AbiError::InvalidArgument));
    }

    #[test]
    fn abi3_peripherals() {
        let mut d = SimDevice::default();
        d.pwm_open(PwmSpec {
            timer: 1,
            freq_hz: 1000,
        })
        .unwrap();
        d.pwm_set(1, 2, 32_768).unwrap();
        assert_eq!(d.pwm.duty(1, 2), Some(32_768));
        assert!(d.events.last().unwrap().ends_with("pwm1.2 duty 32768"));
        assert_eq!(d.adc_read(5), Ok(0));
        d.apply(Command::Adc { pin: 5, value: 777 }).unwrap();
        assert_eq!(d.adc_read(5), Ok(777));
        assert!(
            d.apply(Command::Adc {
                pin: 5,
                value: 4096
            })
            .is_err()
        );
        assert_eq!(d.adc_read(200), Err(AbiError::Unsupported));
        d.i2c_open(I2cConfig {
            bus: 0,
            freq_hz: 100_000,
        })
        .unwrap();
        d.i2c_transfer(0, 0x50, &[0, b'o', b'k'], &mut []).unwrap();
        let mut rx = [0; 2];
        d.i2c_transfer(0, 0x50, &[0], &mut rx).unwrap();
        assert_eq!(&rx, b"ok");
        assert!(d.events.last().unwrap().ends_with("i2c0 0x50 w 0x00 r ok"));
        assert_eq!(
            d.i2c_transfer(0, 0x10, &[0], &mut rx),
            Err(AbiError::Transport)
        );
        assert!(d.events.last().unwrap().ends_with("Transport"));
        d.pwm_stop(1).unwrap();
        assert_eq!(d.pwm.duty(1, 2), None);
    }

    #[test]
    fn i2c_command_presets_a_register() {
        let mut d = SimDevice::default();
        d.apply(Command::I2c {
            bus: 0,
            reg: 0x00,
            value: 0x5A,
        })
        .unwrap();
        assert!(
            d.events
                .last()
                .unwrap()
                .ends_with("i2c0 0x50 reg 0x00 <- 0x5a"),
            "{:?}",
            d.events
        );
        d.i2c_open(I2cConfig {
            bus: 0,
            freq_hz: 100_000,
        })
        .unwrap();
        let mut rx = [0; 1];
        d.i2c_transfer(0, periph::I2C_DEVICE_ADDR, &[0x00], &mut rx)
            .unwrap();
        assert_eq!(rx, [0x5A]);
        let bad = d.apply(Command::I2c {
            bus: 200,
            reg: 0,
            value: 1,
        });
        assert!(bad.is_err_and(|e| e.contains("no i2c bus 200")));
    }

    #[test]
    fn parses_bytes() {
        assert_eq!(byte("0x5a"), Ok(0x5A));
        assert_eq!(byte("0X5A"), Ok(0x5A));
        assert_eq!(byte("255"), Ok(255));
        assert_eq!(byte("0"), Ok(0));
        for bad in ["", "0x", "256", "0x1ff", "x5", "5a", "-1"] {
            assert!(byte(bad).is_err(), "{bad:?}");
        }
    }

    use middleware::stream::pattern;
    use wasm_host::Preamble;

    const W: u16 = 20;
    const H: u16 = 10;
    /// Window top-left corner on the panel.
    const X0: u16 = 5;
    const Y0: u16 = 7;

    /// A camera board with a 20×10 test-pattern source on `cam` (64-byte
    /// chunks, 10 ms), and a display board with a sink drawing it at
    /// `(X0, Y0)`.
    fn camera_and_display() -> (SimDevice, SimDevice) {
        let key = Key::new("cam").unwrap();
        let cfg = SourceConfig::new(W, H, 10)
            .unwrap()
            .with_chunk_data(64)
            .unwrap();
        let mut cam = SimDevice::default();
        assert_eq!(
            cam.route_source(Source::Camera(CameraPins::AI_THINKER), key, cfg),
            Err(AbiError::Unsupported)
        );
        assert_eq!(cam.route_source(Source::TestPattern, key, cfg), Ok(0));
        let mut view = SimDevice::default();
        let window = Preamble::mipi_window(X0, Y0, X0 + W - 1, Y0 + H - 1).unwrap();
        let sink = SinkConfig::new(13, cfg.frame_len())
            .unwrap()
            .with_preamble(window);
        assert_eq!(
            view.route_sink(key, 0, &sink),
            Err(AbiError::Busy),
            "bus closed"
        );
        view.spi_open(SpiConfig {
            bus: 0,
            sck: 12,
            mosi: Some(11),
            miso: None,
            cs: Some(10),
            freq_khz: 40_000,
            mode: 0,
        })
        .unwrap();
        assert_eq!(view.route_sink(key, 0, &sink), Ok(0));
        assert_eq!(
            view.route_sink(key, 0, &sink),
            Err(AbiError::Busy),
            "bus taken"
        );
        (cam, view)
    }

    /// Runs `frames` frame periods, delivering each chunk when `pass` says
    /// so.
    fn stream(
        cam: &mut SimDevice,
        view: &mut SimDevice,
        frames: u64,
        mut pass: impl FnMut() -> bool,
    ) {
        for f in 1..=frames {
            cam.advance_to(f * 10_000);
            for (key, data) in cam.take_outbox() {
                if pass() {
                    assert!(view.route_receive(&key, &data));
                }
            }
        }
    }

    fn in_window(x: u16, y: u16) -> bool {
        (X0..X0 + W).contains(&x) && (Y0..Y0 + H).contains(&y)
    }

    #[test]
    fn r10_source_chunks_drive_the_sink_onto_the_panel() {
        let (mut cam, mut view) = camera_and_display();
        assert_eq!(view.spi_transfer(0, b"x", 1), Err(AbiError::Busy));
        assert_eq!(view.gpio_write(13, false), Err(AbiError::Busy));
        assert!(!view.route_receive("other", b"x"));
        stream(&mut cam, &mut view, 3, || true);
        let panel = view.panel();
        for y in 0..panel::HEIGHT {
            for x in 0..panel::WIDTH {
                if in_window(x, y) {
                    let want = pattern::pixel(2, W, H, x - X0, y - Y0);
                    assert_eq!(panel.pixel(x, y), Some(want), "({x}, {y})");
                } else {
                    assert!(!panel.written(x, y), "({x}, {y}) outside the window");
                }
            }
        }
        // 400 bytes in 64-byte chunks: 7 per frame.
        assert_eq!(cam.route_stat(0, RouteStat::Frames), Ok(3));
        assert_eq!(cam.route_stat(0, RouteStat::Chunks), Ok(21));
        assert_eq!(view.route_stat(0, RouteStat::Frames), Ok(3));
        assert_eq!(view.route_stat(0, RouteStat::Chunks), Ok(21));
        assert_eq!(view.route_stat(0, RouteStat::ChunksDropped), Ok(0));
        let e = view.pop_event().unwrap();
        assert_eq!((e.kind, e.source, e.value), (EventKind::RouteFrames, 0, 3));
        let e = cam.pop_event().unwrap();
        assert_eq!((e.kind, e.source, e.value), (EventKind::RouteFrames, 0, 3));
        assert!(
            view.events
                .iter()
                .any(|l| l.ends_with("route0 frame 2 drawn"))
        );
        assert!(
            cam.events
                .iter()
                .any(|l| l.ends_with("route0 frame 2 -> cam (7 chunks)"))
        );

        assert_eq!(view.route_stop(0), Ok(()));
        assert_eq!(view.route_stop(0), Err(AbiError::Busy));
        assert_eq!(view.route_stat(0, RouteStat::Frames), Err(AbiError::Busy));
        assert!(view.spi_transfer(0, b"x", 1).is_ok(), "bus released");
        assert!(!view.route_receive("cam", b"x"), "key released");
    }

    #[test]
    fn r10_lossy_delivery_never_misplaces_pixels() {
        let (mut cam, mut view) = camera_and_display();
        let mut bus = bus::Bus::new(150, 42);
        let frames = 40;
        stream(&mut cam, &mut view, frames, || bus.pass());
        assert!(bus.lost > 0);
        let panel = view.panel();
        for y in 0..panel::HEIGHT {
            for x in 0..panel::WIDTH {
                if !in_window(x, y) {
                    assert!(!panel.written(x, y), "({x}, {y}) outside the window");
                } else if panel.written(x, y) {
                    let got = panel.pixel(x, y);
                    assert!(
                        (0..frames as u32)
                            .any(|f| Some(pattern::pixel(f, W, H, x - X0, y - Y0)) == got),
                        "({x}, {y}) = {got:?} is in no frame"
                    );
                }
            }
        }
        let frames_drawn = view.route_stat(0, RouteStat::Frames).unwrap();
        let dropped = view.route_stat(0, RouteStat::FramesDropped).unwrap();
        assert!(
            frames_drawn > 0 && dropped > 0,
            "{frames_drawn} drawn, {dropped} dropped"
        );
        assert!(frames_drawn + dropped <= frames as u32);
        assert!(view.route_stat(0, RouteStat::ChunksDropped).unwrap() > 0);
    }

    #[test]
    fn r10_late_clock_skips_source_frames() {
        let (mut cam, _) = camera_and_display();
        cam.advance_to(35_000);
        assert_eq!(cam.take_outbox().len(), 7, "only the latest frame");
        assert_eq!(cam.route_stat(0, RouteStat::FramesDropped), Ok(2));
        assert_eq!(cam.next_due_us(), Some(40_000));
        let kinds: Vec<_> = std::iter::from_fn(|| cam.pop_event())
            .map(|e| (e.kind, e.value))
            .collect();
        assert_eq!(
            kinds,
            vec![(EventKind::RouteFrames, 1), (EventKind::RouteDropped, 2)]
        );
        assert!(
            cam.events
                .last()
                .unwrap()
                .ends_with("route0 frame 2 -> cam (7 chunks, 2 skipped)")
        );
    }

    /// A JPEG test-pattern source publishes the baked fixture frames, in
    /// order and looping, one frame per period; JPEG sizes without
    /// fixtures are refused.
    #[test]
    fn r10_jpeg_source_publishes_the_fixture_frames_in_order() {
        use middleware::stream::{chunk, frames::fixtures};
        let key = Key::new("app/cam/frame").unwrap();
        let mut cam = SimDevice::default();
        let odd = SourceConfig::jpeg(200, 200, 100).unwrap();
        assert_eq!(
            cam.route_source(Source::TestPattern, key, odd),
            Err(AbiError::InvalidArgument)
        );
        let cfg = SourceConfig::jpeg(240, 240, 100).unwrap();
        assert_eq!(cam.route_source(Source::TestPattern, key, cfg), Ok(0));
        for n in 0..10u32 {
            cam.advance_to(u64::from(n + 1) * 100_000);
            let want = fixtures::JPEG_240.frame(n);
            assert_eq!(want, fixtures::JPEG_240.frame(n % 8), "loops");
            let mut frame = Vec::new();
            for (k, msg) in cam.take_outbox() {
                assert_eq!(k, "app/cam/frame");
                let c = chunk::decode(&msg).unwrap();
                assert_eq!(c.header.offset as usize, frame.len());
                assert_eq!(c.header.total as usize, want.len());
                frame.extend_from_slice(c.data);
            }
            assert_eq!(frame.as_slice(), want, "frame {n}");
        }
        assert_eq!(cam.route_stat(0, RouteStat::Frames), Ok(10));
    }
}
