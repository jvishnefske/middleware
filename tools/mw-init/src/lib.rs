//! `mw-init`: PID 1 and the mount applets for the appliance — the one
//! crate in the workspace that is allowed `unsafe`.
//!
//! The `mw` multicall binary boots a minimal Linux appliance with
//! `init=/sbin/init`, where `/sbin/init` is a symlink to `mw`. PID 1 has
//! duties std does not cover: mount(2) for the base filesystems,
//! sigprocmask(2)/sigtimedwait(2) to own its signals, waitpid(2) on *any*
//! child (PID 1 inherits every orphan on the system), kill(2) for the
//! shutdown TERM sweep, sync(2) and reboot(2). Those are libc calls, so
//! they live here — in [`sys`], one small module of safe wrappers over
//! commented `unsafe` blocks — and the rest of the workspace keeps
//! `#![forbid(unsafe_code)]`.
//!
//! Three applets, each the repo's `<name>_cli_main(args) -> ExitCode`
//! shape (args = argv after the program name; `-h`/`--help` prints the
//! usage on stdout and exits 0; a usage error prints it on stderr and
//! exits 2):
//!
//! * [`init_cli_main`] — `mw init [--config <FILE>]`: mount the base
//!   filesystems (as PID 1), start the services of `/etc/mw-init.conf`,
//!   respawn them per policy, reap orphans, shut down on a signal
//!   (SIGTERM/SIGINT reboot, SIGUSR1 halt, SIGUSR2 power off).
//! * [`mount_cli_main`] — `mw mount [-t <type>] [-o <opts>]
//!   [<source> <target>]`: the mount table with no arguments, mount(2)
//!   with two.
//! * [`umount_cli_main`] — `mw umount [-l] <target>`: umount2(2), `-l`
//!   is `MNT_DETACH`.
//!
//! Functional core / imperative shell: the config parser ([`config`]),
//! the option mapping and command-line parsers ([`mount`], [`init`]) and
//! the respawn decisions ([`supervise`]) are pure and unit-tested; the
//! thin shells in [`init`] and [`mount`] do the syscalls through [`sys`].
//! The real signal loop as PID 1 is exercised by the integrator's QEMU
//! boot test, not here.

#![warn(missing_docs)]

pub mod config;
pub mod init;
pub mod mount;
// The libc symbols the libc-free release target lacks (mount, umount2,
// reboot, sync, sigtimedwait), defined as raw syscalls there; the module
// is empty on every other target (see raw.rs's cfg).
mod raw;
pub mod supervise;
pub mod sys;

pub use init::{INIT_USAGE, init_cli_main};
pub use mount::{MOUNT_USAGE, UMOUNT_USAGE, mount_cli_main, umount_cli_main};
