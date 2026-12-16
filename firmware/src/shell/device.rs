//! The board as a payload sees it: the [`wasm_host::Device`] implementation.
//!
//! [`EspDevice`] holds, for one payload run:
//!
//! * the [`PinLease`] on the static pin bank (GPIO, interrupts, routing);
//! * the SPI bus 0 (DMA) and UART 1 drivers, taken from the static [`HW`]
//!   home as blocking-mode [`Hw`] parts and turned async for the run, then
//!   returned on drop, because `wasm_host::Payload` needs a `'static`
//!   device and drops it inside a failed load (esp-hal's async drivers are
//!   not `Send`, so only the blocking parts can rest in a static);
//! * the LEDC ([`LedcHw`]) and ADC1 ([`AdcUnit`]) behind the ABI 3 PWM and
//!   ADC imports, and I2C bus 0 ([`Bus0`], ABI 3, ESP32 and ESP32-S3), which
//!   rest in [`HW`] the same way;
//! * the pure [`Claims`] table that decides which pins SPI, UART, I2C, the
//!   camera, GPIO interrupts, PWM outputs, ADC inputs and LED strips may
//!   hold, and the pure [`PwmTable`] of open PWM timers;
//! * the RMT channel 0 WS2812 transmitter ([`LedStrip`]) and the pure
//!   [`Strips`] table, see *LED strips (ABI 7)* below. The transmitter
//!   rests in [`HW`] between runs like the other drivers; its strips are
//!   forgotten and their pins released with the others.
//!
//! Every peripheral import follows the same order: the pure transition
//! first (claims, PWM table), then the hardware, then the new pure values
//! are committed, so a refused call changes nothing.
//!
//! # I2C (ABI 3)
//!
//! `i2c_open(0, freq)` takes the profile's mapped pins
//! ([`Profile::i2c_pins`]: SDA 26 / SCL 27 on the ESP32, SDA 5 / SCL 6 on
//! the ESP32-S3), refuses them with `Busy` while a sink route owns either,
//! claims them (`InvalidArgument` if SPI, UART, PWM, the camera or an
//! interrupt holds one), applies the clock and routes both lines open
//! drain. Re-opening reconfigures the clock. `i2c_transfer` runs one
//! bounded blocking transfer (see `super::i2c`); `Busy` before `i2c_open`.
//! Bus 1, and I2C on a profile without a map, is `Unsupported`. The pins
//! stay claimed until the payload stops.
//!
//! # Serving requests (ABI 5)
//!
//! `serve` accepts any key a payload may serve
//! ([`crate::serve::servable`]: not `sys/...`); wasm-host keeps the live
//! table and the controller routes serial requests on it to
//! `Payload::request`. `node_id` answers the node `sys/info` reports (the
//! base MAC, zero-padded).
//! `manifest` (ABI 10) answers the bytes `sys/manifest` replies with, from
//! the same board manifest ([`super::board_manifest`]).
//!
//! The four payload timers ([`super::timer`]) and the event queue
//! ([`super::irq`]) are firmware-wide statics shared with their ISRs.
//!
//! Dropping the device (payload stop, trap, reload, failed load) stops all
//! timers, cancels SPI DMA and UART transmit, closes every peripheral,
//! zeroes every PWM channel, releases every pin (interrupts off, signals
//! detached, analog pins back on the digital mux) and clears the event
//! queue. The peripherals go back to [`HW`] whatever state they were in:
//! SPI through [`SpiBus::close`] (idle, payload transfer or sink-route
//! write in flight; see `crate::periph::dma_hw`), UART, the LEDC, ADC1
//! and I2C by value (I2C forgets the payload's open, [`Bus0::close`]), so
//! the next payload can open them again.
//!
//! The controller awaits [`EspDevice::io`] alongside messages and ticks; it
//! completes SPI and UART work and pushes `DmaDone` / `UartRx` events.
//!
//! # Routes (ABI 4)
//!
//! The device keeps the payload's [`Routes`] (handles, keys, what each sink
//! owns); all decisions are in `crate::route`.
//!
//! * `route_source` (feature `espnow`): `TestPattern` only (`Camera` is
//!   `Unsupported` until the OV2640 driver lands): the generated pattern
//!   for RGB565, the baked 240×240 / 120×120 JPEG frames for JPEG (feature
//!   `cam-fixtures`, on for ESP32 and ESP32-S3; another JPEG size is
//!   `InvalidArgument`, and without the feature `Unsupported`); the key must travel over
//!   ESP-NOW (`app/...`, at most 64 bytes) and a chunk must fit one frame
//!   (≤ 167 data bytes), else `Unsupported`. The route is entered in the
//!   radio task's [`SOURCES`](super::radio::SOURCES) table, which sends it.
//! * `route_sink`: bus 0 only (`InvalidArgument` otherwise), `Busy` if the
//!   bus is not open or a payload transfer is in flight, or another sink
//!   owns the bus, pin or key. The D/C pin must be a payload GPIO the chip
//!   lets drive (`Unsupported` otherwise) and not routed to SPI or UART or
//!   armed for an interrupt (`InvalidArgument`); a pin the payload already
//!   drives as an output is taken over. While the route runs the payload's
//!   `spi_open` / `spi_transfer` on the bus and `gpio_*` / `gpio_irq` on
//!   the D/C pin are `Busy`, and `uart_open` cannot take the pin.
//! * The controller hands every message on a sink route's key to
//!   [`EspDevice::route_message`] instead of `on_message`. It steps the
//!   route, then for each transfer drives D/C and DMAs the bytes
//!   ([`SpiBus::write_route`]) from the received buffer, and raises
//!   `RouteFrames` / `RouteDropped`. A failed transfer stops the route
//!   (bus and pin released, `RouteStopped` with `Transport`).
//! * `route_stop` releases the route and purges its pending events;
//!   `route_stat` reads the sink's counters or the source's in the table.
//!   Dropping the device clears every route.
//!
//! # LED strips (ABI 7)
//!
//! The decisions are in `crate::ledstrip` ([`Strips`], the encoder,
//! the deadline and latch wait); the transmitter is [`super::ledstrip`].
//! The board drives one strip of at most [`ledstrip::LEDS`] LEDs on RMT
//! channel 0 (8 on the ESP32-S3, 10 on the ESP32).
//!
//! * `ledstrip_open`: `Unsupported` if the RMT did not come up at boot.
//!   The pin is checked and claimed as
//!   [`LedStrip`](crate::periph::claims::Owner::LedStrip)
//!   ([`Claims::claim_ledstrip`]: a missing pin is `InvalidArgument`, a
//!   reserved or input-only one `Unsupported`, one held by SPI, UART, PWM,
//!   I2C, the camera or an armed interrupt `InvalidArgument`), and a pin a
//!   sink route drives as D/C is `InvalidArgument` too. Then the table
//!   decides: the open strip's pin gets the same handle with the new
//!   length, a second pin is `NoResources`, a chain longer than
//!   [`ledstrip::LEDS`] `Unsupported`. A new pin is first driven low as a
//!   plain output, then `RMT_SIG_0` is routed to it ([`PinBank::route_out`];
//!   the RMT idles low). Nothing is sent.
//! * `ledstrip_write`: `Busy` for a handle that is not open,
//!   `InvalidArgument` for a frame longer than the strip, then
//!   [`LedStrip::send`] (latch wait, transmit, bounded wait); a failed or
//!   late transmission is `Transport`.
//! * `ledstrip_close`: `Busy` for a handle that is not open; the pin is
//!   unrouted to idle plain GPIO and its claim dropped (the LEDs keep their
//!   colours). Dropping the device closes every strip.
//! * While a strip is open, `gpio_*` and `gpio_irq` on its pin are refused
//!   (`InvalidArgument`), and SPI, UART, PWM, I2C, the camera and sink
//!   routes cannot take it.

