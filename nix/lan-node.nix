# The middleware node on a LAN: the networking and the node service every
# Linux image of the middleware shares (the x86_64 base and its demo VM,
# the Raspberry Pi robot, the robot VM). An image adds only what is its
# own: boot and disks, the TPM (nix/x86-base.nix), the Pi's provisioning,
# SSH policy and memory budget (nix/robot-pi.nix), the mesh role
# (nix/robot.nix).
#
# Networking (systemd-networkd):
#   * DHCP on every wired and wireless link (mw.lan.interfaces: en*, eth*,
#     wl*). A host with a fixed address says so in a networkd unit of its
#     own, which sorts before 90-mw-lan.
#   * Optionally a static address from a runtime file (mw.lan.envFile):
#     MW_NET_ADDRESS (CIDR), MW_NET_INTERFACE (default
#     mw.lan.staticInterface), MW_NET_GATEWAY, MW_NET_DNS (space-separated).
#     mw-net-config writes /run/systemd/network/40-mw-static.network before
#     networkd starts; a malformed address is logged and DHCP stays.
#   * Optionally Wi-Fi from a runtime wpa_supplicant.conf
#     (mw.lan.wifi.configFile): udev starts mw-wifi@<interface> for every
#     wireless interface that appears, once the file exists. The image holds
#     no network and no key.
#   * wait-online (mw.lan.waitOnline) means an IPv4 address on any link;
#     off where a board may never get one (an unprovisioned Pi). The node
#     does not depend on it: it waits for an address itself and restarts
#     when its links change (posix-node/src/ifaces.rs).
#
# The node (nix/posix-node.nix, services.mw-posix-node):
#   * listens for Zenoh peers on mw.lan.listen (tcp/0.0.0.0:7447), answers
#     multicast scouts (`mwctl scout`) and announces itself by DNS-SD
#     (_mw-node._tcp) on each link; the firewall opens TCP 7447, UDP 5353
#     (DNS-SD) and UDP 7446 (Zenoh scouting)
#   * publishes through a zenohd on loopback (mw.lan.localRouter), port
#     mw.lan.routerPort: 17447, or 17450 on a mesh robot, whose Envoy owns
#     127.0.0.1:17447 (nix/robot.nix). An enrolment (`sys/cert/install`
#     writes tls/env) or the image's runtime env file (MW_ZENOH_ROUTER)
#     points it elsewhere: EnvironmentFile wins over the unit's defaults.
#   * answers sys/info, sys/log and sys/manifest per node, and, with
#     mw.lan.provisionOverLan, the enrolment keys (`just provision`)
#   * a stable node id (mw-node-identity): the firmware's UUID (DMI), the
#     board's serial number (device tree: a Raspberry Pi's), the first
#     wired or wireless MAC, or /etc/machine-id, hashed; a live system's
#     /etc/machine-id is new at every boot, so it comes last
#   * restarts into a new enrolment when tls/env changes
{ config, lib, pkgs, ... }:
let
  cfg = config.mw.lan;
  state = "/var/lib/mw-posix-node";
  robot = lib.attrByPath [ "services" "mw-robot" "enable" ] false config;

  # No plugins, no scouting: a router on loopback and nothing else.
  zenohdConfig = pkgs.writeText "zenohd.json5" (builtins.toJSON {
    mode = "router";
    listen.endpoints = [ config.services.mw-posix-node.zenohRouter ];
    scouting.multicast.enabled = false;
    scouting.gossip.enabled = false;
    plugins_loading.enabled = false;
  });

  # The runtime file's MW_NET_* (already in the environment) to a networkd file.
  netConfig = pkgs.writeShellScript "mw-net-config" ''
    set -u
    export PATH=${lib.makeBinPath [ pkgs.coreutils pkgs.gnugrep ]}
    out=/run/systemd/network/40-mw-static.network
    rm -f "$out"
    addr=''${MW_NET_ADDRESS:-}
    [ -n "$addr" ] || exit 0
    iface=''${MW_NET_INTERFACE:-${cfg.staticInterface}}
    cidr='^[0-9]{1,3}(\.[0-9]{1,3}){3}/[0-9]{1,2}$'
    ip4='^[0-9]{1,3}(\.[0-9]{1,3}){3}$'
    if ! echo "$addr" | grep -Eq "$cidr" || ! echo "$iface" | grep -Eq '^[a-z0-9]+$'; then
      echo "mw-net-config: ignoring MW_NET_ADDRESS=$addr MW_NET_INTERFACE=$iface (want a.b.c.d/n and an interface name); DHCP stays" >&2
      exit 0
    fi
    mkdir -p /run/systemd/network
    {
      printf '[Match]\nName=%s\n\n[Network]\nAddress=%s\n' "$iface" "$addr"
      gw=''${MW_NET_GATEWAY:-}
      if [ -n "$gw" ]; then
        echo "$gw" | grep -Eq "$ip4" && printf 'Gateway=%s\n' "$gw" \
          || echo "mw-net-config: ignoring MW_NET_GATEWAY=$gw" >&2
      fi
      for d in ''${MW_NET_DNS:-}; do
        echo "$d" | grep -Eq "$ip4" && printf 'DNS=%s\n' "$d" \
          || echo "mw-net-config: ignoring DNS server $d" >&2
      done
    } > "$out.new"
    mv -f "$out.new" "$out"
    echo "mw-net-config: $iface static $addr"
  '';
