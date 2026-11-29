# The middleware's x86_64 base system, as a NixOS module: the Linux node
# (mw-posix-node, nix/posix-node.nix) on a generic x86_64 machine, with its LAN
# side and its enrolment side. Nothing here is machine-specific, and nothing
# here is an orchestrator: a host that wants one (k3s, say) adds it on top
# (the nixos repo's rainier does).
#
# Networking and the node service are nix/lan-node.nix (mw.lan.*), the
# module every middleware image shares: DHCP on every link, the node on
# tcp/0.0.0.0:7447 with DNS-SD and Zenoh scouting, a zenohd on loopback, a
# stable node id, the firewall. The mw.x86 names of its options
# (listen, provisionOverLan, localRouter, zenohdPackage) still work. What is
# x86's own: SSH on (the host brings the keys), the TPM key and the state
# filesystem below.
#
# Provision: the node's identity is a certificate request it makes itself
# (`sys/cert/csr`), signed by the mesh CA (tools/mw-pki) and installed back
# (`sys/cert/install`, `just provision`); the key never leaves the node. With
# mw.x86.tpm the key lives in the TPM 2.0: a tpm2-pkcs11 token the node makes
# on first start, which its certificate store signs through (posix-node/src/
# cert.rs `Chip::Pkcs11`, the SecureChip trait). Without it the key is a file in
# the node's state directory.
#
# Persistence: on a live (tmpfs) root the state directory (the trust record,
# the certificate store, the TPM token's key blobs) is gone at reboot.
# mw.x86.stateLabel names an ext4 filesystem to mount there instead.
{ config, lib, pkgs, ... }:
let
  cfg = config.mw.x86;
  state = "/var/lib/mw-posix-node";
  tpm = cfg.tpm.enable;
  pkcs11 = config.security.tpm2.pkcs11.package;
  store = "${state}/tpm2-pkcs11";
  tpmEnv = {
    TPM2_PKCS11_STORE = store;
    TPM2_PKCS11_TCTI = "device:/dev/tpmrm0";
    TPM2TOOLS_TCTI = "device:/dev/tpmrm0";
    TPM2_PKCS11_BACKEND = "esysdb"; # no FAPI probing
    TPM2_PKCS11_LOG_LEVEL = "0";
  };
in
{
  imports = [
    ./lan-node.nix
    (lib.mkRenamedOptionModule [ "mw" "x86" "listen" ] [ "mw" "lan" "listen" ])
    (lib.mkRenamedOptionModule [ "mw" "x86" "provisionOverLan" ] [ "mw" "lan" "provisionOverLan" ])
    (lib.mkRenamedOptionModule [ "mw" "x86" "localRouter" ] [ "mw" "lan" "localRouter" ])
    (lib.mkRenamedOptionModule [ "mw" "x86" "zenohdPackage" ] [ "mw" "lan" "zenohdPackage" ])
  ];

  options.mw.x86 = {
    tpm = {
      enable = lib.mkEnableOption "the node's key in the TPM 2.0 (a tpm2-pkcs11 token)";
      tokenLabel = lib.mkOption { type = lib.types.str; default = "mw-node"; };
      keyLabel = lib.mkOption {
        type = lib.types.str;
        default = "mw-device";
        description = "The key's label in the token (MW_CERT_PKCS11_LABEL).";
      };
    };
    stateLabel = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "mw-state";
      description = ''
        The label of an ext4 filesystem to mount at ${state}, so the node's
        state survives a reboot of a live system. null: the state lives on
        whatever the root is.
      '';
    };
  };

  config = {
    # With the TPM: the token's settings (the node signs through it).
    services.mw-posix-node = lib.mkIf tpm {
      environment = tpmEnv // {
        MW_CERT_PKCS11_LABEL = cfg.tpm.keyLabel;
        PKCS11_MODULE = "${pkcs11}/lib/libtpm2_pkcs11.so";
        PKCS11_TOKEN = cfg.tpm.tokenLabel;
      };
      # The TPM device node is group tss; a non-empty list also lifts the
      # module's PrivateDevices.
      supplementaryGroups = [ "tss" ];
    };

    services.openssh = {
      enable = lib.mkDefault true;
      settings.PasswordAuthentication = lib.mkDefault false;
    };

    systemd.services.mw-posix-node = lib.mkIf tpm {
      after = [ "mw-tpm-provision.service" ];
      wants = [ "mw-tpm-provision.service" ];
      # The token's PIN, written by mw-tpm-provision.
      serviceConfig.EnvironmentFile = [ "-${state}/tpm.env" ];
    };

    # The token the node signs through, made once (its presence is tpm.env).
    systemd.services.mw-tpm-provision = lib.mkIf tpm {
      description = "Make the middleware node's TPM token (tpm2-pkcs11)";
      before = [ "mw-posix-node.service" ];
      unitConfig.ConditionPathExists = [ "/dev/tpmrm0" "!${state}/tpm.env" ];
      environment = tpmEnv;
      path = [ pkgs.tpm2-pkcs11.bin pkgs.openssl pkgs.coreutils ];
      serviceConfig = {
        Type = "oneshot";
        User = "mw-posix-node";
        Group = "mw-posix-node";
        SupplementaryGroups = [ "tss" ];
        StateDirectory = "mw-posix-node";
        StateDirectoryMode = "0700";
        UMask = "0077";
      };
      script = ''
        set -eu
        pin=$(openssl rand -hex 16)
        sopin=$(openssl rand -hex 16)
        mkdir -p ${store}
        tpm2_ptool init --path ${store} >/dev/null
        tpm2_ptool addtoken --path ${store} --pid=1 --label=${cfg.tpm.tokenLabel} \
          --sopin="$sopin" --userpin="$pin" >/dev/null
        # Last, so a half-made token is made again.
        printf 'PKCS11_PIN=%s\n' "$pin" > ${state}/tpm.env
      '';
    };

    security.tpm2 = lib.mkIf tpm {
      enable = true;
      pkcs11.enable = true;
    };

    fileSystems.${state} = lib.mkIf (cfg.stateLabel != null) {
      device = "/dev/disk/by-label/${cfg.stateLabel}";
      fsType = "ext4";
      options = [ "noatime" "nofail" "x-systemd.device-timeout=10s" ];
    };

    # efibootmgr: a booted node can set the firmware's next boot (a re-test of a
    # live system from a machine whose firmware boots another disk first).
    environment.systemPackages = [ pkgs.efibootmgr ]
      ++ lib.optionals tpm [ pkgs.tpm2-tools pkgs.tpm2-pkcs11.bin ];
  };
}
