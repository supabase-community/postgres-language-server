# The editor GIF of the README: Neovim with the language server against the demo database.
# Run through `just demos`, which sets up the database.
Output "docs/images/lsp-demo.gif"

Set Shell "bash"
Set FontFamily "DejaVu Sans Mono"
Set FontSize 16
Set Width 1000
Set Height 400
Set Padding 16
Set Theme "Catppuccin Mocha"
Set TypingSpeed 90ms

Hide
Type "cd $PGLS_DEMO_WORKSPACE && clear && nvim --clean -n -i NONE -u $PGLS_DEMO_NVIM queries.sql"
Enter
# The server starts and loads the schema.
Sleep 4s
Show

# A diagnostic from the database: the column doesn't exist.
Sleep 2s

# Fix it with a completion. Typing a letter doesn't open the menu, so ask for it.
Type "fm"
Type "ciwem"
Ctrl+X
Ctrl+O
Sleep 1.5s
Enter
Escape
Sleep 1.5s

# Complete a table and a column.
Type "oselect * from "
Sleep 1.2s
Type "or"
Sleep 1s
Enter
Type " where "
Sleep 1.2s
Type "st"
Sleep 1s
Enter
Type " = 'shipped';"
Escape
Sleep 1s

# Hover a table.
Type "Fo"
Type "K"
Sleep 3s
