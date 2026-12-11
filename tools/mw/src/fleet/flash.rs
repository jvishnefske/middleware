//! `mw fleet flash`: a first firmware through whatever USB shows.
//!
//! Nothing of ours has to be on the board: each path is a ROM bootloader
//! (the ESP ROM over serial — the same one a WebSerial flasher talks to —
//! RP BOOTSEL, the STM32 ROM's DFU) or a debug probe (SWD), and the
//! running-firmware update (`mw ctl fw update`) is never used here.
//!
//! ```text
//! device                         path
//! Pico / Pico 2 (BOOTSEL)        picotool load (Pico 2: the factory image)
//! rp-base (2e8a:0009)            the same; picotool asks it into BOOTSEL
//! ESP32 / -S3 / -C3              espflash write-bin 0x0 (the merged image)
//! ESP8266                        esptool write-flash 0x0
//! STM32 ROM DFU (0483:df11)      dfu-util, alternate setting 0 (internal flash) only
//! micro:bit v2 DAPLink           probe-rs over SWD
//! ST-Link, J-Link, Debug Probe   probe-rs over SWD to the chip --chip names
//! MIMXRT1050-EVKB                not from here: its SWD path is a RAM flasher in the
//!                                source tree (`just provision flash` in a checkout)
//! ```
//!
//! The planner ([`plan`]) is pure but for one optional question to an ESP
//! ROM; it yields the exact argument vectors, which `--dry-run` prints and
//! the tests pin. The images are release assets by name (`--images DIR`),
//! or a source tree's build outputs under the same directory.
//!
//! Never fuses, OTP or option bytes (design.md NF1–NF5): `dfu-util` is
//! given alternate setting 0 only, and an ELF bound for a probe passes
//! [`elf::check`] before `probe-rs` is started.

use super::boards::{self, Board, PROBE_CHIPS};
use super::elf::{self, Forbidden};
use super::run::{Cmd, Runner};
use std::path::{Path, PathBuf};

/// Where an image may be found under the images directory.
struct Want {
    /// Subdirectory ("" for the directory itself: the release layout).
    sub: &'static str,
    prefix: String,
    suffix: &'static str,
    /// `prefix*suffix` (the newest wins) rather than exactly `prefix+suffix`.
    glob: bool,
}

fn exact(sub: &'static str, name: impl Into<String>) -> Want {
    Want {
        sub,
        prefix: name.into(),
        suffix: "",
        glob: false,
    }
}

const RP2040_TREE: &str = "firmware-rp/target/thumbv6m-none-eabi/release";
const RP2350_TREE: &str = "firmware-rp/target/thumbv8m.main-none-eabihf/release";
const IMXRT_TREE: &str = "firmware-imxrt/target/thumbv7em-none-eabihf/release";
const NRF52_TREE: &str = "firmware-nrf52/target/thumbv7em-none-eabihf/release";
const STM32_TREE: &str = "firmware-stm32/target/thumbv6m-none-eabi/release";

/// The image for `chip` through `path` ("probe", "dfu", "rom", or "update"
/// for a running board's A/B slot): release
/// asset names first, then where a source tree's build leaves it.
fn wants(chip: &str, path: &str) -> Vec<Want> {
    match (chip, path) {
        ("esp32" | "esp32s3" | "esp32c3" | "esp8266", _) => vec![
            exact("", format!("esp-base-{chip}.bin")),
            exact("", format!("{chip}.bin")),
            exact("firmware/dist", format!("{chip}.bin")),
        ],
        ("rp2040", _) => vec![
            exact("", "rp-base-rp2040.uf2"),
            exact(RP2040_TREE, "rp-base-rp2040.uf2"),
        ],
        ("rp2350", "update") => ["", RP2350_TREE]
            .into_iter()
            .map(|sub| Want {
                sub,
                prefix: "rp-base-rp2350-".into(),
                suffix: "-update.uf2",
                glob: true,
            })
            .collect(),
        ("rt1050" | "imxrt1052", "update") => ["", IMXRT_TREE]
            .into_iter()
            .map(|sub| Want {
                sub,
                prefix: "imxrt-base-".into(),
                suffix: ".slot",
                glob: true,
            })
            .collect(),
        ("rp2350", _) => ["", RP2350_TREE]
            .into_iter()
            .map(|sub| Want {
                sub,
                prefix: "rp-base-rp2350-".into(),
                suffix: "-factory.uf2",
                glob: true,
            })
            .collect(),
        ("nrf52833", _) => vec![
            exact("", "firmware-nrf52-microbit-v2.elf"),
            exact(NRF52_TREE, "firmware-nrf52"),
        ],
        ("stm32g0b1", "dfu") => vec![
            exact("", "firmware-stm32-ebb42.bin"),
            exact(STM32_TREE, "stm32-base.bin"),
        ],
        ("stm32g0b1", _) => vec![
            exact("", "firmware-stm32-ebb42.elf"),
            exact(STM32_TREE, "stm32-base"),
        ],
        _ => Vec::new(),
    }
}

