# Use in your IDE

The Postgres Language Server has first-class [LSP](<https://microsoft.github.io/language-server-protocol/>) support to seamlessly integrate into your favorite editor.

## VSCode

The language server is available on the [VSCode Marketplace](<https://marketplace.visualstudio.com/items?itemName=Supabase.postgrestools>). It's published from [this repo](<https://github.com/supabase-community/postgres-language-server-vscode>).

## Neovim

### Installation via Mason (Recommended)

The easiest way to install the language server is via [Mason](<https://github.com/williamboman/mason.nvim>):

```
:MasonInstall postgres-language-server
```

### Manual Installation

1. Download the binary for your platform from the [releases page](<https://github.com/supabase-community/postgres-language-server/releases>)
2. Place it in your `$PATH`

### Configuration

[nvim-lspconfig](<https://github.com/neovim/nvim-lspconfig>) ships a `postgres_lsp` config that runs `postgres-language-server lsp-proxy` for `sql` files. On Neovim 0.11 and later, enable it with:

```
vim.lsp.enable('postgres_lsp')
```

On older Neovim versions, use the legacy setup function:

```
require('lspconfig').postgres_lsp.setup{}
```

The config sets `workspace_required = true` with `postgres-language-server.jsonc` as its root marker, so the server only starts for files inside a directory, or one of its parents, that contains a `postgres-language-server.jsonc`. Create one in your project root with:

```
postgres-language-server init
```

For more details, see the [nvim-lspconfig documentation](<https://github.com/neovim/nvim-lspconfig/blob/master/doc/configs.md#postgres_lsp>).

### Troubleshooting

If the language server isn't working:

1. **Check that the binary is executable:**

   ```
   which postgres-language-server
   postgres-language-server --version
   ```
2. **Check LSP status in Neovim:**

   ```
   :LspInfo
   ```

   This shows if the server is attached to your buffer. On Neovim 0.11 and later, `:checkhealth vim.lsp` shows the same information. If the server is not attached, check that a `postgres-language-server.jsonc` exists in the project.
3. **Check the logs:**

   ```
   :LspLog
   ```

   Look for errors related to `postgres_lsp`.
4. **Verify your file is recognized as SQL:**

   ```
   :set filetype?
   ```

   Should output `filetype=sql` for `.sql` files.

## Emacs

### lsp-mode

[lsp-mode](<https://github.com/emacs-lsp/lsp-mode>) ships the `lsp-postgres` client (server id `postgres-ls`). It starts `postgres-language-server lsp-proxy` in `sql-mode` buffers, using the binary on your `PATH` or downloading it with `M-x lsp-install-server`. Run `M-x lsp` in a SQL buffer, or start it automatically:

```
(add-hook 'sql-mode-hook #'lsp-deferred)
```

For more details, refer to their [manual page](<https://emacs-lsp.github.io/lsp-mode/page/lsp-postgres/>).

### Eglot

With the built-in [Eglot](<https://www.gnu.org/software/emacs/manual/html_mono/eglot.html>) client, register the server for `sql-mode`:

```
(with-eval-after-load 'eglot
  (add-to-list 'eglot-server-programs
               '(sql-mode . ("postgres-language-server" "lsp-proxy"))))
```

Then run `M-x eglot` in a SQL buffer, or add `(add-hook 'sql-mode-hook #'eglot-ensure)`.

## Helix

Add the language server and SQL grammar to your Helix `languages.toml`:

```
[language-server.postgres-language-server]
command = "postgres-language-server"
args = ["lsp-proxy"]

[[language]]
name = "sql"
scope = "source.sql"
injection-regex = "sql"
file-types = ["sql"]
comment-token = "--"
roots = ["postgres-language-server.jsonc"]
language-servers = ["postgres-language-server"]
grammar = "sql"

[[grammar]]
name = "sql"
source = { git = "https://github.com/DerekStride/tree-sitter-sql", rev = "7b51ecda191d36b92f5a90a8d1bc3faef1c7b8b8" }
```

## Cursor

The language server is available on the [Open VSX Registry](<https://open-vsx.org/extension/supabase/postgrestools>). Install it from the extensions panel in Cursor.

## Zed

The language server is available as an Extension. It's published from [this repo](<https://github.com/LoamStudios/zed-postgres-language-server>).

> [!TIP]
>
> Is your editor missing from this list? Open a pull request to add it.

## Sublime Text

See [install instructions](<https://lsp.sublimetext.io/language_servers/#postgresql>).

## Multi-root workspaces and monorepos

When your editor opens several workspace folders, the language server loads the `postgres-language-server.jsonc` of each folder and applies it to the files in that folder. Put a configuration file in every folder that contains SQL. To share settings between them, move the common settings into a separate file and reference it with [`extends`](<https://pg-language-server.com/main/configuration/#sharing-settings-with-extends>).

## Integrate in an editor extension

Is your editor missing? Configure it to run `postgres-language-server lsp-proxy` as a language server for SQL files. [Editor Integration API](<https://pg-language-server.com/main/reference/editor_integration/index.md>) has the details for extension authors.