use core::cell::RefCell;

use super::i2c::{self, Bus0};
use crate::chip::{Direction, Profile};
use crate::ledstrip::{StripHandle, Strips};
use crate::periph::claims::{Claims, pins};
use crate::periph::pwm::PwmTable;
use crate::route::sink::{SinkRoute, transfers};
use crate::route::stopped_event;
use crate::route::table::{Kind, Routes};
use embassy_futures::select::select;
use embassy_sync::blocking_mutex::Mutex;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_time::Instant;
use middleware::loader::is_system_key;
use middleware::wasm_abi::events::EventKind;
use middleware::{Key, SenderId};
use wasm_host::I2cConfig;
use wasm_host::{
    AbiError, Device, DmaChannel, Edge, LedStripSpec, Pull, PwmSpec, RouteStat, SinkConfig,
    SpiConfig, TimerSpec, UartConfig,
};
#[cfg(feature = "espnow")]
use wasm_host::{Source, SourceConfig};
#[cfg(feature = "esp32")]
use {super::camera, crate::periph::claims::Owner, wasm_host::CameraPins};

use super::adc::AdcUnit;
use super::bus::Bus;
use super::gpio::{PINS, PinBank, PinLease};
use super::ledstrip::{self, LedStrip};
use super::pwm::{self, LedcHw};
use super::spi::{self, SpiBus, SpiParts};
use super::uart1::{self, Uart1Parts, Uart1Port};
use super::{irq, timer};