in
{
  imports = [ ./posix-node.nix ];

  options.mw.lan = {
    listen = lib.mkOption {
      type = lib.types.str;
      default = "tcp/0.0.0.0:7447";
      description = "The Zenoh endpoint the node listens on for LAN peers.";
    };
    provisionOverLan = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Serve the enrolment keys `sys/cert/csr` and `sys/cert/install` over the
        LAN (the gateway's MW_GATEWAY_SYS_ALLOW beside `sys/info` and `sys/log`),
        so `just provision` can enrol the node from another machine. The CSR is
        public. An install is refused once the node is claimed (a signed pinned
        key; signed installs are not built yet), so until then the first install
        wins: trust on first use. Turn this off on a network you do not control
        and enrol over the local serial port instead.
      '';
    };
    localRouter = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Run a zenohd on loopback for the node (mw.lan.routerPort).";
    };
    routerPort = lib.mkOption {
      type = lib.types.port;
      default = if robot then 17450 else 17447;
      defaultText = lib.literalExpression "if services.mw-robot.enable then 17450 else 17447";
      description = ''
        The loopback port of the node's zenohd. A mesh robot's Envoy listens on
        127.0.0.1:17447 (services.mw-robot.envoy.zenohPort), so there the
        node's own router moves aside.
      '';
    };
    zenohdPackage = lib.mkOption {
      type = lib.types.package;
      description = "zenohd, of the zenoh release the node is built with.";
    };
    interfaces = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ "en*" "eth*" "wl*" ];
      description = "networkd Name= patterns that take DHCP (90-mw-lan).";
    };
    waitOnline = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Whether network-online.target waits for an IPv4 address on any link.
        Off on a board that may never get one; the node does not need it.
      '';
    };
    envFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/var/lib/mw-robot/robot.env";
      description = ''
        A runtime KEY=value file whose MW_NET_* give a static address
        (mw-net-config, see above). It is also read by the node. null: no
        static address service.
      '';
    };
    staticInterface = lib.mkOption {
      type = lib.types.str;
      default = "eth0";
      description = "The interface MW_NET_ADDRESS applies to when MW_NET_INTERFACE is unset.";
    };
    wifi.configFile = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "/var/lib/mw-robot/wpa_supplicant.conf";
      description = ''
        A runtime wpa_supplicant.conf: mw-wifi@<interface> runs wpa_supplicant
        on each wireless interface once it exists. null: no Wi-Fi of ours
        (a host may bring its own).
      '';
    };
  };

  config = lib.mkMerge [
    {
      services.mw-posix-node = {
        enable = true;
        listen = cfg.listen;
        zenohRouter = lib.mkDefault "tcp/127.0.0.1:${toString cfg.routerPort}";
        environment = {
          MW_POSIX_NODE_MACHINE_ID = "/run/mw-node/machine-id";
          # What the node answers per node over Zenoh (posix-node's sysnode.rs):
          # its info, log and manifest (read-only) and, to enrol it, the CSR
          # and the install. The gateway's allowlist, at most eight keys.
          MW_GATEWAY_SYS_ALLOW = lib.concatStringsSep "," (
            [ "sys/info" "sys/log" "sys/manifest" ]
            ++ lib.optionals cfg.provisionOverLan [ "sys/cert/csr" "sys/cert/install" ]
          );
        };
      };

      networking.firewall = {
        allowedTCPPorts = [ 7447 ];
        allowedUDPPorts = [ 5353 7446 ]; # DNS-SD; Zenoh multicast scouting (`mwctl scout`)
      };

      networking.useNetworkd = lib.mkDefault true;
      systemd.network = {
        enable = lib.mkDefault true;
        networks."90-mw-lan" = lib.mkDefault {
          matchConfig.Name = lib.concatStringsSep " " cfg.interfaces;
          networkConfig.DHCP = "yes";
        };
        wait-online = if cfg.waitOnline then {
          # Online means an IPv4 address on any link, not just a link-local
          # IPv6 one.
          extraArgs = [ "--any" "--ipv4" ];
          timeout = lib.mkDefault 30;
        } else {
          enable = false;
        };
      };

      systemd.services.mw-zenohd = lib.mkIf cfg.localRouter {
        description = "Zenoh router for the middleware node (loopback only)";
        wantedBy = [ "multi-user.target" ];
        before = [ "mw-posix-node.service" ];
        after = [ "network.target" ];
        serviceConfig = {
          ExecStart = "${lib.getExe' cfg.zenohdPackage "zenohd"} --config ${zenohdConfig}";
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
          MemoryMax = lib.mkDefault "128M";
        };
      };

      systemd.services.mw-posix-node = {
        after = [ "network-online.target" "mw-node-identity.service" ]
          ++ lib.optional cfg.localRouter "mw-zenohd.service";
        requires = [ "mw-node-identity.service" ];
        wants = [ "network-online.target" ]
          ++ lib.optional cfg.localRouter "mw-zenohd.service";
      };

      # An installed enrolment (`sys/cert/install` writes tls/env last) takes
      # effect by restarting the node, which then reads its router and TLS
      # directory. The pause lets the install's reply leave first.
      systemd.paths.mw-posix-node-enrolment = {
        wantedBy = [ "multi-user.target" ];
        pathConfig = {
          PathChanged = "${state}/tls/env";
          Unit = "mw-posix-node-restart.service";
        };
      };
      systemd.services.mw-posix-node-restart = {
        description = "Restart the middleware node to use its new enrolment";
        serviceConfig = {
          Type = "oneshot";
          ExecStartPre = "${pkgs.coreutils}/bin/sleep 3";
          ExecStart = "${pkgs.systemd}/bin/systemctl restart mw-posix-node.service";
        };
      };

      # A stable machine id for the node id hash (see the header).
      systemd.services.mw-node-identity = {
        description = "Stable machine id for the middleware node";
        wantedBy = [ "multi-user.target" ];
        before = [ "mw-posix-node.service" ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          RuntimeDirectory = "mw-node";
          RuntimeDirectoryPreserve = true;
        };
        path = [ pkgs.coreutils pkgs.gnugrep ];
        # The DMI and MAC steps hash exactly what nix/x86-base.nix hashed
        # before this module, so an x86 node keeps its id.
        script = ''
          usable() {
            case "$1" in
              ""|00000000000000000000000000000000|ffffffffffffffffffffffffffffffff) return 1 ;;
            esac
          }
          hex() { tr -d '\0\n-' | tr 'A-F' 'a-f'; }
          u=$(hex < /sys/class/dmi/id/product_uuid 2>/dev/null || true)
          if ! usable "$u"; then
            s=$(hex < /proc/device-tree/serial-number 2>/dev/null || true)
            u=""
            [ -n "$s" ] && u=$(printf 'serial %s' "$s" | sha256sum | cut -c1-32)
          fi
          for nic in e w; do
            usable "$u" && break
            m=$(cat /sys/class/net/$nic*/address 2>/dev/null | grep -v '^00:00:00:00:00:00$' | sort | head -1 || true)
            u=""
            [ -n "$m" ] && u=$(printf '%s\n' "$m" | sha256sum | cut -c1-32)
          done
          if ! usable "$u"; then
            u=$(hex < /etc/machine-id 2>/dev/null || true)
          fi
          printf '%s\n' "$u" > /run/mw-node/machine-id
          chmod 0644 /run/mw-node/machine-id
        '';
      };
    }

    (lib.mkIf (cfg.envFile != null) {
      systemd.services.mw-net-config = {
        description = "Static address from ${cfg.envFile} (MW_NET_ADDRESS)";
        wantedBy = [ "systemd-networkd.service" ];
        before = [ "systemd-networkd.service" ];
        unitConfig.DefaultDependencies = false;
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          EnvironmentFile = "-${cfg.envFile}";
          ExecStart = netConfig;
        };
      };
    })

    (lib.mkIf (cfg.wifi.configFile != null) {
      networking.wireless.enable = lib.mkDefault false;
      # Each wireless interface that appears wants its mw-wifi@ instance.
      services.udev.extraRules = ''
        ACTION=="add", SUBSYSTEM=="net", ENV{DEVTYPE}=="wlan", TAG+="systemd", ENV{SYSTEMD_WANTS}+="mw-wifi@%k.service"
      '';
      systemd.services."mw-wifi@" = {
        description = "wpa_supplicant on %i with ${cfg.wifi.configFile}";
        bindsTo = [ "sys-subsystem-net-devices-%i.device" ];
        wants = [ "network.target" ];
        after = [ "sys-subsystem-net-devices-%i.device" ];
        before = [ "network.target" ];
        unitConfig.ConditionPathExists = cfg.wifi.configFile;
        serviceConfig = {
          ExecStart = "${pkgs.wpa_supplicant}/bin/wpa_supplicant -i %i -D nl80211 -c ${cfg.wifi.configFile}";
          Restart = "always";
          RestartSec = "5s";
          MemoryMax = "32M";
          CapabilityBoundingSet = [ "CAP_NET_ADMIN" "CAP_NET_RAW" ];
          NoNewPrivileges = true;
          ProtectSystem = "strict";
          ProtectHome = true;
          PrivateTmp = true;
          ReadWritePaths = [ "/run" ];
        };
      };
    })
  ];
}
