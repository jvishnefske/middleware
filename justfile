set positional-arguments

# The payload signer, named once (mwctl's THE SIGNER, `mwctl signer`):
# MW_SIGNER, pkcs11:<LABEL> or a key file. MW_HIL_PKCS11 and MW_HIL_KEY are
# deprecated names for it, used only when MW_SIGNER is unset; with none of the
# three, mwctl reads `signer` in ~/.config/mwctl/config.toml.
export MW_SIGNER := if env("MW_SIGNER", "") != "" { env("MW_SIGNER") } else if env("MW_HIL_PKCS11", "") != "" { "pkcs11:" + env("MW_HIL_PKCS11") } else if env("MW_HIL_KEY", "") != "" { "file:" + env("MW_HIL_KEY") } else { "" }

# Eight commands; `just --list` shows them. Each takes its first argument as a
# subcommand and prints its usage for one it does not know. Three of them are
# the steps a board goes through, and `just` alone prints those first:
# discover, provision, push. Each ends by printing the next command for each
# board (tests/hil/boards.py next_step), index filled in.
#
#   just discover [lan|usb] [seconds]     the boards, numbered (USB, LAN, or both)
#   just provision [index]                install the current firmware where needed
#     just provision boot [index]           type `boot` at a KD240 stopped at U-Boot
#     just provision udev                   udev rules for the boards (sudo)
#     just provision wasm [--no-xtensa]     check the wasm-host backends build
#     just provision build <chip> [variant] build one chip's base firmware
#     just provision erase <index>          remove a board's pinned key
#     just provision os <image> <cert> <version>   a Linux root onto the KD240
#     just provision check [pytest args]    the hardware-in-the-loop tests
#     just provision image                  the robot's Raspberry Pi SD image
#     just provision x86 <target> [--reboot]   the x86_64 node onto a USB stick
#     just provision stm32 <probe>          a BTT EBB42 over an SWD probe (VID:PID[:SERIAL])
#     just provision stm32-dfu              a BTT EBB42 through its ROM's USB DFU
#     just provision flash [index] [--chip <chip>] [--build] [--all] [--dry-run]
#                                           first firmware through whatever USB shows:
#                                           a ROM bootloader (BOOTSEL, ESP ROM, STM32
#                                           DFU) or a debug probe (SWD)
#   just remote [auth <issuer-url>] [admin <url>] [router <tls/host:port>] [tls <dir>] [clear]
#   just push lan <file> [index]          a payload or firmware to a discovered board
#     just push lan hello [index]           the built-in test payload, no file needed
#   just push remote <file> <node>        the same through the mesh router, over mTLS
#   just auth [login [--short]|status|token|logout]    the operator's sign-in
#   just demo [all|up|provision|verify|down|updates]
#   just key [--help]                     keys in an HSM or PKCS#11 token (mw-key)
#   just hooks                            install opt-in git hooks (core.hooksPath)
#
# No server is built in. MW_AUTH_ISSUER, MW_ADMIN_URL, MW_ZENOH_ROUTER and
# MW_ZENOH_TLS_DIR come from the environment, else from the file `just remote`
# writes (~/.config/mwctl/remote.env), else the command that needs one stops
# and names it (tests/hil/remote.py).
#
# Signing: MW_SIGNER (pkcs11:<LABEL> or a key file), else `signer` in
# ~/.config/mwctl/config.toml; `mwctl signer` prints the one in effect.
# MW_HIL_PKCS11 and MW_HIL_KEY still work when MW_SIGNER is unset (deprecated;
# the token wins when both are set).
#
# Waits, each a default the environment overrides: the scan window 1 s (the
# `seconds` argument), one request 300 ms (MW_USB_TIMEOUT_MS on a serial port,
# MW_NET_TIMEOUT_MS over UDP or Zenoh), a KD240 that is still booting not
# waited for (MW_HIL_KD240_WAIT_S), BOOTSEL held by a person 30 s
# (MW_HIL_BOOTSEL_WAIT_S). The waits for a board to come back after an
# install or an erase are not shortened.
#
# One mwctl serves every recipe (tests/hil/boards.py, MWCTL_FEATURES); MWCTL
# names a binary to use instead of building it.

# The three steps (tests/hil/boards.py STEPS), then every recipe.
[private]
default:
    @python3 tests/hil/boards.py steps
    @echo
    @just --list

