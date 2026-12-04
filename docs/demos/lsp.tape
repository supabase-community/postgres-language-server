# The editor demo of the README: Neovim with the language server against the demo database.
# Run through `just demos`, which sets up the database.
Output "docs/images/lsp-demo.gif"

Set Shell "bash"
Set FontFamily "DejaVu Sans Mono"
Set FontSize 16
Set Width 1360
Set Height 600
Set Padding 16
Set Theme "Catppuccin Mocha"
Set TypingSpeed 80ms

Hide
Type "cd $PGLS_DEMO_WORKSPACE && clear && nvim --clean -n -i NONE -u $PGLS_DEMO_NVIM orders.sql"
Enter
# The server starts, loads the schema and runs plpgsql_check.
Sleep 5s
Show

# Semantic highlighting, parameter names as inlay hints, a type check error and a plpgsql_check
# error in a function body.
Sleep 3s

# Hover a function: the overload the call resolves to.
Type "/order_total"
Enter
Type "K"
Sleep 3s
Escape

# Fix the column with a completion. Typing a letter doesn't open the menu, so ask for it.
Type "/emial"
Enter
Type "ciwem"
Ctrl+X
Ctrl+O
Sleep 1.5s
Enter
Escape
Sleep 1.5s

# Format a statement.
Type "15G"
Sleep 1s
Type "gqq"
Sleep 2.5s

# Complete a table and a column.
Type "Go"
Enter
Type "select * from "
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

# Expand `*` into the columns with a code action.
Type "0f*"
Type "gra"
Sleep 2.5s
Type "1"
Enter
Sleep 3s
