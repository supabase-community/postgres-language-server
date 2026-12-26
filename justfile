_default:
  just --list -u

alias f := format
alias r := ready
alias l := lint
alias t := test
alias rg := reset-git
alias qm := quick-modify

# Prepares a fresh checkout or worktree: the libpg_query submodule and the JS dependencies
setup:
	git submodule update --init --recursive
	bun install --frozen-lockfile

# Installs the tools needed to develop
install-tools:
	cargo install cargo-binstall
	cargo install tree-sitter-cli --version "$(cat .tree-sitter-cli-version)" --locked
	cargo binstall cargo-insta taplo-cli sqlx-cli
	cargo binstall --git "https://github.com/astral-sh/uv" uv
	bun install

# Upgrades the tools needed to develop
upgrade-tools:
	cargo install cargo-binstall --force
	cargo install tree-sitter-cli --version "$(cat .tree-sitter-cli-version)" --locked --force
	cargo binstall cargo-insta taplo-cli sqlx-cli --force
	cargo binstall --git "https://github.com/astral-sh/uv" uv --force

# `--bin` instead of `-p`: with `-p`, Cargo enables only the features each tool asks for, and compiles the crates they
# share again for the next tool. `--bin` takes the features of the whole workspace for all of them.
# Generates code generated files for the linter. The configuration, the bindings and the docs read the rules
# compiled into the binary, so the generators that write the rules run first.
gen-lint:
  cargo run --bin xtask_codegen -- analyser
  cargo run --bin xtask_codegen -- splinter
  cargo run --bin xtask_codegen -- pglinter
  cargo run --bin xtask_codegen -- configuration
  cargo run --bin xtask_codegen -- bindings
  cargo run --bin xtask_codegen -- schema-types
  cargo run --bin rules_check
  cargo run --bin docs_codegen
  just format

# Creates a new lint rule in the given path, with the given name. Name has to be camel case. Group should be lowercase.
new-lintrule group rulename severity="error":
  cargo run -p xtask_codegen -- new-lintrule --category=lint --name={{rulename}} --group={{group}} --severity={{severity}}
  just gen-lint

# Format Rust, JS and TOML files
format:
	cargo fmt
	cargo fmt --manifest-path fuzz/Cargo.toml
	taplo format
	bun oxfmt packages/

format-ci:
	cargo fmt --all --check
	cargo fmt --manifest-path fuzz/Cargo.toml --check
	taplo format --check
	bun oxfmt --check packages/

format-ci-versions:
	cargo --version
	taplo --version
	bun oxfmt --version

[unix]
_touch file:
  touch {{file}}

[windows]
_touch file:
  (gci {{file}}).LastWriteTime = Get-Date

# Records the Postgres regression fixtures of a major version (needs Docker), e.g. just record-regress 17 REL_17_12
# Pass --catalog-only to re-record only the catalog, e.g. after the snapshot queries change.
record-regress major *args:
	cargo run -p pgls_postgres_regress --features record --bin record -- {{major}} {{args}}

# Starts the test database and waits until it accepts connections. Rebuilds the image first; with the Docker build cache, that takes seconds unless the Dockerfile changed.
db:
	docker compose up -d --build --wait

# Removes the target directory of this checkout (a link into mbx's cache) and its incremental state; the
# compilations stay in mbx's store for the other checkouts
clean:
	mbx clean

# Run tests of all crates
test:
	cargo test --workspace --no-fail-fast

# How long `just test-crate` lets the tests of a crate run before it stops them. They took up to
# four minutes in past sessions, on a machine that several worktrees kept busy.
test_limit := env("PGLS_TEST_LIMIT", "15m")

# Runs the tests of a crate, e.g. just test-crate pgls_cli or just test-crate pgls_lsp --test server, and stops them after 15 minutes (PGLS_TEST_LIMIT), so that a deadlocked test can't hang forever. The build doesn't count.
test-crate name *args:
	cargo test -p {{name}} --no-fail-fast --no-run {{args}}
	timeout --verbose --kill-after=10s {{test_limit}} cargo test -p {{name}} --no-fail-fast {{args}}

