//! `mw sh`: a minimal POSIX-flavoured shell.
//!
//! The appliance image's whole userland is the `mw` multicall binary, so
//! this is its `/bin/sh`: enough shell to write boot and maintenance
//! scripts that run `mw` applets and the odd pipeline, and nothing more.
//! The language, exactly:
//!
//! * `#` comments (outside quotes, at the start of a word); commands
//!   separated by `;` and newlines; `&&`/`||` short-circuit between
//!   pipelines; `cmd | cmd` pipelines (status of the last command).
//! * Words split on whitespace; `'...'` is literal; `"..."` groups with
//!   `$VAR` expansion and the escapes `\"` `\\` `\$`; outside quotes a
//!   backslash escapes the next character (backslash-newline continues
//!   the line).
//! * `$VAR`, `${VAR}`, `$?` (last status), `$#`, `$0`..`$9`, `$$` (pid);
//!   an unset variable expands to empty. Expansion never field-splits or
//!   globs: one word in, one word out.
//! * Redirects `< f`, `> f`, `>> f`, `2> f`, `2>> f`, `2>&1`, applied
//!   left to right. A failed redirect is status 1 for that command.
//! * `VAR=v cmd` sets the child's environment only; a bare `VAR=v` sets
//!   a shell variable; `export`/`unset` manage what children inherit.
//! * Builtins `cd`, `exit`, `exec`, `export`, `unset`, `:`; everything
//!   else is spawned from `PATH`. A name `PATH` does not have that this
//!   executable carries (a coreutils applet, an `mw` command, `mw`
//!   itself) runs from the executable, so an image holding only `mw`
//!   needs no symlink farm. Anything else: status 127.
//!
//! No job control, globs, subshells, `` ` ``/`$(...)`, control flow or
//! `&` — those are parse errors (status 2), not surprises. The small
//! print, documented because it differs from a full sh: builtins are
//! recognised only as the sole command of a pipeline (in `a | cd x` the
//! name goes to `PATH` and fails); assignment prefixes on a builtin other
//! than `exec` are dropped; redirects on a bare assignment are ignored;
//! interactively every line is a complete unit (no continuation), and in
//! `-c`/script mode the whole text is parsed first, so a parse error
//! anywhere runs nothing.
//!
//! Functional core, imperative shell: [`tokenize`] and [`parse`] are pure
//! text to [`Script`]; [`expand`] is pure over a [`Scope`] snapshot; only
//! [`Shell`] touches the world. The shell never calls
//! `std::env::set_var` (unsafe in edition 2024): shell variables live in
//! the [`Scope`] map (`None` is an `unset` tombstone that hides a process
//! environment variable), and a child's environment is the process
//! environment overlaid with the exported names, the tombstones removed,
//! and the command's own `VAR=v` prefixes last.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead as _, ErrorKind, IsTerminal as _, Write as _};
use std::iter::Peekable;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::str::Chars;

/// Usage text.
pub const HELP: &str = "\
mw sh - a minimal POSIX-flavoured shell for the mw appliance image

USAGE:
    mw sh                              read commands from standard input
                                       (prompt only when it is a terminal)
    mw sh -c <string> [name [arg...]]  run <string>; the operands become
                                       $0, $1, ...
    mw sh <script> [arg...]            run the file; its path is $0, the
                                       operands $1, ...

LANGUAGE:
    cmd arg... | cmd ...        pipelines (status of the last command)
    a && b || c ; d             short-circuit lists, ';' and newlines
    # comment                   to end of line, outside quotes
    'literal'  \"with $VAR\"      quoting; \\x escapes the next character
    $VAR ${VAR} $? $# $0..$9 $$ expansion (unset expands to empty)
    < f  > f  >> f  2> f  2>> f  2>&1    redirects, left to right
    VAR=v cmd                   child environment only
    VAR=v                       shell variable (children: see export)

BUILTINS:
    cd [dir]        change directory (default $HOME), update PWD
    exit [n]        leave the shell with status n (default: last status)
    exec cmd...     replace the shell with cmd
    export VAR[=v]  mark VAR for children's environments
    unset VAR...    remove VAR (also hides an environment variable)
    :               do nothing, successfully

Commands come from PATH; a name PATH lacks that mw itself carries (ls,
cat, mount, node, mw, ...) runs from this executable, no symlink needed.

No job control, globs, subshells, `...`/$(...), control flow or '&'.
Unknown command: status 127; failed redirect: 1; parse error: 2.
";

// ---------------------------------------------------------------------
// Tokenizer (pure): text to words and operators.
// ---------------------------------------------------------------------

/// A piece of a word: literal text (quoting already resolved) or a
/// variable to expand later ([`expand`]). Adjacent literals are merged,
/// so `a"b"c` is one `Lit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Literal text.
    Lit(String),
    /// A variable name, or one of the specials `?`, `#`, `$`, `0`..`9`.
    Var(String),
}

/// One word. `parts` is the full text (so the word can still be an
/// ordinary argument); `assign` is `Some(name)` when the word began with
/// an unquoted `name=` where `name` is a valid identifier — the parser
/// decides whether that position makes it an assignment.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Word {
    /// The pieces, in order.
    pub parts: Vec<Part>,
    /// The assignment candidate's name.
    pub assign: Option<String>,
}

/// A token: a word or an operator. Newlines tokenize as [`Tok::Semi`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    /// A word.
    Word(Word),
    /// `;` or a newline.
    Semi,
    /// `&&`.
    AndIf,
    /// `||`.
    OrIf,
    /// `|`.
    Pipe,
    /// `< f`.
    Lt,
    /// `> f`.
    Gt,
    /// `>> f`.
    GtGt,
    /// `2> f`.
    ErrGt,
    /// `2>> f`.
    ErrGtGt,
    /// `2>&1`.
    ErrToOut,
}

/// A valid variable/assignment name: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A name `$VAR`/`${VAR}` may hold: an identifier or a single special.
fn is_var_name(s: &str) -> bool {
    is_name(s) || matches!(s.as_bytes(), [b'?' | b'#' | b'$' | b'0'..=b'9'])
}

/// The word under construction. `clean` means the word so far is nothing
/// but plain unquoted characters in one literal — the state in which an
/// `=` can start an assignment and a lone `2` can prefix a redirect.
struct Build {
    parts: Vec<Part>,
    lit: String,
    started: bool,
    clean: bool,
    assign: Option<String>,
}

impl Build {
    fn new() -> Build {
        Build {
            parts: Vec::new(),
            lit: String::new(),
            started: true, // set false below; `new` is only used via Default-ish reset
            clean: true,
            assign: None,
        }
    }

    fn fresh() -> Build {
        Build {
            started: false,
            ..Build::new()
        }
    }

    /// Appends a literal character; `plain` keeps `clean` alive.
    fn push(&mut self, c: char, plain: bool) {
        self.started = true;
        if !plain {
            self.clean = false;
        }
        self.lit.push(c);
    }

    /// Marks the word as existing without text (quotes make empty words).
    fn mark(&mut self) {
        self.started = true;
        self.clean = false;
    }

    fn flush_lit(&mut self) {
        if !self.lit.is_empty() {
            self.parts.push(Part::Lit(std::mem::take(&mut self.lit)));
        }
    }

    fn var(&mut self, name: String) {
        self.flush_lit();
        self.parts.push(Part::Var(name));
        self.started = true;
        self.clean = false;
    }

    /// Ends the word, if one exists.
    fn take(&mut self) -> Option<Word> {
        if !self.started {
            return None;
        }
        self.flush_lit();
        let w = Word {
            parts: std::mem::take(&mut self.parts),
            assign: self.assign.take(),
        };
        *self = Build::fresh();
        Some(w)
    }

    /// Is the pending word exactly the plain text `s`? (The `2` of `2>`.)
    fn is_exactly(&self, s: &str) -> bool {
        self.started && self.clean && self.parts.is_empty() && self.lit == s
    }
}

