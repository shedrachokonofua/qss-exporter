{
  description = "qss-exporter — Prometheus exporter and NDJSON observation pipeline for QNAP QSS switches";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  inputs.rust-overlay.url = "github:oxalica/rust-overlay";
  inputs.rust-overlay.inputs.nixpkgs.follows = "nixpkgs";

  outputs =
    { self, nixpkgs, rust-overlay }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
        "x86_64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;

    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
          rustToolchain = pkgs.rust-bin.stable."1.100.1".default;
          cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
        in
        rec {
          default = qss-exporter;
          qss-exporter = (pkgs.makeRustPlatform { cargo = rustToolchain; rustc = rustToolchain; }).buildRustPackage {
            pname = "qss-exporter";
            version = cargoToml.package.version;

            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.aws-lc ];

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
          pkgs = import nixpkgs { inherit system; overlays = [ rust-overlay.overlays.default ]; };
          rustToolchain = pkgs.rust-bin.stable."1.100.1".default;
        in
        {
          default = pkgs.mkShell {
            name = "qss-exporter";

            packages = [
              rustToolchain
              pkgs.cmake
              pkgs.perl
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