/// Idle peripherals a payload drives besides pins and timers.
pub struct Hw {
    /// SPI bus 0, if its driver came up at boot.
    pub spi: Option<SpiParts>,
    /// UART 1, if its driver came up at boot.
    pub uart: Option<Uart1Parts>,
    /// The LED controller (PWM).
    pub ledc: Option<LedcHw>,
    /// ADC1.
    pub adc: Option<AdcUnit>,
    /// I2C bus 0 (ESP32, ESP32-S3), if its driver came up at boot.
    pub i2c: Option<Bus0>,
    /// RMT channel 0 as the LED-strip transmitter, if it came up at boot.
    pub ledstrip: Option<LedStrip>,
}

/// The same peripherals, async, during a payload run.
struct Live {
    spi: Option<SpiBus>,
    uart: Option<Uart1Port>,
    ledc: Option<LedcHw>,
    adc: Option<AdcUnit>,
    i2c: Option<Bus0>,
    ledstrip: Option<LedStrip>,
}

/// Where [`Hw`] rests between payload runs.
pub struct HwHome(Mutex<CriticalSectionRawMutex, RefCell<Option<Hw>>>);

/// The firmware's payload peripherals.
pub static HW: HwHome = HwHome(Mutex::new(RefCell::new(None)));

impl HwHome {
    /// Stores `hw` (at boot, and when a device is dropped).
    pub fn put(&self, hw: Hw) {
        self.0.lock(|c| {
            if let Ok(mut slot) = c.try_borrow_mut() {
                *slot = Some(hw);
            }
        });
    }

    fn take(&self) -> Option<Hw> {
        self.0
            .lock(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take()))
    }
}

/// Milliseconds since boot, wrapping.
pub fn now_ms() -> u32 {
    Instant::now().as_millis() as u32
}

/// The board as a payload sees it.
pub struct EspDevice {
    pins: PinLease,
    hw: Option<Live>,
    claims: Claims,
    pwm: PwmTable,
    routes: Routes,
    strips: Strips,
    /// The camera source route's handle, while one runs.
    #[cfg(feature = "esp32")]
    camera: Option<u8>,
    profile: &'static Profile,
    bus: &'static Bus,
    /// What `node_id` answers.
    node: SenderId,
}

impl EspDevice {
    /// A device for one payload run; `None` while another device holds the
    /// pins. `node` is the node id `sys/info` reports.
    pub fn new(profile: &'static Profile, bus: &'static Bus, node: SenderId) -> Option<Self> {
        let pins = PINS.lease()?;
        irq::clear();
        let hw = HW.take().map(|h| Live {
            spi: h.spi.map(SpiBus::new),
            uart: h.uart.map(Uart1Port::new),
            ledc: h.ledc,
            adc: h.adc,
            i2c: h.i2c,
            ledstrip: h.ledstrip,
        });
        #[cfg(feature = "espnow")]
        super::radio::with_sources(|t| t.clear());
        Some(EspDevice {
            pins,
            hw,
            claims: Claims::new(),
            pwm: PwmTable::new(),
            routes: Routes::new(),
            strips: Strips::new(ledstrip::LIMITS),
            #[cfg(feature = "esp32")]
            camera: None,
            profile,
            bus,
            node,
        })
    }