/// The image file, or the names that were looked for.
pub(super) fn image(dir: &Path, chip: &str, path: &str) -> Result<PathBuf, String> {
    let wants = wants(chip, path);
    for w in &wants {
        let sub = dir.join(w.sub);
        if !w.glob {
            let p = sub.join(format!("{}{}", w.prefix, w.suffix));
            if p.is_file() {
                return Ok(p);
            }
            continue;
        }
        let mut hits: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(&sub)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|e| {
                let n = e.file_name();
                let n = n.to_string_lossy();
                n.len() > w.prefix.len() + w.suffix.len()
                    && n.starts_with(&w.prefix)
                    && n.ends_with(w.suffix)
            })
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect();
        hits.sort();
        if let Some((_, p)) = hits.pop() {
            return Ok(p);
        }
    }
    let names: Vec<String> = wants
        .iter()
        .filter(|w| w.sub.is_empty())
        .map(|w| format!("{}{}{}", w.prefix, if w.glob { "*" } else { "" }, w.suffix))
        .collect();
    Err(format!(
        "no {} in {} (a release asset; --images <dir> names where they are)",
        names.join(" or "),
        dir.display()
    ))
}

/// What flashing one device would do: `cmds` through `how`, or nothing
/// because of `skip`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub chip: Option<String>,
    /// The path, as a person would name it.
    pub how: String,
    pub cmds: Vec<Cmd>,
    /// An ELF that must pass the no-fuse check before `cmds` run.
    pub guard: Option<(PathBuf, Forbidden)>,
    /// Why nothing is flashed.
    pub skip: Option<String>,
}

impl Plan {
    /// A plan that does nothing, and why.
    pub fn skipped(chip: Option<String>, why: impl Into<String>) -> Plan {
        Plan {
            chip,
            how: String::new(),
            cmds: Vec::new(),
            guard: None,
            skip: Some(why.into()),
        }
    }

    /// One line for the listing.
    pub fn line(&self) -> String {
        match (&self.skip, &self.chip) {
            (Some(why), _) => format!("not flashed: {why}"),
            (None, chip) => format!("{} through {}", chip.as_deref().unwrap_or("?"), self.how),
        }
    }
}

/// Every chip `--chip` may name.
pub const CHIPS: &[&str] = &[
    "esp32",
    "esp32c3",
    "esp32s3",
    "esp8266",
    "imxrt1052",
    "nrf52833",
    "rp2040",
    "rp2350",
    "rt1050",
    "stm32g0b1",
];

/// Asks an ESP's ROM which chip it is (`espflash board-info`), for a
/// silent board behind a UART bridge or the USB-JTAG port.
fn rom_chip(port: &str, run: &mut dyn Runner) -> Result<Option<String>, String> {
    let cmd = Cmd::new(
        "espflash",
        [
            "board-info",
            "--port",
            port,
            "--non-interactive",
            "--skip-update-check",
        ],
    );
    let out = run.capture(&cmd, None)?;
    let text = format!("{}{}", out.stdout, out.stderr).to_lowercase();
    Ok(text.split("chip type:").nth(1).and_then(|rest| {
        let word: String = rest
            .trim_start()
            .chars()
            .take_while(char::is_ascii_alphanumeric)
            .collect();
        word.starts_with("esp").then_some(word)
    }))
}

/// The chip to write: the one asked for, else what the board said, else
/// what its USB id or (an ESP) its ROM says.
fn bootstrap_chip(b: &Board, asked: Option<&str>, run: &mut dyn Runner) -> Result<String, String> {
    let kind = b.kind;
    if let Some(c) = asked.or(b.chip()) {
        return Ok(c.to_string());
    }
    if kind.probe {
        return Err(format!(
            "a debug probe; name what it is wired to: --chip {}",
            PROBE_CHIPS.join("|")
        ));
    }
    if kind.family == "rt1050-opensda" {
        return Ok("rt1050".into());
    }
    if kind.bootsel || kind.chips.len() == 1 {
        return Ok(kind.chips[0].to_string());
    }
    if matches!(kind.family, "uart-bridge" | "esp-usb-jtag") && !b.port.is_empty() {
        return match rom_chip(&b.port, run) {
            Ok(Some(chip)) => Ok(chip),
            Ok(None) => Err(
                "silent, and no ESP ROM answered on it (not an ESP, or its reset lines are not wired); \
                 name it with --chip"
                    .into(),
            ),
            Err(e) => Err(format!("the ESP ROM was not asked ({e}); name the chip with --chip")),
        };
    }
    if kind.family == "rp-base" {
        return Err(
            "silent, so a Pico or a Pico 2: hold BOOTSEL and replug it, or name it with --chip"
                .into(),
        );
    }
    Err("the chip is not known; name it with --chip".into())
}

