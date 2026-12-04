# The CLI screenshot of the README. Run through `just demos`, which sets up the database.
Output "/tmp/pgls-demos/cli.gif"

Set Shell "bash"
Set FontFamily "DejaVu Sans Mono"
Set FontSize 16
Set Width 1260
Set Height 700
Set Padding 24
Set Theme "Catppuccin Mocha"
Set TypingSpeed 30ms

Hide
Type "cd $PGLS_DEMO_WORKSPACE && clear"
Enter
Show

Type "postgres-language-server check migrations"
Sleep 300ms
Enter
Sleep 3s
Screenshot "docs/images/cli-demo.png"
