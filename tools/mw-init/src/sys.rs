//! The one unsafe module: thin safe wrappers over the libc calls PID 1
//! and the mount applets need. Every `unsafe` block in the crate is here,
//! each with its contract stated; the callers (and the rest of the
//! workspace) stay free of `unsafe`.
//!
//! Covered: getpid(2)/geteuid(2), mount(2), umount2(2),
//! pthread_sigmask(3)/sigtimedwait(2), waitpid(2), kill(2), sync(2) and
//! reboot(2). std offers no stable interface to any of them —
//! `std::process` spawns and waits on *its own* children, but PID 1 must
//! also reap inherited orphans, which takes `waitpid(-1, .., WNOHANG)`.

use std::ffi::CString;
use std::io;

/// A NUL-terminated copy of `s` for a C call; an embedded NUL byte is an
/// invalid-input error rather than a panic.
fn cstr(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "embedded NUL byte"))
}

/// The calling process id. PID 1 detection is `getpid() == 1`.
pub fn getpid() -> i32 {
    // SAFETY: getpid takes nothing, only returns the pid, and cannot fail.
    unsafe { libc::getpid() }
}

/// The effective uid. The tests use it to skip what only root could do
/// for real (mount, reboot), so an unprivileged `cargo test` is safe and
/// a root one cannot reboot the host.
pub fn geteuid() -> u32 {
    // SAFETY: geteuid takes nothing, only returns the euid, cannot fail.
    unsafe { libc::geteuid() }
}

/// mount(2). A `None` `fstype` passes NULL (bind mounts and remounts
/// ignore the type); an empty `data` passes NULL.
pub fn mount(
    source: &str,
    target: &str,
    fstype: Option<&str>,
    flags: libc::c_ulong,
    data: &str,
) -> io::Result<()> {
    let source = cstr(source)?;
    let target = cstr(target)?;
    let fstype = fstype.map(cstr).transpose()?;
    let data = if data.is_empty() {
        None
    } else {
        Some(cstr(data)?)
    };
    // SAFETY: every pointer is either NULL or a NUL-terminated buffer
    // owned by a CString that outlives the call; the kernel only reads
    // them.
    let rc = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            fstype.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            flags,
            data.as_ref()
                .map_or(std::ptr::null(), |c| c.as_ptr().cast()),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// umount2(2); `flags` is 0 or e.g. [`libc::MNT_DETACH`].
pub fn umount2(target: &str, flags: libc::c_int) -> io::Result<()> {
    let target = cstr(target)?;
    // SAFETY: target is a NUL-terminated buffer alive across the call.
    let rc = unsafe { libc::umount2(target.as_ptr(), flags) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A signal set built by [`block_signals`], for [`wait_signal`].
pub struct SigSet(libc::sigset_t);

/// Blocks `signals` in the calling thread (pthread_sigmask) and returns
/// the set for [`wait_signal`]. Children do not inherit the block:
/// `std::process::Command` resets the signal mask in the child before
/// exec, so supervised services start with the default mask.
pub fn block_signals(signals: &[libc::c_int]) -> io::Result<SigSet> {
    // SAFETY: `set` is local and sigemptyset initialises it; sigaddset
    // writes only within it and fails only for an invalid signal number
    // (callers pass libc constants); pthread_sigmask reads the set and
    // writes no old mask (NULL is allowed).
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        if libc::sigemptyset(&mut set) != 0 {
            return Err(io::Error::last_os_error());
        }
        for &sig in signals {
            if libc::sigaddset(&mut set, sig) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let rc = libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc));
        }
        Ok(SigSet(set))
    }
}

/// Waits up to `timeout_ms` for one of the set's blocked signals
/// (sigtimedwait). `Ok(Some(sig))` is a signal, `Ok(None)` a timeout or
/// EINTR — the caller treats both as "wake up and sweep for children".
pub fn wait_signal(set: &SigSet, timeout_ms: u64) -> io::Result<Option<libc::c_int>> {
    let ts = libc::timespec {
        tv_sec: libc::time_t::try_from(timeout_ms / 1000).unwrap_or(libc::time_t::MAX),
        // < 1_000_000_000, so it fits every c_long.
        tv_nsec: ((timeout_ms % 1000) * 1_000_000) as libc::c_long,
    };
    // SAFETY: `set.0` and `ts` live across the call; the siginfo out
    // pointer is NULL, which POSIX allows (we only need the number).
    let rc = unsafe { libc::sigtimedwait(&set.0, std::ptr::null_mut(), &ts) };
    if rc >= 0 {
        return Ok(Some(rc));
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EAGAIN | libc::EINTR) => Ok(None),
        _ => Err(err),
    }
}

/// One `waitpid(-1, .., WNOHANG)` step: `Some((pid, raw_status))` for a
/// reaped child (supervised or inherited orphan), `None` when there is
/// nothing to reap right now (no children at all, or none exited yet).
pub fn reap_one() -> Option<(i32, i32)> {
    let mut status: libc::c_int = 0;
    // SAFETY: `status` is a valid out-pointer; WNOHANG never blocks; a
    // return of 0 or -1 (ECHILD) means nothing was reaped.
    let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
    if pid > 0 { Some((pid, status)) } else { None }
}