# Run doc tests
test-doc:
	cargo test --doc

# Runs the CLI and the fuzzers' oracles over the real-world SQL in crates/pgls_cli/tests/corpus.toml and compares a summary per source with its snapshot. Fetches the sources on the first run.
corpus:
	cargo test -p pgls_cli --release --test corpus -- --ignored

# Fuzzes a target of fuzz/ (splitter_vs_parser, formatter_roundtrip, lexer_vs_scan, lsp_messages, lsp_sessions, lsp_steps, plpgsql_parse) for the given seconds, with debug assertions, e.g. just fuzz splitter_vs_parser 600.
# With CC=$PWD/fuzz/asan-cc RUSTFLAGS="-Clinker=clang -Clink-arg=-fsanitize=address", libpg_query and the tree-sitter grammar run under AddressSanitizer.
# Seeded from the regression SQL and the corpus test's sources if fetched (target/tmp/corpus), with a dictionary of Postgres' keywords and the target's tokens if the seeds generator writes one (fuzz/seeds/<target>.dict); extra arguments go to libFuzzer. A crash is saved in fuzz/artifacts/<target>/ and reruns with
# cargo fuzz run --fuzz-dir fuzz -s none -a <target> <file>. The target is the host's: a prebuilt cargo-fuzz builds for its own (musl) otherwise.
# lsp_sessions reads an editor session from its input, not SQL, and runs a few sessions a second, so it starts from its own corpus and new random sessions (fuzz/seeds/lsp_sessions), with inputs of any length.
# Its coverage is the edges only: how often the server's threads run a piece of code depends on the timing, so the hit counts would keep adding inputs to its corpus.
# lsp_messages runs a few hundred inputs a second, so it starts from a sample of the SQL seeds (fuzz/seeds/lsp_messages): all of them took its whole nightly time to replay.
# lsp_steps reads the choices of the seeded simulation's walk from its input, one or two bytes each, so it also starts from random inputs (fuzz/seeds/lsp_steps). Its walk ends after 256 choices, about 700 bytes, so its inputs are at most 1024 bytes.
# plpgsql_parse reads a PL/pgSQL function body, so it starts from the bodies of the regression SQL and of libpg_query's PL/pgSQL tests (fuzz/seeds/plpgsql_parse).
fuzz target seconds="300" *args:
	cp Cargo.lock fuzz/Cargo.lock
	env -u CC -u RUSTFLAGS cargo run --manifest-path fuzz/Cargo.toml --example seeds -- target/tmp/corpus
	mkdir -p fuzz/corpus/{{target}}
	cargo fuzz run --fuzz-dir fuzz -s none -a --target "$(rustc -vV | sed -n 's/^host: //p')" {{target}} fuzz/corpus/{{target}} {{ if target == "lsp_sessions" { "fuzz/seeds/lsp_sessions -- -len_control=0 -use_counters=0" } else if target == "lsp_steps" { "fuzz/seeds/lsp_steps --" } else if target == "lsp_messages" { "fuzz/seeds/lsp_messages --" } else if target == "plpgsql_parse" { "fuzz/seeds/plpgsql_parse --" } else { "fuzz/seeds/inputs crates/pgls_statement_splitter/tests/data --" } }} $(test -f fuzz/seeds/{{target}}.dict && echo -dict=fuzz/seeds/{{target}}.dict) -max_len={{ if target == "lsp_steps" { "1024" } else { "4096" } }} -timeout=30 -max_total_time={{seconds}} {{args}}

# Alias for `cargo clippy`, it runs clippy on the whole codebase
lint:
  cargo clippy
  cargo run -p rules_check
  bun oxlint packages/

# Runs what CI's Rust jobs gate on: formatting, clippy with warnings as errors, and a clean codegen
check:
  just format-ci
  cargo clippy --workspace --all-targets -- -D warnings
  just lint-features
  just check-codegen

# Lints the feature sets that `cargo clippy --workspace` misses, like CI's "Lint Project" job. It unifies features,
# so `db` is always on, which `pgls_wasm` builds without, and the recorder of the regression fixtures always off
lint-features:
  cargo clippy -p pgls_workspace -p pgls_catalog --no-default-features --all-targets -- -D warnings
  cargo clippy -p pgls_postgres_regress --features record --all-targets -- -D warnings

