# The Pi robot's role (design.md MS50-MS54): nix/robot.nix plus the MCU
# gateway (nix/gateway.nix), the Linux payload host (nix/posix-node.nix, once
# its crate exists), runtime networking and SSH, and the memory budget of
# a 512 MiB Raspberry Pi Zero 2 W. Nothing here is Pi hardware: the SD
# image (nix/robot-pi-sd.nix) adds that, and checks.robot-pi-boots runs
# this module unchanged in an x86_64 VM.
#
# Runtime files, all in /var/lib/mw-robot (README "Raspberry Pi image"):
#   join-token, bundle.spiffe, robot.env   as nix/robot.nix; robot.env also
#                        carries MW_GATEWAY_*, the posix-node's variables and
#                        the static address below
#   wpa_supplicant.conf  Wi-Fi networks; mw-wifi runs wpa_supplicant on
#                        wlan0 only when it exists
#   authorized_keys      SSH public keys for root; sshd runs only when it
#                        exists, and never accepts passwords
# mw-provision copies any of these five names from the FAT boot partition's
# mw-robot/ directory into /var/lib/mw-robot at boot and deletes them
# there, so a card can be provisioned from any computer.
#
# Networking and the node are nix/lan-node.nix, as on every middleware
# image: DHCP on eth0 and wlan0, robot.env's MW_NET_* for a static address
# (MW_NET_INTERFACE defaults to wlan0 here), wpa_supplicant.conf for Wi-Fi
# (mw-wifi@wlan0), and the posix-node on the LAN (tcp/0.0.0.0:7447, DNS-SD,
# `mwctl scout`) with its own zenohd on 127.0.0.1:17450, beside Envoy's
# 17447. So an unenrolled Pi is a working node on any LAN; a robot on the
# mesh puts MW_ZENOH_ROUTER=tcp/127.0.0.1:17447 (Envoy) in robot.env, or is
# pointed elsewhere by its enrolment (tls/env).
#
# Envoy is nixpkgs' envoy-bin (nix/robot.nix's default: the upstream
# release binary, cached for x86_64 and aarch64).
#
# Memory (512 MiB): Envoy with one worker (--concurrency 1), Go's soft
# limit on spire-agent and spiffe-helper (GOMEMLIMIT), a MemoryMax on every
# service of ours, a zstd zram swap of half the RAM, and a small journal.
{ robotPackage, gatewayPackage, posixNodePackage, zenohdPackage }:
{ config, lib, pkgs, ... }:
let
  stateDir = "/var/lib/mw-robot";
  envFile = "${stateDir}/robot.env";
  provisioned = [ "join-token" "bundle.spiffe" "robot.env" "wpa_supplicant.conf" "authorized_keys" ];

  # Copies the allowlisted files from the boot partition, then removes
  # them there. Mounts the partition itself (it is noauto) when it exists.
  provision = pkgs.writeShellScript "mw-provision" ''
    set -u
    export PATH=${lib.makeBinPath [ pkgs.coreutils pkgs.util-linux ]}
    dev=/dev/disk/by-label/FIRMWARE
    [ -e "$dev" ] || exit 0
    mnt=/run/mw-provision
    mkdir -p "$mnt"
    mount -t vfat -o rw,nosuid,nodev,noexec,umask=0077 "$dev" "$mnt" || exit 0
    src="$mnt/mw-robot"
    if [ -d "$src" ]; then
      for f in ${lib.concatStringsSep " " provisioned}; do
        [ -f "$src/$f" ] || continue
        case "$f" in
          bundle.spiffe) mode=0644 ;;
          *) mode=0600 ;;
        esac
        install -m "$mode" -o root -g root "$src/$f" "${stateDir}/.$f.new" \
          && mv -f "${stateDir}/.$f.new" "${stateDir}/$f" \
          && rm -f "$src/$f" \
          && echo "mw-provision: installed $f"
      done
    fi
    umount "$mnt"
  '';
