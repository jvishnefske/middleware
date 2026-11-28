# The middleware's x86_64 base *image*: nix/x86-base.nix on a bootable UEFI
# disk (systemd-repart: a VFAT ESP with systemd-boot and a UKI, an ext4 root).
# `packages.x86_64-linux.x86-base-image` builds it, `nixosConfigurations.x86-base`
# is the system.
#
# Every setting here that a downstream system may want to change is a
# `mkDefault` (or a whole-value default), so a host that builds on this base
# (the nixos repo's rainier: a live USB, a tmpfs root, k3s on top) overrides the
# disk layout and boot with ordinary definitions and keeps the node, its LAN and
# its provisioning. A host that wants only the services imports
# nix/x86-base.nix instead.
{ config, lib, pkgs, modulesPath, ... }:
let
  efiArch = pkgs.stdenv.hostPlatform.efiArch; # "x64"
  # The wired-Ethernet firmware out of linux-firmware (about 16 MiB of its
  # 825): Realtek, Broadcom (tg3, bnx2, bnx2x), Intel e100 and ice, Chelsio
  # and QLogic. The node is headless and on a cable (en* / eth*), so the GPU,
  # Wi-Fi, Bluetooth, sound and SoC firmware is left out. A host that needs
  # more sets hardware.enableRedistributableFirmware or hardware.firmware.
  ethernetFirmwareDirs = [ "rtl_nic" "tigon" "bnx2" "bnx2x" "e100" "cxgb4" "qed" "intel/ice" ];
  ethernetFirmware = pkgs.runCommand "linux-firmware-ethernet" { } ''
    cd ${pkgs.linux-firmware}/lib/firmware
    for d in ${lib.escapeShellArgs ethernetFirmwareDirs}; do
      mkdir -p "$out/lib/firmware/$(dirname "$d")"
      cp -a "$d" "$out/lib/firmware/$d"
    done
  '';
in
{
  imports = [
    ./x86-base.nix
    "${modulesPath}/image/repart.nix"
  ];

  boot.loader.grub.enable = lib.mkDefault false;
  boot.loader.systemd-boot.enable = lib.mkDefault true;
  boot.loader.efi.canTouchEfiVariables = lib.mkDefault false;
  boot.initrd.systemd.enable = lib.mkDefault true;
  boot.initrd.availableKernelModules = [
    "usb_storage" "uas" "sd_mod" "xhci_pci" "ehci_pci" "ahci" "nvme" "sdhci_pci" "mmc_block"
  ];

  fileSystems."/" = lib.mkDefault { device = "/dev/disk/by-label/nixos"; fsType = "ext4"; };
  fileSystems."/boot" = lib.mkDefault { device = "/dev/disk/by-label/ESP"; fsType = "vfat"; };

  # Firmware: the Ethernet subset above and CPU microcode, not all of
  # linux-firmware (825 MiB, already zstd, so it barely compresses in the
  # image).
  hardware.enableRedistributableFirmware = lib.mkDefault false;
  hardware.firmware = lib.mkDefault [ ethernetFirmware ];
  hardware.cpu.intel.updateMicrocode = lib.mkDefault true;
  hardware.cpu.amd.updateMicrocode = lib.mkDefault true;

  # What a headless node never runs, all NixOS defaults: the nixpkgs source
  # behind the flake registry and NIX_PATH (197 MiB; `nix run nixpkgs#..` on
  # the node then fetches it), nixos-rebuild and the other installer tools
  # (Python, 128 MiB; a remote `nixos-rebuild --target-host` needs only nix
  # here), the default packages (perl, rsync, strace) and the manuals.
  nixpkgs.flake.setFlakeRegistry = lib.mkDefault false;
  nixpkgs.flake.setNixPath = lib.mkDefault false;
  system.disableInstallerTools = lib.mkDefault true;
  environment.defaultPackages = lib.mkDefault [ ];
  documentation.enable = lib.mkDefault false;

  system.stateVersion = lib.mkDefault "26.05";

  image.repart = {
    name = lib.mkDefault "mw-x86-base";
    partitions = lib.mkDefault {
      "10-esp" = {
        contents = {
          "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source =
            "${pkgs.systemd}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
          "/EFI/Linux/${config.system.boot.loader.ukiFile}".source =
            "${config.system.build.uki}/${config.system.boot.loader.ukiFile}";
        };
        repartConfig = {
          Type = "esp";
          Format = "vfat";
          Label = "ESP";
          SizeMinBytes = "256M";
        };
      };
      "20-root" = {
        storePaths = [ config.system.build.toplevel ];
        repartConfig = {
          Type = "root";
          Format = "ext4";
          Label = "nixos";
          Minimize = "guess";
        };
      };
    };
  };
}
