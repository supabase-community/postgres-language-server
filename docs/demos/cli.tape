# The CLI demo of the README. Run through `just demos`, which sets up the database.
Output "docs/images/cli-demo.gif"

Set Shell "bash"
Set FontFamily "DejaVu Sans Mono"
Set FontSize 16
Set Width 1260
Set Height 760
Set Padding 24
Set Theme "Catppuccin Mocha"
Set TypingSpeed 35ms

Hide
Type "cd $PGLS_DEMO_WORKSPACE && clear"
Enter
Show

# Lint and type check a migration against the database.
Type "postgres-language-server check migrations"
Sleep 400ms
Enter
Sleep 5s

Hide
Type "clear"
Enter
Show

# Show how a query would be formatted.
Type "postgres-language-server format queries"
Sleep 400ms
Enter
Sleep 4s

Hide
Type "clear"
Enter
Show

# Lint the database itself.
Type "postgres-language-server dblint"
Sleep 400ms
Enter
Sleep 5s