fn probe_plan(b: &Board, chip: &str, images: &Path) -> Result<Plan, String> {
    let (target, forbidden) = match chip {
        "nrf52833" => ("nRF52833_xxAA", elf::NRF52),
        "stm32g0b1" => ("STM32G0B1CBTx", elf::STM32G0),
        _ => {
            return Err(format!(
                "{chip}: not written through a debug probe here ({})",
                PROBE_CHIPS.join(", ")
            ));
        }
    };
    let elf = image(images, chip, "probe")?;
    let probe = b.probe_selector();
    let file = elf.display().to_string();
    Ok(Plan {
        chip: Some(chip.into()),
        how: "SWD (probe-rs)".into(),
        cmds: vec![
            Cmd::new(
                "probe-rs",
                [
                    "download",
                    "--probe",
                    &probe,
                    "--chip",
                    target,
                    "--binary-format",
                    "elf",
                    &file,
                ],
            ),
            Cmd::new("probe-rs", ["reset", "--probe", &probe, "--chip", target]),
        ],
        guard: Some((elf, forbidden)),
        skip: None,
    })
}

fn serial_ok(serial: &str) -> Result<(), String> {
    if serial.len() <= 64 && serial.bytes().all(|c| c.is_ascii_alphanumeric()) {
        Ok(())
    } else {
        Err(format!(
            "USB serial {serial:?}: expected 1-64 letters or digits"
        ))
    }
}

fn rom_plan(b: &Board, chip: &str, images: &Path) -> Result<Plan, String> {
    let kind = b.kind;
    let done = |how: &str, cmd: Cmd| {
        Ok(Plan {
            chip: Some(chip.to_string()),
            how: how.into(),
            cmds: vec![cmd],
            guard: None,
            skip: None,
        })
    };
    if chip.starts_with("linux-") {
        return Err(format!(
            "{chip}: a Linux board is not flashed (boot the released image; then mw fleet provision)"
        ));
    }
    if !kind.probe && !kind.chips.contains(&chip) {
        return Err(format!(
            "{chip}: not a chip a {} device can be ({})",
            kind.family,
            kind.chips.join(", ")
        ));
    }
    if kind.probe || kind.family == "microbit-daplink" {
        return probe_plan(b, chip, images);
    }
    serial_ok(&b.serial)?;
    let ser = |flag: &str| -> Vec<String> {
        if b.serial.is_empty() {
            Vec::new()
        } else {
            vec![flag.to_string(), b.serial.clone()]
        }
    };
    match chip {
        "esp32" | "esp32s3" | "esp32c3" if !b.port.is_empty() => {
            let bin = image(images, chip, "rom")?.display().to_string();
            done(
                "the ESP ROM (espflash)",
                Cmd::new(
                    "espflash",
                    [
                        "write-bin",
                        "--chip",
                        chip,
                        "--port",
                        &b.port,
                        "--non-interactive",
                        "--skip-update-check",
                        "0x0",
                        &bin,
                    ],
                ),
            )
        }
        "esp8266" if !b.port.is_empty() => {
            let bin = image(images, chip, "rom")?.display().to_string();
            done(
                "the ESP ROM (esptool)",
                Cmd::new(
                    "esptool",
                    ["--chip", "esp8266", "--port", &b.port, "--baud", "460800", "write-flash", "0x0", &bin],
                ),
            )
        }
        "rp2040" | "rp2350" => {
            let uf2 = image(images, chip, "rom")?.display().to_string();
            let mut args = vec!["load".to_string(), "-x".into(), "-f".into()];
            args.extend(ser("--ser"));
            args.push(uf2);
            let how = if chip == "rp2350" {
                "BOOTSEL (picotool, factory image)"
            } else {
                "BOOTSEL (picotool)"
            };
            done(how, Cmd::new("picotool", args))
        }
        "stm32g0b1" if kind.family == "stm32-dfu" => {
            let bin = image(images, chip, "dfu")?.display().to_string();
            let mut args = vec!["-d".to_string(), "0483:df11".into()];
            args.extend(ser("-S"));
            // Alternate setting 0 is the internal flash; the option bytes
            // are another alternate setting and are never named (NF5).
            args.extend(["-a", "0", "-s", "0x08000000:leave", "-D", &bin].map(String::from));
            done("ROM DFU (dfu-util)", Cmd::new("dfu-util", args))
        }
        "stm32g0b1" => Err(
            "stm32g0b1: hold BOOT and press RESET for the ROM's DFU (0483:df11), or flash through its SWD probe with --chip stm32g0b1"
                .into(),
        ),
        "rt1050" | "imxrt1052" => Err(format!(
            "{chip}: written over SWD by a RAM flasher that lives in the source tree; run `just provision flash` in a checkout"
        )),
        _ => Err(format!("{chip}: no ROM or probe path from this USB device")),
    }
}

