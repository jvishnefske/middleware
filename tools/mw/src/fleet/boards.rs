//! The boards on USB: what each USB id is, and what each board says.
//!
//! The table is `tests/hil/boards.py`'s, row for row, so `mw fleet` and
//! the justfile recipes number the same devices the same way:
//!
//! ```text
//! USB id        what it is                 chips                first firmware
//! 2e8a:0009     rp-base (running)          rp2040 rp2350        BOOTSEL (picotool)
//! 2e8a:000f     Pico 2 in BOOTSEL          rp2350               picotool, factory image
//! 2e8a:0003     Pico in BOOTSEL            rp2040               picotool
//! 303a:1001     Espressif USB-JTAG         esp32s3 esp32c3      the ESP ROM
//! 10c4:ea60 1a86:7523 1a86:55d4 0403:6001
//!               a UART bridge              esp32 esp8266 ...    the ESP ROM (DTR/RTS)
//! 1366:0105     EVKB on-board J-Link       rt1050               SWD (source tree only)
//! 1fc9:0094     imxrt-base (running)       rt1050               SWD (source tree only)
//! 0403:6011     KD240 console (if 01,      linux-aarch64        none: a Linux board is
//!               product "KD Carrier Card")                      enrolled, not flashed
//! 1209:0001     stm32-base (if 00, by      stm32g0b1            DFU or SWD
//!               product string)
//! 0d28:0204     micro:bit v2 DAPLink       nrf52833             SWD (probe-rs)
//! 0483:df11     STM32 ROM DFU              stm32g0b1            dfu-util, internal flash
//! 2e8a:000c, ST-Link ids, 1366:xxxx        a debug probe: the target is named with --chip
//! ```
//!
//! Anything else is never listed and never touched. Discovery reads sysfs
//! and, for a board with a serial port, asks `sys/info` once through this
//! executable's `ctl` applet; it never drives a probe's debug port.
//!
//! A KD240's console is also its bootloader's: a byte that arrives during
//! U-Boot's countdown stops the boot. So that console is **not asked**
//! unless `--ask-console` says the board is known to be up.

use super::run::{Cmd, Runner};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a USB id says a device is.
#[derive(Debug, PartialEq, Eq)]
pub struct UsbKind {
    /// The family name shown in listings.
    pub family: &'static str,
    /// The chips `sys/info` may report for it (for a probe: the chips this
    /// repository can write through one).
    pub chips: &'static [&'static str],
    /// In a ROM bootloader: no serial port to ask.
    pub bootsel: bool,
    /// A debug probe (SWD): its target is whatever it is wired to.
    pub probe: bool,
}

