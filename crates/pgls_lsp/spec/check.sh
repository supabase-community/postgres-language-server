#!/usr/bin/env bash
# Checks every configuration of LspDiagnostics.tla with everystate, and fails unless each ends as
# expected: the code's configurations pass (0), each one without a historic fix finds the race
# that fix closed (12 an invariant, 13 liveness).
set -uo pipefail
cd "$(dirname "$0")"

failed=0
while read -r config expected; do
  start=$SECONDS
  output=$(everystate -config "$config.cfg" LspDiagnostics.tla 2>&1)
  code=$?
  echo "$config: exit $code, expected $expected ($((SECONDS - start)) s)"
  if [ "$code" != "$expected" ]; then
    echo "$output"
    failed=1
  fi
done <<'EOF'
Current 0
CurrentConcurrent 0
Without760 12
Without1008 12
Without1266Version 12
Without1266Lock 12
Without1420 13
Without1477 13
Without1489 12
Without1496 12
EOF
exit $failed
