{
  description = "A simple rust flake";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs?ref=nixos-unstable";
    rust-overlay.url = "github:oxalica/rust-overlay";
  };
  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      # laptop + Pi
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAll =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          let
            pkgs = import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            };
          in
          f pkgs (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
        );

      # works for native and cross pkgs: trunk/wasm-bindgen run on the build machine
      mkPackage =
        pkgs: toolchain:
        let
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
        in
        rustPlatform.buildRustPackage {
          pname = "discopult";
          version = "0.1.0";
          src = ./.;
          cargoLock.lockFile = ./Cargo.lock;
          # wasm-bindgen-cli must be the same version as wasm-bindgen in Cargo.lock (pinned in ui/Cargo.toml)
          nativeBuildInputs = [
            pkgs.buildPackages.trunk
            pkgs.buildPackages.wasm-bindgen-cli
          ];
          # UI first: the server embeds ui/dist at compile time
          preBuild = ''
            export HOME=$TMPDIR
            (cd ui && trunk build --release --offline)
          '';
          cargoBuildFlags = [ "-p" "discopult" ];
          cargoTestFlags = [
            "-p"
            "discopult"
            "-p"
            "discopult-protocol"
          ];
          meta.mainProgram = "discopult";
        };
    in
    {
      devShells = forAll (
        pkgs: toolchain: {
          default = pkgs.mkShell {
            buildInputs = [
              toolchain
              pkgs.cargo-sort
              pkgs.cargo-edit
              pkgs.trunk
              pkgs.just
            ];
          };
        }
      );

      packages = nixpkgs.lib.recursiveUpdate (forAll (
        pkgs: toolchain: {
          default = mkPackage pkgs toolchain;
        }
      )) {
        # real cross build for the Pi on the laptop, no QEMU: `nix build .#pi`
        x86_64-linux.pi =
          let
            pkgsCross = import nixpkgs {
              system = "x86_64-linux";
              crossSystem = nixpkgs.lib.systems.examples.aarch64-multiplatform;
              overlays = [ rust-overlay.overlays.default ];
            };
          in
          mkPackage pkgsCross (pkgsCross.pkgsBuildHost.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml);
      };

      nixosModules.default =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          cfg = config.services.discopult;
        in
        {
          options.services.discopult = {
            enable = lib.mkEnableOption "discopult DMX lighting desk";
            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
            };
            uart = lib.mkOption {
              type = lib.types.nullOr lib.types.str;
              default = "/dev/ttyAMA0";
              description = "Serial device for DMX output; null runs without output.";
            };
            port = lib.mkOption {
              type = lib.types.port;
              default = 8080;
            };
            openFirewall = lib.mkOption {
              type = lib.types.bool;
              default = false;
              description = "Open the web port. v1 has no auth: anyone on the network can control the lights.";
            };
          };

          config = lib.mkIf cfg.enable {
            systemd.services.discopult = {
              description = "discopult DMX lighting desk";
              wantedBy = [ "multi-user.target" ];
              after = [ "network.target" ];
              # fixtures/ and projects/ go into /var/lib/discopult (e.g. with `just pi`)
              environment = {
                DISCOPULT_ADDR = "0.0.0.0:${toString cfg.port}";
                DISCOPULT_DATA = "/var/lib/discopult";
              }
              // lib.optionalAttrs (cfg.uart != null) { DISCOPULT_UART = cfg.uart; };
              serviceConfig = {
                ExecStart = lib.getExe cfg.package;
                DynamicUser = true;
                SupplementaryGroups = [ "dialout" ]; # access to the UART
                StateDirectory = "discopult";
                Restart = "always";
                RestartSec = 1;
                NoNewPrivileges = true;
                ProtectSystem = "strict";
                ProtectHome = true;
                PrivateTmp = true;
              };
            };
            networking.firewall.allowedTCPPorts = lib.mkIf cfg.openFirewall [ cfg.port ];
          };
        };
    };
}
