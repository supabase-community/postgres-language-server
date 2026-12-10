<div align="center">
  <img src="docs/images/pls-github.png" alt="Postgres Language Server" width="80%">

____

  A collection of language tools and a Language Server Protocol (LSP) implementation for Postgres, focusing on developer experience and reliable SQL tooling.

  [Documentation](https://pg-language-server.com/latest/) | [Installation](https://pg-language-server.com/latest/getting_started/) | [Coding Agents](https://pg-language-server.com/latest/guides/coding_agents/) | [Upgrading to 1.0](https://pg-language-server.com/latest/guides/upgrading_to_1_0/) | [CLI Releases](https://github.com/supabase-community/postgres-language-server/releases)

  [VSCode](https://marketplace.visualstudio.com/items?itemName=Supabase.postgrestools) | [Cursor](https://open-vsx.org/extension/supabase/postgrestools) | [Neovim](https://github.com/neovim/nvim-lspconfig/blob/master/doc/configs.md#postgres_lsp) | [Emacs](https://pg-language-server.com/latest/guides/ide_setup/#emacs) | [Helix](https://pg-language-server.com/latest/guides/ide_setup/#helix) | [Zed](https://github.com/LoamStudios/zed-postgres-language-server) | [Sublime Text](https://lsp.sublimetext.io/language_servers/#postgresql)
</div>

## Overview

LSP Demo             |  CLI Demo
:-------------------------:|:-------------------------:
![LSP Demo](/docs/images/lsp-demo.gif)  |  ![CLI Demo](/docs/images/cli-demo.gif)

This project provides a toolchain for Postgres development, built on Postgres' own parser `libpg_query` to ensure 100% syntax compatibility. It is built on a Server-Client architecture with a transport-agnostic design. All features can be accessed through the [Language Server Protocol](https://microsoft.github.io/language-server-protocol/), a CLI, and a WebAssembly module that runs in the browser. The goal is to make all the great Postgres tooling out there as accessible as possible, and to build anything that is missing ourselves.

The following features are available today:

- [Autocompletion, Hover, Inlay Hints & Semantic Highlighting](https://pg-language-server.com/latest/features/editor_features/)
- [Syntax Diagnostics](https://pg-language-server.com/latest/features/syntax_diagnostics/)
- [Type Checking](https://pg-language-server.com/latest/features/type_checking/)
- [Formatting](https://pg-language-server.com/latest/features/formatting/)
- [Migration Linting](https://pg-language-server.com/latest/features/linting/)
- [Database Linting](https://pg-language-server.com/latest/features/database_linting/)
- [PL/pgSQL Support](https://pg-language-server.com/latest/features/plpgsql/)

## Development

```bash
nix develop     # or skip if not using Nix
just setup
just db
```

See [CONTRIBUTING.md](./CONTRIBUTING.md) for the development workflow and [ARCHITECTURE.md](./ARCHITECTURE.md) for an overview of the code base.

## Acknowledgements

A big thanks to the following projects, without which this project wouldn't have been possible:

- [libpg_query](https://github.com/pganalyze/libpg_query): For extracting the Postgres' parser
- [Biome](https://github.com/biomejs/biome): For implementing a toolchain infrastructure we could copy from
- [Squawk](https://github.com/sbdchd/squawk), [Eugene](https://github.com/kaaveland/eugene) and [pgfence](https://github.com/flvmnt/pgfence): For the migration lint rules many of ours are ported from
- [Splinter](https://github.com/supabase/splinter) and [pglinter](https://github.com/pmpetit/pglinter): For the database lint rules
- [plpgsql_check](https://github.com/okbob/plpgsql_check): For the PL/pgSQL checks many of our rules are ported from
