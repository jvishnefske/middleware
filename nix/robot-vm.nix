# The emulated robot: nix/robot.nix on a small NixOS guest, run under QEMU
# (`nix run .#robot-vm`, which wraps `system.build.vm`; see README "Robot VM").
#
# Networking: the default QEMU user-mode NIC (outbound only) plus, when the
# launcher is given `--tap` or `--bridge`, a second NIC with `mw.lab.mac`,
# statically addressed on the lab subnet (the lab bridge has no DHCP).
# flake.nix sets both `mw.lab` values and hands the MAC to the launcher too.
#
# The robot app itself is `services.mw-robot.package`, which flake.nix sets
# from the cargo workspace.
{ config, lib, ... }:
{
  imports = [ ./robot.nix ./common/dev-vm.nix ];

  options.mw.lab = {
    mac = lib.mkOption {
      type = lib.types.str;
      example = "52:54:00:66:00:21";
      description = ''
        The MAC of the NIC on the lab bridge. The guest matches its network
        on it, and the launcher (nix/robot/run-vm.sh) puts the same value on
        the QEMU command line, so the two agree by construction.
      '';
    };

    address = lib.mkOption {
      type = lib.types.str;
      example = "192.168.66.21/24";
      description = "That NIC's static address, in CIDR form.";
    };
  };

  config = {
    system.stateVersion = "26.05";
    networking.hostName = "mw-robot";
    networking.useNetworkd = true;
    systemd.network.networks."40-lab" = {
      matchConfig.MACAddress = config.mw.lab.mac;
      address = [ config.mw.lab.address ];
      linkConfig.RequiredForOnline = "no";
    };

    services.mw-robot = {
      enable = true;
      # No server is built in: robot.env in the shared directory below
      # (`mw robot enroll --robot-dir`) names the SPIRE server and gateway.
      serverFromEnvFile = true;
    };

    virtualisation.vmVariant = {
      # The runtime files, from the host directory the launcher names
      # (MW_ROBOT_STATE, default ./robot-state). Read at boot.
      virtualisation.sharedDirectories.mw-robot = {
        source = ''"''${MW_ROBOT_STATE:-$PWD/robot-state}"'';
        target = "/var/lib/mw-robot";
      };
      # A development VM on an isolated lab: root on the serial console.
      services.getty.autologinUser = "root";
    };
  };
}