/// The plan for one USB device. `asked` is `--chip`.
pub fn plan(b: &Board, asked: Option<&str>, images: &Path, run: &mut dyn Runner) -> Plan {
    let chip = match bootstrap_chip(b, asked, run) {
        Ok(c) => c,
        Err(why) => return Plan::skipped(None, why),
    };
    rom_plan(b, &chip, images).unwrap_or_else(|why| Plan::skipped(Some(chip), why))
}

/// Runs one plan: the no-fuse check, then each command; the first that
/// fails is the error.
pub fn execute(p: &Plan, run: &mut dyn Runner) -> Result<(), String> {
    if let Some((elf, forbidden)) = &p.guard {
        let bytes = std::fs::read(elf).map_err(|e| format!("{}: {e}", elf.display()))?;
        elf::check(&bytes, *forbidden).map_err(|e| format!("{}: {e}", elf.display()))?;
    }
    for cmd in &p.cmds {
        match run.run(cmd)? {
            0 => {}
            n => return Err(format!("{} failed (exit {n})", cmd.line())),
        }
    }
    Ok(())
}

/// The options of `mw fleet flash`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Args {
    pub index: Option<String>,
    pub chip: Option<String>,
    pub images: PathBuf,
    pub all: bool,
    pub dry_run: bool,
}

