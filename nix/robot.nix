# NixOS module: a Linux robot on the mesh (design.md MS43-MS45).
#
#   spire-agent      join_token node attestation against the cluster's SPIRE
#                    server; the token and the trust bundle are runtime
#                    files, so the image holds no secrets
#   spiffe-helper    as the robot user (uid 1000, the registration selector
#                    `unix:uid:1000`): keeps the robot's X509-SVID, key and
#                    bundle in /run/spiffe
#   mw-envoy         loopback h2c and TCP listeners, mTLS with that SVID to
#                    the Istio ingress gateway (nix/robot/envoy.yaml)
#   mw-robot         the robot app, as the robot user, talking h2c and Zenoh
#                    to the local Envoy only
#
# Runtime file contract, directory /var/lib/mw-robot (see README "Robot VM"):
#   join-token     the token `just helm::robot-join <name> unix:uid:1000` prints
#   bundle.spiffe  the trust bundle, SPIFFE format (ConfigMap
#                  spire-system/spire-bundle, key bundle.spiffe)
#   robot.env      KEY=value lines over environmentDefaults; read by
#                  spire-agent, mw-envoy and mw-robot. `mw robot enroll`
#                  writes it with every server setting
#
# No server is built in. The six server settings (agentVars and envoyVars
# below) have no default: a system sets them in environmentDefaults, or
# sets serverFromEnvFile and leaves them to robot.env; one that does
# neither fails an assertion naming what is missing. A setting still unset
# when spire-agent or mw-envoy starts stops that unit with exit status 78
# and a line naming the variable, and the unit is not restarted.
#
# spire-agent starts only once join-token and bundle.spiffe exist
# (ConditionPathExists). mw-envoy starts regardless when every setting of
# its own is in environmentDefaults, so an unprovisioned robot boots with
# Envoy up and no identity; when it depends on robot.env it starts only
# once that file exists. The other units start regardless.
{ config, lib, pkgs, ... }:
let
  cfg = config.services.mw-robot;
  stateDir = "/var/lib/mw-robot";
  envFile = "${stateDir}/robot.env";
  spiffeDir = "/run/spiffe";
  certDir = "/run/mw-envoy/certs";
  agentSocket = config.services.spire.agent.settings.agent.socket_path;

  sdsSvid = pkgs.replaceVars ./robot/sds-svid.yaml { inherit certDir; };
  sdsBundle = pkgs.replaceVars ./robot/sds-bundle.yaml { inherit certDir; };
  envoyTemplate = pkgs.replaceVars ./robot/envoy.yaml {
    adminPort = toString cfg.envoy.adminPort;
    httpPort = toString cfg.envoy.httpPort;
    zenohPort = toString cfg.envoy.zenohPort;
    inherit (cfg) trustDomain;
    inherit certDir sdsSvid sdsBundle;
  };
  helperConf = pkgs.replaceVars ./robot/spiffe-helper.conf {
    inherit agentSocket spiffeDir;
  };

  # The server settings, none with a default. spire-agent's:
  agentVars = [ "MW_SPIRE_SERVER_ADDRESS" ];
  # Envoy's: the runtime variables envoy.yaml takes (envsubst's allow list).
  envoyVars = [ "MW_GATEWAY_ADDRESS" "MW_GATEWAY_PORT" "MW_GATEWAY_SNI"
                "MW_ZENOH_GATEWAY_PORT" "MW_ZENOH_SNI" ];
  # Those environmentDefaults does not set: robot.env has to.
  unset = lib.filter (v: (cfg.environmentDefaults.${v} or "") == "");
  missing = unset (agentVars ++ envoyVars);

  # `mw-require-env <unit> <VAR>... -- <command>...`: runs the command
  # when every variable is set and not empty. Otherwise names each missing
  # one and exits 78 (EX_CONFIG), which the units do not restart on. It is
  # the unit's main process, since RestartPreventExitStatus does not cover
  # ExecStartPre.
  requireEnv = pkgs.writeShellScript "mw-require-env" ''
    set -eu
    unit=$1
    shift
    bad=0
    while [ "$1" != -- ]; do
      if [ -z "$(${pkgs.coreutils}/bin/printenv "$1" || true)" ]; then
        echo "$unit: $1 is not set: set it in ${envFile} (mw robot enroll writes it) or in services.mw-robot.environmentDefaults" >&2
        bad=1
      fi
      shift
    done
    shift
    [ "$bad" = 0 ] || exit 78
    exec "$@"
  '';
  require = unit: vars: "${requireEnv} ${unit} ${lib.concatStringsSep " " vars} -- ";

  # Renders the Envoy config, and seeds certDir with a throwaway
  # self-signed pair so Envoy starts (and watches certDir) before the robot
  # has an identity. Upstream mTLS fails until the real SVID is copied in.
  envoyPrepare = pkgs.writeShellScript "mw-envoy-prepare" ''
    set -eu
    export PATH=${lib.makeBinPath [ pkgs.envsubst pkgs.openssl pkgs.coreutils ]}
    envsubst '${lib.concatMapStringsSep " " (v: "\${${v}}") envoyVars}' \
      < ${envoyTemplate} > /run/mw-envoy/envoy.yaml
    mkdir -p ${certDir}
    if [ ! -s ${certDir}/svid.pem ]; then
      openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 \
        -nodes -days 1 -subj /CN=unprovisioned \
        -keyout ${certDir}/svid_key.pem -out ${certDir}/svid.pem 2>/dev/null
      cp ${certDir}/svid.pem ${certDir}/bundle.pem
    fi
  '';

  # Copies spiffe-helper's files into certDir, each through a rename so
  # Envoy's directory watch fires and never reads a half-written file.
  copyCerts = pkgs.writeShellScript "mw-envoy-certs" ''
    set -eu
    export PATH=${lib.makeBinPath [ pkgs.coreutils ]}
    [ -d ${certDir} ] || exit 0
    for f in svid.pem svid_key.pem bundle.pem; do
      install -m 0400 -o mw-envoy -g mw-envoy ${spiffeDir}/$f ${certDir}/.$f.new
      mv -f ${certDir}/.$f.new ${certDir}/$f
    done
  '';
