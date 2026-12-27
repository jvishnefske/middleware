//! Imperative shell: hardware bring-up and the tasks around the pure core
//! (feature `shell`, enabled by each chip feature).
//!
//! The shell is part of the library so that a board crate can run it with
//! its own [`Board`] (E27): the `esp-base` binary is a thin `main` that
//! calls [`run`] with [`Board::chip_default`] of [`CHIP`] and its own
//! version, and a board firmware does the same with its board. The caller
//! provides what the binary crate must own:
//!
//! * the `#[esp_rtos::main]` entry point and the ESP-IDF application
//!   descriptor (`esp_bootloader_esp_idf::esp_app_desc!()`), both of which
//!   need the binary crate's identity;
//! * `-Tlinkall.x` as a link argument of its binary (cargo passes link
//!   arguments only from the binary's own build script);
//! * a `static` [`Board`] built from [`CHIP`] (or [`Board::chip_default`]).
//!
//! The shell links `esp-backtrace` as the panic handler. Calling [`run`]
//! more than once is a bug: it takes the peripherals and its statics.
//!
//! Boot sequence ([`run`]):
//!
//! 1. `esp_hal::init` at maximum CPU clock; heap regions per
//!    `board::PROFILE` (the compiled chip's heap plan, which a board
//!    cannot change); `esp-rtos` scheduler and embassy time driver on
//!    TIMG0. A board built from another chip's profile is replaced by the
//!    chip default and the mismatch logged ([`crate::board::for_chip`]).
//! 2. One `link` task per serial port: UART0 at 115200 baud on every chip,
//!    plus USB-Serial-JTAG on ESP32-S3 and ESP32-C3. Nothing is printed as
//!    plain text after this point; logs are `sys/log` publications. Each
//!    link first writes one `0x00` delimiter to separate its frames from
//!    any ROM banner text.
//! 3. The partition table is read and the `payload` and `trust` data
//!    partitions located (see `partitions.csv`), and the SPI flash mode and
//!    clock read from the bootloader's image header logged
//!    ([`crate::chip::FlashSettings`]: code runs from flash through the
//!    cache at that speed); the stored image header is
//!    CRC verified and the pinned signing key, if any, read
//!    ([`crate::trust_store`]). `sys/info` reports the board's name and
//!    firmware version ([`Board::profile`], [`Board::firmware`]), and
//!    `sys/board` describes the board's profile (its reserved and released
//!    pins included). The `presence` task starts watching the board's
//!    presence button for the re-key window.
//! 4. With `wasm` (ESP32, ESP32-S3), the board's safe-mode pin, if any, is
//!    sampled once through the pin bank (pull-up enabled, a blocking
//!    `SAFE_MODE_SETTLE_MS` wait, read, returned to high impedance). Then
//!    the payload peripherals come up: the GPIO interrupt handler, the
//!    timer alarm on TIMG1, SPI2 with DMA (`spi`), UART1 (`uart1`), I2C0
//!    (`i2c`), the LEDC for PWM (`pwm`) and ADC1 (`adc`, built while the
//!    board is split, before the pin bank), on the ESP32 the I2S0 camera
//!    receiver (`camera`), and RMT channel 0 for ABI 7 LED strips
//!    (`ledstrip`), all without pins until a payload opens them.
//! 5. With `espnow` (ESP32, ESP32-S3), Wi-Fi comes up in station mode on
//!    the fixed ESP-NOW channel and the `radio` task starts: `app/...`
//!    publishes go out over ESP-NOW, `app/...` samples come in, source
//!    routes stream from it, and requests addressed to this station
//!    (`middleware::rpc`) reach the controller as `bus::Port::Radio`
//!    requests, admitted by `crate::ota` (signed updates on a claimed
//!    device only). A radio that fails to start is logged and the
//!    firmware runs without it.
//! 6. The `controller` runs on the main task and starts the stored payload
//!    if one is valid (and the `wasm` runtime is built in), unless the
//!    safe-mode pin read low ([`crate::board::autostart`]): then the
//!    payload stays installed and stopped, and `sys/log` says
//!    `safe mode: GPIOn held at boot; stored payload not started`.
//!    Payloads run with the board's fuel per call
//!    ([`Board::fuel_per_call`]).
//!
//! Without `wasm` no payload ever starts, so the safe-mode pin is not
//! sampled.
//!
//! Ownership is a tree: the main task owns the controller (state, flash
//! store, trust store, payload); each link task owns its port. They meet
//! only through the `'static` `bus::Bus` channels; the presence task and
//! the controller share the re-key window through `presence::WINDOW`. With
//! `wasm`, the payload's peripherals rest in statics shared with their ISRs
//! or between runs: the pin bank (`gpio::PINS`), the interrupt event queue
//! (`irq`), the timer alarm (`timer`) and the SPI/UART/I2C/LEDC/ADC/RMT
//! drivers (`device::HW`).

