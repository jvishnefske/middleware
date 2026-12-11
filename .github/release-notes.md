Check a download against `SHA256SUMS` (`sha256sum -c --ignore-missing SHA256SUMS`).
The `mw-<arch>-linux` executables also carry a `.sha256` sidecar and a GitHub
build-provenance attestation: `gh attestation verify mw-<arch>-linux -R <owner>/<repo>`.
Nothing here writes fuses or OTP, and no firmware is signed: a board that pins a
key takes an update signed at install time (`mw ctl fw update --key` or `--pkcs11`).

`mwctl` below is the `ctl` subcommand of the one Linux executable: download
`mw-<arch>-linux`, `chmod +x`, and either run `./mw-x86_64-linux ctl …` or
symlink it as `mwctl` (argv[0] selects the command).

## Microcontrollers

| Board | File | Install |
|---|---|---|
| Raspberry Pi Pico (RP2040) | `rp-base-rp2040.uf2` | Hold BOOTSEL while plugging in USB, copy the file to the `RPI-RP2` drive; or `picotool load -x -f rp-base-rp2040.uf2` |
| Raspberry Pi Pico 2 (RP2350), first install | `rp-base-rp2350-<V>-factory.uf2` | Through BOOTSEL as above (partition table and slot A); or `picotool load -x` |
| Raspberry Pi Pico 2 (RP2350), update | `rp-base-rp2350-<V>-update.uf2` | `mwctl --port <tty> fw update <file>` on a board already running rp-base |
| MIMXRT1050-EVKB, update | `imxrt-base-<V>.slot` | `mwctl --port <tty> fw update <file>` |
| MIMXRT1050-EVKB, first install | `imxrt-boot.bin` and the `.slot` | Over SWD from a checkout: `python3 firmware-imxrt/tools/flash.py 0x0:imxrt-boot.bin 0x400000:imxrt-base-<V>.slot` |
| BBC micro:bit v2 (nRF52833) | `firmware-nrf52-microbit-v2.hex` | Copy to the `MICROBIT` drive; or `probe-rs download --chip nRF52833_xxAA firmware-nrf52-microbit-v2.elf` |
| BigTreeTech EBB42 CAN (STM32G0B1) | `firmware-stm32-ebb42.bin` | Hold BOOT, press RESET, then `dfu-util -d 0483:df11 -a 0 -s 0x08000000:leave -D firmware-stm32-ebb42.bin`; or `probe-rs download --chip STM32G0B1CBTx firmware-stm32-ebb42.elf` |
| ESP32, ESP32-S3, ESP32-C3 | `esp-base-<chip>.bin` | Merged image at offset 0: `espflash write-bin 0x0 esp-base-<chip>.bin` |
| ESP8266 | `esp-base-esp8266.bin` | `esptool --chip esp8266 write_flash 0x0 esp-base-esp8266.bin` |

The `.elf` files are for a debug probe (probe-rs). `esp-base-<chip>.bsp.json`
is the chip's board support package (mw-bsp/1), the same profile the firmware
serves on `sys/board`.

## Linux

| File | What |
|---|---|
| `mw-x86_64-linux`, `mw-aarch64-linux` | The one executable: every host program as a subcommand (`mw --help` lists them — `node`, `gateway`, `wsgw`, the updates channel, `ctl`, `key`, `pki`, `zenohd`, …) or through a symlink named after the old binary. Static, no libc, no dependencies. PKCS#11 (`mw key`, `--pkcs11`) needs `dlopen`, so use a dynamic build for that (`nix build .#mw-gnu` or `cargo build -p mw` from a checkout). |
| `mw-x86-base-x86_64.raw.zst` | Bootable UEFI disk of the x86_64 base system: `zstd -dc mw-x86-base-x86_64.raw.zst \| sudo dd of=/dev/sdX bs=4M conv=fsync status=progress` |
| `mw-robot-pi-aarch64.img.zst` | Raspberry Pi Zero 2 W / Pi 3 robot SD image, written the same way. See README, "Raspberry Pi robot image". |
