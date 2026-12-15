-- A minimal Neovim (0.11+) setup for the LSP demo: the language server and nothing else.
vim.o.termguicolors = true
vim.o.number = true
vim.o.signcolumn = "no"
vim.o.fillchars = "eob: "
vim.o.laststatus = 0
vim.o.ruler = false
vim.o.showmode = false
vim.o.shortmess = vim.o.shortmess .. "IFcS"
vim.o.completeopt = "menuone,noinsert,popup"
vim.o.pumheight = 8
vim.o.updatetime = 200
vim.o.hlsearch = false

vim.diagnostic.config({
  virtual_text = { prefix = "●", spacing = 2 },
  signs = false,
  severity_sort = true,
  update_in_insert = false,
})

vim.lsp.config("postgres_lsp", {
  cmd = { vim.env.PGLS_BIN or "postgres-language-server", "lsp-proxy" },
  filetypes = { "sql" },
  root_markers = { "postgres-language-server.jsonc" },
})
vim.lsp.enable("postgres_lsp")

vim.api.nvim_create_autocmd("LspAttach", {
  callback = function(args)
    local client = vim.lsp.get_client_by_id(args.data.client_id)
    if client and client:supports_method("textDocument/completion") then
      vim.lsp.completion.enable(true, client.id, args.buf, { autotrigger = true })
    end
    vim.lsp.inlay_hint.enable(true, { bufnr = args.buf })
  end,
})

vim.o.winborder = "rounded"
-- Let the terminal theme's background show through, so the editor matches the padding around it.
vim.api.nvim_set_hl(0, "Normal", { bg = "NONE" })
vim.api.nvim_set_hl(0, "NormalNC", { bg = "NONE" })
