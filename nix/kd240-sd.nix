# The Kria KD240 hardware: a NixOS SD card image for the K24 SOM on the
# KD240 drives carrier. This is the hardware abstraction; the middleware
# services (nix/kd240.nix) and the host that extends it (the cnc repo)
# import this for the boot chain, kernel, device tree and SD card layout.
#
# Boot chain: the K24 SOM boots its QSPI U-Boot (factory-programmed, not
# touched here). That U-Boot reads the SD card through the KD240's USB
# card reader (`usb 0`; Linux sees it as /dev/sda) and runs boot.scr on
# the FAT partition. boot.scr moves ramdisk_addr_r clear of the kernel
# and boots the NixOS extlinux menu on the root partition.
#
#   partition 1, FAT, label KD240BOOT, bootable: boot.scr only
#   partition 2, ext4, label NIXOS_SD: the system with /boot/extlinux;
#       grown to fill the card at first boot
#
# The kernel is cross-compiled on x86_64 with USB_ONBOARD_DEV_USB5744
# (the SD slot is behind a USB5744 hub that must be attached over SMBus)
# and PREEMPT_RT. Build the card image with
#
#   nix build .#packages.x86_64-linux.sd-image-kd240
{ config, lib, pkgs, modulesPath, ... }:
let
  bootLabel = "KD240BOOT";
  # The device tree for the K24 SOM on the KD240 carrier (mainline ≥ 6.15).
  dtb = "xilinx/zynqmp-smk-k24-revA-sck-kd-g-revA.dtb";
  # U-Boot runs this from the bootable FAT partition.
  bootScr = pkgs.runCommand "kd240-boot.scr" { nativeBuildInputs = [ pkgs.buildPackages.ubootTools ]; } ''
    cat > boot.cmd <<'EOF'
    echo KD240: initrd at 0x18000000, clear of the kernel, booting the NixOS menu on ''${devtype} ''${devnum}:2
    setenv ramdisk_addr_r 0x18000000
    sysboot ''${devtype} ''${devnum}:2 any ''${pxefile_addr_r} /boot/extlinux/extlinux.conf
    EOF
    mkimage -A arm64 -O linux -T script -C none -n kd240-boot -d boot.cmd $out
  '';
in
{
  imports = [ "${modulesPath}/installer/sd-card/sd-image.nix" ];

  nixpkgs.hostPlatform = "aarch64-linux";
  networking.hostName = lib.mkDefault "kd240";

  # -- kernel: cross-compiled 6.18 LTS with USB_ONBOARD_DEV_USB5744 -------
  #
  # The kernel is cross-compiled on an x86-64 host: a modified kernel is
  # not in the binary cache, and compiling under qemu takes hours.
  # Everything else stays the native aarch64 build from cache.nixos.org.
  boot.kernelPackages =
    let
      cross = import pkgs.path {
        localSystem = "x86_64-linux";
        crossSystem = "aarch64-linux";
      };
      kernel = cross.linux_6_18.override {
        structuredExtraConfig = with lib.kernel; {
          USB_ONBOARD_DEV_USB5744 = yes;
          PREEMPT_RT = yes;
          # No Rust support: nothing here needs it, and it would mean
          # building a cross rustc.
          RUST = lib.mkForce unset;
          DRM_NOVA = lib.mkForce unset;
          NOVA_CORE = lib.mkForce unset;
          DRM_PANIC_SCREEN_QR_CODE = lib.mkForce unset;
        };
      };
    in
    pkgs.linuxPackagesFor kernel;

  boot.loader.grub.enable = false;
  boot.loader.generic-extlinux-compatible = {
    enable = true;
    configurationLimit = 5;
  };
  hardware.deviceTree = {
    enable = true;
    name = dtb;
    filter = "zynqmp-*k24*.dtb";
  };

  # console=tty0: the USB-UART (ttyPS1) is left free for the middleware
  # node's local serial link (mwctl over serial). earlycon prints early
  # boot messages; clk_ignore_unused keeps PL clocks alive. The lockup and
  # panic parameters are explained with the watchdog below.
  #
  # cpuidle.off=1: the DTB's only idle state, CPU_SLEEP_0, is a PSCI
  # power-down through the factory QSPI firmware. With it, this mainline
  # kernel hard-locked a core ("hard LOCKUP on cpu 3") 1-10 min after
  # every boot; with cpuidle off the same board and image ran 30 min
  # (and on). The cores idle in WFI instead: a little more power, no RT
  # wake-up latency from a power-down.
  boot.kernelParams = [ "console=tty0" "earlycon" "clk_ignore_unused" "cpuidle.off=1" ]
    ++ [ "nmi_watchdog=panic" "softlockup_panic=1" "panic=10" ];

  # A hang reboots instead of leaving the board dead until someone power
  # cycles it. systemd pets the SoC's hardware watchdog. A hard or soft
  # lockup panics (the default only logs it, and a board seen with "hard
  # LOCKUP on cpu 3" stayed dead), and a panic reboots after 10 s. They
  # are kernel parameters so they hold from boot, before sysctl runs.
  systemd.settings.Manager.RuntimeWatchdogSec = "30s";
  boot.kernel.sysctl."kernel.panic" = 10;

  # The kernel log goes to tty0 only, so a board with no display leaves
  # nothing to read after a watchdog reset or a hang (design.md KD5).
  # Keep the journal on the card, flushed every second, so the previous
  # boot's kernel log survives: `journalctl -k -b -1` with the card in a
  # reader (`--directory <root>/var/log/journal`).
  services.journald.extraConfig = ''
    Storage=persistent
    SyncIntervalSec=1s
  '';

  # The USB card reader chain: the SD slot is behind a USB5744 hub that
  # requires the onboard-usb-dev driver's SMBus attach, and the hub sits
  # behind a GPIO reset chip on I2C1.
  boot.initrd.availableKernelModules = [
    "gpio-zynq" "i2c-cadence" "gpio-pca9570" "phy-zynqmp" "onboard_usb_dev" "uas"
  ];

  # -- SD image layout -----------------------------------------------------
  image.baseName = lib.mkDefault "mw-kd240";
  sdImage = {
    firmwarePartitionName = bootLabel;
    firmwareSize = 64;
    populateFirmwareCommands = ''
      cp ${bootScr} ./firmware/boot.scr
    '';
    populateRootCommands = ''
      mkdir -p ./files/boot
      ${config.boot.loader.generic-extlinux-compatible.populateCmd} -c ${config.system.build.toplevel} -d ./files/boot
    '';
    # Mark partition 1 (the FAT with boot.scr) bootable. U-Boot's distro
    # boot scans only bootable partitions.
    postBuildCommands = ''
      ${pkgs.util-linux}/bin/sfdisk --activate $img 1
    '';
  };

  # Fail the build if the device tree is missing from the kernel.
  system.systemBuilderCommands = ''
    test -e ${config.hardware.deviceTree.package}/${dtb} || {
      echo "error: ${dtb} is not in ${config.hardware.deviceTree.package}" >&2; exit 1; }
  '';
}