    fn i2c(&mut self) -> Result<&mut Bus0, AbiError> {
        self.hw
            .as_mut()
            .and_then(|h| h.i2c.as_mut())
            .ok_or(AbiError::Unsupported)
    }

    /// Starts the camera source route (ESP32-CAM, R15).
    #[cfg(all(feature = "esp32", feature = "espnow"))]
    fn start_camera(
        &mut self,
        pins: CameraPins,
        key: Key<'_>,
        cfg: SourceConfig,
    ) -> Result<u8, AbiError> {
        if !self.profile.camera() || !camera::present() {
            return Err(AbiError::Unsupported);
        }
        if self.camera.is_some() {
            return Err(AbiError::Busy);
        }
        let route = crate::route::SourceRoute::camera(cfg, now_ms())?;
        let route_key =
            crate::route::sources::RouteKey::from_key(key).map_err(|_| AbiError::Unsupported)?;
        if pins.all().into_iter().any(|p| self.routes.owns_pin(p)) {
            return Err(AbiError::Busy);
        }
        let claims = self.claims.claim_camera(self.profile, &pins)?;
        let free = camera::prepare()?;
        let (routes, handle) = self.routes.add(key, Kind::Source)?;
        self.pins.with(|b| camera::route(b, &pins))?;
        self.claims = claims;
        self.routes = routes;
        self.camera = Some(handle);
        super::radio::with_sources(|t| t.start(handle, route_key, route));
        self.bus.log(format_args!(
            "camera: route {handle} {}x{} JPEG every {} ms on {key} (frame buffer {} B, DMA ring {} B, heap {free} B free)",
            cfg.width,
            cfg.height,
            cfg.period_ms,
            camera::FRAME_BYTES,
            camera::RING_BYTES,
        ));
        Ok(handle)
    }

    /// Gives the camera's pins back when its route ends.
    #[cfg(feature = "esp32")]
    fn release_camera(&mut self, handle: u8) {
        if self.camera == Some(handle) {
            self.camera = None;
            let old = self.claims.pins_of(Owner::Camera);
            self.claims = self.claims.release(Owner::Camera);
            self.pins
                .with(|b| {
                    for p in pins(old) {
                        b.unroute(p);
                    }
                    Ok(())
                })
                .ok();
        }
    }

    fn ledstrip(&mut self) -> Result<&mut LedStrip, AbiError> {
        self.hw
            .as_mut()
            .and_then(|h| h.ledstrip.as_mut())
            .ok_or(AbiError::Unsupported)
    }

    fn spi(&mut self) -> Result<&mut SpiBus, AbiError> {
        self.hw
            .as_mut()
            .and_then(|h| h.spi.as_mut())
            .ok_or(AbiError::Unsupported)
    }

    fn uart(&mut self) -> Result<&mut Uart1Port, AbiError> {
        self.hw
            .as_mut()
            .and_then(|h| h.uart.as_mut())
            .ok_or(AbiError::Unsupported)
    }

    fn ledc(&mut self) -> Result<&mut LedcHw, AbiError> {
        self.hw
            .as_mut()
            .and_then(|h| h.ledc.as_mut())
            .ok_or(AbiError::Unsupported)
    }

    /// `Busy` while a sink route drives `pin` as its D/C pin.
    fn check_route_pin(&self, pin: u8) -> Result<(), AbiError> {
        if self.routes.owns_pin(pin) {
            Err(AbiError::Busy)
        } else {
            Ok(())
        }
    }

    /// The sink route consuming messages on `key`, if any: such messages go
    /// to [`EspDevice::route_message`], not to the payload.
    pub fn sink_for(&self, key: Key<'_>) -> Option<u8> {
        self.routes.sink_for(key).map(|(h, _)| h)
    }