const fn kind(family: &'static str, chips: &'static [&'static str]) -> UsbKind {
    UsbKind {
        family,
        chips,
        bootsel: false,
        probe: false,
    }
}

const ESP_ANY: &[&str] = &["esp32", "esp32c3", "esp32s3", "esp8266"];
const RT1050: &[&str] = &["imxrt1052", "rt1050"];
/// Chips a debug probe can be told to write (`--chip`).
pub const PROBE_CHIPS: &[&str] = &["nrf52833", "stm32g0b1"];

static RP_BASE: UsbKind = kind("rp-base", &["rp2040", "rp2350"]);
static RP2350_BOOTSEL: UsbKind = UsbKind {
    bootsel: true,
    ..kind("rp2350-bootsel", &["rp2350"])
};
static RP2040_BOOTSEL: UsbKind = UsbKind {
    bootsel: true,
    ..kind("rp2040-bootsel", &["rp2040"])
};
static ESP_USB_JTAG: UsbKind = kind("esp-usb-jtag", &["esp32c3", "esp32s3"]);
static UART_BRIDGE: UsbKind = kind("uart-bridge", ESP_ANY);
static RT1050_OPENSDA: UsbKind = kind("rt1050-opensda", RT1050);
static RT1050_USB: UsbKind = kind("rt1050-usb", RT1050);
static MICROBIT: UsbKind = kind("microbit-daplink", &["nrf52833"]);
static STM32_DFU: UsbKind = UsbKind {
    bootsel: true,
    ..kind("stm32-dfu", &["stm32g0b1"])
};
static DEBUG_PROBE: UsbKind = UsbKind {
    probe: true,
    ..kind("debug-probe", PROBE_CHIPS)
};
static STLINK: UsbKind = UsbKind {
    probe: true,
    ..kind("stlink", PROBE_CHIPS)
};
static JLINK: UsbKind = UsbKind {
    probe: true,
    ..kind("jlink", PROBE_CHIPS)
};
static KD240_CONSOLE: UsbKind = kind("kd240-console", &["linux-aarch64"]);
static STM32_BASE: UsbKind = kind("stm32-base", &["stm32g0b1"]);

/// ST-Link V2, V2-1 and V3 product ids (the ones probe-rs knows).
const STLINK_PIDS: &[u16] = &[
    0x3748, 0x374A, 0x374B, 0x374D, 0x374E, 0x374F, 0x3752, 0x3753, 0x3754,
];

/// The kind of a USB device, or `None` (never listed, never probed).
/// `product` and `interface` settle the two ids shared with devices that
/// are not ours (0403:6011 is also a JTAG adapter; 1209:0001 is a shared
/// test id).
pub fn usb_kind(
    vid: u16,
    pid: u16,
    product: &str,
    interface: Option<u8>,
) -> Option<&'static UsbKind> {
    match (vid, pid) {
        (0x0403, 0x6011) => {
            (product == "KD Carrier Card" && interface == Some(1)).then_some(&KD240_CONSOLE)
        }
        (0x1209, 0x0001) => {
            (product == "stm32-base" && interface == Some(0)).then_some(&STM32_BASE)
        }
        (0x2E8A, 0x0009) => Some(&RP_BASE),
        (0x2E8A, 0x000F) => Some(&RP2350_BOOTSEL),
        (0x2E8A, 0x0003) => Some(&RP2040_BOOTSEL),
        (0x2E8A, 0x000C) => Some(&DEBUG_PROBE),
        (0x303A, 0x1001) => Some(&ESP_USB_JTAG),
        (0x10C4, 0xEA60) | (0x1A86, 0x7523 | 0x55D4) | (0x0403, 0x6001) => Some(&UART_BRIDGE),
        (0x1366, 0x0105) => Some(&RT1050_OPENSDA),
        (0x1FC9, 0x0094) => Some(&RT1050_USB),
        (0x0D28, 0x0204) => Some(&MICROBIT),
        (0x0483, 0xDF11) => Some(&STM32_DFU),
        (0x0483, p) if STLINK_PIDS.contains(&p) => Some(&STLINK),
        // SEGGER's vendor id is J-Links only; 0105 (above) is the EVKB's.
        (0x1366, _) => Some(&JLINK),
        _ => None,
    }
}

/// A serial port with a USB parent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbTty {
    /// `/dev/ttyACM0`.
    pub path: String,
    pub vid: u16,
    pub pid: u16,
    pub product: String,
    pub serial: String,
    /// The USB device's sysfs directory (one per physical device).
    pub usb: PathBuf,
    /// `bInterfaceNumber` of the interface the port belongs to.
    pub interface: Option<u8>,
}

/// A USB device (for ROM bootloaders and probes, which may have no port).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbDevice {
    pub vid: u16,
    pub pid: u16,
    pub product: String,
    pub serial: String,
    pub usb: PathBuf,
}

fn read(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

fn hex16(p: &Path) -> Option<u16> {
    u16::from_str_radix(&read(p)?, 16).ok()
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(Result::ok).map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    v
}

/// Every tty under `sys_root` (normally `/sys`) with a USB parent, in name
/// order.
pub fn usb_ttys(sys_root: &Path) -> Vec<UsbTty> {
    let mut out = Vec::new();
    for tty in sorted_entries(&sys_root.join("class/tty")) {
        let name = tty
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        // .../usbX/X-Y/X-Y:1.0/ttyACM0, or .../X-Y:1.0/ttyUSB0/tty/ttyUSB0.
        let Ok(dev) = std::fs::canonicalize(tty.join("device")) else {
            continue;
        };
        let Some(usb) = dev.ancestors().find(|p| p.join("idVendor").exists()) else {
            continue;
        };
        let (Some(vid), Some(pid)) = (hex16(&usb.join("idVendor")), hex16(&usb.join("idProduct")))
        else {
            continue;
        };
        // The interface is the port node itself or a parent of it.
        let interface = dev
            .ancestors()
            .take(3)
            .find_map(|p| read(&p.join("bInterfaceNumber")))
            .and_then(|s| u8::from_str_radix(&s, 16).ok());
        out.push(UsbTty {
            path: format!("/dev/{name}"),
            vid,
            pid,
            product: read(&usb.join("product")).unwrap_or_default(),
            serial: read(&usb.join("serial")).unwrap_or_default(),
            usb: usb.to_path_buf(),
            interface,
        });
    }
    out
}

/// Every USB device under `sys_root`, in sysfs order.
pub fn usb_devices(sys_root: &Path) -> Vec<UsbDevice> {
    sorted_entries(&sys_root.join("bus/usb/devices"))
        .into_iter()
        .filter_map(|d| {
            let vid = hex16(&d.join("idVendor"))?;
            Some(UsbDevice {
                vid,
                pid: hex16(&d.join("idProduct")).unwrap_or(0),
                product: read(&d.join("product")).unwrap_or_default(),
                serial: read(&d.join("serial")).unwrap_or_default(),
                usb: std::fs::canonicalize(&d).unwrap_or(d),
            })
        })
        .collect()
}

/// One board on USB: how to reach it and what it said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Board {
    /// The serial port, or empty (a ROM bootloader, a probe without one).
    pub port: String,
    pub kind: &'static UsbKind,
    /// `VID:PID` as sysfs prints it (lowercase hex).
    pub usb_id: String,
    pub serial: String,
    pub usb: PathBuf,
    /// `sys/info`, when the board was asked and answered.
    pub info: Option<BTreeMap<String, String>>,
    /// Why it did not answer, or why it was not asked.
    pub error: Option<String>,
}

