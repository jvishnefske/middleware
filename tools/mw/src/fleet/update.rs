//! `mw fleet update`: a release's firmware onto a board that runs ours.
//!
//! Two links, one rule — the **board** decides what it accepts:
//!
//! * **USB** (a board from `mw fleet discover`). A board with A/B slots
//!   (RP2350, i.MX RT1050) takes the image over the running protocol:
//!   `mw ctl fw update` writes the inactive slot, reboots into it on
//!   trial and confirms it once its self-test passes; a failed trial
//!   falls back. A board without A/B (ESP32 family, ESP8266, RP2040,
//!   nRF52833) is rewritten whole through its ROM bootloader or probe —
//!   exactly `mw fleet flash`'s path for it.
//! * **LAN** (`--zenoh <endpoint> --node <id>`): A/B boards only, through
//!   the mesh. Over the mesh a board accepts nothing unsigned, so `--key`
//!   is required here and the plan is refused without it.
//!
//! The image is a file from `--images` or, with `--release <tag>`, from a
//! release fetched and verified first ([`super::release`]). The host's
//! checks say the file is the one the release lists; a claimed board
//! then verifies the commit against the key it pinned — `--key` signs it
//! — and refuses anything else, so a wrong or tampered image stops at
//! the board whatever the host believed.
//!
//! A Linux board's root is not updated here: `mw ctl os update` takes the
//! image, its root-signed certificate and a version from that board's own
//! release.

use super::boards::{self, Board, ctl};
use super::flash::{self, Plan};
use super::run::{Cmd, Runner};
use std::path::{Path, PathBuf};

/// Chips with A/B firmware slots, updated over the running protocol.
pub const A_B_CHIPS: &[&str] = &["rp2350", "rt1050", "imxrt1052"];

fn ab_plan(
    chip: &str,
    link: Vec<String>,
    how: &str,
    key: Option<&str>,
    images: &Path,
    mw: &str,
) -> Plan {
    let image = match flash::image(images, chip, "update") {
        Ok(p) => p.display().to_string(),
        Err(why) => return Plan::skipped(Some(chip.to_string()), why),
    };
    let mut args = link;
    args.extend(["fw".to_string(), "update".into(), image]);
    if let Some(k) = key {
        args.extend(["--key".to_string(), k.to_string()]);
    }
    Plan {
        chip: Some(chip.to_string()),
        how: how.to_string(),
        cmds: vec![Cmd::new(mw, args)],
        guard: None,
        skip: None,
    }
}

/// The update plan for one USB board.
pub fn plan_usb(
    b: &Board,
    index: usize,
    key: Option<&str>,
    images: &Path,
    mw: &str,
    timeout_ms: u32,
    run: &mut dyn Runner,
) -> Plan {
    let Some(chip) = b.chip().map(str::to_string) else {
        return Plan::skipped(
            None,
            format!("no firmware of ours answers; a first image is: mw fleet flash {index}"),
        );
    };
    if chip.starts_with("linux-") {
        return Plan::skipped(
            Some(chip),
            "a Linux root is updated with: mw ctl os update <IMAGE> [CERT] --version <N>",
        );
    }
    if A_B_CHIPS.contains(&chip.as_str()) {
        let link = ctl(mw, &b.port, timeout_ms, &[]).args;
        return ab_plan(
            &chip,
            link,
            "the inactive A/B slot (trial boot, then confirm)",
            key,
            images,
            mw,
        );
    }
    // No A/B slot: the whole image again, through the ROM or the probe.
    let mut p = flash::plan(b, None, images, run);
    if p.skip.is_none() {
        p.how = format!("{} (no A/B slot: the whole image)", p.how);
    }
    p
}

/// Where a board on the LAN is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lan {
    /// A Zenoh endpoint (a router: `tcp/192.168.1.10:7447`, `tls/host:443`).
    pub endpoint: String,
    /// The board's node id, 16 hex digits.
    pub node: String,
}

/// One request's timeout over the mesh, ms (`MW_NET_TIMEOUT_MS`).
pub fn net_timeout_ms(var: &dyn Fn(&str) -> Option<String>) -> Result<u32, String> {
    match var("MW_NET_TIMEOUT_MS").map(|s| s.trim().to_string()) {
        None => Ok(300),
        Some(s) if s.is_empty() => Ok(300),
        Some(s) => {
            s.parse::<u32>().ok().filter(|n| *n >= 1).ok_or_else(|| {
                format!("MW_NET_TIMEOUT_MS={s:?}: expected a whole number, 1 or more")
            })
        }
    }
}