    /// Runs one message received on sink route `handle`'s key: steps the
    /// route, makes its bus transfers (D/C per segment) and raises its
    /// events. Bounded: at most `MAX_TRANSFERS` transfers, each bounded by
    /// the SPI route timeout.
    pub async fn route_message(&mut self, handle: u8, msg: &[u8]) {
        let Some((_, route)) = self.routes.get(handle).and_then(|e| match e.kind {
            Kind::Sink { route, .. } => Some((handle, route)),
            Kind::Source => None,
        }) else {
            return;
        };
        let (next, plan) = route.receive(msg);
        self.routes = self.routes.with_sink(handle, next);
        let cfg = *next.config();
        let mut result = Ok(());
        for segment in transfers(&cfg.preamble, &plan) {
            result = match self.pins.with(|b| b.write(cfg.dc_pin, segment.dc)) {
                Ok(()) => match self.spi() {
                    Ok(spi) => spi.write_route(segment.bytes).await,
                    Err(e) => Err(e),
                },
                Err(e) => Err(e),
            };
            if result.is_err() {
                break;
            }
        }
        let time_us = irq::now_us() as u32;
        match result {
            Ok(()) => {
                for event in plan.report().events(handle, time_us).into_iter().flatten() {
                    irq::push(event);
                }
            }
            Err(_) => {
                if self.release_route(handle).is_ok() {
                    irq::push(stopped_event(handle, AbiError::Transport, time_us));
                }
            }
        }
    }

    /// Frees route `handle`: a source leaves the radio table; a sink gives
    /// its bus and D/C pin back to the payload (the pin stays an output at
    /// its last level).
    fn release_route(&mut self, handle: u8) -> Result<(), AbiError> {
        let (routes, _entry) = self.routes.remove(handle)?;
        self.routes = routes;
        #[cfg(feature = "esp32")]
        self.release_camera(handle);
        #[cfg(feature = "espnow")]
        if _entry.kind == Kind::Source {
            super::radio::with_sources(|t| t.stop(handle));
        }
        Ok(())
    }

    /// Drops a GPIO interrupt claim when the pin is reconfigured.
    fn reconfigure(&mut self, pin: u8) -> Result<(), AbiError> {
        self.check_route_pin(pin)?;
        self.claims.check_gpio(pin)?;
        self.claims = self.claims.set_irq(self.profile, pin, false)?;
        Ok(())
    }

    /// Completes SPI or UART work; pending forever when none is running.
    pub async fn io(&mut self) {
        match self.hw.as_mut() {
            Some(Live { spi, uart, .. }) => {
                let spi_done = async {
                    match spi {
                        Some(s) => s.completion().await,
                        None => core::future::pending().await,
                    }
                };
                let uart_step = async {
                    match uart {
                        Some(u) => u.io().await,
                        None => core::future::pending().await,
                    }
                };
                select(spi_done, uart_step).await;
            }
            None => core::future::pending().await,
        }
    }
}

impl Drop for EspDevice {
    fn drop(&mut self) {
        timer::stop_all();
        #[cfg(feature = "espnow")]
        super::radio::with_sources(|t| t.clear());
        if let Some(mut live) = self.hw.take() {
            if let Some(ledc) = live.ledc.as_mut() {
                ledc.zero_all();
            }
            HW.put(Hw {
                spi: live.spi.and_then(SpiBus::close),
                uart: live.uart.map(Uart1Port::close),
                ledc: live.ledc,
                adc: live.adc,
                i2c: live.i2c.map(Bus0::close),
                ledstrip: live.ledstrip,
            });
        }
        irq::clear();
        // `pins` drops next and releases every pin.
    }
}

/// Re-routes the pins of one peripheral: pins in `old` but not `new` go
/// back to plain GPIO, then `route` connects the new ones.
fn reroute(
    bank: &mut PinBank,
    old: u64,
    new: u64,
    route: impl FnOnce(&mut PinBank) -> Result<(), AbiError>,
) -> Result<(), AbiError> {
    for p in pins(old & !new) {
        bank.unroute(p);
    }
    route(bank)
}

impl Device for EspDevice {
    fn log(&mut self, line: &str) {
        self.bus.log(format_args!("{line}"));
    }

    fn publish(&mut self, key: Key<'_>, data: &[u8]) -> Result<(), AbiError> {
        if is_system_key(key) {
            return Err(AbiError::InvalidKey);
        }
        #[cfg(feature = "espnow")]
        if crate::radio::goes_over_air(key) {
            super::radio::send(key, data);
        }
        self.bus.publish(key, data).map_err(|_| AbiError::Transport)
    }

