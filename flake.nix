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
        mbxVersion = "2.4.0";
        mbxRelease =
          {
            x86_64-linux = {
              target = "x86_64-unknown-linux-musl";
              sha256 = "882ca1c8a2ffe9000ce98048bd4f38b08299a14b84130fb02b972e1b9abae1f5";
            };
            aarch64-linux = {
              target = "aarch64-unknown-linux-musl";
              sha256 = "4bbe93b9b5692f461a262c4559d3b3a7458593b125e8f15521793983bb4849f6";
            };
            aarch64-darwin = {
              target = "aarch64-apple-darwin";
              sha256 = "0e666dbad163e381c0be7e39170ed3bd8f132f284dfb064bcb0a68ecb6b975c8";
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
              sha256 = "00ffe4a332a112b6fd7f47d20be61bf76cbf39856fa98c944de51c822d39bdfc";
            };
            aarch64-linux = {
              target = "linux-arm64";
              sha256 = "8ddaba064d2c424bde08e6b6de38773cf2d650f9b3f3cb36c719d16bad8e9457";
            };
            aarch64-darwin = {
              target = "macos-arm64";
              sha256 = "c650b555ce82e5dff62d11e9b7aeda3ccc70e611b8776d639f3f067087e5dd94";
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
