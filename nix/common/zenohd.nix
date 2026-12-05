# The loopback Zenoh router the Linux node publishes through.
#
# mw-posix-node needs a router (MW_ZENOH_ROUTER is required, and the node
# exits when it cannot connect). The robot role gets one from its Envoy;
# a plain Linux board runs its own, so nix/x86-base.nix and nix/kd240.nix
# both ran this unit. It is one zenohd with no plugins and no scouting,
# listening on loopback only: nothing off the host can reach it, and it
# joins no mesh of its own.
#
# The unit is ordered before mw-posix-node so the node finds the router on
# its first connect rather than on a restart.
{ config, lib, pkgs, ... }:
let
  cfg = config.mw.zenohd;
  zenohdConfig = pkgs.writeText "zenohd.json5" (builtins.toJSON {
    mode = "router";
    listen.endpoints = [ cfg.endpoint ];
    scouting.multicast.enabled = false;
    scouting.gossip.enabled = false;
    plugins_loading.enabled = false;
  });
in
{
  options.mw.zenohd = {
    enable = lib.mkEnableOption "a zenohd router on loopback for this host's middleware node";

    package = lib.mkOption {
      type = lib.types.package;
      description = "zenohd, of the zenoh release the node is built with.";
    };

    endpoint = lib.mkOption {
      type = lib.types.str;
      default = "tcp/127.0.0.1:17447";
      description = ''
        The endpoint the router listens on, which is also what the node and
        the gateway are pointed at. Loopback: it serves this host only.
      '';
    };
  };

  config.systemd.services.mw-zenohd = lib.mkIf cfg.enable {
    description = "Zenoh router for the middleware node (loopback only)";
    wantedBy = [ "multi-user.target" ];
    before = [ "mw-posix-node.service" ];
    after = [ "network.target" ];
    serviceConfig = {
      ExecStart = "${lib.getExe' cfg.package "zenohd"} --config ${zenohdConfig}";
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
}
