{
  description = "PostgreSQL Language Server Development Environment";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      rust-overlay,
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

        # mbx (mr boxington), a build cache for Cargo: the shell runs `cargo` through it (shellHook below). From its
        # release binaries: its flake builds it from source, which took four minutes of the first `nix develop`. The
        # wrapper is the one of its flake (`postInstall`). After changing the version, update the hashes, which are
        # the digests of the release's assets.
        mbxVersion = "2.6.0";
        mbxRelease =
          {
            x86_64-linux = {
              target = "x86_64-unknown-linux-musl";
              sha256 = "7e27db6a951cafbc25940716825b7e1c147d730d3144a29b2b0a6039312adb9e";
            };
            aarch64-linux = {
              target = "aarch64-unknown-linux-musl";
              sha256 = "738b7463678876792866ac1480ffbe56ce519cc5591b947e7918d2f551658ddb";
            };
            aarch64-darwin = {
              target = "aarch64-apple-darwin";
              sha256 = "d847e58dfbe6c5948a5b5595c937d7660aed541d1da28b623a76b2db1e8f40cd";
            };
          }
          .${system};
        mbxPackage = pkgs.stdenvNoCC.mkDerivation {
          pname = "mbx";
          version = mbxVersion;
          src = pkgs.fetchurl {
            url = "https://github.com/jdx/mr-boxington/releases/download/v${mbxVersion}/mbx-${mbxRelease.target}.tar.gz";
            inherit (mbxRelease) sha256;
          };
          sourceRoot = ".";
          nativeBuildInputs = [ pkgs.makeWrapper ];
          # The binary stays as released: stripping would break the signature of the macOS one.
          dontStrip = true;
          installPhase = ''
            runHook preInstall
            install -Dm755 mbx "$out/bin/mbx"
            makeWrapper "$out/bin/mbx" "$out/libexec/mbx/cargo" \
              --set MBX_CARGO_SHIM_MODE 1 \
              --set MBX_CARGO_SHIM_PATH "$out/libexec/mbx/cargo"
            runHook postInstall
          '';
          doInstallCheck = true;
          installCheckPhase = ''"$out/bin/mbx" --version | grep -F "${mbxVersion}"'';
        };

        # Nightly toolchain for rustfmt (used by codegen)
        rustNightly = pkgs.rust-bin.nightly.latest.minimal.override {
          extensions = [ "rustfmt" ];
        };

        # Extract just nightly rustfmt (to avoid nightly rustc taking precedence)
        nightlyRustfmtOnly = pkgs.runCommand "nightly-rustfmt" { } ''
          mkdir -p $out/bin
          ln -s ${rustNightly}/bin/rustfmt $out/bin/rustfmt
        '';

        # The tree-sitter CLI at the version CI uses (.tree-sitter-cli-version), from its release binaries:
        # nixpkgs doesn't package every release, and building it from crates.io took a minute and a half.
        # After changing the version, update the hashes.
        treeSitterCliRelease =
          {
            x86_64-linux = {
              target = "linux-x64";
              sha256 = "d01042f94ba3d6827ddc9788e235f75d8366431be42bdf90ade534d960c98b7d";
            };
            aarch64-linux = {
              target = "linux-arm64";
              sha256 = "404be5d54a4955571c4067c21d4699660eab3a534cefb0659341b207f7139ec5";
            };
            aarch64-darwin = {
              target = "macos-arm64";
              sha256 = "46cb97d9a2c52c94e22d9a76c2f1116156b8b61f98360e2a9cce05fcb197cd4d";
            };
          }
          .${system};
        treeSitterCli = pkgs.stdenv.mkDerivation rec {
          pname = "tree-sitter-cli";
          version = pkgs.lib.trim (builtins.readFile ./.tree-sitter-cli-version);
          src = pkgs.fetchurl {
            url = "https://github.com/tree-sitter/tree-sitter/releases/download/v${version}/tree-sitter-${treeSitterCliRelease.target}.gz";
            inherit (treeSitterCliRelease) sha256;
          };
          dontUnpack = true;
          dontStrip = true;
          # The Linux binaries are linked against the system's glibc and libgcc.
          nativeBuildInputs = pkgs.lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.autoPatchelfHook;
          buildInputs = pkgs.lib.optional pkgs.stdenv.hostPlatform.isLinux pkgs.stdenv.cc.cc.lib;
          installPhase = ''
            runHook preInstall
            mkdir -p "$out/bin"
            gunzip -c "$src" > "$out/bin/tree-sitter"
            chmod 755 "$out/bin/tree-sitter"
            runHook postInstall
          '';
          doInstallCheck = true;
          installCheckPhase = ''"$out/bin/tree-sitter" --version | grep -F "${version}"'';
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
