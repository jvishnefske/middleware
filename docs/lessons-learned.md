# Lessons learned: Linux nodes on the LAN

What bringing up posix-nodes on real machines taught (an x86 PC booted from
a USB stick, `rainier`, and a Raspberry Pi 4 from `sd-image-robot-pi`).
Each entry is the symptom, the cause, and what changed. design.md has the
rules (OS5b, OS5c, OS7); this page is how they were found.

## Being found on the LAN

**The host opens the firewall, not the node module.** A flashed Pi took a
DHCP address and answered ping, but `just discover lan` never listed it. TCP 22 was
refused at once (sshd off: no key provisioned), while TCP 7447 timed out:
the firewall dropped the Zenoh listener, the scouts (UDP 7446) and DNS-SD
(UDP 5353). `nix/posix-node.nix` leaves the firewall to the host;
`nix/x86-base.nix` opened it and `nix/robot-pi.nix` did not. The Pi image
now opens the same three ports, and `checks.robot-pi-eval` fails without
them. *Probe a silent node by timing a connect: refused = reachable, nothing
listening; a timeout = dropped.*

**Listening on all interfaces is not being scouted on all of them.** The
listener (`tcp/0.0.0.0:7447`) takes connections on every IPv4 interface,
but Zenoh joins the multicast scouting group only on the interfaces that
have an IPv4 address when the session opens (`scouting/multicast/interface:
"auto"`), and never again; DNS-SD carries the address of that moment. Wi-Fi
that comes up after Ethernet, a cable plugged in later, or a renumbered
lease was never scouted. `posix-node/src/ifaces.rs` watches the same set
and restarts the node (`Restart=always`) when it changes for 20 s;
interfaces without IPv4 (pod veths) do not count, nor do point-to-point
links or the container bridges in `MW_POSIX_NODE_IFACE_IGNORE`.

**The LAN side must not depend on the router.** With the firewall open the
Pi still did not show: its node exited ("Unable to connect to any of
tcp/127.0.0.1:17447") and systemd restarted it, over and over, before its
listener opened. An unprovisioned robot's Envoy has nothing behind it, and
the node treated its mesh runner ending as fatal. The runner is now
supervised and retried with backoff; the node serves the LAN meanwhile.
*Read the node's journal before the network: a crash loop looks like a
closed port from outside.*

**A node that boots from a stick takes a new DHCP address.** rainier came
back on .123, .124, .125, .126 across boots. Find it by MAC (`ip neigh`
after a ping sweep) or by `mwctl scout`, not by the last address.

## Updating a Linux root over Zenoh

**What a posix-node answers over Zenoh is its own list, not `gw/sys`.**
`mwctl os info` timed out although the node had an A/B root: per node, the
node served only the gateway's allowlist (at most 8 keys), forwarded in
1 KiB serial frames, and an OS chunk is 64 KiB. `sys/os/*` now goes
straight to the controller, as `sys/cert/*` does (#34).

**Exposing a write path over the network changes who can use it.** Trust on
first use was safe on the serial port; over Zenoh it would let anyone on
the LAN install and boot a root on an unclaimed node. Over the network an
unclaimed node now answers `sys/os/info` only (OS5b). A host with no serial
port is claimed over SSH: the key proposed over Zenoh, accepted as root on
the machine (OS5c, #36).

**A root CLI in a service-owned directory follows no links.** The SSH
accept runs as root in the node user's state directory: it reads with
`O_NOFOLLOW` and writes through an `O_EXCL` temporary file renamed into
place, and the accept names the whole key, not a 64-bit fingerprint, so a
proposal cannot be swapped between the operator's check and the pin.

**Long requests need long waits at every hop.** `mwctl`'s Zenoh link waited
a fixed 8 s for every query and ignored `--timeout`; the node's own wait
follows the query's deadline. A 3 GB root's `sys/os/commit` (the node
hashes the slot) committed, but its reply was lost. `sys/os/commit` now
waits up to 15 min on both sides. *When a request "fails" after a long
transfer, ask the device's state (`os info`) before retrying.*

**Signing is a separate step from publishing.** `mwctl os update` on a
claimed node needs the root-signed `Os` cert, and only `mw-release
publish` made one, onto the channel. `mw-release sign --out <cert>` writes
it to a file. The os controls (`os reboot|confirm|abort`) also needed
`--key` accepted over Zenoh.

## Working in this repository

**Format only what you touched.** `cargo fmt -p mwctl` rewrote ~135 places
in files nobody had changed; posix-node is clean. Check `git diff --stat`
after formatting, and run `rustfmt` on the changed files when a crate is
not.

**A full disk corrupts files quietly.** With the disk at 0 bytes free,
`cargo fmt` left `posix-node/tests/node.rs` empty and `--check` then passed
on the empty file. Check `df -h /` before large builds (an x86 slot image
is ~3 GB, a Pi SD image ~2 GB) and `wc -l` the files you edited after one.

**A nested build must not inherit the coverage instrumentation.** Under
`cargo llvm-cov`, every `payload-sim` test that shells out to a build of the
wasm payloads failed with `can't find crate for profiler_builtins`.
cargo-llvm-cov sets no `RUSTFLAGS` at all: it points `RUSTC_WRAPPER` at
itself and passes the flags and the crate names to instrument in
`__CARGO_LLVM_COV_RUSTC_WRAPPER_RUSTFLAGS` and `..._CRATE_NAMES`. `middleware`
is one of those names and the payload SDK depends on it by path, so the
nested cargo rebuilt it for `wasm32-unknown-unknown` with
`-C instrument-coverage` — a target with no profiler runtime.
`tools/payload-sim/tests/common::payload_build` builds every such child with
that whole family removed, and ci.yml pins the cargo-llvm-cov version so the
set of variables cannot change under us. *A spawned host binary of ours is
the opposite case: there `LLVM_PROFILE_FILE` must be kept, so the child's
profile joins the run.*

**A rebase merge makes merged branches look unmerged.** After auto-merge
(rebase), `git rev-list origin/main..<branch>` still counts the branch's
commits: they were rewritten. Compare trees (`git diff origin/main
<branch>`), not commit counts.