/// `$`: a variable reference, or a literal dollar when nothing follows
/// that we expand. `$(` is rejected rather than silently literal.
fn dollar(it: &mut Peekable<Chars>, w: &mut Build) -> Result<(), String> {
    match it.peek().copied() {
        Some('{') => {
            it.next();
            let mut name = String::new();
            loop {
                match it.next() {
                    Some('}') => break,
                    Some(c) => name.push(c),
                    None => return Err("'${' without '}'".into()),
                }
            }
            if is_var_name(&name) {
                w.var(name);
                Ok(())
            } else {
                Err(format!("bad substitution: ${{{name}}}"))
            }
        }
        Some('(') => Err("command substitution ($(...)) is not supported".into()),
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {
            let mut name = String::new();
            while let Some(&c) = it.peek() {
                if c.is_ascii_alphanumeric() || c == '_' {
                    name.push(c);
                    it.next();
                } else {
                    break;
                }
            }
            w.var(name);
            Ok(())
        }
        Some(c @ ('?' | '#' | '$' | '0'..='9')) => {
            it.next();
            w.var(c.to_string());
            Ok(())
        }
        // `$` followed by anything else (or nothing) is a literal dollar,
        // as in sh.
        _ => {
            w.push('$', false);
            Ok(())
        }
    }
}

/// The inside of `"..."`: `\` escapes `"` `\` `$` (and removes a
/// newline); any other backslash stays; `$` expands; `` ` `` is refused.
fn dquote(it: &mut Peekable<Chars>, w: &mut Build) -> Result<(), String> {
    loop {
        match it.next() {
            None => return Err("unterminated \"".into()),
            Some('"') => return Ok(()),
            Some('\\') => match it.next() {
                None => return Err("unterminated \"".into()),
                Some(c @ ('"' | '\\' | '$')) => w.lit.push(c),
                Some('\n') => {}
                Some(c) => {
                    w.lit.push('\\');
                    w.lit.push(c);
                }
            },
            Some('$') => dollar(it, w)?,
            Some('`') => return Err("command substitution (`...`) is not supported".into()),
            Some(c) => w.lit.push(c),
        }
    }
}

/// Tokenizes shell source. Newlines become [`Tok::Semi`]; everything the
/// language excludes (`&`, `` ` ``, `$()`, subshells, other fd games) is
/// an error here, so it can never half-work.
pub fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let mut toks = Vec::new();
    let mut w = Build::fresh();
    let mut it = src.chars().peekable();
    // Ends the pending word, if any, before an operator or separator.
    macro_rules! end_word {
        () => {
            if let Some(word) = w.take() {
                toks.push(Tok::Word(word));
            }
        };
    }
    while let Some(c) = it.next() {
        match c {
            ' ' | '\t' | '\r' => end_word!(),
            '\n' => {
                end_word!();
                toks.push(Tok::Semi);
            }
            '#' if !w.started => {
                // Comment to end of line; the newline stays for the loop.
                while it.peek().is_some_and(|&n| n != '\n') {
                    it.next();
                }
            }
            '\'' => {
                w.mark();
                loop {
                    match it.next() {
                        Some('\'') => break,
                        Some(ch) => w.lit.push(ch),
                        None => return Err("unterminated '".into()),
                    }
                }
            }
            '"' => {
                w.mark();
                dquote(&mut it, &mut w)?;
            }
            '\\' => match it.next() {
                None => w.push('\\', false),
                Some('\n') => {} // line continuation
                Some(ch) => w.push(ch, false),
            },
            '$' => dollar(&mut it, &mut w)?,
            '`' => return Err("command substitution (`...`) is not supported".into()),
            '(' | ')' => return Err("subshells are not supported".into()),
            '&' => {
                if it.peek() == Some(&'&') {
                    it.next();
                    end_word!();
                    toks.push(Tok::AndIf);
                } else {
                    return Err("background jobs ('&') are not supported".into());
                }
            }
            '|' => {
                end_word!();
                if it.peek() == Some(&'|') {
                    it.next();
                    toks.push(Tok::OrIf);
                } else {
                    toks.push(Tok::Pipe);
                }
            }
            ';' => {
                end_word!();
                toks.push(Tok::Semi);
            }
            '<' => {
                end_word!();
                toks.push(Tok::Lt);
            }
            '>' => {
                if w.is_exactly("2") {
                    // The `2` was a file descriptor, not a word.
                    w = Build::fresh();
                    match it.peek() {
                        Some('>') => {
                            it.next();
                            toks.push(Tok::ErrGtGt);
                        }
                        Some('&') => {
                            it.next();
                            if it.next() == Some('1') {
                                toks.push(Tok::ErrToOut);
                            } else {
                                return Err("only 2>&1 is supported after '2>&'".into());
                            }
                        }
                        _ => toks.push(Tok::ErrGt),
                    }
                } else {
                    end_word!();
                    match it.peek() {
                        Some('>') => {
                            it.next();
                            toks.push(Tok::GtGt);
                        }
                        Some('&') => {
                            return Err("fd duplication other than 2>&1 is not supported".into());
                        }
                        _ => toks.push(Tok::Gt),
                    }
                }
            }
            '=' => {
                if w.assign.is_none()
                    && w.started
                    && w.clean
                    && w.parts.is_empty()
                    && is_name(&w.lit)
                {
                    w.assign = Some(w.lit.clone());
                }
                w.push('=', true);
            }
            _ => w.push(c, true),
        }
    }
    if let Some(word) = w.take() {
        toks.push(Tok::Word(word));
    }
    Ok(toks)
}

// ---------------------------------------------------------------------
// Parser (pure): tokens to a small AST.
// ---------------------------------------------------------------------

/// `&&` or `||`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connector {
    /// Run the next pipeline when the status is 0.
    And,
    /// Run the next pipeline when the status is not 0.
    Or,
}

/// A redirect; the file name is a [`Word`], expanded at run time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Redir {
    /// `< f`.
    In(Word),
    /// `> f`.
    Out(Word),
    /// `>> f`.
    Append(Word),
    /// `2> f`.
    Err(Word),
    /// `2>> f`.
    ErrAppend(Word),
    /// `2>&1`.
    ErrToOut,
}

/// One simple command: leading assignments, the argument words, the
/// redirects in source order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cmd {
    /// Leading `VAR=value` prefixes (the child's environment, or shell
    /// variables when `argv` is empty).
    pub assigns: Vec<(String, Word)>,
    /// The command and its arguments, unexpanded.
    pub argv: Vec<Word>,
    /// Redirects, in order.
    pub redirs: Vec<Redir>,
}

/// `cmd | cmd | cmd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline(pub Vec<Cmd>);

/// Pipelines joined by `&&`/`||`, evaluated left to right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndOr {
    /// The first pipeline, always run.
    pub first: Pipeline,
    /// The rest, each guarded by its connector.
    pub rest: Vec<(Connector, Pipeline)>,
}

/// A whole input: the `;`/newline-separated lists, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script(pub Vec<AndOr>);

/// A token that ends a simple command.
fn terminator(t: &Tok) -> bool {
    matches!(t, Tok::Semi | Tok::AndIf | Tok::OrIf | Tok::Pipe)
}

/// Removes the `name=` prefix (length `n`) from an assignment word,
/// leaving the value. The prefix is always the start of the first `Lit`
/// (that is how the tokenizer detected it).
fn strip_prefix_lit(mut w: Word, n: usize) -> Word {
    if let Some(Part::Lit(s)) = w.parts.first_mut() {
        s.drain(..n);
        if s.is_empty() {
            w.parts.remove(0);
        }
    }
    w
}

type Toks = Peekable<std::vec::IntoIter<Tok>>;

fn redirect_target(it: &mut Toks) -> Result<Word, String> {
    match it.next() {
        Some(Tok::Word(w)) => Ok(w),
        _ => Err("a redirect needs a file name".into()),
    }
}