use esp_backtrace as _;

#[cfg(feature = "wasm")]
mod adc;
mod board;
mod bus;
#[cfg(all(feature = "esp32", feature = "wasm"))]
mod camera;
mod controller;
#[cfg(feature = "wasm")]
mod device;
mod flash;
#[cfg(feature = "wasm")]
mod gpio;
#[cfg(feature = "wasm")]
mod i2c;
#[cfg(feature = "wasm")]
mod irq;
#[cfg(feature = "wasm")]
mod ledstrip;
mod link;
mod presence;
#[cfg(feature = "wasm")]
mod pwm;
#[cfg(feature = "espnow")]
mod radio;
#[cfg(feature = "wasm")]
mod spi;
#[cfg(feature = "wasm")]
mod timer;
#[cfg(feature = "wasm")]
mod uart1;

use crate::binding_store::BindingStore;
#[cfg(feature = "wasm")]
use crate::board::Autostart;
use crate::board::{Board, SafeMode, autostart, for_chip};
use crate::chip::FlashSettings;
use crate::chip::Profile;
use crate::dispatch::{Context, State};
use crate::store::PayloadStore;
use crate::trust_store::{Persisted, TrustStore};
use embassy_executor::Spawner;
use esp_bootloader_esp_idf::partitions::{
    FlashStorage, PARTITION_TABLE_MAX_LEN, read_partition_table,
};
use esp_hal::Async;
use esp_hal::clock::CpuClock;
use esp_hal::flash::Config as FlashConfig;
use esp_hal::timer::timg::TimerGroup;
use esp_hal::uart::Uart;
use middleware::loader::manifest::Manifest;
use middleware::loader::trust::TrustState;
use static_cell::ConstStaticCell;

use bus::{Bus, Port};
use controller::{Controller, Store};
use flash::PartitionedFlash;

#[cfg(any(feature = "esp32s3", feature = "esp32c3"))]
use esp_hal::usb::usb_serial_jtag::UsbSerialJtag;

/// Label of the payload data partition in `partitions.csv`.
const PAYLOAD_PARTITION: &str = "payload";
/// Label of the trust data partition in `partitions.csv`.
const TRUST_PARTITION: &str = "trust";
/// Label of the binding data partition in `partitions.csv` (BD3); a
/// device flashed with an older table has none, and binds are
/// `Unavailable` there.
const BINDING_PARTITION: &str = "binding";

/// The chip's eFuse base MAC (the Wi-Fi station address).
pub(crate) fn base_mac() -> [u8; 6] {
    let mut mac = [0u8; 6];
    for (dst, src) in mac
        .iter_mut()
        .zip(esp_hal::efuse::base_mac_address().as_bytes())
    {
        *dst = *src;
    }
    mac
}

/// The node id reported at the end of `sys/info`: the base MAC, the
/// sender id of this device's ESP-NOW frames.
fn node_id() -> middleware::SenderId {
    middleware::SenderId::from_mac(base_mac())
}

/// The compiled chip's profile: the base of every [`Board`] this shell
/// runs.
pub const CHIP: Profile = board::PROFILE;

/// How long the safe-mode pin's pull-up settles before it is read.
#[cfg(feature = "wasm")]
pub const SAFE_MODE_SETTLE_MS: u32 = 1;