# USB: sysfs, then each board's sys/info. LAN: Zenoh scouting (`mwctl scout`,
# UDP 224.0.0.224:7446) and DNS-SD (_mw-node._tcp) for `seconds` [1], and the
# boards MW_HIL_LAN names. What a scan cannot see is listed in
# tests/hil/discover.py.
[doc("List the boards, numbered, each with its next step: just discover [lan|usb] [seconds]. No argument = USB and LAN; the index is the one provision and push take")]
[no-exit-message]
discover *args:
    @python3 tests/hil/discover.py "$@"

# The current base firmware through each board's bootloader (ESP ROM, RP
# BOOTSEL or A/B partitions, the RT1050's HyperFlash bootloader); a Linux
# board gets its mesh identity instead. Never fuses or OTP (design.md
# NF1-NF4). Claimed boards sign with MW_SIGNER (or mwctl's config.toml).
# Arguments that start with -- go to tests/hil/provision.py (--build, --all,
# --no-lan, --no-mdns, --env-only, --enroll-lan, --mwctl, --scout-seconds).
[doc("Install the current firmware on every board that needs it, or on board [index]. Subcommands: flash [index] [--chip <chip>] [--build] [--all] [--dry-run] | boot [index] | udev | wasm [--no-xtensa] | build <chip> [variant] | erase <index> | os <image> <cert> <version> | check [pytest args] | image | x86 <target> [--reboot] | stm32 <probe> | stm32-dfu")]
[no-exit-message]
provision *args:
    #!/usr/bin/env bash
    set -euo pipefail
    sub="${1:-}"
    case "$sub" in
      ""|-*) exec python3 tests/hil/provision.py "$@" ;;
      flash) shift; exec python3 tests/hil/flash.py "$@" ;;
      boot) shift; [[ $# -le 1 ]] && exec python3 tests/hil/boards.py boot "$@" ;;
      udev) shift; [[ $# -eq 0 ]] && exec just _udev ;;
      wasm) shift; exec scripts/check-wasm-backends.sh "$@" ;;
      build) shift; [[ $# -le 3 ]] && exec just _build "$@" ;;
      erase) shift; exec python3 tests/hil/unprovision.py "$@" ;;
      os) shift; [[ $# -eq 3 ]] && exec python3 tests/hil/os_update.py "$@" ;;
      check) shift; exec python3 -m pytest tests/hil "$@" ;;
      image) shift; [[ $# -eq 0 ]] && exec nix build .#sd-image-robot-pi --print-out-paths ;;
      x86) shift; [[ $# -ge 1 ]] && exec just _x86 "$@" ;;
      stm32) shift; [[ $# -eq 1 ]] && exec just _install-stm32 "$@" ;;
      stm32-dfu) shift; [[ $# -eq 0 ]] && exec just _install-stm32-dfu ;;
      *) [[ "$sub" =~ ^[0-9]+$ ]] && exec python3 tests/hil/provision.py "$@" ;;
    esac
    echo "usage: just provision [index] | flash [index] [--chip <chip>] [--build] [--all] [--dry-run] | boot [index] | udev | wasm [--no-xtensa] | build <chip> [variant] | erase <index> | os <image> <cert> <version> | check [pytest args] | image | x86 <target> [--reboot] | stm32 <probe> | stm32-dfu" >&2
    exit 2

[doc("Store the remote servers (~/.config/mwctl/remote.env, 0600): just remote [auth <issuer-url>] [admin <url>] [router <tls/host:port>] [tls <dir>] [clear]. No argument prints what is in effect and from where; the environment wins over the file")]
[no-exit-message]
remote *args:
    @python3 tests/hil/remote.py "$@"

# A .wasm file is a payload (mwctl upload --start); a .uf2, .bin or .slot
# file is a firmware image (mwctl fw update). `lan`: a board `just discover`
# lists, by its index (none needed when there is one board). `remote`: node
# <node> through MW_ZENOH_ROUTER with the certificate in MW_ZENOH_TLS_DIR.
[doc("Send a payload (.wasm) or a firmware image to a board, signed with MW_SIGNER: just push lan <file>|hello [index] (hello = the built-in test payload) | just push remote <file> <node> (through MW_ZENOH_ROUTER, mTLS)")]
[no-exit-message]
push *args:
    @python3 tests/hil/push.py "$@"

# Keys in a PKCS#11 token (HSM, TPM 2.0, smart card, SoftHSM2) through
# tools/mw-key, whose operations follow WebCrypto's SubtleCrypto: list,
# generate, derive, import, export, wrap, unwrap, encrypt, decrypt, sign,
# verify, delete, init-token. Module, token and PIN come from PKCS11_MODULE,
# PKCS11_TOKEN, PKCS11_PIN (environment or ~/.env), never the command line.
[doc("Manage keys in an HSM or PKCS#11 token, WebCrypto-style: just key --help")]
key *args:
    cargo run -q -p mw-key -- "$@"

[doc("Sign in to MW_AUTH_ISSUER (mwctl auth): just auth [login|status|token|logout]; default login")]
[no-exit-message]
auth action="login" flag="":
    #!/usr/bin/env bash
    set -euo pipefail
    usage="usage: just auth [login [--short]|status|token|logout]"
    case "$1" in
      login|status|token|logout) ;;
      *) echo "$usage" >&2; exit 2 ;;
    esac
    # A plain login asks for an offline session (README: a sign-in that
    # lasts); --short asks for the browser-length one instead. --offline is
    # the old name for today's default and still taken. Both belong to login
    # alone, since that is where the session is chosen.
    case "${2:-}" in
      "") ;;
      --short|--offline) [ "$1" = login ] || { echo "just auth: $2 applies to login only" >&2; exit 2; } ;;
      *) echo "$usage" >&2; exit 2 ;;
    esac
    remote="$(just _remote-env MW_AUTH_ISSUER)"
    eval "$remote"
    mwctl="$(python3 tests/hil/boards.py)"
    exec "$mwctl" auth "$1" ${2:+"$2"}

