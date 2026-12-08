# Installation

The Postgres Language Server is one binary, `postgres-language-server`, that runs both the CLI and the language server. Most [editor extensions](<https://pg-language-server.com/main/guides/ide_setup/index.md>) download it for you. To use the CLI, install it with one of the options below.

## Package manager

Install it as a development dependency of your project, so that everyone on the team and CI use the same version:

```
pnpm add -D -E @postgres-language-server/cli
```

## Supported platforms

The binaries of each release, by platform:

| CPU Architecture | Operating System | Binary name |
| --- | --- | --- |
| x86\_64 | Linux | `postgres-language-server_x86_64-unknown-linux-gnu` |
| x86\_64 | Linux (musl) | `postgres-language-server_x86_64-unknown-linux-musl` |
| aarch64 | Linux | `postgres-language-server_aarch64-unknown-linux-gnu` |
| aarch64 | Linux (musl) | `postgres-language-server_aarch64-unknown-linux-musl` |
| x86\_64 | macOS | `postgres-language-server_x86_64-apple-darwin` |
| aarch64 (M1/M2) | macOS | `postgres-language-server_aarch64-apple-darwin` |
| x86\_64 | Windows | `postgres-language-server_x86_64-pc-windows-msvc.exe` |
| aarch64 | Windows | `postgres-language-server_aarch64-pc-windows-msvc.exe` |

> [!NOTE]
>
> Use the Linux variant for Windows Subsystem for Linux (WSL). The musl binary is statically linked: pick it on distributions without glibc, such as Alpine, or when you need a binary without system dependencies.

## Homebrew

Postgres Language Server is available as a [Homebrew formula](<https://formulae.brew.sh/formula/postgres-language-server>) for macOS and Linux users.

```
brew install postgres-language-server
```

## Nix

The CLI is packaged in [nixpkgs](<https://search.nixos.org/packages?query=postgres-language-server>) as `postgres-language-server`:

```
# Install into your profile
nix profile install nixpkgs#postgres-language-server

# Or try it without installing
nix run nixpkgs#postgres-language-server -- --version
```

In a NixOS, home-manager or `devShell` configuration, add `pkgs.postgres-language-server` to the list of packages. The nixpkgs version can lag behind the latest GitHub release.

## Using a published binary

Download the binary for your platform (see the [table above](<#supported-platforms>)) from the latest release on GitHub and make it executable:

```
curl -L https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_aarch64-apple-darwin -o postgres-language-server
chmod +x postgres-language-server
```

On Windows, download the `.exe` with `Invoke-WebRequest -Uri <url> -OutFile postgres-language-server.exe`.

## Build from source

The CLI is not published to crates.io, so `cargo install postgres-language-server` does not work. To build it yourself, clone the repository with its submodule ([libpg\_query](<https://github.com/pganalyze/libpg_query>) lives in `crates/pgls_query/vendor/libpg_query`):

```
git clone --recursive https://github.com/supabase-community/postgres-language-server
cd postgres-language-server
# In an existing clone: git submodule update --init
```

You need:

- the Rust toolchain pinned in `rust-toolchain.toml`, which rustup installs on the first `cargo` command,
- a C compiler,
- libclang, for bindgen in `crates/pgls_query/build.rs`. Set `LIBCLANG_PATH` to the directory that contains it if it is not found,
- the [tree-sitter CLI](<https://github.com/tree-sitter/tree-sitter/tree/master/crates/cli>) at the version in `.tree-sitter-cli-version` on the `PATH`, e.g. `cargo install tree-sitter-cli --version "$(cat .tree-sitter-cli-version)" --locked`,
- Node.js, which `tree-sitter generate` runs `grammar.js` with.

[Nix](<https://nixos.org>) users get all of these with `nix develop` (see `flake.nix`).

Then build the CLI:

```
cargo build --release -p pgls_cli
```

The binary is `target/release/postgres-language-server`. A bare `cargo build` in the root builds the whole workspace, including the code generators and test tooling, which you don't need for the CLI.