static BUS: ConstStaticCell<Bus> = ConstStaticCell::new(Bus::new());
/// The chip's `sys/manifest` (MF3), built once at boot.
static MANIFEST: static_cell::StaticCell<Manifest> = static_cell::StaticCell::new();

/// The board's manifest without a node id: the capabilities `profile` and
/// this build offer. `sys/manifest` serves it with the node id, and a
/// payload reads the same bytes through the `manifest` import (ABI 10), so
/// both come from this one function.
pub(crate) fn board_manifest(profile: &Profile) -> Manifest {
    profile.manifest(
        cfg!(feature = "wasm"),
        cfg!(feature = "espnow"),
        cfg!(feature = "cam-fixtures"),
    )
}

#[embassy_executor::task]
async fn uart_link(mut uart: Uart<'static, Async>, bus: &'static Bus) {
    link::prime(&mut uart).await;
    link::serve(link::PortLink::with_inbox(uart), Port::Uart, bus).await;
}

#[cfg(any(feature = "esp32s3", feature = "esp32c3"))]
#[embassy_executor::task]
async fn usb_link(mut usb: UsbSerialJtag<'static, Async>, bus: &'static Bus) {
    link::prime(&mut usb).await;
    link::serve(link::PortLink::with_inbox(usb), Port::Usb, bus).await;
}

/// What [`open_storage`] found on flash.
struct Storage {
    store: Option<Store>,
    /// The trust partition, when present and readable.
    trust: Option<TrustStore>,
    /// The persisted root of trust and control counter (Unclaimed without
    /// a trust partition).
    state: Persisted,
    /// The binding partition, when present and readable.
    binding: Option<BindingStore>,
}

impl Storage {
    fn empty() -> Self {
        Storage {
            store: None,
            trust: None,
            state: Persisted::default(),
            binding: None,
        }
    }
}

/// Opens the payload partition named [`PAYLOAD_PARTITION`] and the trust
/// partition named [`TRUST_PARTITION`]. The trust record is read before the
/// flash moves into the payload store, which then lends it back for trust
/// saves ([`PayloadStore::flash`]).
fn open_storage(mut flash: FlashStorage<'static>, limit: u32) -> Storage {
    let mut table = [0u8; PARTITION_TABLE_MAX_LEN];
    let (payload, trust, binding) = {
        let Ok(parts) = read_partition_table(&mut flash, &mut table) else {
            return Storage::empty();
        };
        let find = |label: &str| parts.iter().find(|e| e.label_as_str() == label);
        (
            find(PAYLOAD_PARTITION),
            find(TRUST_PARTITION),
            find(BINDING_PARTITION),
        )
    };
    let mut flash = PartitionedFlash::new(flash, [payload, trust, binding]);
    let (trust, state) = match trust.map(|e| TrustStore::open(&mut flash, e.offset(), e.len())) {
        Some(Ok((t, s))) => (Some(t), s),
        _ => (None, Persisted::default()),
    };
    let binding = binding.and_then(|e| BindingStore::open(&mut flash, e.offset(), e.len()).ok());
    let store = payload.and_then(|e| PayloadStore::new(flash, e.offset(), e.len(), limit).ok());
    Storage {
        store,
        trust,
        state,
        binding,
    }
}

/// This device's ESP-NOW station MAC (the eFuse base MAC), which signed
/// control requests name.
#[cfg(feature = "espnow")]
fn own_mac() -> crate::ota::Mac {
    radio::own_mac()
}

/// Without `espnow` nothing arrives over the air, so no request names a
/// MAC.
#[cfg(not(feature = "espnow"))]
fn own_mac() -> crate::ota::Mac {
    [0; 6]
}

/// Samples the board's safe-mode pin once through the installed pin bank,
/// before anything can claim it. The wait is blocking, so this boot-only
/// delay adds nothing to the main task's future.
#[cfg(feature = "wasm")]
fn sample_safe_mode(board: &Board) -> SafeMode {
    match board.safe_mode() {
        None => SafeMode::NoPin,
        Some(pin) => {
            gpio::PINS.settle_pull_up(pin);
            esp_hal::delay::Delay::new().delay_millis(SAFE_MODE_SETTLE_MS);
            SafeMode::from_sample(gpio::PINS.boot_button(pin))
        }
    }
}

