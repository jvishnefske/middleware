# `esp-hal` and Xtensa toolchain upgrade path

Decision and migration record for bumping the pinned Xtensa Rust toolchain
(`1.97.0.0`, pinned in PR #114) to `1.100.0.0` alongside `esp-hal 1.3.0`, and
for keeping `xtensa-esp8266-none-elf` decoupled on its own `esp-8266` toolchain.

The bump is gated by green CI (ESP32, ESP32-S3, and both ESP32-C3 variants) and
a physical boot + smoke check on ESP32 and ESP32-S3 hardware.

## Current state (2027-01-01)

| Component | Current pin / version | Where |
|---|---|---|
| `espup` | `0.19.0` | `.github/workflows/release-main.yml`, `release.yml`, `ci-xtensa.yml` |
| `espflash` | `4.7.0` | `.github/workflows/release-main.yml`, `release.yml`, `ci-xtensa.yml` |
| Xtensa Rust (`esp-rs/rust-build`) | `1.100.0.0` (LLVM 22, `esp-22.1.4_20260825`) | `espup install --name esp-new ... --toolchain-version 1.100.0.0` |
| `esp-hal` | `~1.3.0` (`1.3.0` in `firmware/Cargo.lock`) | `firmware/Cargo.toml` |
| `esp-radio` | `1.0.0-rc.0` | `firmware/Cargo.toml` |
| `esp-rtos` | `0.5.0` | `firmware/Cargo.toml` |
| `esp-bootloader-esp-idf` | `0.7.0` (`unstable-hal`, `embedded-storage`) | `firmware/Cargo.toml` |
| `esp-alloc` / `esp-backtrace` / `esp-println` | `0.12.0` / `0.21.0` / `0.19.0` (deprecated `esp-storage` removed in favor of `esp_hal::flash::Flash` + `FlashRegion`) | `firmware/Cargo.toml` |
| `firmware/Cargo.toml` `rust-version` | `1.91` (kept for pure-core consumers `posix-node`, `firmware-rp`, and `firmware-esp8266` on `1.97.0.0`; chip builds enforce `1.100` via `esp-hal 1.3`) | `firmware/Cargo.toml`, `firmware/rust-toolchain.toml` |
| `firmware-esp8266` | `esp-8266` (`1.97.0.0`), `esp8266-hal 0.5.1`, `xtensa-lx 0.7`, `esptool==5.7.0` | `firmware-esp8266/Cargo.toml`, best-effort (`continue-on-error: true`) |

`firmware/Cargo.toml` builds `[profile.release]` with `lto = "fat"`,
`codegen-units = 1`, `opt-level = "s"`, and overrides
`[profile.{dev,release}.package.esp-hal]` to `opt-level = 2` (required by
`esp-hal 1.3.0` for `esp_hal::flash::Flash`).

## Why `1.100.0.0` broke `esp-hal 1.2.2`

When `esp-rs/rust-build` promoted `v1.100.0.0` (LLVM 22, `esp-22.1.4_20260825`)
to `releases/latest` on 2026-12-09, three independent issues hit this
repository:

1. **`global_asm!` emission order (`esp-rs/esp-hal#6497`, backported in `#6943`
   → `esp-hal 1.2.3`, 2026-11-26).** Starting in `rustc 1.99`
   (`rust-lang/rust@bf74b6c`), `global_asm!` blocks are emitted in mangled
   symbol order instead of source order. On `esp-hal 1.2.2`:
   - ESP32-S3 fails to link in `__pre_init` with
     `dangerous relocation: l32r: literal placed after use: (.literal+0x28)`
     (the exact failure documented in PR #114).
   - ESP32 links but `xtensa-lx-rt`'s split `Reset` assembly truncates after
     `.data` init, never setting `VECBASE` or calling `main`, so the board
     watchdog-resets in a loop (`esp-rs/rust#287`).
2. **Full-LTO `__post_init` literal placement (`esp-rs/esp-hal#6976`, merged
   2026-11-30 → `esp-hal 1.3.0`, 2026-12-08).** Under `lto = "fat"`,
   `esp-hal/src/soc/mod.rs` emitted `__post_init`'s literal table without
   `.pushsection .text` / `.popsection`, so crate concatenation could place the
   table in `.rwtext.literal` in RAM and fail link with
   `l32r: literal target out of range`. Commit `08477ab31b` (`#6976`) is **not**
   in `esp-hal 1.2.3` (which was tagged four days earlier); it ships in
   `esp-hal 1.3.0`.
3. **Removal of `xtensa-esp8266-none-elf` from `esp-rs/rust` `esp-1.100.0.0`.**
   `compiler/rustc_target/src/spec/targets/xtensa_esp8266_none_elf.rs` exists
   in tag `esp-1.97.0.0` (755 bytes) and is absent (HTTP 404) in tag
   `esp-1.100.0.0`.

## Upgrade path for `firmware/` (ESP32, ESP32-S3, ESP32-C3)

### Do not take an intermediate `esp-hal 1.2.3` + `1.100.0.0` step

`esp-hal 1.2.3` fixes `#6497` (`__pre_init` / `Reset`) but **does not contain
`#6976`**. Because `firmware/Cargo.toml` enables `lto = "fat"`, pairing `1.2.3`
with `1.100.0.0` remains vulnerable to dependency-order-sensitive full-LTO link
failures in `__post_init`. Keep the Xtensa pin at `1.97.0.0` for as long as
`firmware/` stays on `esp-hal 1.2.x`.

### Recommended path: coordinated bump to `esp-hal 1.3.0` + Xtensa `1.100.0.0`

`esp-hal 1.3.0` and `esp-radio 1.0.0-rc.0` both require **Rust 1.100.0+**
(`esp-rs/esp-hal#6864`), and `esp-hal 1.3.0` contains both `#6497` and `#6976`.
Stable Rust is already `1.100.1`, so ESP32-C3 (`stable`) already satisfies the
MSRV. The HAL crates and Xtensa toolchain must move together in one PR:

1. **Prerequisite:** merge PR #116 (`ci-xtensa.yml`) first so the upgrade PR is
   gated by ESP32 and ESP32-S3 Xtensa builds in PR CI rather than only
   post-merge.
2. **Crate versions (verified published on crates.io on 2026-12-20):**
   - `esp-hal`: `1.2.2` → `1.3.0`
   - `esp-radio`: `1.0.0-beta.1` → `1.0.0-rc.0` (drops Wi-Fi Aware/FTM by
     default, ~65 KB flash savings; `ESP_RADIO_CONFIG_WIFI_SOFTAP_SUPPORT=false`
     can save ~30 KB more if SoftAP is unused)
   - `esp-rtos`: `0.4.0` → `0.5.0`
   - `esp-bootloader-esp-idf`: `0.6.0` → `0.7.0`
   - `esp-alloc`: `0.11.0` → `0.12.0`
   - `esp-backtrace`: `0.20.0` → `0.21.0`
   - `esp-println`: `0.18.0` → `0.19.0`
   - `esp-storage`: removed (deprecated upstream in favor of
     `esp_hal::flash::Flash` + `esp-bootloader-esp-idf`'s `FlashRegion`)
   - `firmware/Cargo.toml`: keep `rust-version = "1.91"` for pure-core
     consumers (`posix-node`, `firmware-rp`, `firmware-esp8266`); chip builds
     enforce Rust `1.100` via `esp-hal 1.3`.
3. **Toolchain pin updates (ESP32 / ESP32-S3 only):**
   - Bump `--toolchain-version 1.97.0.0` → `1.100.0.0` (and cache keys) in
     `.github/workflows/ci-xtensa.yml`, `release-main.yml` (`esp32` job), and
     `release.yml` (`esp32` job).
   - Keep `espup@0.19.0` and `espflash@4.7.0` pinned (latest releases as of
     2026-12-20).
4. **Expected `firmware/src/shell/` migration points** (from the `esp-hal 1.3.0`
   and `esp-radio 1.0.0-rc.0` migration guides, checked against current imports):
   - **`firmware/src/shell/ledstrip.rs` (required):** RMT unstable API was
     rewritten in `esp-hal 1.3.0`. Replace `Rmt::new` /
     `TxChannelConfig::default().with_clk_divider(1)` /
     `rmt.channel0.configure_tx(&config)` with `rmt.tx_channel(...)` and
     `TxConfig::default().with_tick_rate(...)`; update
     `self.channel.reborrow().transmit(frame)` to the new `&mut self`
     `channel.transmit(&data)?` API.
   - **`firmware/src/shell/radio.rs` (verify):** `esp-radio 1.0.0-rc.0` changes
     `ControllerConfig::country_info` default from `"CN"` to `"01"` (world safe
     mode with 802.11d). `firmware/src/radio.rs` uses fixed `CHANNEL = 1`, which
     is allowed in every regulatory domain, so no channel break is expected, but
     confirm `WifiController::new` (`WifiError::InUse`) and the new default
     32/32 queue sizes fit within `Profile::radio_heap`.
   - **`firmware/src/shell/camera.rs` and `firmware/src/shell/spi.rs`
     (low risk):** neither uses the removed `DmaPriority::set_priority` or
     `new_with_config` APIs; verify `DmaRxStreamBuf::new`, `DmaRxBuf`, and
     `DmaTxBuf` still compile cleanly.
   - **`opt-level = 2` for `esp-hal` (required):** `esp_hal::flash::Flash`'s
     `with_caches_suspended()` (`#[ram(unstable(checked))]`) requires building
     `esp-hal` at `opt-level` 2 or 3 in every profile (`esp-hal/src/lib.rs`,
     `esp_hal_checks.x`). At `opt-level = "s"` or `"z"`, GNU ld (used for
     ESP32 and ESP32-S3) catches only some forbidden flash references, so the
     link can pass and the chip lock up at run time. `firmware/Cargo.toml`
     therefore sets `[profile.dev.package.esp-hal]` and
     `[profile.release.package.esp-hal]` to `opt-level = 2`.
5. **Mandatory verification gate before merging the upgrade PR:**
   - Green PR CI on `ESP32 and ESP32-S3 base firmware (Xtensa)`, both
     `ESP32-C3 base firmware` variants (`default` and `wasm-micro`),
     `firmware/` host unit tests (`cargo test --lib`), and
     `firmware-esp8266/` host unit tests & clippy.
   - **Physical boot + smoke test on both an ESP32 and an ESP32-S3 board**
     (`mwctl info`, flash read/write, LED strip RMT transmit, and ESP-NOW
     smoke). Because `esp-rs/rust#287` proved a link-green Xtensa image can
     still fail at `Reset`, CI link success alone is not sufficient.

## Decided (owner, 2026-12-21): option 1, decouple the ESP8266 toolchain

`firmware-esp8266/` builds with its own rustup toolchain `esp-8266` (`espup`
`1.97.0.0`, override with `ESP8266_TOOLCHAIN`), and the two `esp8266` release
jobs install that toolchain independently so the ESP32/ESP32-S3 jobs move to
`1.100.0.0` without affecting ESP8266.

- **CI verification:** `ESP8266 image (best effort)` on `esp-8266` @ `1.97.0.0`
  passed 6 consecutive `release-main.yml` runs after PR #122
  (`50819814857`–`52086416964`, ~2m 12s – 2m 57s each), and `.github/workflows/ci.yml`
  runs the `firmware-esp8266` pure-core host tests and clippy on PRs with no
  Xtensa toolchain cost.
- **MSRV guardrail:** because `firmware-esp8266` compiles pure-core `middleware`
  and `esp-base` (`default-features = false, features = ["trust"]`) under
  `esp-8266` (`rustc 1.97.0`), both pure cores must remain compatible with
  Rust `1.97.0`. Raising pure-core MSRV past `1.97` is the trigger to revisit
  Option 3 (freeze or retire ESP8266).

## Decision (was open): `xtensa-esp8266-none-elf` (`firmware-esp8266/`)

Because `esp-1.100.0.0` dropped the built-in `xtensa-esp8266-none-elf` target
spec, upgrading ESP32/ESP32-S3 to `1.100.0.0` requires choosing how to handle
`firmware-esp8266/` (which is a standalone crate on `esp8266-hal 0.5.1`, marked
best-effort in release workflows, with working ESP8266EX hardware coverage in
`design.md` E7–E13 and E26):

| Option | Summary | Trade-offs |
|---|---|---|
| **1. Decouple the ESP8266 toolchain pin (recommended if ESP8266 remains active)** | Keep the `esp8266` jobs in `release-main.yml` and `release.yml` pinned to `--toolchain-version 1.97.0.0` while `esp32` moves to `1.100.0.0`. Add an `ESP8266_TOOLCHAIN` env override in `firmware-esp8266/build.sh` (defaulting to `esp-new` or a separate `esp-8266` name) so local developers can keep both toolchains installed side-by-side. | Zero risk to `firmware-esp8266`, preserves working `esp8266.bin` releases, trivial CI diff. Freezes ESP8266 on `1.97.0.0` (acceptable because `esp8266-hal 0.5.1` is itself maintenance-only). |
| **2. Custom target JSON on `1.100.0.0`** | Commit a `xtensa-esp8266-none-elf.json` derived from `esp-1.97.0.0`'s 755-byte `xtensa_esp8266_none_elf.rs` (`cpu: "esp8266"`, `+forced-atomics`, `max_atomic_width: 32`, linker `xtensa-lx106-elf-gcc`) and build with `-Zjson-target-spec`. | Keeps a single Xtensa toolchain version, but custom JSON target specs break across rustc schema updates and LLVM 22 `lx106` codegen would need hardware re-verification. |
| **3. Freeze or retire ESP8266 release builds** | Remove the `esp8266` job from `release-main.yml`/`release.yml` (either freezing the last known-good binary or retiring ESP8266 support). | Lowest ongoing CI/tooling cost, but drops an already-implemented target; product decision for the owner. |

## What was not verified yet

- **Physical boot + smoke tests on ESP32 and ESP32-S3 hardware** (`mwctl info`,
  flash read/write, LED strip RMT transmit, ESP-NOW): CI builds and host tests
  are green, but no ESP32 or ESP32-S3 boards are currently attached to the test
  host USB. These hardware checks remain required before merging PR #134.
- `xtensa-esp8266-none-elf` custom JSON target compilation under `1.100.0.0`
  (Option 2) was not attempted because Option 1 was chosen and verified.
