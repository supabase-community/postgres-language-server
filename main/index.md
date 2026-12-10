# Postgres Language Server

A collection of language tools and a Language Server Protocol (LSP) implementation for Postgres, focusing on developer experience and reliable SQL tooling.

---

**Source Code**: [github.com/supabase-community/postgres-language-server](<https://github.com/supabase-community/postgres-language-server>)

**Upgrading from 0.x?** Run `postgres-language-server migrate`, see [Upgrading to 1.0](<https://pg-language-server.com/main/guides/upgrading_to_1_0/index.md>).

---

The language server is built on Postgres' own parser `libpg_query` to ensure 100% syntax compatibility. It uses a Server-Client architecture and is transport-agnostic. This means all features can be accessed through the Language Server Protocol as well as a CLI.

The following features are available today:

- [Autocompletion, Hover, Inlay Hints &amp; Semantic Highlighting](<https://pg-language-server.com/main/features/editor_features/index.md>)
- [Syntax Diagnostics](<https://pg-language-server.com/main/features/syntax_diagnostics/index.md>)
- [Type Checking](<https://pg-language-server.com/main/features/type_checking/index.md>)
- [Formatting](<https://pg-language-server.com/main/features/formatting/index.md>)
- [Migration Linting](<https://pg-language-server.com/main/features/linting/index.md>)
- [Database Linting](<https://pg-language-server.com/main/features/database_linting/index.md>)
- [PL/pgSQL Support](<https://pg-language-server.com/main/features/plpgsql/index.md>)

For future plans and opportunities to contribute, please check out the issues and discussions. Any contributions are welcome!