in
{
  imports = [ ./robot.nix ./gateway.nix ./lan-node.nix ];

  system.stateVersion = "26.05";

  services.mw-robot = {
    enable = true;
    package = robotPackage;
    envoy.concurrency = 1;
  };
  services.mw-gateway = {
    enable = true;
    package = gatewayPackage;
  };
  # udev may start the gateway during coldplug, before multi-user.target
  # pulls mw-provision in; bring it in so robot.env is in place first.
  systemd.services.mw-gateway = {
    wants = [ "mw-provision.service" ];
    after = [ "mw-provision.service" ];
  };
  services.mw-posix-node.package = posixNodePackage;
  mw.lan = {
    inherit zenohdPackage;
    envFile = envFile;
    staticInterface = "wlan0";
    wifi.configFile = "${stateDir}/wpa_supplicant.conf";
    # No waiting for "online" (MS58): an unprovisioned Pi (no
    # wpa_supplicant.conf, no cable on a Zero 2 W) never gets there, and
    # the wait would fail on every boot. Envoy retries its upstream
    # connections itself, and the node waits for an address on its own.
    waitOnline = false;
  };

  # --- memory ---------------------------------------------------------
  zramSwap = {
    enable = true;
    algorithm = "zstd";
    memoryPercent = 50;
  };
  services.journald.extraConfig = ''
    SystemMaxUse=48M
    RuntimeMaxUse=16M
  '';
  systemd.services.mw-envoy.serviceConfig.MemoryMax = "160M";
  systemd.services.mw-zenohd.serviceConfig.MemoryMax = "64M";
  systemd.services.mw-robot.serviceConfig.MemoryMax = "64M";
  systemd.services.spire-agent = {
    environment.GOMEMLIMIT = "48MiB";
    serviceConfig.MemoryMax = "96M";
  };
  systemd.services.spiffe-helper = {
    environment.GOMEMLIMIT = "24MiB";
    serviceConfig.MemoryMax = "48M";
  };
  documentation.enable = false;
  documentation.man.enable = false;
  documentation.nixos.enable = false;
  programs.command-not-found.enable = false;
  # A headless appliance: no fonts, X11 helpers, sudo (no wheel users),
  # containers or the default perl/rsync/strace set.
  fonts.fontconfig.enable = false;
  programs.ssh.setXAuthLocation = false;
  security.sudo.enable = false;
  boot.enableContainers = false;
  environment.defaultPackages = [ ];
  environment.stub-ld.enable = false;
  # Image size: no nixpkgs source in the registry or NIX_PATH (about
  # 200 MiB), no on-device nixos-rebuild and its Python (deploy with
  # `nixos-rebuild --target-host` from another machine, or a new image),
  # only the agent's output of spire (not the 140 MiB server), and
  # userborn instead of the Perl user activation script.
  nixpkgs.flake.setFlakeRegistry = false;
  nixpkgs.flake.setNixPath = false;
  system.disableInstallerTools = true;
  services.spire.agent.package = pkgs.spire.agent;
  services.userborn.enable = true;

  # --- accounts and SSH -----------------------------------------------
  users.mutableUsers = false;
  users.users.root.hashedPassword = "!";
  # Root logs in only with a key from the runtime authorized_keys file,
  # which NixOS cannot see at build time.
  users.allowNoPasswordLogin = true;
  services.openssh = {
    enable = true;
    authorizedKeysInHomedir = false;
    authorizedKeysFiles = lib.mkForce [ "${stateDir}/authorized_keys" ];
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "prohibit-password";
      AllowUsers = [ "root" ];
    };
  };
  # SSH is off until the runtime file names a key.
  systemd.services.sshd.unitConfig.ConditionPathExists = "${stateDir}/authorized_keys";

  # --- provisioning from the boot partition ---------------------------
  systemd.services.mw-provision = {
    description = "Copy /var/lib/mw-robot files from the boot partition";
    wantedBy = [ "multi-user.target" ];
    after = [ "local-fs.target" "systemd-tmpfiles-setup.service" ];
    before = [
      "mw-net-config.service" "systemd-networkd.service"
      "spire-agent.service" "mw-envoy.service" "mw-robot.service"
      "mw-gateway.service" "mw-posix-node.service" "sshd.service"
    ];
    unitConfig.DefaultDependencies = false;
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = provision;
    };
  };

  # --- networking (nix/lan-node.nix) ---------------------------------
  networking.usePredictableInterfaceNames = false;
  # The runtime files come from the boot partition first.
  systemd.services.mw-net-config.after = [ "mw-provision.service" ];
  systemd.services."mw-wifi@" = {
    wants = [ "mw-provision.service" ];
    after = [ "mw-provision.service" ];
  };
}
