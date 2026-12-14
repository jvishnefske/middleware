{
  description = "middleware: static service binaries, OCI images, the robot VM and their checks";

  # nixos-26.05 rather than the lab repo's nixos-24.11: 24.11 has neither
  # spiffe-helper nor zenoh, and its spire (1.11) is four minors behind the
  # lab's SPIRE server (chart spire-0.30.3, SPIRE 1.15.3); 26.05 ships spire
  # 1.15.1, spiffe-helper 0.11 and envoy 1.36.
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The real Rust std on *-unknown-linux-none (no libc): its patches,
    # runtime, target JSON and pinned nightly. Its sources only; the
    # toolchain and the patched std are built here, for both build
    # machines (nix/linux-none.nix).
    rust-std = {
      url = "github:jvishnefske/rust-std";
      flake = false;
    };
  };

  outputs = { self, nixpkgs, crane, rust-overlay, rust-std }:
    let
      system = "x86_64-linux";
      armSystem = "aarch64-linux";
      pkgsFor = s: import nixpkgs {
        system = s;
        overlays = [ rust-overlay.overlays.default ];
      };
      pkgs = pkgsFor system;
      # The native aarch64 package set: built natively on aarch64 (CI), and
      # on x86_64 only a source of cache.nixos.org substitutes (the Pi
      # kernel and Envoy, nix/robot-pi-sd.nix).
      pkgsArm = pkgsFor armSystem;
      inherit (pkgs) lib;

      # The cargo workspace without the parts that are not in it (the
      # firmware and payload workspaces, the web app) or that do not affect
      # the build (nix files, prose), so editing them rebuilds nothing.
      # payloads/jpeg and payloads/sdk stay: tools/payload-sim depends on
      # them by path. esp-base's library (firmware/Cargo.toml, build.rs and
      # src) stays: posix-node depends on it by path; its build script only
      # adds linker arguments for ESP targets.
      src = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.difference ./. (lib.fileset.unions [
          (lib.fileset.difference ./firmware (lib.fileset.unions [
            ./firmware/Cargo.toml
            ./firmware/build.rs
            ./firmware/src
          ]))
          ./firmware-esp8266
          (lib.fileset.difference ./payloads (lib.fileset.unions [ ./payloads/jpeg ./payloads/sdk ]))
          ./nix
          ./flake.nix
          ./flake.lock
          ./scripts
          ./README.md
          ./CHANGELOG.md
          ./design.md
          (lib.fileset.difference ./web ./web/protocol-wasm)
          (lib.fileset.maybeMissing ./target)
        ]);
      };

      # mw-posix-node linked dynamically against glibc: a host whose node loads
      # a PKCS#11 module (the TPM, tpm2-pkcs11) needs `dlopen`, which a binary
      # without libc does not have. Everything else uses the libc-free one
      # (packages.mw-posix-node). The native toolchain, no cross compiler;
      # stable rustc, pinned, which also runs the clippy gate.
      gnuCrane = (crane.mkLib pkgs).overrideToolchain
        (pkgs.rust-bin.stable."1.95.0".minimal.override { extensions = [ "clippy" ]; });
      gnuCommon = {
        inherit src;
        pname = "mw-posix-node-gnu";
        version = (gnuCrane.crateNameFromCargoToml { cargoToml = ./posix-node/Cargo.toml; }).version;
        strictDeps = true;
        doCheck = false;
      };
      posixNodeGnu = gnuCrane.buildPackage (gnuCommon // {
        cargoArtifacts = gnuCrane.buildDepsOnly (gnuCommon // {
          cargoExtraArgs = "--locked -p mw-posix-node";
        });
        cargoExtraArgs = "--locked -p mw-posix-node --bin mw-posix-node";
        meta.mainProgram = "mw-posix-node";
      });
      # The multicall binary with glibc, for the same reason: `mw key`,
      # `mw pki` and every `--pkcs11` option dlopen() a PKCS#11 module.
      mwGnuCommon = gnuCommon // {
        pname = "mw-gnu";
        version = (gnuCrane.crateNameFromCargoToml { cargoToml = ./tools/mw/Cargo.toml; }).version;
      };
      mwGnu = gnuCrane.buildPackage (mwGnuCommon // {
        cargoArtifacts = gnuCrane.buildDepsOnly (mwGnuCommon // {
          cargoExtraArgs = "--locked -p mw";
        });
        cargoExtraArgs = "--locked -p mw --bin mw";
        meta.mainProgram = "mw";
      });

      # nix/binaries.nix entries whose crate directory exists (mw-posix-node
      # joins once posix-node/ lands).
      binaryList = lib.filterAttrs
        (_: b: builtins.pathExists (./. + "/${b.dir}/Cargo.toml"))
        (import ./nix/binaries.nix);

      # The service binaries and zenohd on x86_64-unknown-linux-none: the
      # real std with no libc (rust-std), static non-PIE executables
      # (design.md MS40, MS59).
      rust = import ./nix/linux-none.nix {
        inherit pkgs lib src;
        rustStd = rust-std;
        binaries = binaryList;
      };
      # The same binaries for aarch64 (design.md MS49): cross compiled on
      # x86_64, native on aarch64.
      armTarget = "aarch64-unknown-linux-none";
      rustArmCross = import ./nix/linux-none.nix {
        inherit pkgs lib src;
        rustStd = rust-std;
        binaries = binaryList;
        target = armTarget;
      };
      rustArmNative = import ./nix/linux-none.nix {
        pkgs = pkgsArm;
        inherit lib src;
        rustStd = rust-std;
        binaries = binaryList;
        target = armTarget;
      };

      # Clippy over the runner crate and its examples, with the gate's
      # flags, on stable rustc (lints do not depend on the target).
      clippy = gnuCrane.cargoClippy {
        inherit src;
        pname = "mw-service-clippy";
        version = "0.0.0";
        strictDeps = true;
        cargoArtifacts = gnuCrane.buildDepsOnly {
          inherit src;
          pname = "mw-service";
          version = "0.0.0";
          strictDeps = true;
          cargoExtraArgs = "--locked -p mw-service";
        };
        cargoExtraArgs = "--locked -p mw-service";
        cargoClippyExtraArgs = "--all-targets -- -D warnings";
      };

      # Image tag and labels: the commit for a clean tree, `dev` otherwise.
      tag = self.shortRev or "dev";
      images = import ./nix/images.nix {
        inherit pkgs lib tag;
        source = "https://github.com/jvishnefske/middleware";
        revision = self.rev or "dirty";
      };

      bins = rust.binaries // {
        zenohd = rust.zenohd;
        mw-posix-node-gnu = posixNodeGnu;
        mw-gnu = mwGnu;
      };
      imagePackages = lib.mapAttrs' (name: exe:
        lib.nameValuePair "image-${name}" (images.mkImage name exe)) bins;

      # The robot app (nix/binaries.nix lists mw-robot).
      robotPackage = rust.binaries.mw-robot;
      labMac = "52:54:00:66:00:21";
      labAddress = "192.168.66.21/24";

      robotVm = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          ./nix/robot-vm.nix
          {
            services.mw-robot.package = robotPackage;
            mw.lab = { mac = labMac; address = labAddress; };
          }
        ];
      };
      vm = robotVm.config.virtualisation.vmVariant.system.build.vm;

      # The Pi robot (nix/robot-pi.nix on nix/robot-pi-sd.nix): `native`
      # evaluates for an aarch64 build machine, `cross` for x86_64.
      #
      # The role takes its binaries through the services' `package` options,
      # so one module hands it a whole package set.
      piPackages = bs: {
        services.mw-robot.package = bs.mw-robot;
        services.mw-gateway.package = bs.mw-gateway;
        # The Linux payload host joins the image as soon as its crate lands
        # (nix/binaries.nix); until then nix/robot-pi.nix's settings for it
        # are inert.
        services.mw-posix-node = lib.mkIf (bs ? mw-posix-node) {
          enable = true;
          package = bs.mw-posix-node;
        };
      };
      # Cross compiling the Pi on x86_64: the kernel and envoy-bin (an
      # upstream binary patched for the native glibc) come from the native
      # aarch64 package set, which cache.nixos.org already holds, so the
      # kernel is not compiled.
      piCross = {
        nixpkgs.buildPlatform = system;
        boot.kernelPackages = pkgsArm.linuxPackages;
        services.mw-robot.envoy.package = pkgsArm.envoy-bin;
        # U-Boot for the firmware partition (sd-image-aarch64's
        # populateFirmwareCommands) also comes from the native set: it is a
        # cache.nixos.org substitute, and cross building it locally fails under
        # Determinate Nix 2.33 ("path ... is too large ...; limit is 52 bytes",
        # its empty structured-attrs outputChecks read as a size limit).
        # (nix/robot-pi-sd.nix used to read a `nativePkgs` argument that no
        # module system call passes any more, so the image did not evaluate.)
        nixpkgs.overlays = [
          (_: _: {
            inherit (pkgsArm) ubootRaspberryPi3_64bit ubootRaspberryPi4_64bit;
          })
        ];
      };
      robotPi = { native }: nixpkgs.lib.nixosSystem {
        modules = [
          ./nix/robot-pi.nix
          ./nix/robot-pi-sd.nix
          (piPackages (if native then rustArmNative.binaries else rustArmCross.binaries))
        ] ++ lib.optional (!native) piCross;
      };
      robotPiNative = robotPi { native = true; };
      robotPiCross = robotPi { native = false; };
      sdImageOf = c: c.config.system.build.sdImage;

      # The Kria KD240 middleware node (nix/kd240.nix on nix/kd240-sd.nix):
      # the base image the cnc-lathe-emco-makeict repo extends. Cross-
      # compiled on x86_64 (the kernel cannot come from the cache).
      kd240 = nixpkgs.lib.nixosSystem {
        modules = [
          ./nix/kd240.nix
          ./nix/kd240-sd.nix
          {
            services.mw-posix-node.package = rustArmCross.binaries.mw-posix-node;
            mw.zenohd.package = rustArmCross.zenohd;
            services.mw-gateway = lib.mkIf (binaryList ? mw-gateway) {
              enable = true;
              package = rustArmCross.binaries.mw-gateway;
            };
          }
        ];
      };
      kd240Services = [ "mw-posix-node" "mw-zenohd" "sshd" ]
        ++ lib.optional (binaryList ? mw-gateway) "mw-gateway";

      # The x86_64 base system (nix/x86-base-image.nix) with the TPM key on.
      x86Base = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [ self.nixosModules.x86-base-image { mw.x86.tpm.enable = true; } ];
      };

      # The end-to-end demo's client: the base as a QEMU VM (nix/demo-vm.nix).
      x86Demo = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [ self.nixosModules.x86-base-image ./nix/demo-vm.nix ];
      };

      # The services the Pi must have (checks.robot-pi-eval, robot-pi-image).
      piServices = [ "mw-robot" "mw-envoy" "spire-agent" "spiffe-helper" "mw-gateway" "mw-provision" "mw-net-config" "mw-wifi" "sshd" ]
        ++ lib.optional (binaryList ? mw-posix-node) "mw-posix-node";

      launcher = pkgs.replaceVarsWith {
        name = "robot-vm";
        src = ./nix/robot/run-vm.sh;
        dir = "bin";
        isExecutable = true;
        replacements = {
          inherit (pkgs) bash;
          inherit labMac;
          vm = "${vm}/bin/run-mw-robot-vm";
        };
      };

      e2e = pkgs.replaceVarsWith {
        name = "mw-e2e";
        src = ./nix/e2e.sh;
        dir = "bin";
        isExecutable = true;
        replacements = {
          inherit (pkgs) bash;
          robotVm = "${launcher}/bin/robot-vm";
          images = lib.concatStringsSep "\n"
            (lib.mapAttrsToList (n: p: "${n} ${p}") imagePackages);
        };
      };

      e2eGreps = lib.concatMapStringsSep "\n"
        (n: "echo \"$plan\" | grep -qF \"${n} ${imagePackages.${n}}\"")
        (lib.attrNames imagePackages);

      # Every image is a static, non-root, shell-less docker archive.
      imageChecks = lib.mapAttrs' (name: image:
        lib.nameValuePair "${name}-contents"
          (pkgs.callPackage ./nix/tests/image-contents.nix {
            inherit image;
            name = lib.removePrefix "image-" name;
          }))
        imagePackages;
    in
    {
      packages.${system} = bins // imagePackages
        // lib.mapAttrs' (n: p: lib.nameValuePair "${n}-aarch64" p) rustArmCross.binaries
        // {
        robot-vm = launcher;
        inherit e2e;
        default = rust.binaries.hello;
        sd-image-robot-pi = sdImageOf robotPiCross;
        sd-image-kd240 = sdImageOf kd240;
        x86-base-image = x86Base.config.system.build.image;
        x86-demo-vm = x86Demo.config.virtualisation.vmVariant.system.build.vm;
      };
      packages.${armSystem} = rustArmNative.binaries // {
        sd-image-robot-pi = sdImageOf robotPiNative;
      };

      apps.${system} = {
        e2e = { type = "app"; program = "${e2e}/bin/mw-e2e"; };
        robot-vm = { type = "app"; program = "${launcher}/bin/robot-vm"; };
      };

      nixosModules.robot = ./nix/robot.nix;
      nixosModules.robot-pi-gateway = ./nix/gateway.nix;
      nixosModules.posix-node = ./nix/posix-node.nix;
      # The updates channel client (design.md UP6/UP7).
      nixosModules.updater = ./nix/updater.nix;
      # The browser's WebSocket endpoint onto the mesh (design.md M9).
      nixosModules.wsgw = ./nix/wsgw.nix;
      # Two older names for posix-node, kept because downstream flakes pin
      # them (CHANGELOG, the posix-node rename): `robot-posix-node` from
      # before the module left the robot, `robot-pi-node` from before it
      # hosted boards other than Pis.
      nixosModules.robot-posix-node = self.nixosModules.posix-node;
      nixosModules.robot-pi-node = self.nixosModules.posix-node;
      # The x86_64 base (nix/x86-base.nix): the Linux node with its LAN side
      # and its provisioning, TPM key optional; no orchestrator. `x86-base` is
      # the services (a host brings its own boot and disk layout);
      # `x86-base-image` adds a bootable UEFI disk whose every setting is a
      # default, so a downstream system overrides it (the nixos repo builds
      # rainier, with k3s, on this).
      nixosModules.x86-base = { config, lib, pkgs, ... }: let
        packages = self.packages.${pkgs.stdenv.hostPlatform.system};
      in {
        imports = [ ./nix/x86-base.nix ];
        # With the TPM key the node loads tpm2-pkcs11: the dynamic glibc build.
        services.mw-posix-node.package = lib.mkDefault
          (if config.mw.x86.tpm.enable then packages.mw-posix-node-gnu else packages.mw-posix-node);
        mw.x86.zenohdPackage = lib.mkDefault self.packages.${pkgs.stdenv.hostPlatform.system}.zenohd;
      };
      nixosModules.x86-base-image = {
        imports = [ ./nix/x86-base-image.nix self.nixosModules.x86-base ];
      };
      nixosConfigurations.x86-base = x86Base;
      nixosConfigurations.x86-demo = x86Demo;
      nixosConfigurations.robot-vm = robotVm;
      nixosConfigurations.robot-pi = robotPiNative;
      nixosConfigurations.robot-pi-cross = robotPiCross;
      nixosConfigurations.kd240 = kd240;

      # The KD240 hardware module: a downstream (the cnc repo) imports it
      # alongside its own services instead of nix/kd240.nix.
      nixosModules.kd240-sd = ./nix/kd240-sd.nix;

      checks.${system} = imageChecks // {
        inherit clippy;
        robot-boots = import ./nix/tests/robot-boots.nix { inherit pkgs robotPackage; };
        robot-vm = vm;

        # The Pi system evaluates for both build machines with every
        # service, the udev rule and no baked-in runtime file (MS50-MS54).
        robot-pi-eval = import ./nix/tests/robot-pi-eval.nix {
          inherit pkgs lib piServices;
          configs = { native = robotPiNative; cross = robotPiCross; };
        };
        # The cross-built image: size, boot files, device trees, closure,
        # no secrets (MS53, MS54).
        robot-pi-image = pkgs.callPackage ./nix/tests/robot-pi-image.nix {
          inherit piServices;
          image = sdImageOf robotPiCross;
          toplevel = robotPiCross.config.system.build.toplevel;
        };
        # nix/robot-pi.nix in an x86_64 VM with no Pico attached (MS51, MS52).
        robot-pi-boots = import ./nix/tests/robot-pi-boots.nix {
          inherit pkgs;
          piModules = [ ./nix/robot-pi.nix (piPackages rust.binaries) ];
        };

        # The KD240 system evaluates with its services, DHCP on Ethernet,
        # and the Zenoh firewall ports.
        kd240-eval = import ./nix/tests/kd240-eval.nix {
          inherit pkgs lib kd240Services;
          config = kd240;
        };
        # The service binaries get past their Zenoh configuration at start
        # (MS57): natively, and the aarch64 build under qemu-user.
        static-startup = import ./nix/tests/static-startup.nix {
          inherit pkgs;
          inherit (rust) binaries;
        };
        aarch64-startup = import ./nix/tests/static-startup.nix {
          inherit pkgs;
          name = "aarch64-startup";
          binaries = rustArmCross.binaries;
          runner = "${pkgs.qemu-user}/bin/qemu-aarch64";
        };

        # The multicall binary as PID 1: an initramfs of nothing but `mw`,
        # booted under QEMU; the configured service reaches the console and
        # SIGUSR2 powers the machine off (tools/mw-init, docs/home-infra.md).
        init-boot = import ./nix/tests/init-boot.nix {
          inherit pkgs;
          mw = rust.binaries.mw;
        };

        # Static, non-PIE, libc-free executables for each machine (MS49, MS59).
        x86_64-static = import ./nix/tests/linux-none-elf.nix {
          inherit pkgs lib;
          name = "x86_64-static";
          binaries = rust.binaries // { inherit (rust) zenohd; };
          machine = "Advanced Micro Devices X86-64";
        };
        aarch64-static = import ./nix/tests/linux-none-elf.nix {
          inherit pkgs lib;
          name = "aarch64-static";
          binaries = rustArmCross.binaries // { inherit (rustArmCross) zenohd; };
          machine = "AArch64";
        };

        # The launcher maps --tap/--bridge/--state onto QEMU and the share.
        robot-vm-launcher = pkgs.runCommand "robot-vm-launcher" { } ''
          set -eu
          cd "$TMPDIR"
          tap=$(${launcher}/bin/robot-vm --dry-run --tap tap-mwrobot --state s1)
          echo "$tap" | grep -qF "MW_ROBOT_STATE=$TMPDIR/s1 "
          echo "$tap" | grep -qF -- "-netdev tap,id=lab,ifname=tap-mwrobot,script=no,downscript=no"
          echo "$tap" | grep -qF -- "-device virtio-net-pci,netdev=lab,mac=${labMac}"
          test -d s1
          br=$(${launcher}/bin/robot-vm --dry-run --bridge br-infra --state s2 -- -m 2048)
          echo "$br" | grep -qF -- "-netdev bridge,id=lab,br=br-infra"
          echo "$br" | grep -qF -- " -m 2048"
          if ${launcher}/bin/robot-vm --bogus 2>/dev/null; then exit 1; fi
          touch $out
        '';

        # The e2e skeleton lists every image and runs nothing.
        e2e-plan = pkgs.runCommand "e2e-plan" { } ''
          set -eu
          plan=$(${e2e}/bin/mw-e2e)
          ${e2eGreps}
          echo "$plan" | grep -qF "would: mw load"
          touch $out
        '';
      };

      # Built on an aarch64 machine (the release workflow's arm runner).
      checks.${armSystem} = {
        robot-pi-image = pkgsArm.callPackage ./nix/tests/robot-pi-image.nix {
          inherit piServices;
          image = sdImageOf robotPiNative;
          toplevel = robotPiNative.config.system.build.toplevel;
        };
      };

      formatter.${system} = pkgs.nixpkgs-fmt;
    };
}
