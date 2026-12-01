#!/bin/sh
# Compiles cc.ts to bin/cc, the script the hunters get as /usr/bin/cc.
# Needs Node and npm; bin/cc is committed, so building the workspace doesn't.
set -eu

crate=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$crate/.." && pwd)
out=$root/target/cc

cd "$crate"
npm ci --no-audit --no-fund --silent
npx tsc -p tsconfig.json
# tsc marks the output as a module with a trailing `export {};`. The runtime
# runs scripts, so drop it, and refuse anything else module-only.
sed '/^export {};$/d' "$out/cc.js" > bin/cc
if grep -En '^(import|export) ' bin/cc; then
  echo "bin/cc must be a script, not a module" >&2
  exit 1
fi
chmod 755 bin/cc