fn command(it: &mut Toks) -> Result<Cmd, String> {
    let mut c = Cmd::default();
    loop {
        match it.next_if(|t| !terminator(t)) {
            None => break,
            Some(Tok::Word(mut w)) => match (c.argv.is_empty(), w.assign.take()) {
                // `VAR=value` before the first command word: an assignment.
                (true, Some(name)) => {
                    let value = strip_prefix_lit(w, name.len() + 1);
                    c.assigns.push((name, value));
                }
                // After the first word, `VAR=value` is a plain argument.
                _ => c.argv.push(w),
            },
            Some(Tok::Lt) => c.redirs.push(Redir::In(redirect_target(it)?)),
            Some(Tok::Gt) => c.redirs.push(Redir::Out(redirect_target(it)?)),
            Some(Tok::GtGt) => c.redirs.push(Redir::Append(redirect_target(it)?)),
            Some(Tok::ErrGt) => c.redirs.push(Redir::Err(redirect_target(it)?)),
            Some(Tok::ErrGtGt) => c.redirs.push(Redir::ErrAppend(redirect_target(it)?)),
            Some(Tok::ErrToOut) => c.redirs.push(Redir::ErrToOut),
            // `next_if` never yields a terminator; nothing else exists.
            Some(Tok::Semi | Tok::AndIf | Tok::OrIf | Tok::Pipe) => break,
        }
    }
    if c.assigns.is_empty() && c.argv.is_empty() && c.redirs.is_empty() {
        return Err("syntax error: missing command".into());
    }
    Ok(c)
}

fn pipeline(it: &mut Toks) -> Result<Pipeline, String> {
    let mut cmds = vec![command(it)?];
    while it.next_if(|t| *t == Tok::Pipe).is_some() {
        cmds.push(command(it)?);
    }
    Ok(Pipeline(cmds))
}

fn and_or(it: &mut Toks) -> Result<AndOr, String> {
    let first = pipeline(it)?;
    let mut rest = Vec::new();
    loop {
        let conn = match it.peek() {
            Some(Tok::AndIf) => Connector::And,
            Some(Tok::OrIf) => Connector::Or,
            _ => break,
        };
        it.next();
        rest.push((conn, pipeline(it)?));
    }
    Ok(AndOr { first, rest })
}

/// Parses a token stream into a [`Script`]. Empty lists (blank lines,
/// stray `;`) are skipped silently.
pub fn parse(toks: Vec<Tok>) -> Result<Script, String> {
    let mut it: Toks = toks.into_iter().peekable();
    let mut items = Vec::new();
    loop {
        while it.next_if(|t| *t == Tok::Semi).is_some() {}
        if it.peek().is_none() {
            break;
        }
        items.push(and_or(&mut it)?);
        // `and_or` stops only at `;`/newline or the end; consume the
        // separator (there is nothing else it could be).
        it.next();
    }
    Ok(Script(items))
}

// ---------------------------------------------------------------------
// Expansion (pure over a Scope snapshot).
// ---------------------------------------------------------------------

/// The shell's variables and parameters. `vars` maps a name to its value
/// or to `None`, the `unset` tombstone that hides a process environment
/// variable (the shell cannot remove one for real: `std::env::remove_var`
/// is unsafe). Lookup order: specials, the map, the process environment.
#[derive(Debug, Clone)]
pub struct Scope {
    /// Shell variables; `None` means "unset, even if the environment has it".
    pub vars: HashMap<String, Option<String>>,
    /// Names exported to children (ordered, for predictable iteration).
    pub exported: BTreeSet<String>,
    /// `$0` at index 0, then the positional parameters.
    pub params: Vec<String>,
    /// `$?`: the last command's status.
    pub status: i32,
    /// `$$`.
    pub pid: u32,
}

impl Scope {
    /// A fresh scope; `params[0]` is `$0`.
    pub fn new(params: Vec<String>) -> Scope {
        Scope {
            vars: HashMap::new(),
            exported: BTreeSet::new(),
            params,
            status: 0,
            pid: std::process::id(),
        }
    }

    /// The value a variable expands to (empty when unset).
    pub fn get(&self, name: &str) -> String {
        match name.as_bytes() {
            [b'?'] => self.status.to_string(),
            [b'#'] => self.params.len().saturating_sub(1).to_string(),
            [b'$'] => self.pid.to_string(),
            [d @ b'0'..=b'9'] => self
                .params
                .get(usize::from(d - b'0'))
                .cloned()
                .unwrap_or_default(),
            _ => match self.vars.get(name) {
                Some(Some(v)) => v.clone(),
                Some(None) => String::new(),
                None => std::env::var(name).unwrap_or_default(),
            },
        }
    }
}

/// Expands one word to one string (no field splitting, no globs).
pub fn expand(w: &Word, scope: &Scope) -> String {
    w.parts
        .iter()
        .map(|p| match p {
            Part::Lit(l) => l.clone(),
            Part::Var(n) => scope.get(n),
        })
        .collect()
}

// ---------------------------------------------------------------------
// Executor (the imperative shell).
// ---------------------------------------------------------------------

/// Whether to keep going or leave the shell (the `exit` builtin).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// Keep reading.
    Go,
    /// Leave with this status.
    Exit(i32),
}

/// A child's standard input.
enum In {
    Inherit,
    Pipe(std::io::PipeReader),
    File(std::fs::File),
}

impl In {
    fn stdio(self) -> Stdio {
        match self {
            In::Inherit => Stdio::inherit(),
            In::Pipe(p) => p.into(),
            In::File(f) => f.into(),
        }
    }
}

/// A child's standard output or error.
enum Out {
    Inherit,
    Pipe(std::io::PipeWriter),
    File(std::fs::File),
}

impl Out {
    fn stdio(self) -> Stdio {
        match self {
            Out::Inherit => Stdio::inherit(),
            Out::Pipe(p) => p.into(),
            Out::File(f) => f.into(),
        }
    }

    /// `2>&1`: another handle on the same destination. When stdout is
    /// inherited that destination is the shell's own stdout descriptor —
    /// which need not be where its stderr goes — so it is duplicated for
    /// real, not approximated with another inherit.
    fn dup(&self) -> Result<Out, String> {
        match self {
            Out::Inherit => shell_stdout().map(Out::File),
            Out::Pipe(p) => p
                .try_clone()
                .map(Out::Pipe)
                .map_err(|e| format!("2>&1: {e}")),
            Out::File(f) => f
                .try_clone()
                .map(Out::File)
                .map_err(|e| format!("2>&1: {e}")),
        }
    }
}

/// A fresh handle on the shell's standard output (for `2>&1`).
fn shell_stdout() -> Result<std::fs::File, String> {
    use std::os::fd::AsFd as _;
    std::io::stdout()
        .as_fd()
        .try_clone_to_owned()
        .map(std::fs::File::from)
        .map_err(|e| format!("2>&1: {e}"))
}

fn open_read(path: &str) -> Result<std::fs::File, String> {
    std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))
}

fn open_trunc(path: &str) -> Result<std::fs::File, String> {
    std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))
}

fn open_append(path: &str) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("{path}: {e}"))
}

/// Where a builtin's output and errors go after its redirects. Builtins
/// write no regular output, so only the error sink is ever written; the
/// output file is still opened (and truncated) for `> f`'s side effect.
struct Sinks {
    out: Option<std::fs::File>,
    err: Option<std::fs::File>,
}

impl Sinks {
    fn open(cmd: &Cmd, scope: &Scope) -> Result<Sinks, String> {
        let mut s = Sinks {
            out: None,
            err: None,
        };
        for r in &cmd.redirs {
            match r {
                // Opened to honour "a failed redirect is status 1".
                Redir::In(w) => drop(open_read(&expand(w, scope))?),
                Redir::Out(w) => s.out = Some(open_trunc(&expand(w, scope))?),
                Redir::Append(w) => s.out = Some(open_append(&expand(w, scope))?),
                Redir::Err(w) => s.err = Some(open_trunc(&expand(w, scope))?),
                Redir::ErrAppend(w) => s.err = Some(open_append(&expand(w, scope))?),
                Redir::ErrToOut => {
                    s.err = match &s.out {
                        Some(f) => Some(f.try_clone().map_err(|e| format!("2>&1: {e}"))?),
                        None => Some(shell_stdout()?),
                    }
                }
            }
        }
        Ok(s)
    }

