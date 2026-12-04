#!/usr/bin/env bash
# Records the README demos (docs/images/cli-demo.gif, docs/images/lsp-demo.gif) with VHS.
#
# Starts a throwaway Postgres on 127.0.0.1:54329 from the repository's Dockerfile, which has
# plpgsql_check, loads schema.sql, copies workspace/ to a temporary directory and runs each tape
# against it. Needs docker, vhs (with ttyd and ffmpeg) and nvim 0.11+.
#
# Usage: record.sh <postgres-language-server binary> [tape...]
set -euo pipefail

bin=$(realpath "$1")
shift
demos=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$demos/../.." && pwd)
tapes=("$@")
[ ${#tapes[@]} -gt 0 ] || tapes=("$demos/cli.tape" "$demos/lsp.tape")

container=pgls-demo-db
tmp=$(mktemp -d)
cleanup() {
  docker rm -f "$container" >/dev/null 2>&1 || true
  rm -rf "$tmp"
}
trap cleanup EXIT

docker build -q -t pgls-demo-db --build-arg PG_MAJOR=17 "$repo" >/dev/null
docker rm -f "$container" >/dev/null 2>&1 || true
docker run -d --rm --name "$container" -e POSTGRES_PASSWORD=postgres -p 127.0.0.1:54329:5432 \
  pgls-demo-db >/dev/null
# Over TCP, which only comes up after the init scripts that create the extensions.
for _ in $(seq 60); do
  docker exec "$container" pg_isready -U postgres -h 127.0.0.1 >/dev/null 2>&1 && break
  sleep 1
done
docker exec -i "$container" psql -q -v ON_ERROR_STOP=1 -U postgres <"$demos/schema.sql"

mkdir -p "$tmp/bin"
ln -s "$bin" "$tmp/bin/postgres-language-server"
cp -r "$demos/workspace" "$tmp/workspace"

export PATH="$tmp/bin:$PATH"
export PGLS_DEMO_WORKSPACE="$tmp/workspace"
export PGLS_DEMO_NVIM="$demos/nvim.lua"
# Keep the language server's logs out of the user's cache.
export PGLS_LOG_PATH="$tmp/logs"

cd "$repo"
for tape in "${tapes[@]}"; do
  vhs "$tape"
done
