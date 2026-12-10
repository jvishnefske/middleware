//! The five libc symbols the libc-free target does not have.
//!
//! `*-unknown-linux-none` links no libc at all: std (jvishnefske/rust-std)
//! makes its own raw syscalls, and the `libc` crate is compiled with musl's
//! types and constants for an empty `target_env` but nothing to link
//! against. Whatever std itself uses resolves (open, dup2, waitpid, kill,
//! sigprocmask, `__errno_location`, …); the five calls only PID 1 needs do
//! not — so this module *is* their definition: each is exported under the
//! C name with musl's signature and makes the syscall itself, inline
//! assembly per architecture, negative return turned into errno/-1 exactly
//! as a libc wrapper would.
//!
//! Compiled only for that target (`target_env = ""`): the glibc and musl
//! builds get the real wrappers from their libc.

#![cfg(all(
    target_os = "linux",
    target_env = "",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use std::ffi::{c_char, c_int, c_ulong, c_void};

unsafe extern "C" {
    /// musl's errno location; provided by the target's std runtime.
    fn __errno_location() -> *mut c_int;
}

/// Syscall numbers for the two release architectures.
#[cfg(target_arch = "x86_64")]
mod nr {
    pub const MOUNT: usize = 165;
    pub const UMOUNT2: usize = 166;
    pub const REBOOT: usize = 169;
    pub const SYNC: usize = 162;
    pub const RT_SIGTIMEDWAIT: usize = 128;
}
#[cfg(target_arch = "aarch64")]
mod nr {
    pub const MOUNT: usize = 40;
    pub const UMOUNT2: usize = 39;
    pub const REBOOT: usize = 142;
    pub const SYNC: usize = 81;
    pub const RT_SIGTIMEDWAIT: usize = 137;
}

/// One five-argument syscall; fewer arguments pass zeros, which Linux
/// ignores for the calls here.
///
/// # Safety
/// The caller passes pointers the kernel may read or write for the whole
/// call, exactly as for the C function being replaced.
#[cfg(target_arch = "x86_64")]
unsafe fn syscall5(n: usize, a: usize, b: usize, c: usize, d: usize, e: usize) -> isize {
    let ret: isize;
    // SAFETY: the syscall instruction with the Linux x86_64 ABI: number in
    // rax, arguments in rdi/rsi/rdx/r10/r8; rcx and r11 are clobbered.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") n as isize => ret,
            in("rdi") a,
            in("rsi") b,
            in("rdx") c,
            in("r10") d,
            in("r8") e,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        );
    }
    ret
}
#[cfg(target_arch = "aarch64")]
unsafe fn syscall5(n: usize, a: usize, b: usize, c: usize, d: usize, e: usize) -> isize {
    let ret: isize;
    // SAFETY: svc 0 with the Linux aarch64 ABI: number in x8, arguments in
    // x0..x4, result in x0.
    unsafe {
        core::arch::asm!(
            "svc 0",
            in("x8") n,
            inlateout("x0") a as isize => ret,
            in("x1") b,
            in("x2") c,
            in("x3") d,
            in("x4") e,
            options(nostack),
        );
    }
    ret
}

/// A kernel return value as a libc wrapper's: negative means an errno,
/// stored where `io::Error::last_os_error` reads it, and -1 returned.
fn wrap(ret: isize) -> c_int {
    if ret < 0 {
        // SAFETY: __errno_location returns this thread's errno slot.
        unsafe { *__errno_location() = -(ret as c_int) };
        -1
    } else {
        ret as c_int
    }
}

/// mount(2). The signature is musl's, which is what the libc crate
/// declares on this target.
#[unsafe(export_name = "mount")]
pub unsafe extern "C" fn c_mount(
    source: *const c_char,
    target: *const c_char,
    fstype: *const c_char,
    flags: c_ulong,
    data: *const c_void,
) -> c_int {
    // SAFETY: the caller's pointers go straight to the kernel, as in libc.
    wrap(unsafe {
        syscall5(
            nr::MOUNT,
            source as usize,
            target as usize,
            fstype as usize,
            flags as usize,
            data as usize,
        )
    })
}

/// umount2(2).
#[unsafe(export_name = "umount2")]
pub unsafe extern "C" fn c_umount2(target: *const c_char, flags: c_int) -> c_int {
    // SAFETY: as above.
    wrap(unsafe { syscall5(nr::UMOUNT2, target as usize, flags as usize, 0, 0, 0) })
}

/// sync(2): no result, no errno.
#[unsafe(export_name = "sync")]
pub unsafe extern "C" fn c_sync() {
    // SAFETY: sync takes nothing.
    let _ = unsafe { syscall5(nr::SYNC, 0, 0, 0, 0, 0) };
}

/// reboot(2), the libc shape: one command; the magics and a NULL arg are
/// the wrapper's job.
#[unsafe(export_name = "reboot")]
pub unsafe extern "C" fn c_reboot(cmd: c_int) -> c_int {
    const MAGIC1: usize = 0xfee1dead;
    const MAGIC2: usize = 672274793; // LINUX_REBOOT_MAGIC2
    // SAFETY: three integers and a NULL argument pointer.
    wrap(unsafe { syscall5(nr::REBOOT, MAGIC1, MAGIC2, cmd as usize, 0, 0) })
}

/// sigtimedwait(2) over rt_sigtimedwait: the kernel wants the set's size,
/// which is 8 (64 signals) on both architectures; the pointers pass
/// through untouched, so libc's 128-byte sigset_t works (the kernel reads
/// the first 8 bytes).
#[unsafe(export_name = "sigtimedwait")]
pub unsafe extern "C" fn c_sigtimedwait(
    set: *const c_void,
    info: *mut c_void,
    timeout: *const c_void,
) -> c_int {
    // SAFETY: as in libc; the sigsetsize constant is the kernel's _NSIG/8.
    wrap(unsafe {
        syscall5(
            nr::RT_SIGTIMEDWAIT,
            set as usize,
            info as usize,
            timeout as usize,
            8,
            0,
        )
    })
}
