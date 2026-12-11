//! `mw` binary: the multicall dispatcher ([`mw::multicall`]).
//!
//! argv[0] picks the applet when it names an old binary (symlink
//! dispatch); otherwise the first argument is the command. Everything
//! else — flags, behaviour, exit codes — belongs to the applet.

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args();
    let argv0 = args.next();
    mw::multicall::run(argv0.as_deref(), args.collect())
}
