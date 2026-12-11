//! `mw sh` end to end: the real binary, real programs from PATH.
//!
//! Each test runs `mw sh` (via `CARGO_BIN_EXE_mw`) with `-c`, a script
//! file or piped standard input, against coreutils that exist on NixOS
//! and the ubuntu CI image (`printf`, `cat`, `tr`, `wc`, `env`, `pwd`).
//! Scratch files live under `CARGO_TARGET_TMPDIR`. Assertions are pure
//! Rust over captured output — no grep, no host shell.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const MW: &str = env!("CARGO_BIN_EXE_mw");

/// A scratch path unique to the test.
fn tmp(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mw-sh-{name}"))
}

/// Runs `mw sh <args>` and returns the output.
fn sh(args: &[&str]) -> Output {
    Command::new(MW)
        .arg("sh")
        .args(args)
        .output()
        .expect("mw runs")
}

/// Runs `mw sh -c <src>`.
fn sh_c(src: &str) -> Output {
    sh(&["-c", src])
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn echoes_through_printf() {
    let o = sh_c("printf '%s %s' hello world");
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o), "hello world");
}

#[test]
fn pipes_through_real_tools() {
    let o = sh_c("printf hello | tr a-z A-Z");
    assert_eq!(stdout(&o), "HELLO");
    assert!(o.status.success());
    // Three stages; whitespace squeezed in Rust, not by the shell.
    let o = sh_c("printf 'a b c d' | wc -w | tr -d ' \\n'");
    assert_eq!(stdout(&o), "4");
}

#[test]
fn quoting_and_expansion() {
    let o = sh_c("X=5; printf '%s' \"v=${X}\"");
    assert_eq!(stdout(&o), "v=5");
    // Single quotes are literal; a backslash escapes outside quotes.
    let o = sh_c(r"printf '%s' '$X'");
    assert_eq!(stdout(&o), "$X");
    let o = sh_c(r"printf '%s' \$X");
    assert_eq!(stdout(&o), "$X");
    // $$ is a pid, $? starts at 0.
    let o = sh_c("printf '%s:%s' $? $$");
    let out = stdout(&o);
    let (q, pid) = out.split_once(':').expect("two fields");
    assert_eq!(q, "0");
    assert!(pid.parse::<u32>().is_ok(), "{pid}");
}

#[test]
fn comments_end_the_line() {
    let o = sh_c("printf a # printf b");
    assert_eq!(stdout(&o), "a");
}

#[test]
fn redirects_into_a_scratch_file_and_back() {
    let f = tmp("redir");
    let fd = f.display();
    let o = sh_c(&format!(
        "printf abc > {fd}; printf def >> {fd}; cat < {fd}"
    ));
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o), "abcdef");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "abcdef");
    // > truncates.
    let o = sh_c(&format!("printf x > {fd}; cat {fd}"));
    assert_eq!(stdout(&o), "x");
}

#[test]
fn stderr_redirects() {
    let f = tmp("stderr");
    let fd = f.display();
    let o = sh_c(&format!("cat /surely/not/here 2> {fd}"));
    assert!(!o.status.success());
    assert_eq!(stderr(&o), "", "stderr went to the file");
    assert!(!std::fs::read_to_string(&f).unwrap().is_empty());
    // 2>> appends a second line.
    let o = sh_c(&format!("cat /surely/not/again 2>> {fd}"));
    assert!(!o.status.success());
    assert_eq!(std::fs::read_to_string(&f).unwrap().lines().count(), 2);
}

#[test]
fn two_to_one_joins_streams() {
    // The child's error lands on our captured stdout, not stderr.
    let o = sh_c("cat /surely/not/here 2>&1");
    assert!(!o.status.success());
    assert!(!stdout(&o).is_empty(), "error text on stdout");
    assert_eq!(stderr(&o), "");
    // And into a pipe: the next stage counts the error line.
    let o = sh_c("cat /surely/not/here 2>&1 | wc -l | tr -d ' \\n'");
    assert_eq!(stdout(&o), "1");
}

#[test]
fn and_or_short_circuit() {
    let o = sh_c(": && printf a || printf b");
    assert_eq!(stdout(&o), "a");
    let o = sh_c("cat /surely/not/here 2> /dev/null && printf a || printf b");
    assert_eq!(stdout(&o), "b");
    // || keeps the shell's final status at the success.
    assert!(o.status.success());
}

#[test]
fn exit_codes_propagate() {
    assert_eq!(sh_c("exit 3").status.code(), Some(3));
    assert_eq!(sh_c("exit 0").status.code(), Some(0));
    // The shell's status is the last command's.
    assert_eq!(sh_c("cat /surely/not 2> /dev/null").status.code(), Some(1));
}

#[test]
fn missing_command_is_127_and_does_not_stop_the_script() {
    let o = sh_c("surely-not-a-command-mw; printf after");
    assert_eq!(stdout(&o), "after");
    assert!(stderr(&o).contains("command not found"), "{}", stderr(&o));
    let o = sh_c("surely-not-a-command-mw");
    assert_eq!(o.status.code(), Some(127));
}

#[test]
fn failed_redirect_is_status_one() {
    let o = sh_c("printf x > /surely/not/a/dir/file");
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(stdout(&o), "", "the command must not have run");
}

#[test]
fn parse_error_is_status_two_and_runs_nothing() {
    for src in ["printf ran | ", "printf ran & x", "printf 'unterminated"] {
        let o = sh_c(src);
        assert_eq!(o.status.code(), Some(2), "{src}");
        assert_eq!(stdout(&o), "", "{src}: nothing may run");
        assert!(!stderr(&o).is_empty(), "{src}: says what failed");
    }
}