in
{
  options.services.mw-robot = {
    enable = lib.mkEnableOption "the middleware robot stack (SPIRE agent, spiffe-helper, Envoy, robot app)";

    package = lib.mkOption {
      type = lib.types.package;
      description = "The robot app; its `meta.mainProgram` is run.";
    };

    args = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "Arguments to the robot app.";
    };

    name = lib.mkOption {
      type = lib.types.str;
      default = "robot";
      description = "The robot's name (MW_ROBOT_NAME); its SPIFFE ID is spiffe://<trustDomain>/robot/<name> by the server's registration.";
    };

    uid = lib.mkOption {
      type = lib.types.int;
      default = 1000;
      description = "The robot user's uid: the workload selector `unix:uid:<uid>` the SPIRE registration names.";
    };

    trustDomain = lib.mkOption {
      type = lib.types.str;
      default = "infra.local";
      description = "SPIFFE trust domain of the SPIRE server and the gateway.";
    };

    spireServerPort = lib.mkOption {
      type = lib.types.port;
      default = 30081;
      description = "The SPIRE server's port (the lab's NodePort passthrough).";
    };

    environmentDefaults = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      example = {
        MW_SPIRE_SERVER_ADDRESS = "node.example.test";
        MW_GATEWAY_ADDRESS = "node.example.test";
        MW_GATEWAY_PORT = "30443";
        MW_GATEWAY_SNI = "apps.example.test";
        MW_ZENOH_GATEWAY_PORT = "30443";
        MW_ZENOH_SNI = "zenohd.apps.example.test";
      };
      description = ''
        Runtime settings, each overridable by ${envFile}. The server
        settings have no default: ${lib.concatStringsSep ", " (agentVars ++ envoyVars)}
        (the SPIRE server's address; the mesh gateway's address, its port
        and TLS server name for the robots' h2c, and its port and TLS
        server name for the Zenoh router). Set all six here, or set
        `serverFromEnvFile`.
      '';
    };

    serverFromEnvFile = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = ''
        The server settings `environmentDefaults` leaves out arrive in
        ${envFile} at run time (`mw robot enroll` writes all six), so the
        system is built without them. mw-envoy then starts only once that
        file exists, and it and spire-agent refuse to start, naming the
        variable, while a setting is still missing.
      '';
    };

    envoy = {
      adminPort = lib.mkOption { type = lib.types.port; default = 15000; description = "Envoy admin, loopback."; };
      httpPort = lib.mkOption { type = lib.types.port; default = 15001; description = "h2c listener, loopback."; };
      zenohPort = lib.mkOption { type = lib.types.port; default = 17447; description = "Zenoh TCP listener, loopback."; };
      # envoy-bin, Envoy's release binary: nixpkgs' Bazel source build is
      # not in the binary cache and its dependency tarball no longer
      # matches its hash (nixos-26.05, envoy 1.36.10).
      package = lib.mkPackageOption pkgs "envoy-bin" { };
      concurrency = lib.mkOption {
        type = lib.types.nullOr lib.types.ints.positive;
        default = null;
        description = "Envoy's --concurrency (worker threads); null: one per CPU, Envoy's default. The Pi image sets 1 to save memory.";
      };
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [{
      assertion = missing == [ ] || cfg.serverFromEnvFile;
      message = ''
        services.mw-robot: no server is built in, and ${lib.concatStringsSep ", " missing} ${if lib.length missing == 1 then "is" else "are"} not set.
        Set ${if lib.length missing == 1 then "it" else "them"} in services.mw-robot.environmentDefaults, or set
        services.mw-robot.serverFromEnvFile = true when ${envFile} supplies
        ${if lib.length missing == 1 then "it" else "them"} at run time (`mw robot enroll` writes that file).'';
    }];

    users.users.robot = {
      isNormalUser = true;
      inherit (cfg) uid;
      group = "robot";
    };
    users.groups.robot = { };
    users.users.mw-envoy = { isSystemUser = true; group = "mw-envoy"; };
    users.groups.mw-envoy = { };

    systemd.tmpfiles.rules = [
      "d ${stateDir} 0755 root root -"
      "d ${spiffeDir} 0750 robot robot -"
    ];

    environment.systemPackages = [ pkgs.spiffe-helper cfg.envoy.package ];
    environment.variables.SPIFFE_ENDPOINT_SOCKET = agentSocket;

    services.spire.agent = {
      enable = true;
      settings = {
        agent = {
          trust_domain = cfg.trustDomain;
          server_address = "$MW_SPIRE_SERVER_ADDRESS";
          server_port = cfg.spireServerPort;
          join_token_file = "$CREDENTIALS_DIRECTORY/join-token";
          trust_bundle_path = "$CREDENTIALS_DIRECTORY/bundle.spiffe";
          trust_bundle_format = "spiffe";
        };
        plugins = {
          KeyManager.disk.plugin_data.directory = "$STATE_DIRECTORY";
          NodeAttestor.join_token.plugin_data = { };
          WorkloadAttestor.unix.plugin_data = { };
        };
      };
    };
    systemd.services.spire-agent = {
      unitConfig.ConditionPathExists = [ "${stateDir}/join-token" "${stateDir}/bundle.spiffe" ];
      environment = lib.getAttrs (lib.subtractLists (unset agentVars) agentVars) cfg.environmentDefaults;
      serviceConfig = {
        EnvironmentFile = "-${envFile}";
        # The spire module's command line (nixpkgs, services/security/
        # spire/agent.nix) behind the check for the server's address.
        ExecStart = let agent = config.services.spire.agent; in lib.mkForce (
          require "spire-agent" agentVars
          + "${lib.getExe' agent.package "spire-agent"} run "
          + lib.cli.toCommandLineShellGNU { } { inherit (agent) expandEnv; config = agent.configFile; });
        RestartPreventExitStatus = 78;
        LoadCredential = [
          "join-token:${stateDir}/join-token"
          "bundle.spiffe:${stateDir}/bundle.spiffe"
        ];
        RestartSec = "5s";
      };
    };

    systemd.services.spiffe-helper = {
      description = "spiffe-helper: the robot's X509-SVID on disk";
      wantedBy = [ "multi-user.target" ];
      after = [ "spire-agent.service" ];
      serviceConfig = {
        ExecStart = "${pkgs.spiffe-helper}/bin/spiffe-helper -config ${helperConf}";
        User = "robot";
        Group = "robot";
        Restart = "always";
        RestartSec = "5s";
      };
    };

    # A new bundle.pem is the last file spiffe-helper writes per renewal.
    systemd.paths.mw-envoy-certs = {
      wantedBy = [ "multi-user.target" ];
      pathConfig.PathChanged = "${spiffeDir}/bundle.pem";
    };
    systemd.services.mw-envoy-certs = {
      description = "Copy the robot SVID to Envoy";
      after = [ "mw-envoy.service" ];
      serviceConfig = { Type = "oneshot"; ExecStart = copyCerts; };
    };

    systemd.services.mw-envoy = {
      description = "Envoy: robot loopback listeners, mTLS to the mesh gateway";
      wantedBy = [ "multi-user.target" ];
      after = [ "network-online.target" ];
      wants = [ "network-online.target" ];
      # With a setting left to robot.env, an unprovisioned robot holds
      # Envoy back, as it does spire-agent, instead of failing the unit.
      unitConfig.ConditionPathExists = lib.mkIf (unset envoyVars != [ ]) envFile;
      environment = cfg.environmentDefaults;
      serviceConfig = {
        EnvironmentFile = "-${envFile}";
        User = "mw-envoy";
        Group = "mw-envoy";
        RuntimeDirectory = "mw-envoy";
        RuntimeDirectoryMode = "0750";
        ExecStartPre = envoyPrepare;
        ExecStart = require "mw-envoy" envoyVars
          + "${cfg.envoy.package}/bin/envoy --log-level info -c /run/mw-envoy/envoy.yaml"
          + lib.optionalString (cfg.envoy.concurrency != null) " --concurrency ${toString cfg.envoy.concurrency}";
        RestartPreventExitStatus = 78;
        # Pick up an SVID issued before Envoy started.
        ExecStartPost = "+${pkgs.bash}/bin/sh -c '[ -s ${spiffeDir}/bundle.pem ] && ${copyCerts} || true'";
        Restart = "always";
        RestartSec = "2s";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
      };
    };

    systemd.services.mw-robot = {
      description = "Robot app (h2c and Zenoh through the local Envoy)";
      wantedBy = [ "multi-user.target" ];
      after = [ "mw-envoy.service" "spiffe-helper.service" ];
      environment = cfg.environmentDefaults // {
        MW_ROBOT_NAME = cfg.name;
        MW_ROBOT_UPSTREAM = "http://127.0.0.1:${toString cfg.envoy.httpPort}";
        MW_ZENOH_ROUTER = "tcp/127.0.0.1:${toString cfg.envoy.zenohPort}";
        MW_SPIFFE_DIR = spiffeDir;
        SPIFFE_ENDPOINT_SOCKET = agentSocket;
      };
      serviceConfig = {
        EnvironmentFile = "-${envFile}";
        ExecStart = lib.escapeShellArgs ([ (lib.getExe cfg.package) ] ++ cfg.args);
        User = "robot";
        Group = "robot";
        Restart = "on-failure";
        RestartSec = "5s";
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
      };
    };
  };
}
