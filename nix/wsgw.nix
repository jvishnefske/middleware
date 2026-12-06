# The browser's way onto the mesh (design.md M9, docs/wsgw.md).
#
# `mw-wsgw` terminates a browser's WebSocket, checks an OIDC bearer by
# introspection, and speaks the mesh on its own behalf as a zenoh client
# holding a `tool-<name>` identity. It never signs anything: the page
# signs with a key it cannot itself read and the node verifies against the
# key it pinned, so a compromised endpoint can deny service and read
# telemetry but cannot change what a node runs.
#
# Two things are deliberately NOT in this module, because getting them
# wrong is worse than not having them:
#
#   * The introspection client's secret. It comes from an
#     `EnvironmentFile`, never from `environment`, which lands in a
#     world-readable unit file.
#   * TLS. This serves plain HTTP on loopback or a cluster-internal
#     address and something in front of it terminates TLS -- an ingress,
#     or a reverse proxy. A service that both terminates TLS and holds a
#     mesh identity would be two secrets in one blast radius.
{ config, lib, pkgs, ... }:
let
  cfg = config.services.mw-wsgw;
in
{
  options.services.mw-wsgw = {
    enable = lib.mkEnableOption "the WebSocket endpoint a browser reaches a node through";

    package = lib.mkOption {
      type = lib.types.package;
      description = "The mw-wsgw build to run.";
    };

    listen = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1:8099";
      description = ''
        Where to listen, `host:port`. Loopback by default: something in
        front terminates TLS (module comment), so binding a routable
        address is a deliberate choice rather than the default.
      '';
    };

    authIssuer = lib.mkOption {
      type = lib.types.str;
      example = "https://auth.example.com/realms/example";
      description = ''
        The OIDC issuer, as `MW_AUTH_ISSUER`. Introspection goes to
        `<issuer>/protocol/openid-connect/token/introspect`, and a token
        whose `iss` is not exactly this is refused.
      '';
    };

    audience = lib.mkOption {
      type = lib.types.str;
      default = "mw-wsgw";
      description = ''
        The audience a token must carry, as `MW_WSGW_AUDIENCE`. The realm
        needs an audience mapper naming it, or every token fails this
        check -- see docs/wsgw.md.
      '';
    };

    clients = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "mw-wsgw" ];
      description = ''
        The OIDC client ids whose tokens are accepted (`azp` or
        `client_id`), as `MW_WSGW_CLIENTS`. Empty accepts none, which is
        the safe default for a value nobody has set.
      '';
    };

    allow = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "operator@example.com" ];
      description = ''
        The verified email addresses that may operate a node, as
        `MW_WSGW_ALLOW`. Empty allows nobody.
      '';
    };

    allowKeys = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = ''
        The request keys a page may reach, as `MW_WSGW_ALLOW_KEYS`; empty
        takes the endpoint's own default (the deploy keys and the
        read-only keys). `sys/trust/*`, `sys/fw/*`, `sys/os/*` and
        `sys/cert/*` are refused whatever is listed here.
      '';
    };

    allowTelemetry = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      example = [ "app/telemetry/" ];
      description = ''
        The telemetry key expressions a page may subscribe to, as
        `MW_WSGW_ALLOW_TELEMETRY`. Empty means no telemetry, which is the
        default on purpose: **the router's ACL has to grant these to this
        endpoint's certificate as well**, and a zenoh rule covers a
        message only if the rule's key includes it -- so this list and the
        router's `key_exprs` are two changes, not one (docs/wsgw.md).
      '';
    };

    zenohRouter = lib.mkOption {
      type = lib.types.str;
      example = "tls/mesh.example.com:7447";
      description = ''
        The mesh router, as `MW_ZENOH_ROUTER`. A `tls/` locator: TLS
        parameters are attached only to those, so a `tcp/` locator here
        would connect unencrypted with the credentials ignored.
      '';
    };

    tlsDir = lib.mkOption {
      type = lib.types.str;
      default = "/var/lib/mw-wsgw/tls";
      description = ''
        The mesh identity directory, as `MW_ZENOH_TLS_DIR`: files named
        `ca`, `cert` and `key`. `cert` is the leaf **followed by its
        issuing CA** and `ca` is the root -- a bare leaf is refused by a
        router that holds only the root and cannot build the path.
      '';
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = ''
        A file holding `MW_WSGW_INTROSPECT_CLIENT=<id>:<secret>`. The
        secret belongs here and nowhere else: `environment` lands in a
        world-readable unit file.
      '';
    };

    environment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Extra environment, merged last. Not for secrets.";
    };

    memoryMax = lib.mkOption {
      type = lib.types.str;
      default = "256M";
      description = "systemd MemoryMax for the service.";
    };

    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Open the listen port. Off by default: see `listen`.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.allow != [ ] && cfg.clients != [ ];
        message =
          "services.mw-wsgw: allow and clients must both be set, or the endpoint accepts nobody and is only pretending to run.";
      }
      {
        assertion = lib.hasPrefix "tls/" cfg.zenohRouter;
        message =
          "services.mw-wsgw.zenohRouter must be a tls/ locator: TLS parameters are attached only to those, so a tcp/ one connects unencrypted with the mesh credentials ignored.";
      }
      {
        assertion = cfg.environmentFile != null;
        message =
          "services.mw-wsgw.environmentFile must hold MW_WSGW_INTROSPECT_CLIENT: introspection needs the resource server's credentials, and they must not go in the unit file.";
      }
    ];

    networking.firewall = lib.mkIf cfg.openFirewall {
      allowedTCPPorts = [ (lib.toInt (lib.last (lib.splitString ":" cfg.listen))) ];
    };

    users.users.mw-wsgw = {
      isSystemUser = true;
      group = "mw-wsgw";
    };
    users.groups.mw-wsgw = { };

    systemd.services.mw-wsgw = {
      description = "The browser's WebSocket endpoint onto the mesh";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      environment = {
        MW_WSGW_LISTEN = cfg.listen;
        MW_AUTH_ISSUER = cfg.authIssuer;
        MW_WSGW_AUDIENCE = cfg.audience;
        MW_WSGW_CLIENTS = lib.concatStringsSep "," cfg.clients;
        MW_WSGW_ALLOW = lib.concatStringsSep "," cfg.allow;
        MW_WSGW_ALLOW_KEYS = lib.concatStringsSep "," cfg.allowKeys;
        MW_WSGW_ALLOW_TELEMETRY = lib.concatStringsSep "," cfg.allowTelemetry;
        MW_ZENOH_ROUTER = cfg.zenohRouter;
        MW_ZENOH_TLS_DIR = cfg.tlsDir;
      } // cfg.environment;
      # A restart loop must not be rate-limited into staying down: the
      # endpoint is useless while it is not running, and the identity
      # provider being briefly unreachable is a normal thing.
      unitConfig.StartLimitIntervalSec = 0;
      serviceConfig = {
        EnvironmentFile = lib.optional (cfg.environmentFile != null) "${cfg.environmentFile}";
        ExecStart = lib.getExe cfg.package;
        User = "mw-wsgw";
        Group = "mw-wsgw";
        StateDirectory = "mw-wsgw";
        StateDirectoryMode = "0700";
        Restart = "always";
        RestartSec = "2s";
        RestartSteps = 6;
        RestartMaxDelaySec = "60s";
        MemoryMax = cfg.memoryMax;
        CapabilityBoundingSet = "";
        AmbientCapabilities = "";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        PrivateDevices = true;
        ProtectKernelTunables = true;
        ProtectKernelModules = true;
        ProtectKernelLogs = true;
        ProtectControlGroups = true;
        ProtectClock = true;
        ProtectHostname = true;
        ProtectProc = "invisible";
        # AF_NETLINK: the zenoh client lists the network interfaces
        # (getifaddrs) when it opens a session, as mw-posix-node's unit
        # records for the same reason.
        RestrictAddressFamilies = [ "AF_INET" "AF_INET6" "AF_UNIX" "AF_NETLINK" ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        LockPersonality = true;
        SystemCallArchitectures = "native";
        SystemCallFilter = [ "@system-service" "~@privileged" ];
        UMask = "0077";
      };
    };
  };
}
