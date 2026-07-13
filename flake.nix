{
  description = "qss-exporter — Prometheus exporter and NDJSON observation pipeline for QNAP QSS switches";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-26.05";
    fenix = {
      url = "github:nix-community/fenix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { self, nixpkgs, fenix }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
        "x86_64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;

      # Fenix's pre-built tarballs fail chmod in the nix sandbox.
      # Wrap each component with a tar-based unpack that uses
      # --no-same-permissions so the sandbox does not reject the operation.
      safeComponent = component: component.overrideAttrs (_: {
        dontMakeSourcesWritable = true;
        sourceRoot = "";
        unpackPhase = ''
          runHook preUnpack
          mkdir unpacked
          tar -xf "$src" -C unpacked --no-same-permissions
          cd unpacked/*
          runHook postUnpack
        '';
      });

      # Build a combined 1.97.0 toolchain from Fenix's raw components.
      # Each component is wrapped with safeComponent for the sandbox.
      mkToolchain =
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          raw = fenix.packages.${system}.fromToolchainName {
            name = "1.97.0";
            sha256 = "sha256-OATSZm98Es5kIFuqaba+UvkQtFsVgJEBMmS+t6od5/U=";
          };
          rustc = safeComponent raw.rustc-unwrapped;
          rustStd = safeComponent raw.rust-std;
          # rustfmt-preview's install.sh copies unpatchified ELF binaries whose
          # interpreter is /lib64/ld-linux-x86-64.so.2.  That works on an FHS
          # host but fails in the nix sandbox and CI's nixos/nix image (no
          # /lib64).  Patch rustfmt and cargo-fmt to the nix dynamic linker.
          rustfmt = (safeComponent raw.rustfmt-preview).overrideAttrs (old: {
            nativeBuildInputs =
              (old.nativeBuildInputs or [ ])
              ++ pkgs.lib.optional pkgs.stdenv.isLinux pkgs.patchelf;
            installPhase = ''
              patchShebangs install.sh
              CFG_DISABLE_LDCONFIG=1 ./install.sh --prefix=$out
              rm $out/lib/rustlib/{components,install.log,manifest-*,rust-installer-version,uninstall.sh} || true
            '';
            postFixup = pkgs.lib.optionalString pkgs.stdenv.isLinux ''
              for bin in $out/bin/rustfmt $out/bin/cargo-fmt; do
                patchelf --set-interpreter "${pkgs.stdenv.cc.bintools.dynamicLinker}" "$bin"
              done
            '';
          });
        in
        fenix.packages.${system}.combine [
          (safeComponent raw.cargo)
          rustc
          rustStd
          (safeComponent raw.clippy-preview-unwrapped)
          rustfmt
          (safeComponent raw.rust-src)
        ];
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          rustToolchain = mkToolchain system;
          cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
        in
        rec {
          default = qss-exporter;
          qss-exporter = (pkgs.makeRustPlatform { cargo = rustToolchain; rustc = rustToolchain; }).buildRustPackage {
            pname = "qss-exporter";
            version = cargoToml.package.version;

            src = ./.;
            dontMakeSourcesWritable = true;
            sourceRoot = "";
            unpackPhase = ''
              runHook preUnpack
              build_dir="$PWD"
              copy_tree() {
                src_root="$1"
                build_root="$2"
                mkdir -p "$build_root"
                cd "$src_root"
                while IFS= read -r -d "" path; do
                  mkdir -p "$build_root/$path"
                done < <(find . -mindepth 1 -type d -print0)
                while IFS= read -r -d "" path; do
                  cp --no-preserve=mode,timestamps "$path" "$build_root/$path"
                  chmod 0755 "$build_root/$path"
                done < <(find . -mindepth 1 -type f -print0)
              }
              copy_tree "$src" "$build_dir/source"
              cd "$build_dir/source"
              runHook postUnpack
            '';
            dontCargoSetupPostUnpack = true;
            postUnpack = ''
              eval "''${cargoDepsHook-}"
              ln -s "$cargoDeps" "$build_dir/source/vendor"
              export cargoDepsCopy="$cargoDeps"
              cd "$build_dir/source"
              mkdir -p .cargo
              cat > .cargo/config.toml <<'EOF'
              [source.crates-io]
              replace-with = "vendored-sources"
              [source.vendored-sources]
              directory = "vendor"
              EOF
            '';

            cargoLock.lockFile = ./Cargo.lock;

            doCheck = true;

            meta = {
              description = cargoToml.package.description;
              license = pkgs.lib.licenses.mit;
              mainProgram = "qss-exporter";
            };
          };
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          rustToolchain = mkToolchain system;
        in
        {
          default = pkgs.mkShell {
            name = "qss-exporter";

            packages = [
              rustToolchain
              pkgs.cargo-deny
              pkgs.curl
              pkgs.git
              pkgs.bashInteractive
              pkgs.coreutils
              pkgs.findutils
              pkgs.gnugrep
              pkgs.gnused
              pkgs.gawk
              pkgs.gnutar
              pkgs.gzip
              pkgs.which
            ];

            RUST_BACKTRACE = "1";
            CARGO_TERM_COLOR = "always";

            shellHook = ''
              echo "qss-exporter nix shell: $(rustc --version)"
            '';
          };
        }
      );
    };
}