    fn err_line(&mut self, msg: &str) {
        match &mut self.err {
            Some(f) => {
                let _ = writeln!(f, "{msg}");
            }
            None => eprintln!("{msg}"),
        }
    }
}

fn status_code(s: ExitStatus) -> i32 {
    s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0))
}

/// How a command name is served by this executable itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Own {
    /// `mw`: the dispatcher; the arguments already start with a command.
    Dispatcher,
    /// A command or coreutils applet: run as `mw <name> ...`.
    Applet,
}

/// Whether `name` is a command this executable serves and no directory
/// of `path` (a `PATH` value) holds a file of that name. A name with a
/// slash is a path and is never looked up. This is what lets an image
/// hold nothing but `mw` and still say `ls | wc -l` without a symlink
/// farm; where `PATH` has the name, `PATH` wins as in any shell.
pub fn own_applet(name: &str, path: &str) -> Option<Own> {
    if name.contains('/') {
        return None;
    }
    let own = if name == "mw" {
        Own::Dispatcher
    } else if crate::multicall::is_command(name) {
        Own::Applet
    } else {
        return None;
    };
    let on_path = path
        .split(':')
        .filter(|d| !d.is_empty())
        .any(|d| std::path::Path::new(d).join(name).is_file());
    (!on_path).then_some(own)
}

/// This executable, for [`own_applet`]. `/proc/self/exe` when the kernel
/// cannot name it (it always can on Linux once /proc is mounted, which
/// `mw init` does before any service runs).
fn self_exe() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_else(|_| "/proc/self/exe".into())
}

/// The running shell: a [`Scope`] plus the ability to spawn.
pub struct Shell {
    /// Variables, parameters, `$?`.
    pub scope: Scope,
}

impl Shell {
    /// A shell whose `$0, $1, ...` are `params`.
    pub fn new(params: Vec<String>) -> Shell {
        Shell {
            scope: Scope::new(params),
        }
    }

    /// Runs one unit of source (a line, a `-c` string, a script file).
    /// A parse error prints to standard error, sets `$?` to 2 and runs
    /// nothing — which in whole-text mode is exactly "stop at the error".
    pub fn run_source(&mut self, src: &str) -> Flow {
        match tokenize(src).and_then(parse) {
            Ok(script) => self.run_script(&script),
            Err(e) => {
                eprintln!("mw sh: {e}");
                self.scope.status = 2;
                Flow::Go
            }
        }
    }

    fn run_script(&mut self, s: &Script) -> Flow {
        for item in &s.0 {
            if let Flow::Exit(n) = self.run_and_or(item) {
                return Flow::Exit(n);
            }
        }
        Flow::Go
    }

    fn run_and_or(&mut self, a: &AndOr) -> Flow {
        if let Flow::Exit(n) = self.run_pipeline(&a.first) {
            return Flow::Exit(n);
        }
        for (conn, p) in &a.rest {
            let run = match conn {
                Connector::And => self.scope.status == 0,
                Connector::Or => self.scope.status != 0,
            };
            if run && let Flow::Exit(n) = self.run_pipeline(p) {
                return Flow::Exit(n);
            }
        }
        Flow::Go
    }

    fn run_pipeline(&mut self, p: &Pipeline) -> Flow {
        if let [cmd] = p.0.as_slice() {
            let argv: Vec<String> = cmd.argv.iter().map(|w| expand(w, &self.scope)).collect();
            if argv.is_empty() {
                // Assignments alone become shell variables; redirects on a
                // bare assignment are ignored (module docs).
                for (name, w) in &cmd.assigns {
                    let v = expand(w, &self.scope);
                    self.scope.vars.insert(name.clone(), Some(v));
                }
                self.scope.status = 0;
                return Flow::Go;
            }
            if let Some(flow) = self.builtin(cmd, &argv) {
                return flow;
            }
        }
        self.scope.status = self.external_pipeline(&p.0);
        Flow::Go
    }

    /// Runs a builtin, or `None` when the name is not one. Assignment
    /// prefixes on a builtin other than `exec` are dropped (module docs).
    fn builtin(&mut self, cmd: &Cmd, argv: &[String]) -> Option<Flow> {
        if !matches!(
            argv[0].as_str(),
            "cd" | "exit" | "exec" | "export" | "unset" | ":"
        ) {
            return None;
        }
        if argv[0] == "exec" {
            return Some(self.run_exec(cmd, argv));
        }
        let mut sinks = match Sinks::open(cmd, &self.scope) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("mw sh: {e}");
                self.scope.status = 1;
                return Some(Flow::Go);
            }
        };
        let args = &argv[1..];
        let status = match argv[0].as_str() {
            "cd" => self.cd(args, &mut sinks),
            "export" => self.export(args, &mut sinks),
            "unset" => {
                for a in args {
                    self.scope.vars.insert(a.clone(), None);
                    self.scope.exported.remove(a);
                }
                0
            }
            "exit" => {
                let code = match args.first() {
                    None => self.scope.status,
                    Some(a) => a.parse().unwrap_or_else(|_| {
                        sinks.err_line(&format!("mw sh: exit: '{a}': not a number"));
                        2
                    }),
                };
                return Some(Flow::Exit(code));
            }
            // `:` — do nothing, successfully.
            _ => 0,
        };
        self.scope.status = status;
        Some(Flow::Go)
    }

    fn cd(&mut self, args: &[String], sinks: &mut Sinks) -> i32 {
        let dir = match args {
            [] => {
                let home = self.scope.get("HOME");
                if home.is_empty() {
                    sinks.err_line("mw sh: cd: HOME not set");
                    return 1;
                }
                home
            }
            [d] => d.clone(),
            _ => {
                sinks.err_line("mw sh: cd: too many arguments");
                return 1;
            }
        };
        if let Err(e) = std::env::set_current_dir(&dir) {
            sinks.err_line(&format!("mw sh: cd: {dir}: {e}"));
            return 1;
        }
        // PWD follows the shell, exported as a login shell would have it.
        let pwd = std::env::current_dir()
            .map(|p| p.display().to_string())
            .unwrap_or(dir);
        self.scope.vars.insert("PWD".into(), Some(pwd));
        self.scope.exported.insert("PWD".into());
        0
    }

    fn export(&mut self, args: &[String], sinks: &mut Sinks) -> i32 {
        let mut status = 0;
        for a in args {
            let (name, value) = match a.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (a.as_str(), None),
            };
            if !is_name(name) {
                sinks.err_line(&format!("mw sh: export: '{a}': not a valid name"));
                status = 1;
                continue;
            }
            if let Some(v) = value {
                self.scope.vars.insert(name.into(), Some(v.into()));
            }
            self.scope.exported.insert(name.into());
        }
        status
    }

    /// `exec cmd...`: replace the shell. `CommandExt::exec` applies the
    /// configured environment and redirects, then only returns on failure.
    fn run_exec(&mut self, cmd: &Cmd, argv: &[String]) -> Flow {
        let Some(prog) = argv.get(1) else {
            // `exec` with nothing to run: a no-op (we do not re-plumb the
            // shell's own file descriptors).
            self.scope.status = 0;
            return Flow::Go;
        };
        match self.command_for(cmd, &argv[1..], In::Inherit, Out::Inherit) {
            Err(e) => {
                eprintln!("mw sh: {e}");
                self.scope.status = 1;
                Flow::Go
            }
            Ok(mut c) => {
                let e = c.exec();
                self.scope.status = if e.kind() == ErrorKind::NotFound {
                    eprintln!("mw sh: {prog}: command not found");
                    127
                } else {
                    eprintln!("mw sh: {prog}: {e}");
                    126
                };
                Flow::Go
            }
        }
    }

    /// A configured `Command`: argv, the environment overlay (exported
    /// names, tombstones removed, `VAR=v` prefixes last) and the
    /// redirects applied left to right over the pipeline's plumbing.
    fn command_for(
        &self,
        cmd: &Cmd,
        argv: &[String],
        stdin0: In,
        stdout0: Out,
    ) -> Result<Command, String> {
        // PATH wins; a name PATH does not have that this executable
        // carries (`ls`, `node`, `mw` itself) is run from the executable.
        let mut c = match own_applet(&argv[0], &self.scope.get("PATH")) {
            Some(Own::Dispatcher) => Command::new(self_exe()),
            Some(Own::Applet) => {
                let mut c = Command::new(self_exe());
                c.arg(&argv[0]);
                c
            }
            None => Command::new(&argv[0]),
        };
        c.args(&argv[1..]);
        for (k, v) in &self.scope.vars {
            match v {
                Some(val) if self.scope.exported.contains(k) => {
                    c.env(k, val);
                }
                None => {
                    c.env_remove(k);
                }
                _ => {}
            }
        }
        for (name, w) in &cmd.assigns {
            c.env(name, expand(w, &self.scope));
        }
        let mut sin = stdin0;
        let mut sout = stdout0;
        let mut serr = Out::Inherit;
        for r in &cmd.redirs {
            match r {
                Redir::In(w) => sin = In::File(open_read(&expand(w, &self.scope))?),
                Redir::Out(w) => sout = Out::File(open_trunc(&expand(w, &self.scope))?),
                Redir::Append(w) => sout = Out::File(open_append(&expand(w, &self.scope))?),
                Redir::Err(w) => serr = Out::File(open_trunc(&expand(w, &self.scope))?),
                Redir::ErrAppend(w) => serr = Out::File(open_append(&expand(w, &self.scope))?),
                Redir::ErrToOut => serr = sout.dup()?,
            }
        }
        c.stdin(sin.stdio());
        c.stdout(sout.stdio());
        c.stderr(serr.stdio());
        Ok(c)
    }

    /// Spawns a pipeline (also a single external command). Each command
    /// that cannot run (bad redirect: 1, not found: 127, other spawn
    /// error: 126) is recorded without stopping its neighbours; dropping
    /// its pipe ends gives the next command EOF. The pipeline's status is
    /// the last command's.
    fn external_pipeline(&mut self, cmds: &[Cmd]) -> i32 {
        enum Slot {
            Running(Child),
            Done(i32),
        }
        let mut slots: Vec<Slot> = Vec::with_capacity(cmds.len());
        let mut prev: Option<std::io::PipeReader> = None;
        let last = cmds.len() - 1;
        for (i, cmd) in cmds.iter().enumerate() {
            let stdin0 = match prev.take() {
                Some(r) => In::Pipe(r),
                None => In::Inherit,
            };
            let stdout0 = if i < last {
                match std::io::pipe() {
                    Ok((r, w)) => {
                        prev = Some(r);
                        Out::Pipe(w)
                    }
                    Err(e) => {
                        // Out of descriptors; the downstream command reads
                        // our terminal at worst. Practically unreachable.
                        eprintln!("mw sh: pipe: {e}");
                        Out::Inherit
                    }
                }
            } else {
                Out::Inherit
            };
            let argv: Vec<String> = cmd.argv.iter().map(|w| expand(w, &self.scope)).collect();
            if argv.is_empty() {
                // An assignments-only slot in a pipeline runs nothing.
                slots.push(Slot::Done(0));
                continue;
            }
            match self.command_for(cmd, &argv, stdin0, stdout0) {
                Err(e) => {
                    eprintln!("mw sh: {e}");
                    slots.push(Slot::Done(1));
                }
                Ok(mut c) => match c.spawn() {
                    Ok(child) => slots.push(Slot::Running(child)),
                    Err(e) if e.kind() == ErrorKind::NotFound => {
                        eprintln!("mw sh: {}: command not found", argv[0]);
                        slots.push(Slot::Done(127));
                    }
                    Err(e) => {
                        eprintln!("mw sh: {}: {e}", argv[0]);
                        slots.push(Slot::Done(126));
                    }
                },
            }
        }
        let mut status = 0;
        for s in slots {
            status = match s {
                Slot::Done(n) => n,
                Slot::Running(mut child) => match child.wait() {
                    Ok(st) => status_code(st),
                    Err(e) => {
                        eprintln!("mw sh: wait: {e}");
                        1
                    }
                },
            };
        }
        status
    }
}

