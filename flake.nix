{
  description = "PostgreSQL Language Server Development Environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    # mbx (mr boxington), a build cache for Cargo: the shell runs `cargo` through it (shellHook below).
    mbx = {
      url = "github:jdx/mr-boxington/v2.4.0";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      rust-overlay,
      mbx,
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        overlays = [ (import rust-overlay) ];
        pkgs = import nixpkgs {
          inherit system overlays;
        };

        # Read rust-toolchain.toml to get the exact Rust version
        rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;

        mbxPackage = mbx.packages.${system}.mbx;

        # Nightly toolchain for rustfmt (used by codegen)
        rustNightly = pkgs.rust-bin.nightly.latest.minimal.override {
          extensions = [ "rustfmt" ];
        };

        # Extract just nightly rustfmt (to avoid nightly rustc taking precedence)
        nightlyRustfmtOnly = pkgs.runCommand "nightly-rustfmt" { } ''
          mkdir -p $out/bin
          ln -s ${rustNightly}/bin/rustfmt $out/bin/rustfmt
        '';

        # The tree-sitter CLI at the version CI uses (.tree-sitter-cli-version),
        # built from crates.io since nixpkgs doesn't package every release.
        # After changing the version, update both hashes.
        treeSitterCli = pkgs.rustPlatform.buildRustPackage rec {
          pname = "tree-sitter-cli";
          version = pkgs.lib.trim (builtins.readFile ./.tree-sitter-cli-version);
          src = pkgs.fetchCrate {
            inherit pname version;
            hash = "sha256-rde/jA+oXtWbvpMTncMDbtqQHNEjZRiaIP63nheLUq0=";
          };
          cargoHash = "sha256-QgwMhNkLgnYSUJAdolOm3iSp3gOOm9iX+rIcIw44ZTU=";
          doCheck = false;
        };

        # Development dependencies
        buildInputs = with pkgs; [
          # Nightly rustfmt (for codegen) - must come before stable toolchain
          nightlyRustfmtOnly
          # Rust toolchain (stable from rust-toolchain.toml)
          rustToolchain

          # Node.js ecosystem
          bun
          nodejs_24

          # Python for additional tooling
          python3
          python3Packages.pip

          # System dependencies
          pkg-config
          openssl

          # Build tools
          just
          git
          taplo

          # Build cache shared by every checkout and worktree; `cargo` runs through it (shellHook)
          mbxPackage

          # Lints the GitHub Actions workflows; actionlint checks `run:` scripts with shellcheck
          actionlint
          shellcheck

          # Docker
          docker-compose

          # LSP and development tools
          rust-analyzer

          # Additional tools that might be needed
          cmake
          gcc
          libiconv
          llvmPackages.clang
          llvmPackages.libclang

          # WebAssembly toolchain
          emscripten
          treeSitterCli

          # Database tools
          sqlx-cli

          # Fuzzing (`just fuzz`)
          cargo-fuzz
        ];

        # Environment variables
        env = {
          RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
          PKG_CONFIG_PATH = "${pkgs.openssl.dev}/lib/pkgconfig";
          LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
          # Emscripten SDK path for WASM builds
          EMSDK = "${pkgs.emscripten}";
        };

      in
      {
        devShells.default = pkgs.mkShell {
          inherit buildInputs;
          hardeningDisable = [ "fortify" ];
          shellHook = ''
            echo "Postgres Language Server Development Environment"

            # mbx's Cargo wrapper first, so plain `cargo` (and `just`) builds through mbx. It runs the
            # toolchain's cargo after it on the PATH. MBX_DISABLE=1 builds without it.
            export PATH="${mbxPackage}/libexec/mbx:$PATH"
            # mkShell sets CC=gcc and CXX=g++, and mbx leaves a compiler in them alone, so libpg_query and the
            # tree-sitter grammar would compile outside its cache, with the checkout's path in every object. Without
            # them the `cc` crate takes mbx's shims, which run the same gcc wrapper (`cc` on the PATH).
            unset CC CXX

            # Set environment variables
            ${pkgs.lib.concatStringsSep "\n" (
              pkgs.lib.mapAttrsToList (name: value: "export ${name}=\"${value}\"") env
            )}
          '';
        };

        # Formatter for nix files
        formatter = pkgs.nixfmt-rfc-style;
      }
    );
}