# The end-to-end demo (docs/demo.md): a root of trust on a SoftHSM token, an
# mTLS Zenoh hub, an OAuth login, and a QEMU client (the x86_64 base image)
# provisioned over the network and then on the hub with its own certificate.
# Needs docker, softhsm2, openssl, nix (for the VM) and, for speed, /dev/kvm.
# up, provision, verify and down are its steps one at a time (status says
# what is up). `updates` is the updates channel on this machine (design.md
# UP; podman, socat): publish, install, re-publish, refuse a forgery.
[doc("The end-to-end demo (docs/demo.md): just demo [all|up|provision|verify|down|updates]; default all. updates = the updates channel demo")]
[no-exit-message]
demo step="all":
    #!/usr/bin/env bash
    set -euo pipefail
    case "$1" in
      all|up|provision|verify|down|status) exec scripts/demo/demo.sh "$1" ;;
      updates) exec scripts/updates-demo.sh ;;
      *) echo "usage: just demo [all|up|provision|verify|down|updates]" >&2; exit 2 ;;
    esac

[doc("Install the repo's opt-in git hooks (sets core.hooksPath to .githooks)")]
hooks:
    git config core.hooksPath .githooks

# ---- private: reached only through the six commands above.

# `export NAME='value'` lines for the remote-server variables named (each
# from the environment, else remote.env; an unset one is an error). The
# values are quoted: eval the output, never the file.
[no-exit-message]
_remote-env *names:
    @python3 tests/hil/remote.py --export "$@"

# udev rule for the RP boards (BOOTSEL 2e8a:0003 RP2040, 2e8a:000f RP2350,
# and rp-base 2e8a:0009), the ESP USB-JTAG, the STM32 ROM's DFU and the KD240
# console: group plugdev, read-write, so picotool, espflash and dfu-util
# work without sudo. The debug probes have probe-rs's own rules.
_udev:
    printf '%s\n' \
      'SUBSYSTEM=="usb", ATTR{idVendor}=="2e8a", ATTR{idProduct}=="0003", MODE="0660", GROUP="plugdev", TAG+="uaccess"' \
      'SUBSYSTEM=="usb", ATTR{idVendor}=="2e8a", ATTR{idProduct}=="000f", MODE="0660", GROUP="plugdev", TAG+="uaccess"' \
      'SUBSYSTEM=="usb", ATTR{idVendor}=="2e8a", ATTR{idProduct}=="0009", MODE="0660", GROUP="plugdev", TAG+="uaccess"' \
      'SUBSYSTEM=="usb", ATTR{idVendor}=="303a", ATTR{idProduct}=="1001", MODE="0660", GROUP="plugdev", TAG+="uaccess"' \
      'SUBSYSTEM=="usb", ATTR{idVendor}=="0483", ATTR{idProduct}=="df11", MODE="0660", GROUP="plugdev", TAG+="uaccess"' \
      'SUBSYSTEM=="usb", ATTR{idVendor}=="0403", ATTR{idProduct}=="6011", ATTR{product}=="KD Carrier Card", MODE="0660", GROUP="plugdev", TAG+="uaccess"' \
      | sudo tee /etc/udev/rules.d/60-middleware-boards.rules
    sudo udevadm control --reload-rules
    sudo udevadm trigger --subsystem-match=usb