/// The boot decision ([`autostart`]) for the boot `state`, with the
/// safe-mode pin sampled ([`sample_safe_mode`]) and the outcome logged.
#[cfg(feature = "wasm")]
fn boot_autostart(board: &Board, state: State, bus: &Bus) -> Autostart {
    let safe = sample_safe_mode(board);
    let start = autostart(state.startable(), safe);
    match (board.safe_mode(), safe, start) {
        (Some(pin), _, Autostart::SafeMode) => bus.log(format_args!(
            "safe mode: GPIO{pin} held at boot; stored payload not started"
        )),
        (Some(pin), SafeMode::Unreadable, _) => bus.log(format_args!(
            "safe mode: GPIO{pin} unreadable at boot; ignored"
        )),
        _ => {}
    }
    start
}

/// The board run when the caller's was built from another chip's profile.
static WRONG_BOARD: Board =
    match Board::chip_default(&CHIP, concat!(env!("CARGO_PKG_VERSION"), "+wrong-board")) {
        Ok(b) => b,
        Err(e) => panic!("{}", e.as_str()),
    };

/// Brings up the hardware and runs the firmware forever as `board` (see
/// the module docs). `board` must be built from [`CHIP`]; otherwise the
/// chip default runs, reporting firmware `<esp-base version>+wrong-board`,
/// and the boot log names both chips.
pub async fn run(spawner: Spawner, board: &'static Board) -> ! {
    let (board, wrong_chip) = match for_chip(board, CHIP.chip) {
        Ok(b) => (b, None),
        Err(chip) => (&WRONG_BOARD, Some(chip)),
    };
    let peripherals = esp_hal::init(esp_hal::Config::default().with_cpu_clock(CpuClock::max()));
    board::init_heap();
    let hw = board::split(peripherals, board);
    let timg0 = TimerGroup::new(hw.timg0);
    esp_rtos::start(timg0.timer0);

    let bus: &'static Bus = BUS.take();
    let profile = board.profile();

    let uart_ok = hw.uart.is_ok();
    if let Ok(uart) = hw.uart {
        spawner.spawn(uart_link(uart, bus).unwrap());
    }
    #[cfg(any(feature = "esp32s3", feature = "esp32c3"))]
    if let Ok(usb) = hw.usb {
        spawner.spawn(usb_link(usb, bus).unwrap());
    }

    let mut flash = FlashStorage::new(hw.flash, FlashConfig::default()).ok();
    // The bootloader's image header: the flash mode and clock code runs
    // from (read before the flash moves into the payload store).
    let mut header = [0u8; 4];
    let flash_settings = flash.as_mut().and_then(|f| {
        let mut word = [0u32; 1];
        f.read(0, &mut word).ok()?;
        header = word[0].to_le_bytes();
        FlashSettings::from_header(header)
    });
    let Storage {
        mut store,
        trust,
        state: persisted,
        binding,
    } = match flash {
        Some(f) => open_storage(f, profile.max_image),
        None => Storage::empty(),
    };
    let trust_state = persisted.trust;
    let installed = store.as_mut().map(|s| s.verify());
    let capacity = store.as_ref().map_or(0, |s| s.capacity());
    let state = State::boot(matches!(installed, Some(Ok(_))))
        .with_trust(trust_state)
        .with_control(persisted.control)
        .bound(binding.and_then(|b| b.mark()));
    let ctx = Context {
        chip: profile.name,
        firmware: board.firmware(),
        capacity,
        profile: Some(profile),
        board: None,
        runtime: cfg!(feature = "wasm"),
        rekey_window: false,
        staging: false,
        node: Some(node_id()),
        // With the runtime the controller routes requests on served keys
        // to the payload (`crate::serve`); `node_id` answers this node.
        manifest: Some(MANIFEST.init(board_manifest(profile))),
    };

    bus.log(format_args!(
        "esp-base {} on {} (heap {} B, WASM memory {} B, radio {} B, uart {})",
        board.firmware(),
        profile.name,
        profile.heap_total(),
        profile.max_memory_bytes,
        profile.radio_heap,
        if uart_ok { "ok" } else { "failed" },
    ));
    if let Some(chip) = wrong_chip {
        bus.log(format_args!(
            "board: built for {chip:?}, this firmware is for {:?}; running the chip default",
            CHIP.chip
        ));
    }
    match flash_settings {
        Some(s) => bus.log(format_args!("flash: {s} (bootloader header)")),
        None => bus.log(format_args!("flash: mode unknown (header {header:02x?})")),
    }
    match installed {
        None => bus.log(format_args!(
            "no '{PAYLOAD_PARTITION}' partition; loader disabled"
        )),
        Some(Ok(h)) => bus.log(format_args!(
            "stored payload: {} bytes, crc {:08x}",
            h.len, h.crc
        )),
        Some(Err(e)) => bus.log(format_args!("no valid stored payload: {e}")),
    }
    match (&trust, trust_state) {
        (None, _) => bus.log(format_args!(
            "no '{TRUST_PARTITION}' partition; unsigned payloads only (TOFU)"
        )),
        (Some(_), TrustState::Unclaimed) => bus.log(format_args!(
            "trust: unclaimed; any payload accepted until sys/trust/claim"
        )),
        (Some(_), TrustState::Claimed { key, min_version }) => bus.log(format_args!(
            "trust: claimed by {} key {:02x}{:02x}{:02x}{:02x}..., min_version {}, control counter {}",
            key.kind().name(), key.as_bytes()[0], key.as_bytes()[1], key.as_bytes()[2], key.as_bytes()[3], min_version.0, persisted.control.0
        )),
    }
    spawner.spawn(presence::watch(hw.boot, bus).unwrap());

    #[cfg(feature = "wasm")]
    gpio::PINS.install(hw.pins);
    // `state` by value: borrowing it here would keep its 192 bytes in the
    // main task's future across the controller's await.
    #[cfg(feature = "wasm")]
    let start = boot_autostart(board, state, bus);
    #[cfg(feature = "wasm")]
    let controller = {
        gpio::init(hw.payload.io_mux);
        timer::init(TimerGroup::new(hw.payload.timg1).timer0);
        let spi = hw.payload.spi.and_then(spi::SpiParts::new);
        let uart = hw.payload.uart1.and_then(uart1::Uart1Parts::new);
        let i2c = hw.payload.i2c0.map(i2c::Bus0::new);
        if spi.is_none() || uart.is_none() || i2c.is_none() {
            let ok = |up: bool| if up { "ok" } else { "failed" };
            bus.log(format_args!(
                "payload peripherals: spi {}, uart1 {}, i2c0 {}",
                ok(spi.is_some()),
                ok(uart.is_some()),
                ok(i2c.is_some()),
            ));
        }
        #[cfg(feature = "esp32")]
        {
            let cam = hw.payload.cam;
            if !camera::install(cam.i2s0, cam.dma_i2s0) {
                bus.log(format_args!("camera: I2S0 camera receiver failed to start"));
            }
        }
        device::HW.put(device::Hw {
            spi,
            uart,
            ledc: Some(pwm::LedcHw::new(hw.payload.ledc)),
            adc: hw.payload.adc,
            i2c,
            ledstrip: ledstrip::LedStrip::new(hw.payload.rmt),
        });
        #[cfg(feature = "espnow")]
        match radio::start(hw.wifi) {
            Ok(transport) => spawner.spawn(radio::radio_task(transport, bus).unwrap()),
            Err(e) => bus.log(format_args!("espnow: radio start failed: {e:?}")),
        }
        bus.log(format_args!(
            "heap: {} B free after boot",
            esp_alloc::HEAP.free()
        ));
        Controller::new(state, ctx, store, trust, binding, own_mac(), bus, board)
    };
    // Without the runtime nothing starts, so the pin is not sampled.
    #[cfg(not(feature = "wasm"))]
    let start = autostart(false, SafeMode::NoPin);
    #[cfg(not(feature = "wasm"))]
    let controller = Controller::new(state, ctx, store, trust, binding, own_mac(), bus);
    controller.run(start).await
}