impl Board {
    fn new(
        port: &str,
        kind: &'static UsbKind,
        vid: u16,
        pid: u16,
        serial: &str,
        usb: &Path,
    ) -> Board {
        Board {
            port: port.to_string(),
            kind,
            usb_id: format!("{vid:04x}:{pid:04x}"),
            serial: serial.to_string(),
            usb: usb.to_path_buf(),
            info: None,
            error: None,
        }
    }

    /// The chip `sys/info` named.
    pub fn chip(&self) -> Option<&str> {
        self.info.as_ref()?.get("chip").map(String::as_str)
    }

    /// probe-rs's `VID:PID[:SERIAL]` for this device.
    pub fn probe_selector(&self) -> String {
        if self.serial.is_empty() {
            self.usb_id.clone()
        } else {
            format!("{}:{}", self.usb_id, self.serial)
        }
    }

    /// The port, else the serial, else the sysfs path: what a person
    /// would call this device.
    pub fn name(&self) -> String {
        [&self.port, &self.serial]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| self.usb.display().to_string())
    }
}

/// The USB ports and port-less devices worth listing, in the order every
/// command numbers them: ttys by name, then ROM bootloaders and probes.
pub fn candidates(ttys: &[UsbTty], devices: &[UsbDevice]) -> Vec<Board> {
    let mut boards = Vec::new();
    let mut with_tty: Vec<&Path> = Vec::new();
    for t in ttys {
        let Some(kind) = usb_kind(t.vid, t.pid, &t.product, t.interface) else {
            continue;
        };
        if kind.bootsel || (kind.probe && with_tty.contains(&t.usb.as_path())) {
            continue; // a probe with two serial ports is still one probe
        }
        with_tty.push(&t.usb);
        boards.push(Board::new(&t.path, kind, t.vid, t.pid, &t.serial, &t.usb));
    }
    for d in devices {
        let Some(kind) = usb_kind(d.vid, d.pid, &d.product, None) else {
            continue;
        };
        if kind.bootsel || (kind.probe && !with_tty.contains(&d.usb.as_path())) {
            boards.push(Board::new("", kind, d.vid, d.pid, &d.serial, &d.usb));
        }
    }
    boards
}

/// `key:   value` lines (`ctl info`, `trust info`) as a map; the first
/// occurrence of a key wins, bracketed log lines are skipped.
pub fn parse_fields(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        if line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let ok_key = key.starts_with(|c: char| c.is_ascii_alphabetic())
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || " /_-".contains(c));
        // `key:   value`: whitespace must follow the colon (a URL or a
        // time has none).
        if !ok_key || !value.starts_with([' ', '\t']) {
            continue;
        }
        out.entry(key.trim().to_string())
            .or_insert_with(|| value.trim().to_string());
    }
    out
}

/// One request's timeout over a serial port, ms (`MW_USB_TIMEOUT_MS`).
pub fn usb_timeout_ms(var: impl Fn(&str) -> Option<String>) -> Result<u32, String> {
    match var("MW_USB_TIMEOUT_MS").map(|s| s.trim().to_string()) {
        None => Ok(300),
        Some(s) if s.is_empty() => Ok(300),
        Some(s) => {
            s.parse::<u32>().ok().filter(|n| *n >= 1).ok_or_else(|| {
                format!("MW_USB_TIMEOUT_MS={s:?}: expected a whole number, 1 or more")
            })
        }
    }
}