# The base firmware for one chip or platform; no argument lists them.
_build chip="" variant="" target="":
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{chip}}" in
      "")
        cat <<'EOF'
    Chips and platforms for `just provision build <name> [variant]`:
      update k240 <device>    load a KD240 bundle (KRIA_BUNDLE, built by the lathe) into an A/B card
      esp32 esp32s3 esp32c3   MCU, firmware/build.sh
      esp8266                 MCU, firmware-esp8266/build.sh
      rp2040 rp2350           MCU, firmware-rp/build.sh
      rt1050 imxrt1052        MCU, firmware-imxrt/build.sh app; variant image = the
                              bootloader, the app and the SWD flasher (provision flash)
      nrf52833                MCU, firmware-nrf52 (cargo)
      stm32g0b1               MCU, firmware-stm32 (cargo; BTT EBB42 CAN)
      pi64                    Raspberry Pi, 64-bit (aarch64): mw-posix-node
      pi32                    Raspberry Pi, 32-bit: not supported (no armv7 target)
    EOF
        ;;
      update)
        # Loads a bundle the board's owner built (KRIA_BUNDLE: a directory with
        # bundle.json, rootfs.squashfs, Image, initrd, dtb and cmdline) into the
        # inactive slot of a KD240 A/B card on a USB reader (scripts/kria-update.py).
        # Middleware builds no board image: that is the board repository's job.
        case "{{variant}}" in
          k240) ;;
          *) echo "provision build: update takes k240 (the KD240 card), not {{variant}}" >&2; exit 2 ;;
        esac
        if [[ -z "{{target}}" ]]; then
          echo "provision build: update k240 failed: no device given, so there is no card to write. Usage: just provision build update k240 /dev/sdX" >&2; exit 2
        fi
        if [[ -z "${KRIA_BUNDLE:-}" ]]; then
          echo "provision build: update k240 failed: KRIA_BUNDLE is not set, so there is no bundle to load. The bundle is built by the board's repository (the lathe: cd kd240 && just bundle); set KRIA_BUNDLE to its directory, or run that repository's 'just update <device>'." >&2; exit 2
        fi
        python3 scripts/kria-update.py "{{target}}" "$KRIA_BUNDLE" --write
        ;;
      esp32|esp32s3|esp32c3) firmware/build.sh {{chip}} ;;
      esp8266) firmware-esp8266/build.sh ;;
      rp2040|rp2350) firmware-rp/build.sh {{chip}} ;;
      rt1050|imxrt1052)
        case "{{variant}}" in
          "") firmware-imxrt/build.sh app ;;
          image) firmware-imxrt/build.sh image; (cd firmware-imxrt/flasher && cargo build --release) ;;
          *) echo "provision build: {{chip}} variant must be image or empty, not {{variant}}" >&2; exit 2 ;;
        esac
        ;;
      nrf52833) (cd firmware-nrf52 && cargo build --release) ;;
      stm32g0b1) (cd firmware-stm32 && cargo build --release) ;;
      pi64)
        case "{{variant}}" in
          "") nix build .#mw-posix-node-aarch64 --print-out-paths ;;
          sd) nix build .#sd-image-robot-pi --print-out-paths ;;
          *) echo "provision build: pi64 variant must be sd or empty, not {{variant}}" >&2; exit 2 ;;
        esac
        ;;
      pi32) echo "provision build: pi32 is not supported: this repo builds only aarch64 Linux (pi64)" >&2; exit 2 ;;
      *) echo "provision build: unknown chip {{chip}} (run just provision build for the list)" >&2; exit 2 ;;
    esac

