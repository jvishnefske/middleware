//! `mw fleet` as a process: the real binary over a fake sysfs tree, with
//! stand-ins on disk for the two things it starts — its own `ctl` applet
//! (`MW_SELF`) and a flasher on `PATH`. The stand-ins are `/bin/sh`
//! scripts that record their arguments, so what is asserted is exactly
//! what a real board and a real `picotool` would have been given.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MW: &str = env!("CARGO_BIN_EXE_mw");

fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mw-fleet-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A sysfs with one running rp-base on ttyACM0 and one Pico in BOOTSEL.
fn sysfs(root: &Path) {
    let dev = |name: &str, vid: &str, pid: &str, serial: &str| {
        let d = root.join("devices/usb1").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("idVendor"), vid).unwrap();
        std::fs::write(d.join("idProduct"), pid).unwrap();
        std::fs::write(d.join("serial"), serial).unwrap();
        std::fs::create_dir_all(root.join("bus/usb/devices")).unwrap();
        std::os::unix::fs::symlink(&d, root.join("bus/usb/devices").join(name)).unwrap();
        d
    };
    let pico = dev("1-1", "2e8a\n", "0009\n", "E661\n");
    let iface = pico.join("1-1:1.0");
    std::fs::create_dir_all(&iface).unwrap();
    std::fs::write(iface.join("bInterfaceNumber"), "00\n").unwrap();
    std::fs::create_dir_all(root.join("class/tty/ttyACM0")).unwrap();
    std::os::unix::fs::symlink(&iface, root.join("class/tty/ttyACM0/device")).unwrap();
    dev("1-2", "2e8a\n", "0003\n", "\n");
}

struct Rig {
    dir: PathBuf,
}

impl Rig {
    fn new(name: &str) -> Rig {
        let dir = scratch(name);
        sysfs(&dir.join("sys"));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("images")).unwrap();
        std::fs::write(dir.join("images/rp-base-rp2040.uf2"), b"uf2").unwrap();
        // The board: answers `info` and `trust info`, accepts a claim.
        script(
            &dir.join("fake-mw"),
            &format!(
                "echo \"$*\" >> {log}\n\
                 case \"$*\" in\n\
                 *'trust info') echo 'trust:            unclaimed' ;;\n\
                 *'trust claim'*) echo 'claimed' ;;\n\
                 *info) printf 'chip:             rp2040\\nfirmware:         rp-base 0.9.1\\nABI:              v9\\npayload status:   empty\\n' ;;\n\
                 *) echo \"unexpected: $*\" >&2; exit 9 ;;\n\
                 esac\n",
                log = dir.join("ctl.log").display()
            ),
        );
        script(
            &dir.join("bin/picotool"),
            &format!("echo \"$*\" >> {}\n", dir.join("picotool.log").display()),
        );
        Rig { dir }
    }

    fn mw(&self, args: &[&str]) -> Output {
        Command::new(MW)
            .args(args)
            .args(["--sys-root", &self.dir.join("sys").display().to_string()])
            .env("MW_SELF", self.dir.join("fake-mw"))
            .env("MW_IMAGES", self.dir.join("images"))
            .env("PATH", self.dir.join("bin"))
            .env_remove("MW_USB_TIMEOUT_MS")
            .output()
            .expect("mw runs")
    }

    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name)).unwrap_or_default()
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn discover_lists_both_devices_with_next_steps() {
    let rig = Rig::new("discover");
    for form in [&["fleet", "discover"][..], &["discover"][..]] {
        let o = rig.mw(form);
        let text = stdout(&o);
        assert!(o.status.success(), "{o:?}");
        assert!(text.starts_with("USB: 2 board(s)\n"), "{text}");
        assert!(
            text.contains("/dev/ttyACM0") && text.contains("rp-base 0.9.1 ABI v9 payload empty"),
            "{text}"
        );
        assert!(text.contains("next: mw fleet provision 1 --key"), "{text}");
        assert!(
            text.contains("BOOTSEL") && text.contains("next: mw fleet flash 2"),
            "{text}"
        );
    }
    assert!(
        rig.log("ctl.log")
            .starts_with("ctl --port /dev/ttyACM0 --timeout 300 info\n")
    );
}

#[test]
fn a_dry_run_prints_the_command_and_starts_no_flasher() {
    let rig = Rig::new("dry");
    let o = rig.mw(&["flash", "--dry-run"]);
    let text = stdout(&o);
    assert!(o.status.success(), "{o:?}");
    let uf2 = rig.dir.join("images/rp-base-rp2040.uf2");
    assert!(
        text.contains(&format!("would run: picotool load -x -f {}", uf2.display())),
        "{text}"
    );
    assert!(
        text.contains("(already on this ABI: only by index or --all)"),
        "{text}"
    );
    assert!(
        text.ends_with("dry run: 1 device(s) would be flashed\n"),
        "{text}"
    );
    assert_eq!(rig.log("picotool.log"), "");
}