#[test]
fn assignment_prefix_reaches_the_child_not_the_shell() {
    // env prints the child environment; the assertion is pure Rust.
    let o = sh_c("MW_SH_IT=val env");
    assert!(stdout(&o).lines().any(|l| l == "MW_SH_IT=val"));
    // The prefix did not become a shell variable.
    let o = sh_c("MW_SH_IT=val env > /dev/null; printf '%s' \"$MW_SH_IT\"");
    assert_eq!(stdout(&o), "");
    // A bare assignment is shell-local until exported.
    let o = sh_c("MW_SH_IT=x; env");
    assert!(!stdout(&o).lines().any(|l| l.starts_with("MW_SH_IT=")));
    let o = sh_c("MW_SH_IT=x; export MW_SH_IT; env");
    assert!(stdout(&o).lines().any(|l| l == "MW_SH_IT=x"));
    // unset hides even an inherited variable from children.
    let o = Command::new(MW)
        .args(["sh", "-c", "unset MW_SH_INH; env"])
        .env("MW_SH_INH", "inherited")
        .output()
        .expect("mw runs");
    assert!(!stdout(&o).lines().any(|l| l.starts_with("MW_SH_INH=")));
}

#[test]
fn cd_moves_later_commands() {
    let o = sh_c("cd /; pwd");
    assert_eq!(stdout(&o), "/\n");
    assert!(o.status.success());
    // ... and PWD follows for children.
    let o = sh_c("cd /; env");
    assert!(stdout(&o).lines().any(|l| l == "PWD=/"));
    // cd errors keep the script going with status 1.
    let o = sh_c("cd /surely/not/here 2> /dev/null; printf '%s' $?");
    assert_eq!(stdout(&o), "1");
}

#[test]
fn exec_replaces_the_shell() {
    let o = sh_c("exec printf replaced; printf never");
    assert_eq!(stdout(&o), "replaced");
    assert!(o.status.success());
}

#[test]
fn script_file_mode_with_parameters() {
    let s = tmp("script.sh");
    std::fs::write(
        &s,
        "# sample script\nprintf '%s|%s|%s|%s' \"$0\" \"$1\" \"$2\" $#\n",
    )
    .unwrap();
    let o = sh(&[s.to_str().unwrap(), "one", "two"]);
    assert!(o.status.success(), "{}", stderr(&o));
    assert_eq!(stdout(&o), format!("{}|one|two|2", s.display()));
}

#[test]
fn dash_c_operands_become_params() {
    let o = sh(&["-c", "printf '%s|%s|%s' $0 $1 $#", "name", "arg"]);
    assert_eq!(stdout(&o), "name|arg|1");
}

#[test]
fn missing_script_is_127() {
    let o = sh(&["/surely/not/a/script"]);
    assert_eq!(o.status.code(), Some(127));
    assert!(!stderr(&o).is_empty());
}

#[test]
fn help_exits_zero_on_stdout() {
    for flag in ["--help", "-h"] {
        let o = sh(&[flag]);
        assert_eq!(o.status.code(), Some(0), "{flag}");
        assert!(stdout(&o).contains("mw sh"), "{flag}");
        assert!(stdout(&o).contains("USAGE"), "{flag}");
        assert_eq!(stderr(&o), "", "{flag}");
    }
}

#[test]
fn unknown_option_is_two() {
    let o = sh(&["--frobnicate"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(stderr(&o).contains("unknown option"));
}

#[test]
fn stdin_mode_reads_lines_without_a_prompt() {
    use std::io::Write as _;
    let mut child = Command::new(MW)
        .arg("sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("mw runs");
    child
        .stdin
        .take()
        .expect("piped")
        .write_all(b"printf hi\nbad | | pipe\nprintf '%s' $?\nexit 5\nprintf never\n")
        .expect("write stdin");
    let o = child.wait_with_output().expect("wait");
    // No prompt on a pipe; the parse error keeps the loop going with
    // $? = 2; exit ends it before the last line.
    assert_eq!(stdout(&o), "hi2");
    assert!(!stderr(&o).is_empty(), "the bad line is reported");
    assert_eq!(o.status.code(), Some(5));
}

/// Runs `mw sh -c <src>` with a PATH that holds nothing.
fn sh_c_no_path(src: &str) -> Output {
    Command::new(MW)
        .args(["sh", "-c", src])
        .env("PATH", "/surely/not/a/dir")
        .output()
        .expect("mw runs")
}

#[test]
fn applets_run_without_path_or_symlinks() {
    // The appliance case: nothing on PATH, the executable serves its own.
    let o = sh_c_no_path("seq 1 3 | wc -l");
    assert_eq!(stdout(&o).trim(), "3", "{}", stderr(&o));
    let o = sh_c_no_path("echo one two > /dev/null && basename /a/b/c");
    assert_eq!(stdout(&o), "c\n", "{}", stderr(&o));
    assert_eq!(sh_c_no_path("false").status.code(), Some(1));
}

#[test]
fn mw_itself_and_its_commands_run_without_path() {
    let o = sh_c_no_path("mw --version");
    assert!(stdout(&o).starts_with("mw "), "{}", stderr(&o));
    let o = sh_c_no_path("mount --help");
    assert!(stdout(&o).contains("mw mount"), "{}", stderr(&o));
    let o = sh_c_no_path("exec true");
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
}

#[test]
fn unknown_names_are_still_127_without_path() {
    let o = sh_c_no_path("surely-not-a-command-mw");
    assert_eq!(o.status.code(), Some(127));
    assert!(stderr(&o).contains("command not found"), "{}", stderr(&o));
}
