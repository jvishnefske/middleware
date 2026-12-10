//! Embedded coreutils: the uutils (`uu_*`) implementations as applets.
//!
//! An appliance whose whole userland is the one `mw` executable still
//! needs `ls`, `cat`, `mount` and friends on its console. Each applet is
//! the published `uu_<name>` crate's `uumain`, reached as `mw <name>` or
//! through an argv[0] symlink (`ln -s mw ls`), exactly like the service
//! applets. `mount`, `umount` and `init` are not coreutils and live in
//! the `mw-init` crate (they need raw syscalls).
//!
//! uutils' `uumain` takes the full argv — the utility name first — and
//! returns the exit status; `--help`/`--version` are each utility's own.

use std::ffi::OsString;
use std::process::ExitCode;

/// One applet: name, entry. The entries are non-capturing closures so the
/// generic `uumain(impl uucore::Args)` fits one function-pointer type.
type UuMain = fn(Vec<OsString>) -> i32;

macro_rules! applets {
    ($(($name:literal, $krate:ident)),* $(,)?) => {
        /// Every embedded coreutils applet, alphabetically.
        pub const CORE_APPLETS: &[(&str, UuMain)] = &[
            $(($name, |argv: Vec<OsString>| $krate::uumain(argv.into_iter())),)*
        ];
    };
}

applets![
    ("basename", uu_basename),
    ("cat", uu_cat),
    ("chmod", uu_chmod),
    ("chown", uu_chown),
    ("cp", uu_cp),
    ("cut", uu_cut),
    ("date", uu_date),
    ("df", uu_df),
    ("dirname", uu_dirname),
    ("du", uu_du),
    ("echo", uu_echo),
    ("env", uu_env),
    ("false", uu_false),
    ("head", uu_head),
    ("hostname", uu_hostname),
    ("id", uu_id),
    ("kill", uu_kill),
    ("ln", uu_ln),
    ("ls", uu_ls),
    ("mkdir", uu_mkdir),
    ("mktemp", uu_mktemp),
    ("mv", uu_mv),
    ("nproc", uu_nproc),
    ("printf", uu_printf),
    ("pwd", uu_pwd),
    ("readlink", uu_readlink),
    ("realpath", uu_realpath),
    ("rm", uu_rm),
    ("rmdir", uu_rmdir),
    ("seq", uu_seq),
    ("sleep", uu_sleep),
    ("sort", uu_sort),
    ("stat", uu_stat),
    ("sync", uu_sync),
    ("tail", uu_tail),
    ("tee", uu_tee),
    ("touch", uu_touch),
    ("tr", uu_tr),
    ("true", uu_true),
    ("uname", uu_uname),
    ("uniq", uu_uniq),
    ("wc", uu_wc),
    ("whoami", uu_whoami),
    ("yes", uu_yes),
];

/// Runs the named applet, or `None` when the name is not one. `args` are
/// the arguments after the name; `uumain` gets the name prepended, so the
/// utility's own help and errors print the right program name.
pub fn run(name: &str, args: Vec<String>) -> Option<ExitCode> {
    let entry = CORE_APPLETS.iter().find(|(n, _)| *n == name)?;
    let mut argv: Vec<OsString> = Vec::with_capacity(args.len() + 1);
    argv.push(OsString::from(name));
    argv.extend(args.into_iter().map(OsString::from));
    let code = entry.1(argv);
    Some(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_and_unique() {
        let names: Vec<&str> = CORE_APPLETS.iter().map(|(n, _)| *n).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, names, "CORE_APPLETS must be sorted and unique");
    }

    #[test]
    fn unknown_names_are_not_applets() {
        assert!(run("frobnicate", vec![]).is_none());
        assert!(run("mw", vec![]).is_none());
    }

    #[test]
    fn true_and_false_run_in_process() {
        // The two applets with no side effects at all prove the uumain
        // bridge (argv shape, status mapping) without touching the fs.
        // ExitCode has no PartialEq; its Debug form carries the status.
        let dbg = |c: Option<ExitCode>| format!("{c:?}");
        assert_eq!(dbg(run("true", vec![])), dbg(Some(ExitCode::from(0))));
        assert_eq!(dbg(run("false", vec![])), dbg(Some(ExitCode::from(1))));
    }
}