# Compares a snapshot of the working tree (tracked and untracked files) before and after, so it also works with uncommitted changes.
# Fails if `just gen-lint` changes any file, like CI's "Check Codegen" job
check-codegen:
  #!/usr/bin/env bash
  set -euo pipefail
  # Writes the working tree to a tree object through a throwaway copy of the index.
  snapshot() {
    local index
    index=$(mktemp)
    cp "$(git rev-parse --git-path index)" "$index"
    GIT_INDEX_FILE="$index" git add -A
    GIT_INDEX_FILE="$index" git write-tree
    rm -f "$index"
  }
  before=$(snapshot)
  just gen-lint
  after=$(snapshot)
  if [ "$before" != "$after" ]; then
    echo "just gen-lint changed these files:"
    git diff-tree -r --name-status "$before" "$after"
    exit 1
  fi

# Lints the GitHub Actions workflows like CI's "Lint GitHub Actions" job
lint-actions:
  actionlint -color

lint-fix:
  cargo clippy --fix
  cargo run -p rules_check
  bun oxlint --fix packages/

lint-ci-versions:
  rustc --version
  rustup --version
  cargo --version
  cargo sqlx --version
  cargo clippy --version
  bun oxlint --version

lint-ci:
  cargo sqlx prepare --check --workspace
  cargo clippy --workspace --all-targets -- -D warnings
  cargo run -p rules_check
  bun oxlint --fix packages/

serve-docs:
    uv sync
    uv run zensical serve

# Records the README demos (docs/images/cli-demo.gif, docs/images/lsp-demo.gif) with VHS against a
# throwaway Postgres on port 54329. Pass a binary to record it instead of a release build.
demos bin="":
    #!/usr/bin/env bash
    set -euo pipefail
    bin="{{bin}}"
    if [ -z "$bin" ]; then
      cargo build --release -p pgls_cli
      bin=target/release/postgres-language-server
    fi
    nix shell --inputs-from . nixpkgs#vhs nixpkgs#neovim -c docs/demos/record.sh "$bin"

# When you finished coding, run this command. Note that you should have already committed your changes.
# If you haven't run `sqlx prepare` at least once, you need to run `docker compose up`
# to lint the queries.
ready:
  git diff --exit-code --quiet
  cargo run -p xtask_codegen -- splinter
  cargo run -p xtask_codegen -- configuration
  cargo run -p docs_codegen
  cargo run -p xtask_codegen -- bindings
  cargo run -p xtask_codegen -- schema-types
  cargo sqlx prepare --workspace
  just format # format after codegen, so we don't have staged changes before lint-fix
  just lint-fix
  just format # format after linting so we format potential linting writes
  git diff --exit-code --quiet

# Creates a new crate
new-crate name:
  cargo new --lib crates/{{snakecase(name)}}
  cargo run -p xtask_codegen -- new-crate --name={{snakecase(name)}}

# Prints the treesitter tree of the given SQL file
tree-print file:
	cargo run --bin tree_print -- -f {{file}}

clear-branches:
    git branch --merged | egrep -v "(^\\*|main)" | xargs git branch -d

reset-git:
    git checkout main
    git pull
    just clear-branches

merge-main:
    git fetch origin main:main
    git merge main

quick-create branch commit:
    git checkout -b {{branch}}
    git add -A
    git commit -m "{{commit}}"
    git push
    gh pr create --fill

quick-modify:
    just format
    git add -A
    git commit -m "progress"
    git push

# Make sure to set your PGLS_LOG_PATH in your shell profile.
# You can use the PGLS_LOG_LEVEL to set your log level.
# We recommend to install `bunyan` (npm i -g bunyan) and pipe the output through there for color-coding:
# just show-logs | bunyan
show-logs:
    tail -f $(ls $PGLS_LOG_PATH/server.log.* | sort -t- -k2,2 -k3,3 -k4,4 | tail -n 1)