fn lan_link(lan: &Lan, timeout_ms: u32) -> Vec<String> {
    [
        "ctl",
        "--zenoh",
        &lan.endpoint,
        "--node",
        &lan.node,
        "--timeout",
        &timeout_ms.to_string(),
    ]
    .map(String::from)
    .to_vec()
}

/// The update plan for a board on the LAN: asks it what it is, then plans
/// the signed A/B update.
pub fn plan_lan(
    lan: &Lan,
    key: Option<&str>,
    images: &Path,
    mw: &str,
    timeout_ms: u32,
    run: &mut dyn Runner,
) -> Plan {
    let ok_node = lan.node.len() == 16 && lan.node.bytes().all(|c| c.is_ascii_hexdigit());
    if !ok_node {
        return Plan::skipped(
            None,
            format!("--node {:?}: a node id is 16 hex digits", lan.node),
        );
    }
    let mut ask = lan_link(lan, timeout_ms);
    ask.push("info".into());
    let info = match run.capture(&Cmd::new(mw, ask), None) {
        Ok(o) if o.code == 0 => boards::parse_fields(&o.stdout),
        Ok(o) => {
            return Plan::skipped(
                None,
                format!("the board did not answer over the mesh: {}", o.why()),
            );
        }
        Err(e) => return Plan::skipped(None, e),
    };
    let Some(chip) = info.get("chip").cloned() else {
        return Plan::skipped(None, "the board's sys/info names no chip");
    };
    if !A_B_CHIPS.contains(&chip.as_str()) {
        return Plan::skipped(
            Some(chip),
            format!(
                "over the LAN only boards with A/B slots are updated ({}); this one over USB: mw fleet update <index>",
                A_B_CHIPS.join(", ")
            ),
        );
    }
    if key.is_none() {
        return Plan::skipped(
            Some(chip),
            "over the mesh a board accepts nothing unsigned: --key <keyfile> (the key it pinned)",
        );
    }
    ab_plan(
        &chip,
        lan_link(lan, timeout_ms),
        "the mesh, into the inactive A/B slot (signed)",
        key,
        images,
        mw,
    )
}

/// The options of `mw fleet update`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Args {
    pub index: Option<String>,
    pub images: PathBuf,
    pub key: Option<String>,
    pub lan: Option<Lan>,
    pub dry_run: bool,
}

/// How `update` reaches the boards and the terminal.
pub struct Ctx<'a> {
    pub mw: &'a str,
    pub usb_timeout_ms: u32,
    pub net_timeout_ms: u32,
    pub run: &'a mut dyn Runner,
    pub say: &'a mut dyn FnMut(String),
    pub warn: &'a mut dyn FnMut(String),
}

/// One line for the listing: the path, or why the board is not updated.
fn line(p: &Plan) -> String {
    match &p.skip {
        Some(why) => format!("not updated: {why}"),
        None => p.line(),
    }
}

fn show(p: &Plan, dry_run: bool, say: &mut dyn FnMut(String)) {
    say(format!("         {}", line(p)));
    if dry_run {
        for c in &p.cmds {
            say(format!("           would run: {}", c.line()));
        }
    }
}