#[test]
fn flash_runs_the_flasher_for_the_device_in_bootsel() {
    let rig = Rig::new("flash");
    let o = rig.mw(&["fleet", "flash"]);
    let text = stdout(&o);
    assert!(o.status.success(), "{o:?}");
    assert!(
        text.contains("== flashing") && text.contains("rp2040 through BOOTSEL (picotool)"),
        "{text}"
    );
    let uf2 = rig.dir.join("images/rp-base-rp2040.uf2");
    assert_eq!(
        rig.log("picotool.log"),
        format!("load -x -f {}\n", uf2.display())
    );

    // A flasher that fails is reported, and the exit status says so.
    script(
        &rig.dir.join("bin/picotool"),
        "echo 'No accessible RP2040 devices' >&2; exit 249\n",
    );
    let o = rig.mw(&["flash"]);
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    assert!(
        stdout(&o).contains("FAILED: picotool load") && stdout(&o).contains("(exit 249)"),
        "{}",
        stdout(&o)
    );

    // No flasher on PATH at all: named, not a crash.
    std::fs::remove_file(rig.dir.join("bin/picotool")).unwrap();
    let o = rig.mw(&["flash"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        stdout(&o).contains("FAILED: picotool is not installed"),
        "{}",
        stdout(&o)
    );
}

#[test]
fn provision_claims_the_running_board_with_the_key() {
    let rig = Rig::new("provision");
    let o = rig.mw(&["provision", "1", "--key", "/keys/sign.key"]);
    let text = stdout(&o);
    assert!(o.status.success(), "{o:?}");
    assert!(
        text.contains("board 1: ok: claimed: pinned the key in /keys/sign.key"),
        "{text}"
    );
    let log = rig.log("ctl.log");
    assert!(
        log.contains("ctl --port /dev/ttyACM0 --timeout 300 trust info\n"),
        "{log}"
    );
    assert!(
        log.ends_with("ctl --port /dev/ttyACM0 --timeout 300 trust claim --key /keys/sign.key\n"),
        "{log}"
    );

    // Without a key nothing is claimed, and the device in BOOTSEL is
    // pointed at flash.
    std::fs::remove_file(rig.dir.join("ctl.log")).unwrap();
    let o = rig.mw(&["fleet", "provision"]);
    let text = stdout(&o);
    assert!(o.status.success(), "{o:?}");
    assert!(
        text.contains("board 1: unclaimed") && text.contains("board 2: next: mw fleet flash 2"),
        "{text}"
    );
    assert!(!rig.log("ctl.log").contains("claim"));
}

#[test]
fn usage_errors_exit_two_and_help_exits_zero() {
    let rig = Rig::new("usage");
    let o = rig.mw(&["fleet", "frobnicate"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("unknown command 'frobnicate'"));
    let o = rig.mw(&["flash", "--chip", "esp32"]);
    assert_eq!(o.status.code(), Some(2));
    for form in [
        &["fleet", "--help"][..],
        &["flash", "--help"][..],
        &["provision", "-h"][..],
        &["discover", "--help"][..],
    ] {
        let o = Command::new(MW).args(form).output().unwrap();
        assert!(o.status.success(), "{form:?}");
        assert!(
            stdout(&o).starts_with("mw fleet - the device lifecycle"),
            "{form:?}"
        );
    }
}

/// A release served over a real socket: the listing, `SHA256SUMS` and
/// the files, each on its own connection, until the listener is dropped
/// with the test process. Returns the API root.
fn serve_release(tag: &'static str, files: &'static [(&'static str, &'static [u8])]) -> String {
    use std::io::{Read as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let root = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let base = root.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut req = Vec::new();
            let mut buf = [0u8; 2048];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            let line = String::from_utf8_lossy(&req);
            let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
            let body: Option<Vec<u8>> = if path == format!("/repos/o/r/releases/tags/{tag}") {
                let assets: Vec<String> = files
                    .iter()
                    .map(|(n, b)| {
                        format!(
                            r#"{{"name":"{n}","browser_download_url":"{base}/dl/{n}","size":{}}}"#,
                            b.len()
                        )
                    })
                    .collect();
                Some(
                    format!(r#"{{"tag_name":"{tag}","assets":[{}]}}"#, assets.join(","))
                        .into_bytes(),
                )
            } else {
                files
                    .iter()
                    .find(|(n, _)| path == format!("/dl/{n}"))
                    .map(|(_, b)| b.to_vec())
            };
            let reply = match body {
                Some(b) => {
                    let mut r = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        b.len()
                    )
                    .into_bytes();
                    r.extend(b);
                    r
                }
                None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            };
            let _ = s.write_all(&reply);
        }
    });
    root
}

// `printf 'uf2 image' | sha256sum` and `printf 'update image' | sha256sum`.
const RELEASE: &[(&str, &[u8])] = &[
    ("rp-base-rp2040.uf2", b"uf2 image"),
    ("rp-base-rp2350-1.2-update.uf2", b"update image"),
    (
        "SHA256SUMS",
        b"a07ba29d59ef55db8e97a3cbf39bafbfdec6b9f24d6ccaf9f2e66807ecd5c661  rp-base-rp2040.uf2\nc7700ed8ad7f012f1c0fb7523ec34604ea5b1158e8dd0637b390850a92d4aee6  rp-base-rp2350-1.2-update.uf2\n",
    ),
];