# The generic x86_64 middleware node (the nixos repo's hosts/mw-x86-usb.nix:
# mw-posix-node on the LAN, the node's own key and CSR, the TPM when there is
# one) onto the USB stick of a machine running from it, over SSH
# (target: user@host). The machine keeps its own system: the new one is a
# second boot entry, tried once.
_x86 target *flags:
    #!/usr/bin/env bash
    set -euo pipefail
    nixos="${MW_NIXOS_REPO:-$HOME/build/nixos}"
    [[ -x "$nixos/scripts/mw-x86-deploy.sh" ]] || { echo "!!! no $nixos/scripts/mw-x86-deploy.sh: set MW_NIXOS_REPO" >&2; exit 1; }
    snap=$(scripts/mw-snapshot.sh "${TMPDIR:-/tmp}/mw-snapshot-$USER")
    MW_SRC="$snap" "$nixos/scripts/mw-x86-deploy.sh" {{flags}} {{target}}

# ---- the installers: called by tests/hil/boards.py (install_command).

# An ESP32/ESP32-S3/ESP32-C3 through its ROM (espflash).
_install-esp chip port:
    #!/usr/bin/env bash
    set -euo pipefail
    case "{{chip}}" in
      esp32) t=xtensa-esp32-none-elf ;;
      esp32s3) t=xtensa-esp32s3-none-elf ;;
      esp32c3) t=riscv32imc-unknown-none-elf ;;
      *) echo "_install-esp: not an ESP32 chip: {{chip}}" >&2; exit 2 ;;
    esac
    espflash flash --chip {{chip}} --port {{port}} --non-interactive --skip-update-check \
      --partition-table firmware/partitions.csv firmware/target/$t/release/esp-base
    # The ROM prints its boot mode after the reset; DOWNLOAD means IO0 was low.
    python3 tests/hil/esp_boot.py {{port}}

# An ESP8266 through its ROM (esptool).
_install-esp8266 port:
    PORT={{port}} firmware-esp8266/flash.sh

# A Pico (RP2040) through BOOTSEL (picotool; forces BOOTSEL).
_install-rp2040 serial="":
    #!/usr/bin/env bash
    set -euo pipefail
    serial="$1"
    if [[ -n "$serial" && ! "$serial" =~ ^[0-9A-Za-z]{1,64}$ ]]; then echo "!!! serial $serial: expected 1-64 letters or digits" >&2; exit 1; fi
    if lsusb -d 2e8a:0003 >/dev/null 2>&1; then just _usb-writable 2e8a:0003; fi
    ser=(); [[ -n "$serial" ]] && ser=(--ser "$serial")
    picotool load -x -f "${ser[@]}" firmware-rp/target/thumbv6m-none-eabi/release/rp-base-rp2040.uf2

# A Pico 2 running rp-base with A/B partitions takes the update image over
# the protocol (`mwctl fw update`, port "-" when it sits in BOOTSEL);
# otherwise the factory image (partition table + slot A) goes in through
# BOOTSEL, which picotool enters with the firmware's USB reset request.
_install-rp2350 port="-" serial="":
    #!/usr/bin/env bash
    set -euo pipefail
    port="$1"; serial="$2"
    if [[ -n "$serial" && ! "$serial" =~ ^[0-9A-Za-z]{1,64}$ ]]; then echo "!!! serial $serial: expected 1-64 letters or digits" >&2; exit 1; fi
    out=firmware-rp/target/thumbv8m.main-none-eabihf/release
    mwctl="${MWCTL:-target/release/mwctl}"
    ser=(); [[ -n "$serial" ]] && ser=(--ser "$serial")
    # A person holding a button: seconds (BOOTSEL_WAIT is the older name).
    wait="${MW_HIL_BOOTSEL_WAIT_S:-${BOOTSEL_WAIT:-30}}"
    update="$(ls -t $out/rp-base-rp2350-*-update.uf2 | head -1)"
    factory="$(ls -t $out/rp-base-rp2350-*-factory.uf2 | head -1)"
    if [[ "$port" != "-" ]] && "$mwctl" --port "$port" --timeout "${MW_USB_TIMEOUT_MS:-300}" fw info >/dev/null 2>&1; then
      # Signed by MW_SIGNER (exported above) or mwctl's config.toml.
      exec "$mwctl" --port "$port" --timeout "${MW_USB_TIMEOUT_MS:-300}" fw update "$update"
    fi
    if ! lsusb -d 2e8a:000f >/dev/null 2>&1; then
      echo "no A/B firmware answering on $port: factory image through BOOTSEL"
      picotool load -x -f "${ser[@]}" "$factory" 2>/dev/null && exit 0
      # rp-base has no USB reset interface, so BOOTSEL needs the button.
      echo ">>> hold BOOTSEL on the Pico 2 and replug its USB (waiting $wait s)"
      for _ in $(seq "$wait"); do
        lsusb -d 2e8a:000f >/dev/null 2>&1 && break
        sleep 1
      done
      if ! lsusb -d 2e8a:000f >/dev/null 2>&1; then
        echo "!!! no Pico 2 in BOOTSEL appeared: hold BOOTSEL while plugging in USB, then rerun" >&2
        exit 1
      fi
      sleep 1
    fi
    just _usb-writable 2e8a:000f
    picotool load -x "$factory"