/// `mw fleet update`: one LAN board, or the USB boards (all that have a
/// path, or the one `index` names).
pub fn update(usb: &[Board], a: &Args, cx: &mut Ctx<'_>) -> u8 {
    let Ctx {
        mw,
        usb_timeout_ms,
        net_timeout_ms,
        run,
        say,
        warn,
    } = cx;
    let mut todo: Vec<(String, Plan)> = Vec::new();
    if let Some(lan) = &a.lan {
        let p = plan_lan(
            lan,
            a.key.as_deref(),
            &a.images,
            mw,
            *net_timeout_ms,
            &mut **run,
        );
        say(format!("LAN: node {} through {}", lan.node, lan.endpoint));
        show(&p, a.dry_run, &mut **say);
        if p.skip.is_some() {
            warn(format!(
                "mw fleet update: node {} is {}",
                lan.node,
                line(&p)
            ));
            return 1;
        }
        todo.push((format!("node {}", lan.node), p));
    } else {
        let picked = match a.index.as_deref().map(|t| boards::select(usb, t)) {
            Some(Ok((i, _))) => Some(i - 1),
            Some(Err(e)) => {
                warn(format!("mw fleet update: {e}"));
                return 1;
            }
            None => None,
        };
        say(format!(
            "USB: {} device(s) with a known board or probe",
            usb.len()
        ));
        for (i, (row, b)) in boards::numbered(usb).iter().zip(usb).enumerate() {
            say(format!("  {row}"));
            // Only a board that answers is updated; the rest are listed
            // with why not (a first image is `flash`'s job).
            let p = plan_usb(
                b,
                i + 1,
                a.key.as_deref(),
                &a.images,
                mw,
                *usb_timeout_ms,
                &mut **run,
            );
            show(&p, a.dry_run, &mut **say);
            match picked {
                Some(want) if want != i => {}
                Some(_) if p.skip.is_some() => {
                    warn(format!("mw fleet update: device {} is {}", i + 1, line(&p)));
                    return 1;
                }
                _ if p.skip.is_none() => todo.push((b.name(), p)),
                _ => {}
            }
        }
    }
    if todo.is_empty() {
        say("nothing to update (see the lines above)".into());
        return 0;
    }
    if a.dry_run {
        say(format!("dry run: {} board(s) would be updated", todo.len()));
        return 0;
    }
    let mut failed = 0;
    for (name, p) in &todo {
        say(format!("\n== updating {name}: {}", p.line()));
        match flash::execute(p, &mut **run) {
            Ok(()) => say("updated".into()),
            Err(e) => {
                say(format!("FAILED: {e}"));
                failed += 1;
            }
        }
    }
    if failed > 0 {
        say(format!("\n{failed} board(s) not updated"));
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::boards::{candidates, parse_fields, testfs::Sys, usb_devices, usb_ttys};
    use crate::fleet::run::fake::Fake;

    fn images(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mw-fleet-upd-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in [
            "rp-base-rp2350-0.9-update.uf2",
            "rp-base-rp2350-0.9-factory.uf2",
            "rp-base-rp2040.uf2",
            "imxrt-base-0.9.slot",
            "imxrt-boot.bin",
            "esp-base-esp32.bin",
        ] {
            std::fs::write(dir.join(n), b"image").unwrap();
        }
        dir
    }

    /// A Pico 2, a Pico, an ESP32, a Linux board, a silent bridge and a
    /// Pico in BOOTSEL.
    fn bench(tag: &str) -> (Sys, Vec<Board>) {
        let sys = Sys::new(tag);
        for (name, vid, pid, serial, tty) in [
            ("1-1", "2e8a", "0009", "P2", "ttyACM0"),
            ("1-2", "2e8a", "0009", "P1", "ttyACM1"),
            ("1-3", "10c4", "ea60", "E32", "ttyUSB0"),
            ("1-4", "10c4", "ea60", "LNX", "ttyUSB1"),
            ("1-5", "10c4", "ea60", "SIL", "ttyUSB2"),
        ] {
            let d = sys.device(name, vid, pid, "", serial);
            sys.tty(&d, tty, 0, tty.starts_with("ttyUSB"));
        }
        sys.device("1-6", "2e8a", "0003", "RP2 Boot", "");
        let mut boards = candidates(&usb_ttys(sys.root()), &usb_devices(sys.root()));
        for (i, chip) in ["rp2350", "rp2040", "esp32", "linux-aarch64"]
            .iter()
            .enumerate()
        {
            boards[i].info = Some(parse_fields(&format!(
                "chip: {chip}\nfirmware: base 0.8\nABI: v9\npayload status: empty\n"
            )));
        }
        (sys, boards)
    }

    #[test]
    fn each_usb_board_gets_the_path_its_chip_has() {
        let (_sys, boards) = bench("usb");
        let img = images("usb");
        let mut run = Fake::default();
        let mut plan = |i: usize, key: Option<&str>| {
            plan_usb(&boards[i], i + 1, key, &img, "mw", 300, &mut run)
        };

        let p = plan(0, Some("k.key"));
        assert_eq!(
            p.line(),
            "rp2350 through the inactive A/B slot (trial boot, then confirm)"
        );
        assert_eq!(
            p.cmds[0].line(),
            format!(
                "mw ctl --port /dev/ttyACM0 --timeout 300 fw update {} --key k.key",
                img.join("rp-base-rp2350-0.9-update.uf2").display()
            )
        );
        // Unclaimed boards take an unsigned commit: no --key, no flag.
        assert!(!plan(0, None).cmds[0].line().contains("--key"));

        let p = plan(1, None);
        assert_eq!(
            p.line(),
            "rp2040 through BOOTSEL (picotool) (no A/B slot: the whole image)"
        );
        assert!(p.cmds[0].line().starts_with("picotool load -x -f --ser P1"));
        assert!(
            plan(2, None).cmds[0]
                .line()
                .starts_with("espflash write-bin --chip esp32 --port /dev/ttyUSB0")
        );
        assert!(plan(3, None).line().contains("mw ctl os update"));
        assert!(
            plan(4, None)
                .line()
                .contains("a first image is: mw fleet flash 5")
        );
        assert!(plan(5, None).line().contains("mw fleet flash 6"));
        assert!(run.seen.is_empty(), "planning a named chip asks nothing");

        // The RT1050 takes its slot image the same way.
        let mut rt = boards[0].clone();
        rt.info = Some(parse_fields("chip: rt1050\n"));
        let p = plan_usb(&rt, 1, None, &img, "mw", 300, &mut Fake::default());
        assert!(
            p.cmds[0].line().ends_with(&format!(
                "fw update {}",
                img.join("imxrt-base-0.9.slot").display()
            )),
            "{}",
            p.cmds[0].line()
        );
        // No image for it: named.
        let empty = images("usb-empty");
        std::fs::remove_file(empty.join("imxrt-base-0.9.slot")).unwrap();
        let p = plan_usb(&rt, 1, None, &empty, "mw", 300, &mut Fake::default());
        assert!(p.line().contains("no imxrt-base-*.slot in"), "{}", p.line());
    }

    const NODE: &str = "00112233aabbccdd";

    fn lan() -> Lan {
        Lan {
            endpoint: "tcp/192.168.1.10:7447".into(),
            node: NODE.into(),
        }
    }

    #[test]
    fn a_lan_update_is_signed_and_a_b_only() {
        let img = images("lan");
        let link = format!("mw ctl --zenoh tcp/192.168.1.10:7447 --node {NODE} --timeout 500");
        let mut run = Fake::default().on(" info", 0, "chip: rt1050\nABI: v9\n", "");
        let p = plan_lan(&lan(), Some("k.key"), &img, "mw", 500, &mut run);
        assert_eq!(run.seen, [format!("{link} info")]);
        assert_eq!(
            p.line(),
            "rt1050 through the mesh, into the inactive A/B slot (signed)"
        );
        assert_eq!(
            p.cmds[0].line(),
            format!(
                "{link} fw update {} --key k.key",
                img.join("imxrt-base-0.9.slot").display()
            )
        );

        let why = |key: Option<&str>, fake: Fake, l: &Lan| {
            plan_lan(l, key, &img, "mw", 500, &mut { fake }).line()
        };
        let rt = || Fake::default().on(" info", 0, "chip: rt1050\n", "");
        assert!(why(None, rt(), &lan()).contains("accepts nothing unsigned: --key"));
        let esp = Fake::default().on(" info", 0, "chip: esp32\n", "");
        assert!(
            why(Some("k"), esp, &lan())
                .contains("only boards with A/B slots are updated (rp2350, rt1050, imxrt1052)")
        );
        assert!(
            why(
                Some("k"),
                Fake::default().on(" info", 1, "", "timeout\n"),
                &lan()
            )
            .contains("did not answer over the mesh: timeout")
        );
        assert!(
            why(
                Some("k"),
                Fake::default().on(" info", 0, "ABI: v9\n", ""),
                &lan()
            )
            .contains("names no chip")
        );
        assert!(why(Some("k"), Fake::default().missing("mw"), &lan()).contains("not installed"));
        let mut run = Fake::default();
        let bad = Lan {
            node: "xyz".into(),
            ..lan()
        };
        assert!(
            plan_lan(&bad, Some("k"), &img, "mw", 500, &mut run)
                .line()
                .contains("a node id is 16 hex digits")
        );
        assert!(run.seen.is_empty(), "a bad node id asks nothing");
    }

    #[test]
    fn the_net_timeout_is_a_whole_number() {
        assert_eq!(net_timeout_ms(&|_| None), Ok(300));
        assert_eq!(net_timeout_ms(&|_| Some(String::new())), Ok(300));
        assert_eq!(net_timeout_ms(&|_| Some("2000".into())), Ok(2000));
        assert!(
            net_timeout_ms(&|_| Some("0".into()))
                .unwrap_err()
                .contains("MW_NET_TIMEOUT_MS")
        );
    }

    fn go(usb: &[Board], a: &Args, run: &mut Fake) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = {
            let mut cx = Ctx {
                mw: "mw",
                usb_timeout_ms: 300,
                net_timeout_ms: 500,
                run,
                say: &mut |l| out.push(l),
                warn: &mut |l| err.push(l),
            };
            update(usb, a, &mut cx)
        };
        (code, out.join("\n"), err.join("\n"))
    }

    #[test]
    fn a_dry_run_lists_every_board_and_runs_nothing() {
        let (_sys, boards) = bench("dry");
        let a = Args {
            images: images("dry"),
            dry_run: true,
            ..Args::default()
        };
        let mut run = Fake::default();
        let (code, out, _) = go(&boards, &a, &mut run);
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("would run: mw ctl --port /dev/ttyACM0 --timeout 300 fw update"),
            "{out}"
        );
        assert!(
            out.contains("would run: picotool load -x -f --ser P1"),
            "{out}"
        );
        assert!(
            out.contains("not updated: a Linux root is updated with"),
            "{out}"
        );
        // The Pico 2, the Pico and the ESP32 answer and have a path.
        assert!(
            out.ends_with("dry run: 3 board(s) would be updated"),
            "{out}"
        );
        assert!(run.seen.is_empty(), "{:?}", run.seen);
    }

    #[test]
    fn updating_runs_the_plans_and_counts_failures() {
        let (_sys, boards) = bench("real");
        let a = Args {
            images: images("real"),
            key: Some("k.key".into()),
            ..Args::default()
        };
        let mut run = Fake::default().on("espflash", 1, "", "");
        let (code, out, _) = go(&boards, &a, &mut run);
        assert_eq!(code, 1, "{out}");
        assert!(
            out.contains("== updating /dev/ttyACM0: rp2350 through the inactive A/B slot"),
            "{out}"
        );
        assert!(
            out.contains("FAILED: espflash write-bin") && out.contains("1 board(s) not updated"),
            "{out}"
        );
        assert_eq!(out.matches("\nupdated").count(), 2);
        assert_eq!(run.seen.len(), 3);
        assert!(run.seen[0].ends_with("--key k.key"));

        // One board by index; one that has no path; one that is not there.
        let mut run = Fake::default();
        let (code, out, _) = go(
            &boards,
            &Args {
                index: Some("1".into()),
                ..a.clone()
            },
            &mut run,
        );
        assert_eq!((code, run.seen.len()), (0, 1), "{out}");
        let (code, _, err) = go(
            &boards,
            &Args {
                index: Some("4".into()),
                ..a.clone()
            },
            &mut Fake::default(),
        );
        assert_eq!(code, 1);
        assert!(
            err.contains("device 4 is not updated: a Linux root"),
            "{err}"
        );
        let (code, _, err) = go(
            &boards,
            &Args {
                index: Some("9".into()),
                ..a.clone()
            },
            &mut Fake::default(),
        );
        assert_eq!(code, 1);
        assert!(err.contains("no board with index 9"), "{err}");
        // Nothing that answers.
        let (code, out, _) = go(&boards[4..], &a, &mut Fake::default());
        assert_eq!(code, 0);
        assert!(
            out.ends_with("nothing to update (see the lines above)"),
            "{out}"
        );
    }

    #[test]
    fn a_lan_board_is_updated_or_refused() {
        let img = images("lan-run");
        let a = Args {
            images: img.clone(),
            key: Some("k.key".into()),
            lan: Some(lan()),
            ..Args::default()
        };
        let mut run = Fake::default().on(" info", 0, "chip: rp2350\n", "");
        let (code, out, _) = go(&[], &a, &mut run);
        assert_eq!(code, 0, "{out}");
        assert!(
            out.starts_with(&format!("LAN: node {NODE} through tcp/192.168.1.10:7447")),
            "{out}"
        );
        assert!(
            out.contains(&format!("== updating node {NODE}: rp2350 through the mesh")),
            "{out}"
        );
        assert!(run.seen[1].contains("fw update") && run.seen[1].ends_with("--key k.key"));
        // Dry: the command is shown, only `info` was asked.
        let mut run = Fake::default().on(" info", 0, "chip: rp2350\n", "");
        let (code, out, _) = go(
            &[],
            &Args {
                dry_run: true,
                ..a.clone()
            },
            &mut run,
        );
        assert_eq!((code, run.seen.len()), (0, 1));
        assert!(
            out.contains("would run: mw ctl --zenoh")
                && out.ends_with("dry run: 1 board(s) would be updated"),
            "{out}"
        );
        // Unsigned: refused with status 1 before anything is sent.
        let mut run = Fake::default().on(" info", 0, "chip: rp2350\n", "");
        let (code, _, err) = go(&[], &Args { key: None, ..a }, &mut run);
        assert_eq!((code, run.seen.len()), (1, 1));
        assert!(err.contains("accepts nothing unsigned"), "{err}");
    }
}