#[test]
fn fetch_downloads_verifies_and_feeds_flash() {
    let rig = Rig::new("fetch");
    let api = serve_release("v1.2", RELEASE);
    let cache = rig.dir.join("cache");
    let fleet = |args: &[&str]| {
        Command::new(MW)
            .args(args)
            .env("MW_RELEASE_API", &api)
            .env("MW_RELEASE_REPO", "o/r")
            .env("XDG_CACHE_HOME", &cache)
            .env("MW_SELF", rig.dir.join("fake-mw"))
            .env("PATH", rig.dir.join("bin"))
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .output()
            .expect("mw runs")
    };
    let o = fleet(&["fleet", "fetch", "v1.2"]);
    let text = stdout(&o);
    assert!(o.status.success(), "{o:?}");
    let dir = cache.join("mw/releases/v1.2");
    assert!(
        text.contains("  ok  rp-base-rp2040.uf2  (9 bytes; size, SHA256SUMS)"),
        "{text}"
    );
    assert!(
        text.contains(&format!("2 file(s) verified in {}", dir.display())),
        "{text}"
    );
    assert_eq!(
        std::fs::read(dir.join("rp-base-rp2040.uf2")).unwrap(),
        b"uf2 image"
    );

    // The same release as the images of a flash: fetched, then used.
    let sys = rig.dir.join("sys").display().to_string();
    let o = fleet(&[
        "flash",
        "--release",
        "v1.2",
        "--dry-run",
        "--sys-root",
        &sys,
    ]);
    let text = stdout(&o);
    assert!(o.status.success(), "{o:?}");
    assert!(
        text.contains(&format!(
            "would run: picotool load -x -f {}",
            dir.join("rp-base-rp2040.uf2").display()
        )),
        "{text}"
    );

    // A release that is not there, and an asset pattern nothing matches.
    let o = fleet(&["fleet", "fetch", "v9"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("release v9 of o/r: HTTP 404"),
        "{o:?}"
    );
    let o = fleet(&["fleet", "fetch", "v1.2", "--only", "mw-*-linux"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("no asset matching mw-*-linux"),
        "{o:?}"
    );
}

#[test]
fn a_tampered_download_is_refused_by_the_real_binary() {
    const BAD: &[(&str, &[u8])] = &[
        ("rp-base-rp2040.uf2", b"uf2 imagE"),
        ("SHA256SUMS", b"a07ba29d59ef55db8e97a3cbf39bafbfdec6b9f24d6ccaf9f2e66807ecd5c661  rp-base-rp2040.uf2\n"),
    ];
    let rig = Rig::new("tamper");
    let api = serve_release("v1.2", BAD);
    let o = Command::new(MW)
        .args(["fleet", "fetch", "v1.2", "--repo", "o/r", "--dir"])
        .arg(rig.dir.join("out"))
        .env("MW_RELEASE_API", &api)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(1), "{o:?}");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(
        err.contains("rp-base-rp2040.uf2: SHA-256 is") && err.contains("SHA256SUMS says"),
        "{err}"
    );
    assert!(!rig.dir.join("out/v1.2/rp-base-rp2040.uf2").exists());
}

#[test]
fn update_plans_the_a_b_path_for_a_running_pico_2() {
    let rig = Rig::new("update");
    // The stand-in board says it is a Pico 2.
    script(
        &rig.dir.join("fake-mw"),
        &format!(
            "echo \"$*\" >> {log}\ncase \"$*\" in\n*info) printf 'chip: rp2350\\nfirmware: rp-base 0.9\\nABI: v9\\npayload status: empty\\n' ;;\n*'fw update'*) echo updated ;;\n*) exit 9 ;;\nesac\n",
            log = rig.dir.join("ctl.log").display()
        ),
    );
    std::fs::write(rig.dir.join("images/rp-base-rp2350-1.2-update.uf2"), b"u").unwrap();
    let image = rig.dir.join("images/rp-base-rp2350-1.2-update.uf2");
    let o = rig.mw(&["fleet", "update", "1", "--key", "/k/sign.key", "--dry-run"]);
    let text = stdout(&o);
    assert!(o.status.success(), "{o:?}");
    assert!(
        text.contains("rp2350 through the inactive A/B slot (trial boot, then confirm)"),
        "{text}"
    );
    assert!(
        text.ends_with("dry run: 1 board(s) would be updated\n"),
        "{text}"
    );
    assert!(!rig.log("ctl.log").contains("fw update"));

    let o = rig.mw(&["fleet", "update", "1", "--key", "/k/sign.key"]);
    assert!(o.status.success(), "{o:?}");
    assert!(
        rig.log("ctl.log").ends_with(&format!(
            "ctl --port /dev/ttyACM0 --timeout 300 fw update {} --key /k/sign.key\n",
            image.display()
        )),
        "{}",
        rig.log("ctl.log")
    );
}
