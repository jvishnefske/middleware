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
#   mw-gateway     optional (pass gatewayPackage); bound to /dev/mw-pico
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
{ posixNodePackage, gatewayPackage ? null, zenohdPackage }:
{ config, lib, pkgs, ... }:
let
  keys = lib.filter (l: l != "" && !lib.hasPrefix "#" l)
    (lib.splitString "\n" (builtins.readFile ./kd240-authorized-keys));

  zenohdConfig = pkgs.writeText "zenohd.json5" (builtins.toJSON {
    mode = "router";
    listen.endpoints = [ "tcp/127.0.0.1:17447" ];
    scouting.multicast.enabled = false;
    scouting.gossip.enabled = false;
    plugins_loading.enabled = false;
  });
in
{
  imports = [ ./posix-node.nix ./gateway.nix ];

  system.stateVersion = "26.05";

  # -- services -----------------------------------------------------------

  services.mw-posix-node = {
    enable = true;
    package = posixNodePackage;
    # LAN listener: peers and `mwctl scout` reach the node here.
    listen = "tcp/0.0.0.0:7447";
    # The KD240's USB-UART, so `mwctl` talks to the node over serial.
    localSerial = "/dev/ttyPS1";
  };

  services.mw-gateway = lib.mkIf (gatewayPackage != null) {
    enable = true;
    package = gatewayPackage;
    zenohRouter = "tcp/127.0.0.1:17447";
  };

  # No getty on the serial port the node owns.
  systemd.services."serial-getty@ttyPS1".enable = false;

  systemd.services.mw-zenohd = {
    description = "Zenoh router for the middleware node (loopback only)";
    wantedBy = [ "multi-user.target" ];
    before = [ "mw-posix-node.service" ];
    after = [ "network.target" ];
    serviceConfig = {
      ExecStart = "${lib.getExe' zenohdPackage "zenohd"} --config ${zenohdConfig}";
      DynamicUser = true;
      StateDirectory = "mw-zenohd";
      Restart = "always";
      RestartSec = "2s";
      NoNewPrivileges = true;
      ProtectSystem = "strict";
      ProtectHome = true;
      PrivateTmp = true;
      PrivateDevices = true;
      RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" "AF_NETLINK" ];
      MemoryMax = "128M";
    };
  };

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

  services.openssh = {
    enable = true;
    settings = {
      PasswordAuthentication = false;
      KbdInteractiveAuthentication = false;
      PermitRootLogin = "no";
    };
  };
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

  documentation.enable = false;
  documentation.man.enable = false;
  documentation.nixos.enable = false;
  programs.command-not-found.enable = false;
  fonts.fontconfig.enable = false;
  programs.ssh.setXAuthLocation = false;
  boot.enableContainers = false;
  environment.defaultPackages = [ ];
  environment.stub-ld.enable = false;
  nixpkgs.flake.setFlakeRegistry = false;
  nixpkgs.flake.setNixPath = false;
  system.disableInstallerTools = true;
  services.userborn.enable = true;

  environment.systemPackages = with pkgs; [ picocom usbutils i2c-tools ];

  assertions = [
    {
      assertion = keys != [ ];
      message = "nix/kd240-authorized-keys has no SSH key: the board could only be updated by reflashing it.";
    }
  ];
}
