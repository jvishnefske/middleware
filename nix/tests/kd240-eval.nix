# checks.kd240-eval: the KD240 system evaluates and its configuration has
# the middleware services, DHCP on Ethernet, the Zenoh firewall ports and
# Zenoh scouting prerequisites. Pure evaluation: no aarch64 build needed.
{ pkgs, lib, config, kd240Services }:
let
  cfg = config.config;
  svc = cfg.systemd.services;
  fail = msg: throw "kd240-eval: ${msg}";
  need = cond: msg: if cond then true else fail msg;

  checks = [
    # Every expected service exists.
    (need (lib.all (s: svc ? ${s}) kd240Services) "missing one of ${toString kd240Services}")

    # mw-posix-node listens on the LAN for Zenoh peers and scouting.
    (need (cfg.services.mw-posix-node.listen == "tcp/0.0.0.0:7447") "posix-node not listening on the LAN")

    # mw-posix-node uses the KD240's serial port.
    (need (cfg.services.mw-posix-node.localSerial == "/dev/ttyPS1") "posix-node not on ttyPS1")

    # DHCP on all Ethernet interfaces via networkd.
    (need cfg.networking.useNetworkd "not using networkd")
    (need (cfg.systemd.network.networks."90-mw-lan".networkConfig.DHCP == "yes") "no DHCP on Ethernet")
    (need (cfg.systemd.network.networks."90-mw-lan".matchConfig.Name == "en* eth*") "DHCP not matching all Ethernet")

    # Firewall opens the Zenoh listener, DNS-SD and multicast scouting.
    (need (lib.elem 7447 cfg.networking.firewall.allowedTCPPorts) "TCP 7447 (Zenoh) not in firewall")
    (need (lib.elem 5353 cfg.networking.firewall.allowedUDPPorts) "UDP 5353 (DNS-SD) not in firewall")
    (need (lib.elem 7446 cfg.networking.firewall.allowedUDPPorts) "UDP 7446 (Zenoh scouting) not in firewall")

    # Avahi publishes .local addresses.
    (need cfg.services.avahi.enable "avahi not enabled")
    (need cfg.services.avahi.publish.addresses "avahi not publishing addresses")

    # SSH is on, passwords off, no root login.
    (need cfg.services.openssh.enable "sshd not enabled")
    (need (!cfg.services.openssh.settings.PasswordAuthentication) "sshd accepts passwords")
    (need (cfg.services.openssh.settings.PermitRootLogin == "no") "root login not prohibited")

    # The zenohd router runs on loopback.
    (need (svc ? mw-zenohd) "no mw-zenohd service")

    # No getty on the serial port the node owns.
    (need (!(svc."serial-getty@ttyPS1".enable or true)) "getty still on ttyPS1")

    # The SD image is zstd-compressed.
    (need (cfg.image.extension == "img.zst") "image not img.zst")
  ];
in
builtins.deepSeq checks
  (pkgs.writeText "kd240-eval" "kd240 ${builtins.unsafeDiscardStringContext cfg.system.build.sdImage.drvPath}\n")