    fn now_ms(&mut self) -> u32 {
        now_ms()
    }

    fn gpio_output(&mut self, pin: u8) -> Result<(), AbiError> {
        self.reconfigure(pin)?;
        self.pins.with(|b| b.output(pin))
    }

    fn gpio_input(&mut self, pin: u8, pull: Pull) -> Result<(), AbiError> {
        self.reconfigure(pin)?;
        self.pins.with(|b| b.input(pin, pull))
    }

    fn gpio_write(&mut self, pin: u8, high: bool) -> Result<(), AbiError> {
        self.check_route_pin(pin)?;
        self.claims.check_gpio(pin)?;
        self.pins.with(|b| b.write(pin, high))
    }

    fn gpio_read(&mut self, pin: u8) -> Result<bool, AbiError> {
        self.check_route_pin(pin)?;
        self.claims.check_gpio(pin)?;
        self.pins.with(|b| b.read(pin))
    }

    fn now_us(&mut self) -> u32 {
        irq::now_us() as u32
    }

    fn irq_overflow(&mut self) -> u32 {
        irq::take_overflow()
    }

    fn gpio_irq(&mut self, pin: u8, edge: Edge) -> Result<(), AbiError> {
        self.check_route_pin(pin)?;
        let next = self.claims.set_irq(self.profile, pin, edge != Edge::Off)?;
        self.pins.with(|b| b.set_irq(pin, edge))?;
        self.claims = next;
        Ok(())
    }

    fn timer_start(&mut self, spec: TimerSpec) -> Result<(), AbiError> {
        timer::start(spec)
    }

    fn timer_stop(&mut self, id: u8) -> Result<(), AbiError> {
        timer::stop(id)
    }

    fn spi_open(&mut self, cfg: SpiConfig) -> Result<(), AbiError> {
        if self.routes.owns_bus(cfg.bus) {
            return Err(AbiError::Busy);
        }
        let next = self.claims.claim_spi(self.profile, &cfg)?;
        let old = self.claims.spi_pins();
        let bus = self.spi()?;
        if bus.busy() {
            return Err(AbiError::Busy);
        }
        bus.open(&cfg)?;
        self.pins.with(|b| {
            reroute(b, old, next.spi_pins(), |b| {
                b.route_out(cfg.sck, spi::SCK)?;
                if let Some(p) = cfg.mosi {
                    b.route_out(p, spi::MOSI)?;
                }
                match cfg.miso {
                    Some(p) => b.route_in(p, spi::MISO)?,
                    None => spi::MISO.connect_to(&esp_hal::gpio::Level::Low),
                }
                match cfg.cs {
                    Some(p) => b.route_out(p, spi::CS),
                    None => Ok(()),
                }
            })
        })?;
        self.claims = next;
        Ok(())
    }

    fn spi_transfer(&mut self, bus: u8, tx: &[u8], len: usize) -> Result<(), AbiError> {
        if bus != 0 {
            return Err(AbiError::InvalidArgument);
        }
        if self.routes.owns_bus(bus) {
            return Err(AbiError::Busy);
        }
        self.spi()?.transfer(tx, len)
    }

    fn dma_read(&mut self, channel: DmaChannel, out: &mut [u8]) -> Result<usize, AbiError> {
        match channel {
            DmaChannel::Spi0 => self.spi()?.read(out),
            // Transmit only: nothing to read back.
            DmaChannel::Uart1Tx => Ok(0),
        }
    }

    fn uart_open(&mut self, cfg: UartConfig) -> Result<(), AbiError> {
        if [cfg.tx, cfg.rx]
            .into_iter()
            .flatten()
            .any(|p| self.routes.owns_pin(p))
        {
            return Err(AbiError::Busy);
        }
        let next = self.claims.claim_uart(self.profile, &cfg)?;
        let old = self.claims.uart_pins();
        let port = self.uart()?;
        if port.busy() {
            return Err(AbiError::Busy);
        }
        port.open(&cfg)?;
        self.pins.with(|b| {
            reroute(b, old, next.uart_pins(), |b| {
                if let Some(p) = cfg.tx {
                    b.route_out(p, uart1::TXD)?;
                }
                match cfg.rx {
                    Some(p) => b.route_in(p, uart1::RXD),
                    None => Ok(()),
                }
            })
        })?;
        self.claims = next;
        Ok(())
    }

