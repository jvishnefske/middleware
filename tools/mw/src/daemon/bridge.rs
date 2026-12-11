//! The bridge half: the device bridges the daemon keeps running.
//!
//! A bridge is one of this executable's own long-running applets —
//! `gateway` (USB/serial ↔ Zenoh), `wsgw` (WebSocket ↔ Zenoh), `zenohd`
//! (a router for the LAN), `node` — started as a child of the daemon and
//! started again when it exits, with a growing pause. They are children
//! rather than tasks in one runtime so that a bridge that dies (a
//! unplugged adapter, a panic) cannot take the signer with it; systemd
//! stops them with the daemon, because they share its control group.

use std::time::Duration;

/// The applets that may be a bridge.
pub const APPLETS: &[&str] = &["gateway", "wsgw", "zenohd", "node"];

/// The first pause before a bridge is started again.
pub const FIRST_PAUSE: Duration = Duration::from_secs(1);
/// The longest pause.
pub const MAX_PAUSE: Duration = Duration::from_secs(30);
/// A bridge that ran this long was working: the pause starts over.
pub const SETTLED: Duration = Duration::from_secs(60);

/// A `--bridge` value as the words to run: the applet and its arguments.
/// Words are split at whitespace; there is no quoting.
pub fn parse(spec: &str) -> Result<Vec<String>, String> {
    let words: Vec<String> = spec.split_whitespace().map(str::to_string).collect();
    match words.first().map(String::as_str) {
        None => Err("--bridge needs an applet and its arguments, e.g. 'gateway --help'".into()),
        Some(a) if APPLETS.contains(&a) => Ok(words),
        Some(a) => Err(format!(
            "--bridge {a}: not a bridge (one of: {})",
            APPLETS.join(", ")
        )),
    }
}

/// The pause after a run of `ran` that followed a pause of `last`.
pub fn next_pause(last: Option<Duration>, ran: Duration) -> Duration {
    match last {
        Some(last) if ran < SETTLED => (last * 2).min(MAX_PAUSE),
        _ => FIRST_PAUSE,
    }
}

/// Keeps one bridge running: `start` runs it to its end and says how it
/// ended (its status, or why it could not start) and how long it ran.
/// `rounds` bounds the loop for tests; the daemon passes `None`.
pub fn supervise(
    name: &str,
    start: &mut dyn FnMut() -> (Result<i32, String>, Duration),
    pause: &mut dyn FnMut(Duration),
    log: &dyn Fn(String),
    rounds: Option<usize>,
) {
    let mut last = None;
    let mut round = 0;
    while rounds.is_none_or(|n| round < n) {
        round += 1;
        log(format!("bridge {name}: starting"));
        let (end, ran) = start();
        let wait = next_pause(last, ran);
        match end {
            Ok(code) => log(format!(
                "bridge {name}: exited with status {code}; again in {} s",
                wait.as_secs()
            )),
            Err(why) => log(format!(
                "bridge {name}: {why}; again in {} s",
                wait.as_secs()
            )),
        }
        last = Some(wait);
        pause(wait);
    }
}

/// Runs `mw words...` to its end with the daemon's own stdio (the
/// journal).
pub fn run_child(mw: &str, words: &[String]) -> (Result<i32, String>, Duration) {
    use std::os::unix::process::ExitStatusExt as _;
    let began = std::time::Instant::now();
    let end = std::process::Command::new(mw)
        .args(words)
        .stdin(std::process::Stdio::null())
        .status()
        .map(|s| s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)))
        .map_err(|e| format!("could not start {mw}: {e}"));
    (end, began.elapsed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn a_bridge_is_one_of_our_long_running_applets() {
        assert_eq!(
            parse("gateway --port /dev/ttyACM0").unwrap(),
            ["gateway", "--port", "/dev/ttyACM0"]
        );
        assert_eq!(parse("  zenohd  ").unwrap(), ["zenohd"]);
        assert!(
            parse("")
                .unwrap_err()
                .starts_with("--bridge needs an applet")
        );
        assert_eq!(
            parse("sh -c reboot").unwrap_err(),
            "--bridge sh: not a bridge (one of: gateway, wsgw, zenohd, node)"
        );
    }

    #[test]
    fn the_pause_grows_and_starts_over() {
        let s = Duration::from_secs;
        assert_eq!(next_pause(None, s(0)), s(1));
        assert_eq!(next_pause(Some(s(1)), s(0)), s(2));
        assert_eq!(next_pause(Some(s(16)), s(59)), s(30));
        assert_eq!(next_pause(Some(s(30)), s(1)), s(30));
        assert_eq!(next_pause(Some(s(30)), s(60)), s(1));
    }

    #[test]
    fn a_bridge_that_ends_is_started_again() {
        let s = Duration::from_secs;
        let mut ends = vec![
            (Ok(0), s(0)),
            (Err("could not start x: gone".to_string()), s(0)),
            (Ok(137), s(90)),
            (Ok(1), s(2)),
        ]
        .into_iter();
        let pauses = RefCell::new(Vec::new());
        let lines = RefCell::new(Vec::new());
        supervise(
            "gateway",
            &mut || ends.next().unwrap(),
            &mut |d| pauses.borrow_mut().push(d.as_secs()),
            &|l| lines.borrow_mut().push(l),
            Some(4),
        );
        assert_eq!(*pauses.borrow(), [1, 2, 1, 2]);
        let lines = lines.borrow();
        assert_eq!(lines.len(), 8);
        assert_eq!(lines[0], "bridge gateway: starting");
        assert_eq!(
            lines[1],
            "bridge gateway: exited with status 0; again in 1 s"
        );
        assert_eq!(
            lines[3],
            "bridge gateway: could not start x: gone; again in 2 s"
        );
        assert_eq!(
            lines[5],
            "bridge gateway: exited with status 137; again in 1 s"
        );
    }

    #[test]
    fn a_child_reports_its_status() {
        let (end, _) = run_child("/bin/sh", &["-c".to_string(), "exit 7".to_string()]);
        assert_eq!(end, Ok(7));
        let (end, _) = run_child("/bin/sh", &["-c".to_string(), "kill -9 $$".to_string()]);
        assert_eq!(end, Ok(137));
        let (end, _) = run_child("/surely/not/here", &[]);
        assert!(
            end.unwrap_err()
                .starts_with("could not start /surely/not/here: ")
        );
    }
}