# The RT1050-EVKB (mwctl fw update).
_install-rt1050 port slot="":
    #!/usr/bin/env bash
    set -euo pipefail
    port="$1"; slot="$2"
    mwctl="${MWCTL:-target/release/mwctl}"
    slot="${slot:-${MW_HIL_RT_SLOT:-$(ls -t firmware-imxrt/target/thumbv7em-none-eabihf/release/imxrt-base-*.slot | head -1)}}"
    # Signed by MW_SIGNER (exported above) or mwctl's config.toml.
    "$mwctl" --port "$port" --timeout "${MW_USB_TIMEOUT_MS:-300}" fw update "$slot"

# The RT1050-EVKB from nothing, over SWD through its on-board J-Link
# (serial): the bootloader at 0x0 and the firmware in slot A, each read
# back (firmware-imxrt/tools/flash.py). Nothing else is erased: the update
# record, the pinned key and the payload stay as they are.
_flash-rt1050 serial:
    #!/usr/bin/env bash
    set -euo pipefail
    serial="$1"
    if [[ ! "$serial" =~ ^[0-9A-Za-z]{1,64}$ ]]; then echo "!!! probe serial $serial: expected 1-64 letters or digits" >&2; exit 1; fi
    out=firmware-imxrt/target/thumbv7em-none-eabihf/release
    boot=$out/imxrt-boot.bin
    slot="${MW_HIL_RT_SLOT:-$(ls -t $out/imxrt-base-*.slot 2>/dev/null | head -1)}"
    flasher=firmware-imxrt/flasher/target/thumbv7em-none-eabihf/release/imxrt-flasher
    for f in "$boot" "$slot" "$flasher"; do
      if [[ -z "$f" || ! -f "$f" ]]; then echo "!!! ${f:-the slot image} not built: run just provision build rt1050 image" >&2; exit 1; fi
    done
    # probe-rs cannot reset this board through its J-Link; SEGGER's GDB
    # server can, so it is used when it is installed.
    if [[ -z "${IMXRT_GDB:-}" ]] && command -v JLinkGDBServerCLExe >/dev/null; then export IMXRT_GDB=jlink; fi
    export IMXRT_PROBE="1366:0105:$serial" IMXRT_JLINK_SN="$serial"
    export IMXRT_VCOM="${IMXRT_VCOM:-/dev/serial/by-id/usb-SEGGER_J-Link_${serial}-if00}"
    python3 -I firmware-imxrt/tools/flash.py --flasher "$flasher" "0x0:$boot" "0x400000:$slot"

# An nRF52833 over SWD: the micro:bit v2's own DAPLink (the default id), or
# another probe wired to one (id = its VID:PID).
_install-nrf52 probe_serial id="0d28:0204":
    #!/usr/bin/env bash
    set -euo pipefail
    probe_serial="$1"; id="$2"
    if [[ ! "$id" =~ ^[0-9a-fA-F]{4}:[0-9a-fA-F]{4}$ ]]; then echo "!!! probe id $id: expected VID:PID" >&2; exit 1; fi
    if [[ "$id" == 0d28:0204 || -n "$probe_serial" ]] && [[ ! "$probe_serial" =~ ^[0-9A-Za-z]{1,64}$ ]]; then echo "!!! probe serial $probe_serial: expected 1-64 letters or digits" >&2; exit 1; fi
    elf=firmware-nrf52/target/thumbv7em-none-eabihf/release/firmware-nrf52
    if [[ ! -f "$elf" ]]; then echo "!!! $elf not built: run just provision build nrf52833" >&2; exit 1; fi
    # Only flash and RAM may be written. A section at 0x1000_0000 or above is
    # UICR/FICR/OTP-class memory: refuse it (design.md NF1-NF4).
    chk='{ for (i=1;i<=NF;i++) if ($i ~ /^[0-9a-fA-F]{8}$/) { if ($i ~ /^1[0-9a-fA-F]{7}$/) bad=1; break } } END { exit !bad }'
    if readelf -SW "$elf" | grep -E '^ *\[' | awk "$chk"; then
      echo "!!! $elf has a section at 0x10000000 or above (UICR/FICR): refusing to flash" >&2; exit 1
    fi
    probe="$id${probe_serial:+:$probe_serial}"
    probe-rs download --probe "$probe" --chip nRF52833_xxAA --binary-format elf "$elf"
    probe-rs reset --probe "$probe" --chip nRF52833_xxAA