// ---------------------------------------------------------------------
// Entry.
// ---------------------------------------------------------------------

fn exit_code(n: i32) -> ExitCode {
    // Like sh: the status modulo 256 (so `exit -1` leaves with 255).
    ExitCode::from((n & 0xff) as u8)
}

/// Runs a whole text (a `-c` string or a script file) to completion.
fn run_once(src: &str, params: Vec<String>) -> ExitCode {
    let mut sh = Shell::new(params);
    match sh.run_source(src) {
        Flow::Exit(n) => exit_code(n),
        Flow::Go => exit_code(sh.scope.status),
    }
}

/// Reads standard input line by line; each line is a complete unit. The
/// prompt appears only on a terminal. A parse error keeps the loop going
/// with `$?` = 2, as an interactive sh would.
fn repl() -> ExitCode {
    let mut sh = Shell::new(vec!["sh".into()]);
    let tty = std::io::stdin().is_terminal();
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    loop {
        if tty {
            print!("mw$ ");
            let _ = std::io::stdout().flush();
        }
        match lines.next() {
            None => return exit_code(sh.scope.status),
            Some(Err(e)) => {
                eprintln!("mw sh: stdin: {e}");
                return exit_code(1);
            }
            Some(Ok(line)) => {
                if let Flow::Exit(n) = sh.run_source(&line) {
                    return exit_code(n);
                }
            }
        }
    }
}