/// `<mw> ctl --port <port> --timeout <ms> <args...>`.
pub fn ctl(mw: &str, port: &str, timeout_ms: u32, args: &[&str]) -> Cmd {
    let mut a = vec![
        "ctl".to_string(),
        "--port".into(),
        port.into(),
        "--timeout".into(),
        timeout_ms.to_string(),
    ];
    a.extend(args.iter().map(|s| (*s).to_string()));
    Cmd::new(mw, a)
}

/// Asks every board that has a serial port for `sys/info`. A KD240
/// console is asked only with `ask_console` (see the module text).
pub fn ask(
    boards: &mut [Board],
    mw: &str,
    timeout_ms: u32,
    ask_console: bool,
    run: &mut dyn Runner,
) {
    for b in boards.iter_mut().filter(|b| !b.port.is_empty()) {
        if b.kind.family == "kd240-console" && !ask_console {
            b.error = Some(
                "not asked: a byte during U-Boot's countdown stops the boot (--ask-console)".into(),
            );
            continue;
        }
        match run.capture(&ctl(mw, &b.port, timeout_ms, &["info"]), None) {
            Ok(o) if o.code == 0 => b.info = Some(parse_fields(&o.stdout)),
            Ok(o) => b.error = Some(o.why()),
            Err(e) => b.error = Some(e.to_string()),
        }
    }
}

/// What a device that cannot be asked is: in a ROM bootloader
/// (`BOOTSEL`, `DFU`), or a probe with no serial port (`probe`).
pub fn waiting_as(b: &Board) -> &'static str {
    if b.info.is_some() {
        ""
    } else if b.kind.bootsel {
        if b.kind.family == "stm32-dfu" {
            "DFU"
        } else {
            "BOOTSEL"
        }
    } else if b.kind.probe && b.port.is_empty() {
        "probe"
    } else {
        ""
    }
}

/// Silent, in a ROM bootloader, or on another ABI than this build's.
pub fn needs_firmware(b: &Board) -> bool {
    b.info
        .as_ref()
        .is_none_or(|i| i.get("ABI").is_some_and(|a| a.contains("expects")))
}

/// One board on one line: where, what, and what it said.
pub fn row(b: &Board) -> String {
    let waiting = waiting_as(b);
    let place = if b.port.is_empty() {
        format!(
            "{waiting} {}",
            if b.serial.is_empty() {
                b.usb.display().to_string()
            } else {
                b.serial.clone()
            }
        )
    } else {
        b.port.clone()
    };
    let state = match &b.info {
        Some(i) => {
            let get = |k: &str| i.get(k).map_or("?", String::as_str);
            format!(
                "{} ABI {} payload {}",
                get("firmware"),
                get("ABI"),
                get("payload status")
            )
        }
        None if !waiting.is_empty() => waiting.to_string(),
        None => {
            let why: String = b.error.as_deref().unwrap_or("").chars().take(72).collect();
            format!("silent ({why})")
        }
    };
    format!(
        "usb   {place:<22} {:<16} {state}",
        b.chip().unwrap_or(b.kind.family)
    )
}

/// One line per board, its 1-based index first.
pub fn numbered(boards: &[Board]) -> Vec<String> {
    boards
        .iter()
        .enumerate()
        .map(|(i, b)| format!("{:>3}  {}", i + 1, row(b)))
        .collect()
}