# Fails, saying what to run, when the USB device VID:PID is not writable
# by this user (picotool then reports only "unable to connect").
_usb-writable id:
    #!/usr/bin/env bash
    set -euo pipefail
    read -r bus dev < <(lsusb -d {{id}} | awk '{print $2, substr($4,1,3); exit}')
    node=/dev/bus/usb/$bus/$dev
    if [[ ! -w $node ]]; then
      echo "!!! $node ({{id}}) is not writable by $USER: picotool cannot open it." >&2
      echo "!!! fix once: just provision udev (sudo; then unplug and replug the board)" >&2
      exit 1
    fi

# The BTT EBB42 (STM32G0B1) over an SWD probe (probe-rs selector
# VID:PID[:SERIAL]): just provision stm32 <probe>.
_install-stm32 probe:
    #!/usr/bin/env bash
    set -euo pipefail
    probe="$1"
    if [[ ! "$probe" =~ ^[0-9a-fA-F]{4}:[0-9a-fA-F]{4}(:[0-9A-Za-z]{1,64})?$ ]]; then echo "!!! probe $probe: expected VID:PID[:SERIAL]" >&2; exit 1; fi
    elf=firmware-stm32/target/thumbv6m-none-eabi/release/stm32-base
    if [[ ! -f "$elf" ]]; then echo "!!! $elf not built: run just provision build stm32g0b1" >&2; exit 1; fi
    # Only flash (0x0800_0000) and RAM may be written. A section at
    # 0x1FFF_0000-0x1FFF_FFFF is system memory, the OTP area or the option
    # bytes (RDP level 2 is permanent): refuse it (design.md NF1, NF5).
    chk='{ for (i=1;i<=NF;i++) if ($i ~ /^[0-9a-fA-F]{8}$/) { if ($i ~ /^1[fF][fF][fF]/) bad=1; break } } END { exit !bad }'
    if readelf -SW "$elf" | grep -E '^ *\[' | awk "$chk"; then
      echo "!!! $elf has a section in 0x1FFF0000-0x1FFFFFFF (system memory, OTP, option bytes): refusing to flash" >&2; exit 1
    fi
    probe-rs download --probe "$probe" --chip STM32G0B1CBTx --binary-format elf "$elf"
    probe-rs reset --probe "$probe" --chip STM32G0B1CBTx

# The BTT EBB42 through the ROM's USB DFU (hold BOOT, press RESET):
# just provision stm32-dfu. With more than one in DFU, `serial` picks it.
_install-stm32-dfu serial="":
    #!/usr/bin/env bash
    set -euo pipefail
    serial="$1"
    if [[ -n "$serial" && ! "$serial" =~ ^[0-9A-Za-z]{1,64}$ ]]; then echo "!!! serial $serial: expected 1-64 letters or digits" >&2; exit 1; fi
    if ! command -v dfu-util >/dev/null; then echo "!!! dfu-util is not installed (apt install dfu-util, or nix shell nixpkgs#dfu-util)" >&2; exit 1; fi
    ser=(); [[ -n "$serial" ]] && ser=(-S "$serial")
    elf=firmware-stm32/target/thumbv6m-none-eabi/release/stm32-base
    if [[ ! -f "$elf" ]]; then echo "!!! $elf not built: run just provision build stm32g0b1" >&2; exit 1; fi
    objcopy="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin/llvm-objcopy"
    bin="${elf}.bin"
    "$objcopy" -O binary "$elf" "$bin"
    # Alternate setting 0 is the internal flash. The option bytes are a
    # separate alternate setting and are never written (design.md NF5).
    dfu-util -d 0483:df11 "${ser[@]}" -a 0 -s 0x08000000:leave -D "$bin"