/// `mw sh [-c string [name [arg...]] | script [arg...]]` (module docs).
pub fn cli_main(args: Vec<String>) -> ExitCode {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return repl();
    };
    match first.as_str() {
        "-h" | "--help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        "-c" => {
            let Some(src) = args.next() else {
                eprintln!("mw sh: -c needs a command string");
                return ExitCode::from(2);
            };
            let mut params: Vec<String> = args.collect();
            if params.is_empty() {
                params.push("sh".into());
            }
            run_once(&src, params)
        }
        opt if opt.starts_with('-') => {
            eprintln!("mw sh: unknown option '{opt}'");
            eprint!("{HELP}");
            ExitCode::from(2)
        }
        path => match std::fs::read_to_string(path) {
            Ok(src) => {
                let mut params = vec![path.to_string()];
                params.extend(args);
                run_once(&src, params)
            }
            Err(e) => {
                eprintln!("mw sh: {path}: {e}");
                ExitCode::from(127)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn own_applet_serves_what_path_lacks() {
        // Nothing on this PATH: every name the executable carries is its own.
        assert_eq!(own_applet("ls", "/surely/not/a/dir"), Some(Own::Applet));
        assert_eq!(own_applet("node", ""), Some(Own::Applet));
        assert_eq!(own_applet("mount", "::"), Some(Own::Applet));
        assert_eq!(own_applet("mw", ""), Some(Own::Dispatcher));
        // Not a command of ours, a planned stub, or a path: never.
        assert_eq!(own_applet("surely-not-a-command", ""), None);
        assert_eq!(own_applet("frobnicate-planned", ""), None);
        assert_eq!(own_applet("./ls", ""), None);
        assert_eq!(own_applet("/bin/ls", ""), None);
    }

    #[test]
    fn own_applet_yields_to_path() {
        let dir = tmp("own-applet");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ls"), "").unwrap();
        let path = format!("/surely/not:{}", dir.display());
        assert_eq!(own_applet("ls", &path), None, "PATH has it: PATH wins");
        assert_eq!(own_applet("cat", &path), Some(Own::Applet));
    }

    // ----- helpers -------------------------------------------------

    fn lit(s: &str) -> Word {
        Word {
            parts: vec![Part::Lit(s.into())],
            assign: None,
        }
    }

    fn words(toks: &[Tok]) -> Vec<String> {
        toks.iter()
            .map(|t| match t {
                Tok::Word(w) => match w.parts.as_slice() {
                    [Part::Lit(s)] => s.clone(),
                    [] => String::new(),
                    other => panic!("not one literal: {other:?}"),
                },
                other => panic!("not a word: {other:?}"),
            })
            .collect()
    }

    fn script(src: &str) -> Script {
        parse(tokenize(src).expect("tokenize")).expect("parse")
    }

    /// A scratch file path unique to this test process and name.
    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("mw-sh-unit-{}-{name}", std::process::id()))
    }

    fn sh() -> Shell {
        Shell::new(vec!["sh".into()])
    }

    // ----- tokenizer ------------------------------------------------

    #[test]
    fn splits_on_whitespace_and_merges_quoting() {
        assert_eq!(words(&tokenize("a bc\td").unwrap()), ["a", "bc", "d"]);
        assert_eq!(words(&tokenize("a'b c'd").unwrap()), ["ab cd"]);
        assert_eq!(words(&tokenize(r#"x"y z"w"#).unwrap()), ["xy zw"]);
        // Empty quotes still make a word.
        assert_eq!(words(&tokenize("''").unwrap()), [""]);
        assert_eq!(words(&tokenize(r#""""#).unwrap()), [""]);
    }

    #[test]
    fn double_quote_escapes() {
        // \" \\ \$ are escapes; any other backslash stays; \<newline> joins.
        assert_eq!(
            words(&tokenize(r#""a\"b\\c\$d\ne""#).unwrap()),
            [r#"a"b\c$d\ne"#]
        );
        assert_eq!(words(&tokenize("\"a\\\nb\"").unwrap()), ["ab"]);
    }

    #[test]
    fn backslash_outside_quotes() {
        assert_eq!(words(&tokenize(r"a\ b").unwrap()), ["a b"]);
        assert_eq!(words(&tokenize(r"\$HOME").unwrap()), ["$HOME"]);
        // Line continuation joins; a trailing backslash is literal.
        assert_eq!(words(&tokenize("a\\\nb").unwrap()), ["ab"]);
        assert_eq!(words(&tokenize("x\\").unwrap()), ["x\\"]);
    }

    #[test]
    fn variables_tokenize_to_parts() {
        let toks = tokenize("$A${B}c$?$1$$$#").unwrap();
        let Tok::Word(w) = &toks[0] else {
            panic!("{toks:?}")
        };
        assert_eq!(
            w.parts,
            vec![
                Part::Var("A".into()),
                Part::Var("B".into()),
                Part::Lit("c".into()),
                Part::Var("?".into()),
                Part::Var("1".into()),
                Part::Var("$".into()),
                Part::Var("#".into()),
            ]
        );
        // A lone or trailing $ is literal; $ before punctuation too.
        assert_eq!(words(&tokenize("$ a$").unwrap()), ["$", "a$"]);
        // Inside double quotes expansion still happens.
        let toks = tokenize(r#""v=$V""#).unwrap();
        let Tok::Word(w) = &toks[0] else {
            panic!("{toks:?}")
        };
        assert_eq!(w.parts, vec![Part::Lit("v=".into()), Part::Var("V".into())]);
        // Single quotes do not expand.
        assert_eq!(words(&tokenize("'$V'").unwrap()), ["$V"]);
    }

    #[test]
    fn comments_only_start_a_word() {
        let toks = tokenize("a # the rest\nb").unwrap();
        assert_eq!(
            toks,
            vec![Tok::Word(lit("a")), Tok::Semi, Tok::Word(lit("b")),]
        );
        assert_eq!(words(&tokenize("a#b").unwrap()), ["a#b"]);
        assert_eq!(tokenize("# only a comment").unwrap(), vec![]);
    }

    #[test]
    fn operators() {
        assert_eq!(
            tokenize("a|b||c&&d;e\nf").unwrap(),
            vec![
                Tok::Word(lit("a")),
                Tok::Pipe,
                Tok::Word(lit("b")),
                Tok::OrIf,
                Tok::Word(lit("c")),
                Tok::AndIf,
                Tok::Word(lit("d")),
                Tok::Semi,
                Tok::Word(lit("e")),
                Tok::Semi,
                Tok::Word(lit("f")),
            ]
        );
    }

    #[test]
    fn redirect_operators() {
        assert_eq!(
            tokenize("a <i >o >>p 2>e 2>>q 2>&1").unwrap(),
            vec![
                Tok::Word(lit("a")),
                Tok::Lt,
                Tok::Word(lit("i")),
                Tok::Gt,
                Tok::Word(lit("o")),
                Tok::GtGt,
                Tok::Word(lit("p")),
                Tok::ErrGt,
                Tok::Word(lit("e")),
                Tok::ErrGtGt,
                Tok::Word(lit("q")),
                Tok::ErrToOut,
            ]
        );
        // `a2>` is the word a2 then stdout redirect; a quoted "2" is a word.
        assert_eq!(
            tokenize("a2>f").unwrap(),
            vec![Tok::Word(lit("a2")), Tok::Gt, Tok::Word(lit("f"))]
        );
        assert_eq!(
            tokenize("\"2\">f").unwrap(),
            vec![Tok::Word(lit("2")), Tok::Gt, Tok::Word(lit("f"))]
        );
    }

    #[test]
    fn assignment_candidates() {
        let toks = tokenize("FOO=bar").unwrap();
        let Tok::Word(w) = &toks[0] else {
            panic!("{toks:?}")
        };
        assert_eq!(w.assign.as_deref(), Some("FOO"));
        assert_eq!(w.parts, vec![Part::Lit("FOO=bar".into())]);
        // Only the first = starts an assignment; quoting the name defeats it.
        let Tok::Word(w) = &tokenize("A=1=2").unwrap()[0].clone() else {
            panic!()
        };
        assert_eq!(w.assign.as_deref(), Some("A"));
        assert_eq!(w.parts, vec![Part::Lit("A=1=2".into())]);
        for src in ["\"FOO\"=x", "=x", "1X=y", "$X=y", "A\\=1"] {
            let toks = tokenize(src).unwrap();
            let Tok::Word(w) = &toks[0] else {
                panic!("{toks:?}")
            };
            assert_eq!(w.assign, None, "{src}");
        }
    }

    #[test]
    fn rejected_constructs() {
        for src in [
            "a 'unterminated",
            "a \"unterminated",
            "\"trail\\",
            "`date`",
            "\"`date`\"",
            "$(date)",
            "(a)",
            "a & b",
            "a >& b",
            "a 2>&2",
            "${unclosed",
            "${}",
            "${10}",
            "${a-b}",
        ] {
            assert!(tokenize(src).is_err(), "{src} should not tokenize");
        }
    }

    // ----- parser ---------------------------------------------------

    #[test]
    fn parses_pipelines_and_lists() {
        let s = script("a b | c && d || e; f");
        assert_eq!(s.0.len(), 2);
        let first = &s.0[0];
        assert_eq!(first.first.0.len(), 2);
        assert_eq!(first.first.0[0].argv, vec![lit("a"), lit("b")]);
        assert_eq!(first.first.0[1].argv, vec![lit("c")]);
        assert_eq!(first.rest.len(), 2);
        assert_eq!(first.rest[0].0, Connector::And);
        assert_eq!(first.rest[0].1.0[0].argv, vec![lit("d")]);
        assert_eq!(first.rest[1].0, Connector::Or);
        assert_eq!(first.rest[1].1.0[0].argv, vec![lit("e")]);
        assert_eq!(s.0[1].first.0[0].argv, vec![lit("f")]);
    }

    #[test]
    fn parses_redirects_in_order() {
        let s = script("a <i >o 2>&1 >>p");
        let c = &s.0[0].first.0[0];
        assert_eq!(
            c.redirs,
            vec![
                Redir::In(lit("i")),
                Redir::Out(lit("o")),
                Redir::ErrToOut,
                Redir::Append(lit("p")),
            ]
        );
    }

    #[test]
    fn parses_assignments_only_before_the_command() {
        let s = script("A=1 B=$X cmd C=2");
        let c = &s.0[0].first.0[0];
        assert_eq!(c.assigns.len(), 2);
        assert_eq!(c.assigns[0], ("A".into(), lit("1")));
        assert_eq!(
            c.assigns[1],
            (
                "B".into(),
                Word {
                    parts: vec![Part::Var("X".into())],
                    assign: None
                }
            )
        );
        assert_eq!(c.argv, vec![lit("cmd"), lit("C=2")]);
        // A bare assignment parses to a command with no argv; an empty
        // value to an empty word.
        let s = script("A=");
        let c = &s.0[0].first.0[0];
        assert_eq!(c.assigns, vec![("A".into(), Word::default())]);
        assert!(c.argv.is_empty());
    }

    #[test]
    fn skips_blank_lists() {
        assert_eq!(script("").0.len(), 0);
        assert_eq!(script(";;\n\n;").0.len(), 0);
        assert_eq!(script("\na\n\nb\n").0.len(), 2);
    }

    #[test]
    fn parse_errors() {
        for src in ["a &&", "&& a", "| a", "a | ;", "a >", "a 2>"] {
            assert!(
                tokenize(src).and_then(parse).is_err(),
                "{src} should not parse"
            );
        }
    }

    // ----- expansion ------------------------------------------------

    #[test]
    fn expands_vars_params_and_specials() {
        let mut scope = Scope::new(vec!["zero".into(), "one".into()]);
        scope.vars.insert("V".into(), Some("val".into()));
        scope.status = 42;
        let toks = tokenize("$V-$0-$1-$2-$?-$#-'$V'").unwrap();
        let Tok::Word(w) = &toks[0] else { panic!() };
        assert_eq!(expand(w, &scope), "val-zero-one--42-1-$V");
        assert_eq!(scope.get("$"), std::process::id().to_string());
    }

    #[test]
    fn lookup_falls_back_to_the_environment_unless_tombstoned() {
        let mut scope = Scope::new(vec!["sh".into()]);
        let path = std::env::var("PATH").expect("tests run with PATH");
        assert_eq!(scope.get("PATH"), path);
        scope.vars.insert("PATH".into(), None);
        assert_eq!(scope.get("PATH"), "");
        scope.vars.insert("PATH".into(), Some("/x".into()));
        assert_eq!(scope.get("PATH"), "/x");
        assert_eq!(scope.get("MW_SH_SURELY_UNSET_XYZ"), "");
    }

    // ----- builtins (no spawning) ----------------------------------

    #[test]
    fn assignments_set_shell_variables_and_prefixes_do_not() {
        let mut sh = sh();
        assert_eq!(sh.run_source("FOO=bar BAZ=$FOO"), Flow::Go);
        assert_eq!(sh.scope.get("FOO"), "bar");
        // $FOO expanded before FOO was set in this very command? No:
        // assignments apply in order against the starting scope — ours
        // applies them sequentially into the scope, so document by test:
        assert_eq!(sh.scope.get("BAZ"), "bar");
        assert_eq!(sh.scope.status, 0);
        // A prefix on a builtin is dropped, not a shell variable.
        assert_eq!(sh.run_source("X=1 :"), Flow::Go);
        assert_eq!(sh.scope.get("X"), "");
    }

    #[test]
    fn export_and_unset() {
        let mut sh = sh();
        sh.run_source("export A=1 B");
        assert_eq!(sh.scope.get("A"), "1");
        assert!(sh.scope.exported.contains("A"));
        assert!(sh.scope.exported.contains("B"));
        assert_eq!(sh.scope.status, 0);
        sh.run_source("export 1bad=2");
        assert_eq!(sh.scope.status, 1);
        // export with no operands is a quiet success.
        sh.run_source("export");
        assert_eq!(sh.scope.status, 0);
        sh.run_source("unset A");
        assert_eq!(sh.scope.get("A"), "");
        assert!(!sh.scope.exported.contains("A"));
        assert_eq!(sh.scope.status, 0);
    }

    #[test]
    fn colon_resets_status() {
        let mut sh = sh();
        sh.scope.status = 9;
        sh.run_source(":");
        assert_eq!(sh.scope.status, 0);
    }

    #[test]
    fn exit_flows() {
        assert_eq!(sh().run_source("exit 3"), Flow::Exit(3));
        assert_eq!(sh().run_source("exit"), Flow::Exit(0));
        let mut s = sh();
        s.scope.status = 7;
        assert_eq!(s.run_source("exit"), Flow::Exit(7));
        assert_eq!(s.run_source("exit nope"), Flow::Exit(2));
        // exit stops the rest of the script.
        assert_eq!(sh().run_source("exit 5; exit 6"), Flow::Exit(5));
        assert_eq!(sh().run_source(": && exit 5 || exit 6"), Flow::Exit(5));
    }

    #[test]
    fn cd_errors_do_not_move_the_shell() {
        let mut sh = sh();
        sh.run_source("cd /surely/not/a/real/directory/mw-sh");
        assert_eq!(sh.scope.status, 1);
        sh.run_source("cd a b");
        assert_eq!(sh.scope.status, 1);
        // HOME shadowed empty: "HOME not set".
        sh.run_source("HOME=");
        sh.run_source("cd");
        assert_eq!(sh.scope.status, 1);
        // cd errors can be redirected like any stderr.
        let f = tmp("cd-err");
        sh.run_source(&format!("cd /surely/not/here 2> {}", f.display()));
        assert_eq!(sh.scope.status, 1);
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("cd: /surely/not/here"), "{text}");
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn builtin_failed_redirect_is_status_one() {
        let mut sh = sh();
        sh.run_source("cd / < /surely/not/an/input/file");
        assert_eq!(sh.scope.status, 1);
    }

    // ----- executor, spawning real programs ------------------------
    //
    // These run printf/cat/tr/wc/env from PATH (coreutils are present on
    // NixOS and on the ubuntu CI image) and redirect into scratch files,
    // never to the test harness's stdout. cd success is tested in
    // tests/sh.rs (a separate process), because cwd is process-global.

    fn read(f: &PathBuf) -> String {
        let s = std::fs::read_to_string(f).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        let _ = std::fs::remove_file(f);
        s
    }

    #[test]
    fn runs_a_command_with_redirected_output() {
        let f = tmp("out");
        let mut sh = sh();
        sh.run_source(&format!("printf 'a b' > {}", f.display()));
        assert_eq!(sh.scope.status, 0);
        assert_eq!(read(&f), "a b");
    }

    #[test]
    fn append_and_input_redirects() {
        let f = tmp("app");
        let g = tmp("app2");
        let mut sh = sh();
        sh.run_source(&format!("printf x > {f}; printf y >> {f}", f = f.display()));
        sh.run_source(&format!("cat < {} > {}", f.display(), g.display()));
        assert_eq!(sh.scope.status, 0);
        assert_eq!(read(&f), "xy");
        assert_eq!(read(&g), "xy");
    }

    #[test]
    fn pipelines_carry_stdout_and_report_the_last_status() {
        let f = tmp("pipe");
        let mut sh = sh();
        sh.run_source(&format!("printf hello | tr a-z A-Z > {}", f.display()));
        assert_eq!(sh.scope.status, 0);
        assert_eq!(read(&f), "HELLO");
        // Three stages, and the pipeline's status is the last command's
        // even when an earlier stage fails.
        sh.run_source(&format!(
            "printf 'a b c' | wc -w | tr -d ' \\n' > {}",
            f.display()
        ));
        assert_eq!(read(&f), "3");
        sh.run_source("cat /surely/not/here 2> /dev/null | cat > /dev/null");
        assert_eq!(sh.scope.status, 0);
    }

    #[test]
    fn stderr_redirects_and_2to1() {
        let f = tmp("err");
        let mut sh = sh();
        sh.run_source(&format!("cat /surely/not/here 2> {}", f.display()));
        assert_ne!(sh.scope.status, 0);
        assert!(!read(&f).is_empty());
        // 2>&1 after > f sends the error into f.
        sh.run_source(&format!("cat /surely/not/here > {} 2>&1", f.display()));
        assert!(!read(&f).is_empty());
        // 2>> appends.
        sh.run_source(&format!(
            "cat /surely/not/a 2> {f}; cat /surely/not/b 2>> {f}",
            f = f.display()
        ));
        assert_eq!(read(&f).lines().count(), 2);
        // 2>&1 into a pipe: the next stage reads the error line.
        sh.run_source(&format!(
            "cat /surely/not/here 2>&1 | wc -l | tr -d ' \\n' > {}",
            f.display()
        ));
        assert_eq!(read(&f), "1");
    }

    #[test]
    fn missing_commands_are_127_and_the_shell_keeps_going() {
        let f = tmp("127");
        let mut sh = sh();
        sh.run_source("surely-not-a-command-mw-sh 2> /dev/null");
        assert_eq!(sh.scope.status, 127);
        // $? sees it, and the next command still runs.
        sh.run_source(&format!("printf $? > {}", f.display()));
        assert_eq!(read(&f), "127");
        // A non-executable path is 126.
        sh.run_source("/dev/null 2> /dev/null");
        assert_eq!(sh.scope.status, 126);
    }

    #[test]
    fn failed_redirect_is_status_one_without_running() {
        let mut sh = sh();
        sh.run_source("printf x < /surely/not/an/input 2> /dev/null");
        assert_eq!(sh.scope.status, 1);
        // An unwritable target too (directory as file).
        sh.run_source("printf x > /surely/not/a/dir/file 2> /dev/null");
        assert_eq!(sh.scope.status, 1);
    }

    #[test]
    fn and_or_short_circuit() {
        let f = tmp("andor");
        let mut sh = sh();
        sh.run_source(&format!(
            ": && printf a >> {f} || printf b >> {f}; \
             cat /surely/not 2> /dev/null && printf c >> {f} || printf d >> {f}",
            f = f.display()
        ));
        assert_eq!(read(&f), "ad");
    }

    #[test]
    fn assignment_prefix_reaches_the_child_only() {
        let f = tmp("env");
        let mut sh = sh();
        sh.run_source(&format!("MW_SH_T1=val env > {}", f.display()));
        assert!(read(&f).lines().any(|l| l == "MW_SH_T1=val"));
        assert_eq!(sh.scope.get("MW_SH_T1"), "");
        // A shell variable stays out of the environment until exported.
        sh.run_source(&format!("MW_SH_T2=x; env > {}", f.display()));
        assert!(!read(&f).lines().any(|l| l.starts_with("MW_SH_T2=")));
        sh.run_source(&format!("export MW_SH_T2; env > {}", f.display()));
        assert!(read(&f).lines().any(|l| l == "MW_SH_T2=x"));
        // unset tombstones hide an inherited variable from children.
        sh.run_source(&format!("unset MW_SH_T2 HOME; env > {}", f.display()));
        let text = read(&f);
        assert!(!text.lines().any(|l| l.starts_with("MW_SH_T2=")));
        assert!(!text.lines().any(|l| l.starts_with("HOME=")));
    }

    #[test]
    fn expansion_feeds_argv_and_redirect_targets() {
        let f = tmp("exp");
        let mut sh = sh();
        sh.run_source(&format!("OUT={}; X=5", f.display()));
        sh.run_source("printf \"v=${X}\" > $OUT");
        assert_eq!(read(&f), "v=5");
    }

    #[test]
    fn parse_error_sets_status_two_and_runs_nothing() {
        let f = tmp("perr");
        let mut sh = sh();
        sh.run_source(&format!("printf x > {}; (subshell)", f.display()));
        assert_eq!(sh.scope.status, 2);
        assert!(!f.exists(), "a parse error anywhere must run nothing");
    }

    #[test]
    fn builtins_in_a_pipeline_are_not_builtins() {
        let mut sh = sh();
        // `exit` only leaves the shell as the sole command of a pipeline;
        // in a pipe it is a PATH lookup (and coreutils has no exit).
        assert_eq!(
            sh.run_source(": | surely-not-a-builtin-exit 2> /dev/null"),
            Flow::Go
        );
    }

    #[test]
    fn exec_replaces_nothing_on_failure() {
        let mut sh = sh();
        assert_eq!(
            sh.run_source("exec surely-not-a-command 2> /dev/null"),
            Flow::Go
        );
        assert_eq!(sh.scope.status, 127);
        // exec with no command is a no-op.
        assert_eq!(sh.run_source("exec"), Flow::Go);
        assert_eq!(sh.scope.status, 0);
        // A failed redirect stops exec before it replaces anything.
        sh.run_source("exec printf x < /surely/not/here");
        assert_eq!(sh.scope.status, 1);
    }

    // ----- cli_main (everything but the stdin loop) -----------------

    fn code(c: ExitCode) -> String {
        format!("{c:?}")
    }

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn help_exits_zero() {
        assert_eq!(code(cli_main(argv(&["--help"]))), code(ExitCode::SUCCESS));
        assert_eq!(code(cli_main(argv(&["-h"]))), code(ExitCode::SUCCESS));
    }

    #[test]
    fn dash_c_runs_and_propagates_status() {
        let f = tmp("cli");
        assert_eq!(
            code(cli_main(argv(&[
                "-c",
                &format!("printf hi > {}", f.display())
            ]))),
            code(ExitCode::SUCCESS)
        );
        assert_eq!(read(&f), "hi");
        assert_eq!(
            code(cli_main(argv(&["-c", "exit 3"]))),
            code(ExitCode::from(3))
        );
        assert_eq!(
            code(cli_main(argv(&["-c", "surely-not-a-command 2> /dev/null"]))),
            code(ExitCode::from(127))
        );
        // Operands become $0, $1...; without them $0 is "sh".
        let f = tmp("cli0");
        let status = cli_main(argv(&[
            "-c",
            &format!("printf '%s %s %s' $0 $1 $# > {}", f.display()),
            "name",
            "one",
        ]));
        assert_eq!(code(status), code(ExitCode::SUCCESS));
        assert_eq!(read(&f), "name one 1");
        let f = tmp("cli1");
        let status = cli_main(argv(&["-c", &format!("printf %s $0 > {}", f.display())]));
        assert_eq!(code(status), code(ExitCode::SUCCESS));
        assert_eq!(read(&f), "sh");
    }

    #[test]
    fn dash_c_usage_errors() {
        assert_eq!(code(cli_main(argv(&["-c"]))), code(ExitCode::from(2)));
        assert_eq!(code(cli_main(argv(&["--bogus"]))), code(ExitCode::from(2)));
        assert_eq!(
            code(cli_main(argv(&["-c", "a | | b"]))),
            code(ExitCode::from(2))
        );
    }

    #[test]
    fn script_mode_runs_a_file_with_params() {
        let s = tmp("script");
        let f = tmp("script-out");
        // The script path is $0 and the operands $1, $2, ...; the scratch
        // file travels as $2 because the test must not set env vars.
        std::fs::write(&s, "# a script\nprintf '%s:%s:%s' \"$0\" \"$1\" $# > $2\n").unwrap();
        let rc = cli_main(argv(&[s.to_str().unwrap(), "one", f.to_str().unwrap()]));
        assert_eq!(code(rc), code(ExitCode::SUCCESS));
        assert_eq!(read(&f), format!("{}:one:2", s.display()));
        let _ = std::fs::remove_file(&s);
    }

    #[test]
    fn empty_params_make_an_empty_count() {
        // Defensive: a Shell with no $0 still answers $#, $0..$9.
        let shell = Shell::new(vec![]);
        assert_eq!(shell.scope.get("#"), "0");
        assert_eq!(shell.scope.get("0"), "");
    }

    #[test]
    fn missing_script_is_127() {
        assert_eq!(
            code(cli_main(argv(&["/surely/not/a/script.mw-sh"]))),
            code(ExitCode::from(127))
        );
    }

    #[test]
    fn exit_codes_wrap_like_sh() {
        assert_eq!(code(exit_code(0)), code(ExitCode::from(0)));
        assert_eq!(code(exit_code(3)), code(ExitCode::from(3)));
        assert_eq!(code(exit_code(-1)), code(ExitCode::from(255)));
        assert_eq!(code(exit_code(256)), code(ExitCode::from(0)));
    }

    #[test]
    fn signal_statuses_read_as_128_plus() {
        // A process killed by a signal reports 128+sig like sh. ExitStatus
        // can be built from a raw wait status: 9 = SIGKILL.
        let st = std::process::ExitStatus::from_raw(9);
        assert_eq!(status_code(st), 137);
    }
}
