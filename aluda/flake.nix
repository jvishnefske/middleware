{
  description = "Aluda - model-based development environment for robot software";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # Prebuilt upstream Rust toolchains; same pin style as ../middleware so
    # the 1.95.0 toolchain already in the local store is reused.
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # The sibling the workspace's path dependencies name (`../middleware`),
    # as source: the packages below lay it out beside this tree. CI and a
    # local checkout track middleware's main (docs/middleware-pin.md pins
    # the contract, not a commit); a Nix build needs one exact tree, and
    # flake.lock is where it is recorded. `nix flake update middleware`
    # moves it.
    middleware = {
      url = "github:jvishnefske/middleware";
      flake = false;
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      middleware,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];

      forAllSystems =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            }
          )
        );

      # Pinned to match ../middleware (nix/rust.nix); wasm32 for payloads,
      # the sim kernel and the egui app (trunk build).
      rustToolchain =
        pkgs:
        pkgs.rust-bin.stable."1.95.0".default.override {
          targets = [ "wasm32-unknown-unknown" ];
          # llvm-profdata/llvm-cov, which cargo-llvm-cov drives.
          extensions = [ "llvm-tools-preview" ];
        };

      # Native link-time dependencies of eframe/winit on Linux (aluda-app).
      guiDeps =
        pkgs:
        nixpkgs.lib.optionals pkgs.stdenv.isLinux [
          pkgs.libxkbcommon
          pkgs.wayland
          pkgs.libGL
          pkgs.xorg.libX11
          pkgs.xorg.libXcursor
          pkgs.xorg.libXi
          pkgs.xorg.libXrandr
        ];

      # What a build of the web app reads, and nothing else: editing a
      # document or this flake does not rebuild it.
      appSrc = nixpkgs.lib.fileset.toSource {
        root = ./.;
        fileset = nixpkgs.lib.fileset.unions [
          ./Cargo.toml
          ./Cargo.lock
          ./crates
          ./models
          ./golden
          ./scripts
        ];
      };

      # The web app as static files, and as a container image that serves
      # them. Nothing of a deployment is in either: the image takes its
      # addresses from the environment at start (nix/serve.sh).
      #
      #   aluda-app-dist   `trunk build --release`, in the sandbox
      #   mw-deploy        middleware's signed-upload bundle, which the
      #                    Deploy pane imports from beside the page
      #   aluda-app-serve  the entry point: writes config.json and the
      #                    response headers, then serves
      #   image-aluda-app  the three as a docker-archive tarball named
      #                    localhost/aluda/aluda-app:<short rev> (Linux only)
      webPackages =
        pkgs:
        let
          inherit (nixpkgs) lib;
          toolchain = rustToolchain pkgs;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
          aluda-app-dist = pkgs.callPackage ./nix/app-dist.nix {
            inherit rustPlatform;
            rustToolchain = toolchain;
            # Exactly the `wasm-bindgen` in Cargo.lock; trunk refuses another.
            wasm-bindgen-cli = pkgs.wasm-bindgen-cli_0_2_130;
            src = appSrc;
            middlewareSrc = middleware;
          };
          mw-deploy = pkgs.callPackage ./nix/mw-deploy.nix {
            middlewareSrc = middleware;
            rustToolchain = toolchain;
          };
          web = pkgs.callPackage ./nix/image.nix {
            dist = aluda-app-dist;
            mwDeploy = mw-deploy;
            # The commit for a clean tree, `dev` otherwise (as middleware's
            # images are tagged).
            tag = self.shortRev or "dev";
            revision = self.rev or "dirty";
            source = "https://github.com/jvishnefske/aludaModelBasedDevelopment";
          };
        in
        {
          inherit aluda-app-dist mw-deploy;
          aluda-app-www = web.www;
          aluda-app-serve = web.serve;
        }
        // lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
          image-aluda-app = web.image;
        };

      # `nix flake check`: what the gate runs for the files under nix/.
      webChecks =
        pkgs:
        let
          packages = webPackages pkgs;
        in
        {
          # The entry point against the real build: headers, cache rules,
          # config.json, and the values it must refuse.
          serve = pkgs.callPackage ./nix/tests/serve.nix {
            serve = packages.aluda-app-serve;
            dist = packages.aluda-app-dist;
          };
          # nix/csp-hashes.py against an independent computation.
          csp-hashes = pkgs.callPackage ./nix/tests/csp-hashes.nix { };
          # Formatting and lint of what is not Rust: Nix, Python, shell
          # (the entry point itself is shellchecked when it is assembled).
          lint =
            pkgs.runCommand "aluda-nix-lint"
              {
                nativeBuildInputs = [
                  pkgs.nixfmt-rfc-style
                  pkgs.ruff
                  pkgs.shellcheck
                ];
              }
              ''
                cd ${./.}
                nixfmt --check flake.nix nix/*.nix nix/tests/*.nix
                ruff check --no-cache nix
                ruff format --no-cache --check nix
                shellcheck nix/serve.sh nix/tests/*.sh
                touch $out
              '';
        };
    in
    {
      packages = forAllSystems webPackages;

      checks = nixpkgs.lib.genAttrs [ "x86_64-linux" "aarch64-linux" ] (
        system:
        webChecks (
          import nixpkgs {
            inherit system;
            overlays = [ rust-overlay.overlays.default ];
          }
        )
      );

      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [
            (rustToolchain pkgs)
            pkgs.trunk # aluda-app wasm build
            pkgs.wasm-bindgen-cli
            pkgs.pkg-config
            pkgs.cargo-llvm-cov # make coverage
            pkgs.socat # the aluda-hil rig's PTY pair
          ]
          ++ guiDeps pkgs;

          # winit/glow dlopen these at run time on Linux.
          LD_LIBRARY_PATH = nixpkgs.lib.makeLibraryPath (guiDeps pkgs);

          shellHook = ''
            echo "aluda dev shell - rust $(rustc --version | cut -d' ' -f2)"
            echo "  make test | make lint | make coverage | cargo test --workspace"
          '';
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixfmt-rfc-style);
    };
}
