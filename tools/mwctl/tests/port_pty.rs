//! `mwctl --port` on a PTY slave (H7). An integration test because opening
//! a PTY pair needs `libc::openpty`, and the mwctl library forbids unsafe
//! code.
#![cfg(target_os = "linux")]

use mwctl::link::Transport;
use mwctl::port::SerialTransport;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

/// A PTY pair: the master as a file, the slave's path, and the slave's
/// fd, kept open so the master never sees a hangup.
fn openpty() -> (std::fs::File, String, OwnedFd) {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: openpty writes two fds into the given ints; the name,
    // termios and winsize arguments may be null.
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
    // SAFETY: both fds were just opened by openpty and nothing else owns them.
    let (master, slave) = unsafe {
        (
            std::fs::File::from_raw_fd(master),
            OwnedFd::from_raw_fd(slave),
        )
    };
    let path = std::fs::read_link(format!("/proc/self/fd/{}", slave.as_raw_fd())).unwrap();
    (master, path.to_str().unwrap().to_owned(), slave)
}

#[test]
fn h7_opens_a_pty_slave_and_carries_bytes_both_ways() {
    let (mut master, path, _slave) = openpty();
    let mut port = SerialTransport::open(&path, 115_200).expect("a PTY slave opens");
    port.reset().expect("reset is a no-op without modem lines");

    port.write_all(b"to the master").unwrap();
    let mut got = [0u8; 13];
    master.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"to the master");

    master.write_all(b"to mwctl").unwrap();
    let mut back = Vec::new();
    let mut buf = [0u8; 16];
    for _ in 0..50 {
        let n = port.read(&mut buf, Duration::from_millis(100)).unwrap();
        back.extend_from_slice(&buf[..n]);
        if back.len() >= 8 {
            break;
        }
    }
    assert_eq!(back, b"to mwctl");
}