    fn uart_write(&mut self, port: u8, data: &[u8]) -> Result<(), AbiError> {
        self.uart()?.write(port, data)
    }

    fn uart_read(&mut self, port: u8, out: &mut [u8]) -> Result<usize, AbiError> {
        self.uart()?.read(port, out)
    }

    fn pwm_open(&mut self, spec: PwmSpec) -> Result<(), AbiError> {
        let (next, step) = self.pwm.open(self.profile, spec)?;
        self.ledc()?.open(&step)?;
        self.pwm = next;
        Ok(())
    }

    fn pwm_set(&mut self, timer: u8, channel: u8, duty: u16) -> Result<(), AbiError> {
        let (next, step) = self.pwm.set(self.profile, timer, channel, duty)?;
        let signal = pwm::signal(step.channel).ok_or(AbiError::Unsupported)?;
        let claims = match step.route {
            Some(pin) => {
                self.check_route_pin(pin)?;
                self.claims.claim_pwm(self.profile, pin)?
            }
            None => self.claims,
        };
        self.ledc()?.set(step.channel, step.raw);
        if let Some(pin) = step.route {
            self.pins.with(|b| b.route_out(pin, signal))?;
        }
        self.pwm = next;
        self.claims = claims;
        Ok(())
    }

    fn pwm_stop(&mut self, timer: u8) -> Result<(), AbiError> {
        let (next, step) = self.pwm.stop(self.profile, timer)?;
        let Some(step) = step else { return Ok(()) };
        let ledc = self.ledc()?;
        for ch in step.channels {
            ledc.set(ch, 0);
        }
        let mut claims = self.claims;
        for pin in step.pins.into_iter().flatten() {
            self.pins.with(|b| b.drive_low(pin))?;
            claims = claims.release_pwm(pin);
        }
        self.pwm = next;
        self.claims = claims;
        Ok(())
    }

    fn adc_read(&mut self, pin: u8) -> Result<u16, AbiError> {
        self.check_route_pin(pin)?;
        let next = self.claims.claim_adc(self.profile, pin)?;
        let adc = self
            .hw
            .as_mut()
            .and_then(|h| h.adc.as_mut())
            .ok_or(AbiError::Unsupported)?;
        let raw = self.pins.with(|b| b.analog(pin, || adc.read(pin)))?;
        self.claims = next;
        Ok(raw)
    }

    fn i2c_open(&mut self, cfg: I2cConfig) -> Result<(), AbiError> {
        let (sda, scl) = self.profile.i2c_pins(cfg.bus)?;
        if [sda, scl].into_iter().any(|p| self.routes.owns_pin(p)) {
            return Err(AbiError::Busy);
        }
        let next = self.claims.claim_i2c(self.profile, sda, scl)?;
        self.i2c()?.open(&cfg)?;
        self.pins.with(|b| {
            b.route_open_drain(sda, i2c::SDA.0, i2c::SDA.1)?;
            b.route_open_drain(scl, i2c::SCL.0, i2c::SCL.1)
        })?;
        self.claims = next;
        Ok(())
    }

    fn i2c_transfer(
        &mut self,
        bus: u8,
        addr: u8,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), AbiError> {
        self.profile.i2c_pins(bus)?;
        self.i2c()?.transfer(addr, tx, rx)
    }

    #[cfg(feature = "espnow")]
    fn route_source(
        &mut self,
        source: Source,
        key: Key<'_>,
        cfg: SourceConfig,
    ) -> Result<u8, AbiError> {
        if !crate::radio::carries_routes(key) {
            return Err(AbiError::Unsupported);
        }
        match source {
            Source::TestPattern => {}
            #[cfg(feature = "esp32")]
            Source::Camera(pins) => return self.start_camera(pins, key, cfg),
            #[cfg(not(feature = "esp32"))]
            Source::Camera(_) => return Err(AbiError::Unsupported),
        }
        let route = crate::route::SourceRoute::new(cfg, now_ms())?;
        let route_key =
            crate::route::sources::RouteKey::from_key(key).map_err(|_| AbiError::Unsupported)?;
        let (routes, handle) = self.routes.add(key, Kind::Source)?;
        self.routes = routes;
        super::radio::with_sources(|t| t.start(handle, route_key, route));
        Ok(handle)
    }

