# The middleware node on the Kria KD240: mw-posix-node with its LAN-facing
# Zenoh listener, DNS-SD announcement, a loopback zenohd router, the MCU
# gateway (for a USB-attached RP base board), DHCP on every Ethernet port
# and SSH.  This is the base image; the cnc-lathe-emco-makeict repo extends
# it with the lathe service, mesh payloads and PL overlay.
#
# Like nix/x86-base.nix but for the KD240's aarch64 hardware:
#   mw-posix-node  listens on tcp/0.0.0.0:7447 for Zenoh peers and
#                  `mwctl scout`, announces itself by DNS-SD
#                  (_mw-node._tcp), publishes through the loopback zenohd
#   mw-gateway     optional (flake.nix enables it); bound to /dev/mw-pico
#                  by the udev rule (nix/gateway.nix)
#   zenohd         tcp/127.0.0.1:17447, loopback only, no scouting
#   ttyPS1         assigned to posix-node's local serial link (mwctl over
#                  serial); no getty
#   networking     DHCP on en*/eth*; avahi for .local; firewall opens
#                  TCP 7447 (Zenoh listener), UDP 5353 (DNS-SD),
#                  UDP 7446 (Zenoh multicast scouting)
#   SSH            admin user, key-only, no root login
#
# Update a running board with
#   nixos-rebuild switch --flake .#kd240 --target-host admin@kd240.local --sudo
#
# The binaries are `services.mw-posix-node.package`, `mw.zenohd.package` and
# `services.mw-gateway.package`, which flake.nix sets from the cargo
# workspace. The gateway is enabled by flake.nix, because its crate may not
# exist yet (nix/binaries.nix), and what this module says about it is inert
# until it does.
{ config, lib, pkgs, ... }:
let
  keys = lib.filter (l: l != "" && !lib.hasPrefix "#" l)
    (lib.splitString "\n" (builtins.readFile ./kd240-authorized-keys));
in
{
  imports = [
    ./posix-node.nix
    ./gateway.nix
    ./common/appliance.nix
    ./common/ssh.nix
    ./common/zenohd.nix
  ];

  system.stateVersion = "26.05";

  # -- services -----------------------------------------------------------

  services.mw-posix-node = {
    enable = true;
    # LAN listener: peers and `mwctl scout` reach the node here.
    listen = "tcp/0.0.0.0:7447";
    # The KD240's USB-UART, so `mwctl` talks to the node over serial.
    localSerial = "/dev/ttyPS1";
  };

  # The gateway publishes through our own router (nix/common/zenohd.nix), as
  # the node does.
  services.mw-gateway.zenohRouter = config.mw.zenohd.endpoint;

  mw.zenohd.enable = true;

  # No getty on the serial port the node owns.
  systemd.services."serial-getty@ttyPS1".enable = false;

  # -- networking ---------------------------------------------------------

  # DHCP on every Ethernet interface the kernel finds.
  networking.useNetworkd = true;
  systemd.network = {
    enable = true;
    wait-online = {
      enable = true;
      anyInterface = true;
      extraArgs = [ "--ipv4" ];
      timeout = 30;
    };
    networks."90-mw-lan" = {
      matchConfig.Name = "en* eth*";
      networkConfig.DHCP = "yes";
    };
  };

  # Firewall: Zenoh listener, DNS-SD, multicast scouting.
  networking.firewall = {
    allowedTCPPorts = [ 7447 ];
    allowedUDPPorts = [ 5353 7446 ];
  };

  # kd240.local on the LAN.
  services.avahi = {
    enable = true;
    nssmdns4 = true;
    publish = {
      enable = true;
      addresses = true;
    };
  };
  # avahi leaves a stale PID file on restart (seen on the board).
  systemd.services.avahi-daemon.serviceConfig.ExecStartPre = [ "-${pkgs.coreutils}/bin/rm -f /run/avahi-daemon/pid" ];
  services.timesyncd.enable = true;

  # -- accounts and SSH ---------------------------------------------------

  # sshd itself and the no-password settings are nix/common/ssh.nix.
  services.openssh.settings.PermitRootLogin = "no";
  users.users.admin = {
    isNormalUser = true;
    description = "Deploys updates (nixos-rebuild --target-host)";
    extraGroups = [ "wheel" "dialout" ];
    openssh.authorizedKeys.keys = keys;
  };
  security.sudo.wheelNeedsPassword = false;

  nix.settings = {
    experimental-features = [ "nix-command" "flakes" ];
    trusted-users = [ "@wheel" ];
  };
  nix.gc = {
    automatic = true;
    dates = "weekly";
    options = "--delete-older-than 30d";
  };

  # -- image size ---------------------------------------------------------
  #
  # What the board leaves out is nix/common/appliance.nix. These three are
  # what someone on the board's console actually needs: the serial link, the
  # USB tree and the SOM's I2C.

  environment.systemPackages = with pkgs; [ picocom usbutils i2c-tools ];

  assertions = [
    {
      assertion = keys != [ ];
      message = "nix/kd240-authorized-keys has no SSH key: the board could only be updated by reflashing it.";
    }
  ];
}