/// `mw fleet flash` over already-discovered boards: list, choose, run.
/// Returns the exit status; `say` gets stdout lines, `warn` stderr lines.
pub fn flash(
    boards: &[Board],
    a: &Args,
    run: &mut dyn Runner,
    say: &mut dyn FnMut(String),
    warn: &mut dyn FnMut(String),
) -> u8 {
    let picked = match a.index.as_deref().map(|t| boards::select(boards, t)) {
        Some(Ok((i, _))) => Some(i - 1),
        Some(Err(e)) => {
            warn(format!("mw fleet flash: {e}"));
            return 1;
        }
        None => None,
    };
    let plans: Vec<Plan> = boards
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let asked = a.chip.as_deref().filter(|_| picked == Some(i));
            plan(b, asked, &a.images, run)
        })
        .collect();
    say(format!(
        "USB: {} device(s) with a known board or probe",
        boards.len()
    ));
    for ((row, p), b) in boards::numbered(boards).iter().zip(&plans).zip(boards) {
        say(format!("  {row}"));
        let current = p.skip.is_none() && !boards::needs_firmware(b);
        say(format!(
            "         {}{}",
            p.line(),
            if current {
                " (already on this ABI: only by index or --all)"
            } else {
                ""
            }
        ));
        if a.dry_run {
            for c in &p.cmds {
                say(format!("           would run: {}", c.line()));
            }
        }
    }
    let chosen: Vec<usize> = match picked {
        Some(i) => vec![i],
        None => (0..boards.len())
            .filter(|&i| plans[i].skip.is_none() && (a.all || boards::needs_firmware(&boards[i])))
            .collect(),
    };
    if let Some(i) = picked
        && plans[i].skip.is_some()
    {
        warn(format!(
            "mw fleet flash: device {} is {}",
            i + 1,
            plans[i].line()
        ));
        return 1;
    }
    if chosen.is_empty() {
        say(if boards.is_empty() {
            "nothing to flash: no ROM bootloader, board or debug probe of ours on USB".into()
        } else {
            "nothing to flash (see the lines above)".into()
        });
        return 0;
    }
    if a.dry_run {
        say(format!(
            "dry run: {} device(s) would be flashed",
            chosen.len()
        ));
        return 0;
    }
    let mut failed = 0;
    for i in chosen {
        say(format!(
            "\n== flashing {}: {}",
            boards[i].name(),
            plans[i].line()
        ));
        match execute(&plans[i], run) {
            Ok(()) => say("flashed; see it come back with: mw fleet discover".into()),
            Err(e) => {
                say(format!("FAILED: {e}"));
                failed += 1;
            }
        }
    }
    if failed > 0 {
        say(format!(
            "\n{failed} device(s) not flashed; after fixing, rerun: mw fleet flash"
        ));
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::boards::{candidates, parse_fields, testfs::Sys, usb_devices, usb_ttys};
    use crate::fleet::run::fake::Fake;

    /// An images directory with every release asset the planner names.
    struct Images(PathBuf);

    impl Images {
        fn new(tag: &str) -> Images {
            let dir =
                std::env::temp_dir().join(format!("mw-fleet-img-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            for n in [
                "esp-base-esp32.bin",
                "esp-base-esp32s3.bin",
                "esp-base-esp8266.bin",
                "rp-base-rp2040.uf2",
                "rp-base-rp2350-0.9-factory.uf2",
                "rp-base-rp2350-0.9-update.uf2",
                "firmware-stm32-ebb42.bin",
            ] {
                std::fs::write(dir.join(n), b"image").unwrap();
            }
            let good = elf::test_image(0x0800_0000, 16, 0x0800_0000, 16);
            std::fs::write(dir.join("firmware-stm32-ebb42.elf"), &good).unwrap();
            std::fs::write(dir.join("firmware-nrf52-microbit-v2.elf"), &good).unwrap();
            Images(dir)
        }

        fn path(&self, name: &str) -> String {
            self.0.join(name).display().to_string()
        }
    }

    impl Drop for Images {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One of everything on USB.
    fn bench(tag: &str) -> (Sys, Vec<Board>) {
        let sys = Sys::new(tag);
        let pico = sys.device("1-1", "2e8a", "0009", "rp-base", "E661");
        sys.tty(&pico, "ttyACM0", 0, false);
        let bridge = sys.device("1-2", "10c4", "ea60", "CP2102", "0001");
        sys.tty(&bridge, "ttyUSB0", 0, true);
        sys.device("1-3", "2e8a", "000f", "RP2350 Boot", "");
        sys.device("1-4", "0483", "df11", "DFU in FS Mode", "DFU1");
        sys.device("1-5", "0483", "3748", "ST-Link", "STL9");
        let bit = sys.device("1-6", "0d28", "0204", "DAPLink", "9904");
        sys.tty(&bit, "ttyACM1", 1, false);
        let evk = sys.device("1-7", "1366", "0105", "J-Link", "000725");
        sys.tty(&evk, "ttyACM2", 0, false);
        sys.device("1-8", "2e8a", "0003", "RP2 Boot", "");
        let boards = candidates(&usb_ttys(sys.root()), &usb_devices(sys.root()));
        (sys, boards)
    }

    fn by<'a>(boards: &'a [Board], family: &str) -> &'a Board {
        boards.iter().find(|b| b.kind.family == family).unwrap()
    }

    #[test]
    fn each_path_plans_its_exact_commands() {
        let (_sys, boards) = bench("plans");
        let img = Images::new("plans");
        let mut run = Fake::default();
        let lines = |p: &Plan| p.cmds.iter().map(Cmd::line).collect::<Vec<_>>();

        let p = plan(by(&boards, "rp2350-bootsel"), None, &img.0, &mut run);
        assert_eq!(p.line(), "rp2350 through BOOTSEL (picotool, factory image)");
        assert_eq!(
            lines(&p),
            [format!(
                "picotool load -x -f {}",
                img.path("rp-base-rp2350-0.9-factory.uf2")
            )]
        );

        let p = plan(by(&boards, "rp2040-bootsel"), None, &img.0, &mut run);
        assert_eq!(
            lines(&p),
            [format!(
                "picotool load -x -f {}",
                img.path("rp-base-rp2040.uf2")
            )]
        );

        // A running rp-base names itself; its serial picks it.
        let mut pico = by(&boards, "rp-base").clone();
        pico.info = Some(parse_fields("chip: rp2040\nABI: v9\n"));
        let p = plan(&pico, None, &img.0, &mut run);
        assert_eq!(
            lines(&p),
            [format!(
                "picotool load -x -f --ser E661 {}",
                img.path("rp-base-rp2040.uf2")
            )]
        );

        let p = plan(by(&boards, "stm32-dfu"), None, &img.0, &mut run);
        assert_eq!(p.how, "ROM DFU (dfu-util)");
        assert_eq!(
            lines(&p),
            [format!(
                "dfu-util -d 0483:df11 -S DFU1 -a 0 -s 0x08000000:leave -D {}",
                img.path("firmware-stm32-ebb42.bin")
            )]
        );

        let p = plan(by(&boards, "microbit-daplink"), None, &img.0, &mut run);
        let elf = img.path("firmware-nrf52-microbit-v2.elf");
        assert_eq!(
            lines(&p),
            [
                format!(
                    "probe-rs download --probe 0d28:0204:9904 --chip nRF52833_xxAA --binary-format elf {elf}"
                ),
                "probe-rs reset --probe 0d28:0204:9904 --chip nRF52833_xxAA".to_string(),
            ]
        );
        assert_eq!(p.guard.as_ref().unwrap().1, elf::NRF52);

        let p = plan(by(&boards, "stlink"), Some("stm32g0b1"), &img.0, &mut run);
        assert_eq!(p.line(), "stm32g0b1 through SWD (probe-rs)");
        assert!(lines(&p)[0].contains("--probe 0483:3748:STL9 --chip STM32G0B1CBTx"));
        assert_eq!(p.guard.as_ref().unwrap().1, elf::STM32G0);
        assert!(run.seen.is_empty(), "no ROM was asked for any of these");
    }

    #[test]
    fn an_esp_is_named_by_its_rom_or_by_chip() {
        let (_sys, boards) = bench("esp");
        let img = Images::new("esp");
        let bridge = by(&boards, "uart-bridge");
        let mut run = Fake::default().on(
            "board-info",
            0,
            "Chip type:         esp32 (revision v3.1)\n",
            "",
        );
        let p = plan(bridge, None, &img.0, &mut run);
        assert_eq!(
            run.seen,
            ["espflash board-info --port /dev/ttyUSB0 --non-interactive --skip-update-check"]
        );
        assert_eq!(
            p.cmds[0].line(),
            format!(
                "espflash write-bin --chip esp32 --port /dev/ttyUSB0 --non-interactive --skip-update-check 0x0 {}",
                img.path("esp-base-esp32.bin")
            )
        );
        // --chip: the ROM is not asked.
        let mut run = Fake::default();
        let p = plan(bridge, Some("esp8266"), &img.0, &mut run);
        assert!(run.seen.is_empty());
        assert_eq!(
            p.cmds[0].line(),
            format!(
                "esptool --chip esp8266 --port /dev/ttyUSB0 --baud 460800 write-flash 0x0 {}",
                img.path("esp-base-esp8266.bin")
            )
        );
        assert_eq!(p.how, "the ESP ROM (esptool)");
        // No ROM answer, and no espflash at all.
        let mut run = Fake::default().on("board-info", 1, "", "Error: no response\n");
        assert!(
            plan(bridge, None, &img.0, &mut run)
                .line()
                .contains("no ESP ROM answered")
        );
        let mut run = Fake::default().on("board-info", 0, "Chip type: unknown\n", "");
        assert!(
            plan(bridge, None, &img.0, &mut run)
                .line()
                .contains("no ESP ROM answered")
        );
        let mut run = Fake::default().missing("espflash");
        let line = plan(bridge, None, &img.0, &mut run).line();
        assert!(
            line.contains("espflash is not installed") && line.contains("--chip"),
            "{line}"
        );
        // An image that is not there names the file.
        let line = plan(bridge, Some("esp32c3"), &img.0, &mut Fake::default()).line();
        assert!(
            line.contains("no esp-base-esp32c3.bin or esp32c3.bin in"),
            "{line}"
        );
    }

    #[test]
    fn what_has_no_path_says_why() {
        let (_sys, boards) = bench("skips");
        let img = Images::new("skips");
        let mut run = Fake::default();
        let mut why = |b: &Board, chip: Option<&str>| plan(b, chip, &img.0, &mut run).line();
        assert!(
            why(by(&boards, "stlink"), None)
                .contains("name what it is wired to: --chip nrf52833|stm32g0b1")
        );
        assert!(
            why(by(&boards, "stlink"), Some("rp2040"))
                .contains("not written through a debug probe")
        );
        assert!(why(by(&boards, "rp-base"), None).contains("a Pico or a Pico 2"));
        assert!(why(by(&boards, "rt1050-opensda"), None).contains("RAM flasher"));
        assert!(
            why(by(&boards, "rp2040-bootsel"), Some("rp2350"))
                .contains("not a chip a rp2040-bootsel device can be (rp2040)")
        );
        let mut linux = by(&boards, "uart-bridge").clone();
        linux.info = Some(parse_fields("chip: linux-aarch64\n"));
        assert!(why(&linux, None).contains("a Linux board is not flashed"));
        let mut stm = by(&boards, "rp-base").clone();
        stm.kind = boards::usb_kind(0x1209, 0x0001, "stm32-base", Some(0)).unwrap();
        assert!(why(&stm, None).contains("hold BOOT and press RESET"));
        let mut odd = by(&boards, "uart-bridge").clone();
        odd.port.clear();
        assert!(why(&odd, Some("esp32")).contains("no ROM or probe path"));
        assert!(why(&odd, None).contains("the chip is not known"));
        let mut bad = by(&boards, "stm32-dfu").clone();
        bad.serial = "x y".into();
        assert!(why(&bad, None).contains("expected 1-64 letters or digits"));
    }

    #[test]
    fn images_come_from_a_release_dir_or_a_tree_and_the_newest_wins() {
        let dir = std::env::temp_dir().join(format!("mw-fleet-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join(RP2350_TREE);
        std::fs::create_dir_all(&tree).unwrap();
        assert!(
            image(&dir, "rp2350", "rom")
                .unwrap_err()
                .contains("no rp-base-rp2350-*-factory.uf2 in")
        );
        std::fs::write(tree.join("rp-base-rp2350-0.8-factory.uf2"), b"old").unwrap();
        std::fs::write(tree.join("rp-base-rp2350--factory.uf2x"), b"no").unwrap();
        std::fs::write(
            tree.join("rp-base-rp2350-factory.uf2"),
            b"too short to be prefix*suffix",
        )
        .unwrap();
        let old = std::fs::File::open(tree.join("rp-base-rp2350-0.8-factory.uf2")).unwrap();
        old.set_modified(
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000),
        )
        .unwrap();
        std::fs::write(tree.join("rp-base-rp2350-0.10-factory.uf2"), b"new").unwrap();
        assert!(
            image(&dir, "rp2350", "rom")
                .unwrap()
                .ends_with("rp-base-rp2350-0.10-factory.uf2")
        );
        // The release layout (the directory itself) is looked at first.
        std::fs::write(dir.join("rp-base-rp2350-0.7-factory.uf2"), b"release").unwrap();
        assert_eq!(
            image(&dir, "rp2350", "rom").unwrap(),
            dir.join("rp-base-rp2350-0.7-factory.uf2")
        );
        // The tree's own names for the SWD and DFU images.
        std::fs::create_dir_all(dir.join(STM32_TREE)).unwrap();
        std::fs::write(dir.join(STM32_TREE).join("stm32-base"), b"elf").unwrap();
        std::fs::write(dir.join(STM32_TREE).join("stm32-base.bin"), b"bin").unwrap();
        assert!(
            image(&dir, "stm32g0b1", "probe")
                .unwrap()
                .ends_with("stm32-base")
        );
        assert!(
            image(&dir, "stm32g0b1", "dfu")
                .unwrap()
                .ends_with("stm32-base.bin")
        );
        assert!(
            image(&dir, "rt1050", "rom")
                .unwrap_err()
                .starts_with("no  in")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn execute_checks_the_elf_then_runs_in_order() {
        let (_sys, boards) = bench("exec");
        let img = Images::new("exec");
        let p = plan(
            by(&boards, "stlink"),
            Some("stm32g0b1"),
            &img.0,
            &mut Fake::default(),
        );
        let mut run = Fake::default();
        assert_eq!(execute(&p, &mut run), Ok(()));
        assert_eq!(run.seen.len(), 2);
        assert!(
            run.seen[0].starts_with("probe-rs download")
                && run.seen[1].starts_with("probe-rs reset")
        );

        // The first failure stops the plan and names the command.
        let mut run = Fake::default().on("download", 3, "", "");
        let e = execute(&p, &mut run).unwrap_err();
        assert!(
            e.starts_with("probe-rs download") && e.ends_with("failed (exit 3)"),
            "{e}"
        );
        assert_eq!(run.seen.len(), 1);
        let e = execute(&p, &mut Fake::default().missing("probe-rs")).unwrap_err();
        assert!(e.contains("not installed"), "{e}");

        // An image that would write the option bytes never reaches probe-rs.
        std::fs::write(
            img.0.join("firmware-stm32-ebb42.elf"),
            elf::test_image(0x1FFF_6800, 8, 0, 0),
        )
        .unwrap();
        let mut run = Fake::default();
        let e = execute(&p, &mut run).unwrap_err();
        assert!(e.contains("refusing to flash"), "{e}");
        assert!(run.seen.is_empty());
        std::fs::remove_file(img.0.join("firmware-stm32-ebb42.elf")).unwrap();
        assert!(
            execute(&p, &mut run)
                .unwrap_err()
                .contains("firmware-stm32-ebb42.elf")
        );
    }

    struct Said {
        out: Vec<String>,
        err: Vec<String>,
    }

    fn go(boards: &[Board], a: &Args, run: &mut Fake) -> (u8, Said) {
        let mut said = Said {
            out: Vec::new(),
            err: Vec::new(),
        };
        let code = {
            let Said { out, err } = &mut said;
            flash(boards, a, run, &mut |l| out.push(l), &mut |l| err.push(l))
        };
        (code, said)
    }

    #[test]
    fn a_dry_run_lists_every_device_and_runs_nothing() {
        let (_sys, mut boards) = bench("dry");
        let img = Images::new("dry");
        boards[0].info = Some(parse_fields(
            "chip: rp2040\nfirmware: rp-base 0.9\nABI: v9\npayload status: empty\n",
        ));
        let a = Args {
            images: img.0.clone(),
            dry_run: true,
            ..Args::default()
        };
        let mut run = Fake::default().on("board-info", 0, "Chip type: esp32s3\n", "");
        let (code, said) = go(&boards, &a, &mut run);
        let text = said.out.join("\n");
        assert_eq!(code, 0, "{text}");
        assert!(
            text.starts_with("USB: 8 device(s) with a known board or probe"),
            "{text}"
        );
        assert!(
            text.contains(
                "rp2040 through BOOTSEL (picotool) (already on this ABI: only by index or --all)"
            ),
            "{text}"
        );
        assert!(
            text.contains("would run: espflash write-bin --chip esp32s3"),
            "{text}"
        );
        assert!(
            text.contains("would run: dfu-util -d 0483:df11 -S DFU1 -a 0"),
            "{text}"
        );
        assert!(text.contains("not flashed: a debug probe"), "{text}");
        // esp, the micro:bit, two BOOTSEL Picos and the DFU board; not the
        // current Pico, the unnamed probe or the EVKB.
        assert!(
            text.ends_with("dry run: 5 device(s) would be flashed"),
            "{text}"
        );
        assert_eq!(run.seen.len(), 1, "only the ROM question: {:?}", run.seen);
        // --all adds the board that is already current.
        let (_, said) = go(&boards, &Args { all: true, ..a }, &mut run);
        assert!(said.out.last().unwrap().contains("6 device(s)"));
    }

    #[test]
    fn flashing_runs_the_chosen_plans_and_counts_failures() {
        let (_sys, boards) = bench("real");
        let img = Images::new("real");
        let a = Args {
            images: img.0.clone(),
            ..Args::default()
        };
        let mut run = Fake::default()
            .on("board-info", 0, "Chip type: esp32\n", "")
            .on("dfu-util", 74, "", "");
        let (code, said) = go(&boards, &a, &mut run);
        let text = said.out.join("\n");
        assert_eq!(code, 1, "{text}");
        assert!(
            text.contains("== flashing /dev/ttyUSB0: esp32 through the ESP ROM (espflash)"),
            "{text}"
        );
        assert!(
            text.contains("== flashing DFU1: stm32g0b1 through ROM DFU (dfu-util)"),
            "{text}"
        );
        assert!(
            text.contains("FAILED: dfu-util -d 0483:df11") && text.contains("(exit 74)"),
            "{text}"
        );
        assert!(text.contains("1 device(s) not flashed"), "{text}");
        assert_eq!(
            said.out
                .iter()
                .filter(|l| l.starts_with("flashed;"))
                .count(),
            4
        );
        // board-info, then five plans: six commands (the micro:bit has two).
        assert_eq!(run.seen.len(), 1 + 4 + 2, "{:?}", run.seen);
    }

    #[test]
    fn an_index_flashes_that_one_whatever_it_runs() {
        let (_sys, mut boards) = bench("index");
        let img = Images::new("index");
        boards[0].info = Some(parse_fields("chip: rp2040\nABI: v9\n"));
        let mut run = Fake::default();
        let a = Args {
            images: img.0.clone(),
            index: Some("1".into()),
            ..Args::default()
        };
        let (code, said) = go(&boards, &a, &mut run);
        assert_eq!(code, 0, "{:?}", said.out);
        assert_eq!(
            run.seen
                .iter()
                .filter(|l| l.starts_with("picotool"))
                .count(),
            1
        );
        assert!(
            said.out
                .iter()
                .any(|l| l.contains("== flashing /dev/ttyACM0"))
        );

        // --chip belongs to the picked device only.
        let stlink = boards
            .iter()
            .position(|b| b.kind.family == "stlink")
            .unwrap()
            + 1;
        let a = Args {
            images: img.0.clone(),
            index: Some(stlink.to_string()),
            chip: Some("nrf52833".into()),
            dry_run: true,
            ..Args::default()
        };
        let (code, said) = go(
            &boards,
            &a,
            &mut Fake::default().on("board-info", 1, "", ""),
        );
        assert_eq!(code, 0);
        assert!(
            said.out
                .join("\n")
                .contains("nrf52833 through SWD (probe-rs)")
        );
        assert!(said.out.last().unwrap().contains("1 device(s)"));

        // A picked device with no path, and an index that is not there.
        let a = Args {
            images: img.0.clone(),
            index: Some(stlink.to_string()),
            ..Args::default()
        };
        let (code, said) = go(
            &boards,
            &a,
            &mut Fake::default().on("board-info", 1, "", ""),
        );
        assert_eq!(code, 1);
        assert!(
            said.err[0].contains(&format!("device {stlink} is not flashed: a debug probe")),
            "{:?}",
            said.err
        );
        let a = Args {
            index: Some("42".into()),
            ..Args::default()
        };
        let (code, said) = go(&boards, &a, &mut Fake::default());
        assert_eq!(code, 1);
        assert!(said.err[0].contains("no board with index 42"));
    }

    #[test]
    fn nothing_to_flash_is_success() {
        let (code, said) = go(&[], &Args::default(), &mut Fake::default());
        assert_eq!(code, 0);
        assert!(said.out[1].contains("no ROM bootloader, board or debug probe of ours on USB"));
        let (_sys, boards) = bench("none");
        let only: Vec<Board> = boards
            .into_iter()
            .filter(|b| b.kind.family == "stlink")
            .collect();
        let (code, said) = go(&only, &Args::default(), &mut Fake::default());
        assert_eq!(code, 0);
        assert_eq!(
            said.out.last().unwrap(),
            "nothing to flash (see the lines above)"
        );
    }
}
