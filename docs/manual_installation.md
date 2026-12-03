## Manual installation

Directly installing the standalone CLI can be a great alternative if you are not already using a package manager.

### Supported platforms

You have to pick the correct binary for your platform. The following table should help you do so.

| CPU Architecture | Operating System | Binary name |
|------------------|------------------|-------------|
| x86_64 | Linux | `postgres-language-server_x86_64-unknown-linux-gnu` |
| x86_64 | Linux (musl) | `postgres-language-server_x86_64-unknown-linux-musl` |
| aarch64 | Linux | `postgres-language-server_aarch64-unknown-linux-gnu` |
| x86_64 | macOS | `postgres-language-server_x86_64-apple-darwin` |
| aarch64 (M1/M2) | macOS | `postgres-language-server_aarch64-apple-darwin` |
| x86_64 | Windows | `postgres-language-server_x86_64-pc-windows-msvc.exe` |
| aarch64 | Windows | `postgres-language-server_aarch64-pc-windows-msvc.exe` |

> **Note**: Use the Linux variant for Windows Subsystem for Linux (WSL).

> **Note**: The musl binary is statically linked. Pick it on distributions without glibc, such as Alpine, or when you need a binary without system dependencies.


### Homebrew

Postgres Language Server is available as a [Homebrew formula](https://formulae.brew.sh/formula/postgres-language-server) for macOS and Linux users.

```sh
brew install postgres-language-server
```

### Nix

The CLI is packaged in [nixpkgs](https://search.nixos.org/packages?query=postgres-language-server) as `postgres-language-server`:

```sh
# Install into your profile
nix profile install nixpkgs#postgres-language-server

# Or try it without installing
nix run nixpkgs#postgres-language-server -- --version
```

In a NixOS, home-manager or `devShell` configuration, add `pkgs.postgres-language-server` to the list of packages. The nixpkgs version can lag behind the latest GitHub release.

### Using a published binary

To install postgres-language-server, grab the executable for your platform from the latest CLI release on GitHub and give it execution permission.

```bash
# macOS arm (M1 or newer)
curl -L https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_aarch64-apple-darwin -o postgres-language-server
chmod +x postgres-language-server

# macOS x86_64
curl -L https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_x86_64-apple-darwin -o postgres-language-server
chmod +x postgres-language-server

# Linux (x86_64)
curl -L https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_x86_64-unknown-linux-gnu -o postgres-language-server
chmod +x postgres-language-server

# Linux (x86_64, musl)
curl -L https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_x86_64-unknown-linux-musl -o postgres-language-server
chmod +x postgres-language-server

# Linux (aarch64)
curl -L https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_aarch64-unknown-linux-gnu -o postgres-language-server
chmod +x postgres-language-server

# Windows (x86_64, PowerShell)
Invoke-WebRequest -Uri "https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_x86_64-pc-windows-msvc.exe" -OutFile "postgres-language-server.exe"

# Windows (aarch64, PowerShell)
Invoke-WebRequest -Uri "https://github.com/supabase-community/postgres-language-server/releases/latest/download/postgres-language-server_aarch64-pc-windows-msvc.exe" -OutFile "postgres-language-server.exe"
```

Now you can use the Postgres Language Server by simply running `./postgres-language-server`.

### Build from source

The CLI is not published to crates.io, so `cargo install postgres-language-server` does not work. To build it yourself, clone the repository with its submodule ([libpg_query](https://github.com/pganalyze/libpg_query) lives in `crates/pgls_query/vendor/libpg_query`):

```sh
git clone --recursive https://github.com/supabase-community/postgres-language-server
cd postgres-language-server
# In an existing clone: git submodule update --init
```

You need:

- the Rust toolchain pinned in `rust-toolchain.toml`, which rustup installs on the first `cargo` command,
- a C compiler,
- libclang, for bindgen in `crates/pgls_query/build.rs`. Set `LIBCLANG_PATH` to the directory that contains it if it is not found,
- the [tree-sitter CLI](https://github.com/tree-sitter/tree-sitter/tree/master/crates/cli) at the version in `.tree-sitter-cli-version` on the `PATH`, e.g. `cargo install tree-sitter-cli --version "$(cat .tree-sitter-cli-version)" --locked`,
- Node.js, which `tree-sitter generate` runs `grammar.js` with.

[Nix](https://nixos.org) users get all of these with `nix develop` (see `flake.nix`).

Then build the CLI:

```sh
cargo build --release -p pgls_cli
```

The binary is `target/release/postgres-language-server`. A bare `cargo build` in the root builds the whole workspace, including the code generators and test tooling, which you don't need for the CLI.

A clean release build takes about 4 minutes with `-j 6` on 8 cores and uses about 1.7 GB of disk in `target/`. The largest single process peaks at about 2.6 GB of RAM: `tree-sitter generate` needs about 2.5 GB.

With the same tools installed, cargo can also build and install straight from the repository; it fetches the submodule itself. It uses your default Rust toolchain, not the one in `rust-toolchain.toml`:

```sh
cargo install --locked --git https://github.com/supabase-community/postgres-language-server pgls_cli
```
