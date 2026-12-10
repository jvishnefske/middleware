//! The `/etc/mw-init.conf` parser: pure (text in, [`Config`] out), so the
//! policy is unit-testable without a filesystem.
//!
//! Format, one directive per line: `#` comments and blank lines are
//! ignored; everything else is `key=value`:
//!
//! * `run=<command line>` — repeatable; each is one supervised service.
//!   The words are split on whitespace (no quoting). A first word starting
//!   with `/` names a program to execute; anything else is a subcommand of
//!   the mw multicall binary itself, run as `/proc/self/exe <words>`.
//! * `respawn=always|never` — default `always`.
//! * `respawn_delay_ms=<u64>` — default 1000.
//!
//! When the file is missing or has no `run` lines, the default is one
//! service: `node` (the appliance's posix node applet).

/// Where `mw init` looks when `--config` is not given.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/mw-init.conf";

/// The default respawn delay, ms, when `respawn_delay_ms` is absent.
pub const DEFAULT_RESPAWN_DELAY_MS: u64 = 1000;

/// What to do when a supervised service exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Respawn {
    /// Restart it after the configured delay (with crash back-off).
    Always,
    /// Leave it down. With every service down, a non-PID-1 `mw init`
    /// exits with the last service's status; PID 1 keeps reaping orphans.
    Never,
}

/// One supervised service: the words of its `run=` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The command words. Never empty (the parser refuses an empty `run=`).
    pub words: Vec<String>,
}

impl Service {
    /// Whether the first word names a program (`/...`) rather than a
    /// subcommand of the mw binary itself.
    pub fn is_external(&self) -> bool {
        self.words[0].starts_with('/')
    }
}

/// A parsed `mw-init.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The services, in file order; never empty (default: one `node`).
    pub services: Vec<Service>,
    /// The respawn policy for every service.
    pub respawn: Respawn,
    /// Delay before a respawn, ms.
    pub respawn_delay_ms: u64,
}

impl Default for Config {
    /// The missing-file configuration: supervise `node` (as a subcommand
    /// of the mw binary), respawn always, 1 s delay.
    fn default() -> Self {
        Config {
            services: vec![Service {
                words: vec!["node".to_string()],
            }],
            respawn: Respawn::Always,
            respawn_delay_ms: DEFAULT_RESPAWN_DELAY_MS,
        }
    }
}

/// Parses the config text. Errors name the 1-based line: an unknown key,
/// a line without `=`, an empty `run=`, a bad `respawn=` value or a
/// non-numeric `respawn_delay_ms=` all refuse rather than guess.
pub fn parse(text: &str) -> Result<Config, String> {
    let mut services = Vec::new();
    let mut respawn = Respawn::Always;
    let mut respawn_delay_ms = DEFAULT_RESPAWN_DELAY_MS;
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let n = idx + 1;
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("line {n}: expected key=value, got {line:?}"));
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "run" => {
                let words: Vec<String> = value.split_whitespace().map(str::to_string).collect();
                if words.is_empty() {
                    return Err(format!("line {n}: run= needs a command"));
                }
                services.push(Service { words });
            }
            "respawn" => {
                respawn = match value {
                    "always" => Respawn::Always,
                    "never" => Respawn::Never,
                    other => {
                        return Err(format!(
                            "line {n}: respawn= takes always or never, got {other:?}"
                        ));
                    }
                };
            }
            "respawn_delay_ms" => {
                respawn_delay_ms = value
                    .parse()
                    .map_err(|e| format!("line {n}: respawn_delay_ms: {e}"))?;
            }
            other => return Err(format!("line {n}: unknown key {other:?}")),
        }
    }
    if services.is_empty() {
        services = Config::default().services;
    }
    Ok(Config {
        services,
        respawn,
        respawn_delay_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_is_the_default_config() {
        assert_eq!(parse("").unwrap(), Config::default());
        let d = Config::default();
        assert_eq!(d.services[0].words, ["node"]);
        assert!(!d.services[0].is_external());
        assert_eq!(d.respawn, Respawn::Always);
        assert_eq!(d.respawn_delay_ms, 1000);
    }

    #[test]
    fn comments_and_blanks_are_ignored() {
        let cfg = parse("# a comment\n\n   \n  # indented comment\n").unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn run_lines_accumulate_in_order() {
        let cfg = parse("run=/usr/bin/foo --bar baz\nrun=node --quiet\n").unwrap();
        assert_eq!(cfg.services.len(), 2);
        assert_eq!(cfg.services[0].words, ["/usr/bin/foo", "--bar", "baz"]);
        assert!(cfg.services[0].is_external());
        assert_eq!(cfg.services[1].words, ["node", "--quiet"]);
        assert!(!cfg.services[1].is_external());
    }

    #[test]
    fn keys_and_values_may_carry_whitespace() {
        let cfg = parse("  respawn = never \n respawn_delay_ms = 250\n").unwrap();
        assert_eq!(cfg.respawn, Respawn::Never);
        assert_eq!(cfg.respawn_delay_ms, 250);
        // No run lines: the default service still applies.
        assert_eq!(cfg.services, Config::default().services);
    }

    #[test]
    fn bad_lines_are_named_errors() {
        let err = parse("not a directive\n").unwrap_err();
        assert!(err.contains("line 1") && err.contains("key=value"), "{err}");
        let err = parse("# ok\nrun=\n").unwrap_err();
        assert!(err.contains("line 2") && err.contains("run="), "{err}");
        let err = parse("respawn=sometimes\n").unwrap_err();
        assert!(err.contains("always or never"), "{err}");
        let err = parse("respawn_delay_ms=soon\n").unwrap_err();
        assert!(err.contains("respawn_delay_ms"), "{err}");
        let err = parse("color=red\n").unwrap_err();
        assert!(
            err.contains("unknown key") && err.contains("color"),
            "{err}"
        );
    }

    #[test]
    fn run_value_with_only_spaces_is_refused() {
        let err = parse("run=   \n").unwrap_err();
        assert!(err.contains("needs a command"), "{err}");
    }
}