/// The board `target` names: a 1-based index, or a port, USB serial or
/// chip (case-insensitive) that exactly one board has.
pub fn select<'a>(boards: &'a [Board], target: &str) -> Result<(usize, &'a Board), String> {
    if !target.is_empty() && target.bytes().all(|c| c.is_ascii_digit()) {
        let i: usize = target.parse().unwrap_or(0);
        return boards
            .get(i.wrapping_sub(1))
            .map(|b| (i, b))
            .ok_or_else(|| {
                format!(
                    "no board with index {target} (there are {}; list them with: mw fleet discover)",
                    boards.len()
                )
            });
    }
    let t = target.to_lowercase();
    let hits: Vec<usize> = boards
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            [Some(b.port.as_str()), Some(b.serial.as_str()), b.chip()]
                .into_iter()
                .flatten()
                .any(|v| !v.is_empty() && v.to_lowercase() == t)
        })
        .map(|(i, _)| i)
        .collect();
    match hits.as_slice() {
        [] => Err(format!(
            "no board named {target:?}; list them with: mw fleet discover"
        )),
        [i] => Ok((i + 1, &boards[*i])),
        many => Err(format!(
            "{target:?} names {} boards; use the index instead: {}",
            many.len(),
            many.iter()
                .map(|i| (i + 1).to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// What to run next for board `index`, from what it said.
pub fn next_step(b: &Board, index: usize) -> String {
    match waiting_as(b) {
        "probe" => {
            return format!(
                "next: mw fleet flash {index} --chip <chip>   (a debug probe: name the chip it is wired to)"
            );
        }
        "" => {}
        w => {
            return format!(
                "next: mw fleet flash {index}   (in its ROM bootloader, {w}: no firmware of ours yet)"
            );
        }
    }
    let Some(info) = &b.info else {
        if b.kind.family == "kd240-console" {
            return format!(
                "next: mw fleet discover --ask-console   (once the board has booted; then mw fleet provision {index})"
            );
        }
        return format!("next: mw fleet flash {index}   (silent: no firmware of ours answers)");
    };
    if info.get("ABI").is_some_and(|a| a.contains("expects")) {
        return format!("next: mw fleet flash {index}   (its firmware is on another ABI)");
    }
    if b.chip().is_some_and(|c| c.starts_with("linux-")) {
        format!("next: mw fleet provision {index}   (gives it a mesh identity)")
    } else {
        format!(
            "next: mw fleet provision {index} --key <keyfile>   (pins the key its updates must be signed with)"
        )
    }
}

/// The USB boards under `sys_root`, each with a port asked for `sys/info`.
pub fn discover(
    sys_root: &Path,
    mw: &str,
    timeout_ms: u32,
    ask_console: bool,
    run: &mut dyn Runner,
) -> Vec<Board> {
    let mut boards = candidates(&usb_ttys(sys_root), &usb_devices(sys_root));
    ask(&mut boards, mw, timeout_ms, ask_console, run);
    boards
}

/// A sysfs tree in a temporary directory, for tests here and in the
/// commands' tests.
#[cfg(test)]
pub mod testfs {
    use std::path::{Path, PathBuf};

    pub struct Sys(pub PathBuf);

    impl Sys {
        pub fn new(tag: &str) -> Sys {
            // Unique per call: tests run in parallel and may share a tag.
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("mw-fleet-sys-{}-{n}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("class/tty")).unwrap();
            std::fs::create_dir_all(dir.join("bus/usb/devices")).unwrap();
            Sys(dir)
        }

        pub fn root(&self) -> &Path {
            &self.0
        }

        /// A USB device `name` (`1-2`) with its id files.
        pub fn device(
            &self,
            name: &str,
            vid: &str,
            pid: &str,
            product: &str,
            serial: &str,
        ) -> PathBuf {
            let d = self.0.join("devices/usb1").join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("idVendor"), format!("{vid}\n")).unwrap();
            std::fs::write(d.join("idProduct"), format!("{pid}\n")).unwrap();
            if !product.is_empty() {
                std::fs::write(d.join("product"), format!("{product}\n")).unwrap();
            }
            if !serial.is_empty() {
                std::fs::write(d.join("serial"), format!("{serial}\n")).unwrap();
            }
            std::os::unix::fs::symlink(&d, self.0.join("bus/usb/devices").join(name)).unwrap();
            d
        }

        /// A tty `tty` on interface `iface` of device directory `dev`.
        /// `nested` is the usb-serial layout (the port node is a child of
        /// the interface).
        pub fn tty(&self, dev: &Path, tty: &str, iface: u8, nested: bool) {
            let name = dev.file_name().unwrap().to_string_lossy().into_owned();
            let ifdir = dev.join(format!("{name}:1.{iface}"));
            std::fs::create_dir_all(&ifdir).unwrap();
            std::fs::write(ifdir.join("bInterfaceNumber"), format!("{iface:02x}\n")).unwrap();
            let node = if nested { ifdir.join(tty) } else { ifdir };
            std::fs::create_dir_all(&node).unwrap();
            let class = self.0.join("class/tty").join(tty);
            std::fs::create_dir_all(&class).unwrap();
            std::os::unix::fs::symlink(&node, class.join("device")).unwrap();
        }

        /// A tty with no USB parent (a platform UART).
        pub fn platform_tty(&self, tty: &str) {
            let node = self.0.join("devices/platform/serial8250").join(tty);
            std::fs::create_dir_all(&node).unwrap();
            let class = self.0.join("class/tty").join(tty);
            std::fs::create_dir_all(&class).unwrap();
            std::os::unix::fs::symlink(&node, class.join("device")).unwrap();
        }
    }

    impl Drop for Sys {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testfs::Sys;
    use super::*;
    use crate::fleet::run::fake::Fake;

    const INFO: &str = "chip:             rp2350\nfirmware:         rp-base 0.9.1\nABI:              v9\npayload status:   empty\nnode:             00112233aabbccdd\n";

    #[test]
    fn the_table_names_each_id() {
        let fam = |v, p| usb_kind(v, p, "", None).map(|k| k.family);
        assert_eq!(fam(0x2E8A, 0x0009), Some("rp-base"));
        assert_eq!(fam(0x2E8A, 0x000F), Some("rp2350-bootsel"));
        assert_eq!(fam(0x2E8A, 0x0003), Some("rp2040-bootsel"));
        assert_eq!(fam(0x2E8A, 0x000C), Some("debug-probe"));
        assert_eq!(fam(0x303A, 0x1001), Some("esp-usb-jtag"));
        for (v, p) in [
            (0x10C4, 0xEA60),
            (0x1A86, 0x7523),
            (0x1A86, 0x55D4),
            (0x0403, 0x6001),
        ] {
            assert_eq!(fam(v, p), Some("uart-bridge"));
        }
        assert_eq!(fam(0x1366, 0x0105), Some("rt1050-opensda"));
        assert_eq!(fam(0x1366, 0x1015), Some("jlink"));
        assert_eq!(fam(0x1FC9, 0x0094), Some("rt1050-usb"));
        assert_eq!(fam(0x0D28, 0x0204), Some("microbit-daplink"));
        assert_eq!(fam(0x0483, 0xDF11), Some("stm32-dfu"));
        assert_eq!(fam(0x0483, 0x374B), Some("stlink"));
        assert_eq!(fam(0x0483, 0x0001), None);
        assert_eq!(fam(0x1D6B, 0x0002), None, "a root hub is not ours");
        assert!(usb_kind(0x0483, 0xDF11, "", None).unwrap().bootsel);
        assert!(usb_kind(0x0483, 0x3748, "", None).unwrap().probe);
    }

    #[test]
    fn shared_ids_need_their_product_and_interface() {
        let k = |product, iface| usb_kind(0x0403, 0x6011, product, iface).map(|k| k.family);
        assert_eq!(k("KD Carrier Card", Some(1)), Some("kd240-console"));
        assert_eq!(k("KD Carrier Card", Some(0)), None, "the JTAG channel");
        assert_eq!(
            k("FT4232H MiniModule", Some(1)),
            None,
            "another board's adapter"
        );
        let s = |product, iface| usb_kind(0x1209, 0x0001, product, iface).map(|k| k.family);
        assert_eq!(s("stm32-base", Some(0)), Some("stm32-base"));
        assert_eq!(s("someone else's test device", Some(0)), None);
        assert_eq!(s("stm32-base", None), None);
    }

    #[test]
    fn sysfs_is_read_into_ttys_and_devices() {
        let sys = Sys::new("read");
        let pico = sys.device("1-1", "2e8a", "0009", "rp-base", "E6614103E7");
        sys.tty(&pico, "ttyACM0", 0, false);
        let bridge = sys.device("1-2", "10c4", "ea60", "CP2102", "0001");
        sys.tty(&bridge, "ttyUSB0", 0, true);
        sys.device("1-3", "2e8a", "000f", "RP2350 Boot", "");
        sys.platform_tty("ttyS0");
        // A tty whose device link is broken, and a USB entry with no id.
        std::fs::create_dir_all(sys.root().join("class/tty/ttyBroken")).unwrap();
        std::fs::create_dir_all(sys.root().join("bus/usb/devices/usb1")).unwrap();
        // A device whose product id is unreadable is skipped as a tty.
        let odd = sys.device("1-4", "zzzz", "0001", "", "");
        sys.tty(&odd, "ttyACM9", 0, false);

        let ttys = usb_ttys(sys.root());
        let paths: Vec<&str> = ttys.iter().map(|t| t.path.as_str()).collect();
        assert_eq!(paths, ["/dev/ttyACM0", "/dev/ttyUSB0"]);
        assert_eq!((ttys[0].vid, ttys[0].pid), (0x2E8A, 0x0009));
        assert_eq!(ttys[0].serial, "E6614103E7");
        assert_eq!(ttys[0].interface, Some(0));
        assert_eq!(ttys[1].product, "CP2102");
        assert_eq!(
            ttys[1].interface,
            Some(0),
            "found above the usb-serial port node"
        );

        let devs = usb_devices(sys.root());
        assert_eq!(devs.len(), 3, "{devs:?}");
        assert_eq!(devs[2].pid, 0x000F);
        assert_eq!(devs[2].serial, "");

        // No sysfs at all: nothing, not an error.
        assert!(usb_ttys(Path::new("/surely/not/sys")).is_empty());
        assert!(usb_devices(Path::new("/surely/not/sys")).is_empty());
    }

    fn fixture(tag: &str) -> (Sys, Vec<Board>) {
        let sys = Sys::new(tag);
        let pico = sys.device("1-1", "2e8a", "0009", "rp-base", "E661");
        sys.tty(&pico, "ttyACM0", 0, false);
        let bridge = sys.device("1-2", "10c4", "ea60", "CP2102", "0001");
        sys.tty(&bridge, "ttyUSB0", 0, true);
        sys.device("1-3", "2e8a", "000f", "RP2350 Boot", "");
        sys.device("1-4", "0483", "df11", "DFU in FS Mode", "DFU1");
        sys.device("1-5", "0483", "3748", "ST-Link", "STL9");
        let dap = sys.device("1-6", "2e8a", "000c", "Debug Probe", "DP7");
        sys.tty(&dap, "ttyACM3", 1, false);
        sys.tty(&dap, "ttyACM4", 3, false);
        let kd = sys.device("1-7", "0403", "6011", "KD Carrier Card", "KD1");
        sys.tty(&kd, "ttyUSB2", 1, true);
        sys.tty(&kd, "ttyUSB1", 0, true);
        sys.device("1-8", "1d6b", "0002", "hub", "");
        let boards = candidates(&usb_ttys(sys.root()), &usb_devices(sys.root()));
        (sys, boards)
    }

    #[test]
    fn candidates_are_ordered_ports_first_and_probes_listed_once() {
        let (_sys, boards) = fixture("cand");
        let got: Vec<(String, &str)> = boards
            .iter()
            .map(|b| (b.port.clone(), b.kind.family))
            .collect();
        assert_eq!(
            got,
            [
                ("/dev/ttyACM0".to_string(), "rp-base"),
                ("/dev/ttyACM3".to_string(), "debug-probe"),
                ("/dev/ttyUSB0".to_string(), "uart-bridge"),
                ("/dev/ttyUSB2".to_string(), "kd240-console"),
                (String::new(), "rp2350-bootsel"),
                (String::new(), "stm32-dfu"),
                (String::new(), "stlink"),
            ]
        );
        assert_eq!(boards[0].usb_id, "2e8a:0009");
        assert_eq!(boards[6].probe_selector(), "0483:3748:STL9");
        assert_eq!(boards[4].probe_selector(), "2e8a:000f");
        assert_eq!(boards[0].name(), "/dev/ttyACM0");
        assert_eq!(boards[5].name(), "DFU1");
        assert!(boards[4].name().ends_with("1-3"));
    }

    #[test]
    fn fields_are_parsed_first_wins() {
        let f = parse_fields(
            "chip:   esp32\n[log] chip: x\nABI:  v9\nchip: again\nno colon\nurl:http://x\n9bad: x\nbad$key: x\ntime: 12:30\n",
        );
        assert_eq!(f.get("chip").map(String::as_str), Some("esp32"));
        assert_eq!(f.get("ABI").map(String::as_str), Some("v9"));
        assert_eq!(f.get("time").map(String::as_str), Some("12:30"));
        assert_eq!(f.len(), 3, "{f:?}");
    }

    #[test]
    fn the_usb_timeout_is_a_whole_number() {
        assert_eq!(usb_timeout_ms(|_| None), Ok(300));
        assert_eq!(usb_timeout_ms(|_| Some("  ".into())), Ok(300));
        assert_eq!(usb_timeout_ms(|_| Some(" 1500 ".into())), Ok(1500));
        for bad in ["0", "-1", "soon", "1.5"] {
            let e = usb_timeout_ms(|_| Some(bad.into())).unwrap_err();
            assert!(e.contains("MW_USB_TIMEOUT_MS"), "{e}");
        }
    }

    #[test]
    fn asking_fills_info_or_the_reason() {
        let (_sys, mut boards) = fixture("ask");
        let mut run = Fake::default()
            .on("--port /dev/ttyACM0", 0, INFO, "")
            .on("--port /dev/ttyACM3", 1, "", "timeout: no reply\n")
            .missing("--port /dev/ttyUSB0");
        ask(&mut boards, "/x/mw", 300, false, &mut run);
        assert_eq!(
            run.seen[0],
            "/x/mw ctl --port /dev/ttyACM0 --timeout 300 info"
        );
        assert_eq!(
            run.seen.len(),
            3,
            "the console and port-less devices are not asked"
        );
        assert_eq!(boards[0].chip(), Some("rp2350"));
        assert!(!needs_firmware(&boards[0]));
        assert_eq!(boards[1].error.as_deref(), Some("timeout: no reply"));
        assert!(
            boards[2]
                .error
                .as_deref()
                .unwrap()
                .contains("not installed")
        );
        assert!(
            boards[3]
                .error
                .as_deref()
                .unwrap()
                .contains("--ask-console")
        );
        assert!(needs_firmware(&boards[1]) && needs_firmware(&boards[4]));

        // With --ask-console the console is asked like any other port.
        let mut run = Fake::default().on("ttyUSB2", 0, "chip: linux-aarch64\nABI: v9\n", "");
        ask(&mut boards, "/x/mw", 300, true, &mut run);
        assert_eq!(boards[3].chip(), Some("linux-aarch64"));
    }

    #[test]
    fn rows_say_what_each_device_is() {
        let (_sys, mut boards) = fixture("rows");
        let mut run = Fake::default()
            .on("ttyACM0", 0, INFO, "")
            .on("ttyACM3", 1, "", "timeout")
            .on(
                "ttyUSB0",
                0,
                "chip: esp32\nfirmware: esp-base 0.8\nABI: v8 (mwctl expects v9)\n",
                "",
            );
        ask(&mut boards, "mw", 300, false, &mut run);
        let rows = numbered(&boards);
        assert!(
            rows[0].starts_with("  1  usb   /dev/ttyACM0"),
            "{}",
            rows[0]
        );
        assert!(
            rows[0].contains("rp2350") && rows[0].contains("rp-base 0.9.1 ABI v9 payload empty")
        );
        assert!(
            rows[1].contains("debug-probe") && rows[1].contains("silent (timeout)"),
            "{}",
            rows[1]
        );
        assert!(rows[2].contains("payload ?"), "{}", rows[2]);
        assert!(
            rows[4].contains("BOOTSEL") && rows[4].contains("rp2350-bootsel"),
            "{}",
            rows[4]
        );
        assert!(rows[5].contains("DFU DFU1"), "{}", rows[5]);
        assert!(rows[6].contains("probe STL9"), "{}", rows[6]);
        assert_eq!((waiting_as(&boards[0]), waiting_as(&boards[1])), ("", ""));

        assert!(next_step(&boards[0], 1).contains("mw fleet provision 1 --key"));
        assert!(next_step(&boards[1], 2).contains("mw fleet flash 2   (silent"));
        assert!(next_step(&boards[2], 3).contains("another ABI"));
        assert!(next_step(&boards[3], 4).contains("--ask-console"));
        assert!(next_step(&boards[4], 5).contains("ROM bootloader, BOOTSEL"));
        assert!(next_step(&boards[5], 6).contains("ROM bootloader, DFU"));
        assert!(next_step(&boards[6], 7).contains("--chip <chip>"));
        boards[3].info = Some(parse_fields("chip: linux-aarch64\nABI: v9\n"));
        assert!(next_step(&boards[3], 4).contains("mesh identity"));
    }

    #[test]
    fn select_takes_an_index_or_a_unique_name() {
        let (_sys, mut boards) = fixture("select");
        boards[0].info = Some(parse_fields(INFO));
        assert_eq!(select(&boards, "1").unwrap().0, 1);
        assert_eq!(select(&boards, "7").unwrap().1.kind.family, "stlink");
        for bad in ["0", "8", "99999999999999999999999"] {
            assert!(
                select(&boards, bad)
                    .unwrap_err()
                    .contains("no board with index"),
                "{bad}"
            );
        }
        assert_eq!(select(&boards, "/dev/ttyusb0").unwrap().0, 3);
        assert_eq!(select(&boards, "dfu1").unwrap().0, 6);
        assert_eq!(select(&boards, "RP2350").unwrap().0, 1);
        assert!(
            select(&boards, "nope")
                .unwrap_err()
                .contains("no board named")
        );
        boards[1].serial = "E661".into();
        let e = select(&boards, "e661").unwrap_err();
        assert!(e.contains("names 2 boards") && e.contains("1, 2"), "{e}");
    }

    #[test]
    fn discover_reads_and_asks() {
        let sys = Sys::new("discover");
        let pico = sys.device("1-1", "2e8a", "0009", "rp-base", "E661");
        sys.tty(&pico, "ttyACM0", 0, false);
        let mut run = Fake::default().on("ttyACM0", 0, INFO, "");
        let boards = discover(sys.root(), "mw", 250, false, &mut run);
        assert_eq!(boards.len(), 1);
        assert_eq!(boards[0].chip(), Some("rp2350"));
        assert!(run.seen[0].contains("--timeout 250"));
    }
}
