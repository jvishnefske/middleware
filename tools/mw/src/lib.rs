//! `mw`: the middleware multicall binary.
//!
//! One executable carries every host program as an applet, dispatched by
//! subcommand or argv[0] ([`multicall`]): the services (`node`, `gateway`,
//! `wsgw`, the updates channel, `otel`, `robot`), the tools (`ctl` —
//! mwctl's whole device surface — `key`, `pki`, `release`, `update`,
//! `scraper`), the device lifecycle ([`fleet`]), a Zenoh router
//! ([`zenohd`]), and the cluster ops that used
//! to be this crate's whole job, now under `mw cluster` ([`cluster`]).
//!
//! The cluster ops build a service's binary and container image with nix,
//! load the image into the lab's k3s nodes, apply the manifests the binary
//! renders, show status and logs, delete what they applied, print a
//! request's trace from Tempo, provision Zenoh credentials and enroll
//! robots with the lab's SPIRE server.
//!
//! Functional core, imperative shell:
//!
//! * [`multicall`] — the applet table, argv[0] and subcommand dispatch,
//!   the root help.
//! * [`cluster`] — the cluster ops shell (parse, plan, print or execute).
//! * [`zenohd`] — `mw zenohd`: a router-mode Zenoh session in-process.
//! * [`sh`] — `mw sh`: the appliance's minimal shell (pure std, no unsafe).
//! * [`applets`] — the embedded uutils coreutils (`mw ls`, `mw cat`, …).
//! * [`fleet`] — `mw fleet`: discover the boards on USB, flash a first
//!   firmware through a ROM bootloader or a debug probe, claim or enrol.
//! * [`daemon`] — `mw daemon`: the home server, device bridge and software
//!   signer under one systemd unit.
//! * [`cli`] — pure argument parsing of the cluster ops into a
//!   [`cli::Cli`], and their help text.
//! * [`env`](mod@env) — the `MW_*` environment as a value ([`env::Env`]), read
//!   through a lookup function.
//! * [`plan`] — [`plan::plan`]: a command and an environment become typed
//!   [`plan::Step`]s with their exact argument vectors; every command's
//!   plan is unit tested.
//! * [`tempo`] — Tempo URLs, response parsing and the span-tree formatter.
//! * [`robot`] — the lab's `robot-join` output parser and the robot's
//!   enrollment files.
//! * [`zenoh`] — the Zenoh credential Secrets.
//! * [`exec`] — the shell: runs steps with `std::process::Command`
//!   (argument vectors, no shell), stops at the first failure.
//!
//! The binary (`src/main.rs`) hands argv to [`multicall::run`].
#![forbid(unsafe_code)]

pub mod applets;
pub mod cli;
pub mod cluster;
pub mod daemon;
pub mod env;
pub mod exec;
pub mod fleet;
pub mod multicall;
pub mod plan;
pub mod robot;
pub mod sh;
pub mod tempo;
pub mod zenoh;
pub mod zenohd;