/// The conventional exit code of a raw wait status: the exit status for a
/// normal exit, 128+signal for a killed child, 1 for anything else
/// (stopped/continued never reach us — waitpid is called without
/// WUNTRACED).
pub fn exit_code(status: i32) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else if libc::WIFSIGNALED(status) {
        128 + libc::WTERMSIG(status)
    } else {
        1
    }
}

/// kill(2): deliver `sig` to `pid` (the shutdown TERM sweep).
pub fn kill(pid: i32, sig: libc::c_int) -> io::Result<()> {
    // SAFETY: kill takes two integers; a bad pid returns -1/ESRCH.
    let rc = unsafe { libc::kill(pid, sig) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Opens /dev/console and installs it as stdin, stdout and stderr.
///
/// PID 1 in an initramfs that carries no device nodes starts with *no*
/// open descriptors (the kernel logs "unable to open an initial console"),
/// so the first write to stderr would fail — and `eprintln!` turns a write
/// failure into a panic, which in PID 1 is a kernel panic. Called right
/// after devtmpfs is mounted on /dev; a failure is ignored, because with
/// no console there is nowhere to report one.
pub fn adopt_console() {
    let Ok(path) = cstr("/dev/console") else {
        return;
    };
    // SAFETY: open takes the NUL-terminated path and only reads it; dup2
    // and close touch only the descriptors named. Duplicating onto 0..=2
    // is exactly what a shell's redirect does; the source fd is closed
    // when it is not itself one of the three, so nothing leaks to children.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NOCTTY);
        if fd < 0 {
            return;
        }
        libc::dup2(fd, 0);
        libc::dup2(fd, 1);
        libc::dup2(fd, 2);
        if fd > 2 {
            libc::close(fd);
        }
    }
}

/// sync(2): flush filesystem buffers; called once before reboot(2).
pub fn sync() {
    // SAFETY: sync takes nothing and returns nothing.
    unsafe { libc::sync() }
}

/// reboot(2) with [`libc::RB_AUTOBOOT`], [`libc::RB_HALT_SYSTEM`] or
/// [`libc::RB_POWER_OFF`]. On success as PID 1 it does not return; without
/// CAP_SYS_BOOT it fails with EPERM, which is the unprivileged test path.
pub fn reboot(cmd: libc::c_int) -> io::Result<()> {
    // SAFETY: reboot takes an integer command; an unprivileged or invalid
    // call returns -1 and sets errno.
    let rc = unsafe { libc::reboot(cmd) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_code_decodes_wait_statuses() {
        // A normal exit: status in bits 8..16.
        assert_eq!(exit_code(0), 0);
        assert_eq!(exit_code(7 << 8), 7);
        assert_eq!(exit_code(255 << 8), 255);
        // Killed by a signal: signal number in the low 7 bits.
        assert_eq!(exit_code(libc::SIGKILL), 128 + libc::SIGKILL);
        assert_eq!(exit_code(libc::SIGTERM), 128 + libc::SIGTERM);
        // Anything else (0x7f would be "stopped"): the catch-all.
        assert_eq!(exit_code(0x7f), 1);
    }

    #[test]
    fn cstr_rejects_embedded_nul() {
        assert!(cstr("a\0b").is_err());
        assert!(mount("a\0b", "/x", None, 0, "").is_err());
        assert!(umount2("a\0b", 0).is_err());
    }

    #[test]
    fn getpid_is_not_1_in_tests_and_geteuid_answers() {
        assert!(getpid() > 1, "a cargo test is never PID 1");
        let _ = geteuid(); // just exercises the wrapper
    }

    #[test]
    fn kill_signal_zero_to_self_succeeds_and_to_nobody_fails() {
        // Signal 0 only checks deliverability — nothing is delivered.
        assert!(kill(getpid(), 0).is_ok());
        // Pid -1 with a real signal would TERM everything we may signal;
        // an impossible positive pid (> pid_max) fails with ESRCH.
        assert!(kill(i32::MAX, 0).is_err());
    }

    #[test]
    fn wait_signal_times_out_on_an_empty_wait() {
        // SIGWINCH is harmless and nothing sends it here: blocking it in
        // this test thread and waiting 1 ms must time out (Ok(None)).
        let set = block_signals(&[libc::SIGWINCH]).expect("block SIGWINCH");
        let got = wait_signal(&set, 1).expect("sigtimedwait");
        assert_eq!(got, None);
    }

    #[test]
    fn reap_one_is_none_without_children() {
        // The lib test binary spawns no children in this process, so the
        // sweep finds nothing (waitpid returns -1 ECHILD).
        assert!(reap_one().is_none());
    }

    #[test]
    fn mount_fails_cleanly_without_privilege() {
        if geteuid() == 0 {
            return; // as root this would really mount; the point is the error path
        }
        let err = mount("tmpfs", "/", Some("tmpfs"), 0, "").unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EPERM));
        // With a data string (the non-NULL data pointer path).
        let err = mount("tmpfs", "/", Some("tmpfs"), 0, "size=1m").unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EPERM));
        let err = umount2("/", 0).unwrap_err();
        assert!(err.raw_os_error().is_some());
    }
}