    fn route_sink(&mut self, key: Key<'_>, bus: u8, cfg: &SinkConfig) -> Result<u8, AbiError> {
        if bus != 0 {
            return Err(AbiError::InvalidArgument);
        }
        let dc = cfg.dc_pin;
        self.profile.check_pin(dc, Direction::Output)?;
        if self.claims.owner(dc).is_some() {
            return Err(AbiError::InvalidArgument);
        }
        let spi = self.spi()?;
        if !spi.is_open() || spi.busy() {
            return Err(AbiError::Busy);
        }
        let (routes, handle) = self.routes.add(
            key,
            Kind::Sink {
                bus,
                route: SinkRoute::new(*cfg),
            },
        )?;
        // Take the pin over as an output (it may already be one) at the
        // data level, ready for the first frame's preamble.
        self.pins.with(|b| {
            b.output(dc)?;
            b.write(dc, true)
        })?;
        self.routes = routes;
        Ok(handle)
    }

    fn route_stop(&mut self, handle: u8) -> Result<(), AbiError> {
        self.release_route(handle)?;
        let source = i32::from(handle);
        for kind in [
            EventKind::RouteFrames,
            EventKind::RouteDropped,
            EventKind::RouteStopped,
        ] {
            irq::purge(kind, source);
        }
        Ok(())
    }

    fn route_stat(&mut self, handle: u8, stat: RouteStat) -> Result<u32, AbiError> {
        let entry = self.routes.get(handle).ok_or(AbiError::Busy)?;
        let stats = match entry.kind {
            Kind::Sink { route, .. } => route.stats(),
            #[cfg(feature = "espnow")]
            Kind::Source => {
                super::radio::read_sources(|t| t.stats(handle)).ok_or(AbiError::Busy)?
            }
            #[cfg(not(feature = "espnow"))]
            Kind::Source => return Err(AbiError::Busy),
        };
        Ok(stat.of(&stats))
    }

    fn serve(&mut self, key: Key<'_>) -> Result<(), AbiError> {
        crate::serve::servable(key)
    }

    fn node_id(&mut self) -> Result<SenderId, AbiError> {
        Ok(self.node)
    }

    /// The same bytes `sys/manifest` replies with: the boot-time board
    /// manifest ([`super::board_manifest`]) carrying this node's id.
    fn manifest(&mut self, out: &mut [u8]) -> Result<usize, AbiError> {
        super::board_manifest(self.profile)
            .with_node(self.node)
            .encode(out)
            .ok_or(AbiError::NoResources)
    }

    fn ledstrip_open(&mut self, spec: LedStripSpec) -> Result<u8, AbiError> {
        self.ledstrip()?;
        let pin = spec.pin;
        let claims = self.claims.claim_ledstrip(self.profile, pin)?;
        // A sink route's D/C pin is held by another peripheral.
        self.check_route_pin(pin)
            .map_err(|_| AbiError::InvalidArgument)?;
        let reopen = self.strips.on_pin(pin).is_some();
        let (strips, handle) = self.strips.open(spec)?;
        if !reopen {
            // Low first, so connecting the RMT (idle low) makes no pulse.
            self.pins.with(|b| {
                b.output(pin)?;
                b.route_out(pin, ledstrip::SIGNAL)
            })?;
        }
        self.claims = claims;
        self.strips = strips;
        Ok(handle.get())
    }

    fn ledstrip_write(&mut self, handle: u8, grb: &[u8]) -> Result<(), AbiError> {
        self.strips.frame(StripHandle::new(handle)?, grb.len())?;
        self.ledstrip()?.send(grb)
    }

    fn ledstrip_close(&mut self, handle: u8) -> Result<(), AbiError> {
        let (strips, spec) = self.strips.close(StripHandle::new(handle)?)?;
        self.strips = strips;
        self.claims = self.claims.release_ledstrip(spec.pin);
        self.pins.with(|b| {
            b.unroute(spec.pin);
            Ok(())
        })
    }
}
