#!/bin/sh
# Makes a git repository of sample/textkit at $1 (one commit), for trying the
# bug finder:
#
#   scripts/make-sample.sh /tmp/textkit
#   cargo run --release -- --repo /tmp/textkit --task "Figure out why it can't reverse the strings"
set -eu

if [ $# -ne 1 ]; then
  echo "usage: $0 <new repo dir>" >&2
  exit 2
fi
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$1"
cp -R "$root/sample/textkit/." "$1/"
cd "$1"
git init -q -b main
git add .
git -c user.name=textkit -c user.email=textkit@example.invalid commit -q -m "textkit"
git log --oneline
