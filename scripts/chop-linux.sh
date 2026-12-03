#!/bin/sh
# chop-linux.sh [-d depth] [-a arch] <linux> <out-dir> <piece>...
#
# Chops a Linux checkout into small git repositories to hunt in, one per
# piece: a hunt loads its whole tree into memory, so a full kernel is too big.
#
# A piece is one or more comma-separated paths, optionally named:
#
#   fs/fat                   -> <out-dir>/fs-fat
#   fat=fs/fat,fs/nls        -> <out-dir>/fat
#
# Each repository holds the piece's files plus the headers they include,
# followed `depth` levels deep (default 2): <linux/x.h> from include/ and
# include/uapi/, <asm/x.h> from arch/<arch>/include/ (default x86) and
# include/asm-generic/, and "x.h" next to the file that includes it. That's
# enough for a hunter to read the types and helpers a driver uses without
# dragging in the whole include tree; add paths to a piece for more.
#
# Files come from <linux>'s HEAD commit, not its working tree, so a sparse or
# dirty checkout works. Each repository is one commit whose message names the
# upstream commit. An existing <out-dir>/<name> is replaced.
#
#   git clone --depth 1 https://github.com/torvalds/linux ~/linux
#   scripts/chop-linux.sh ~/linux ~/hunt fat=fs/fat,fs/nls fs/exfat drivers/usb/core
set -eu

usage() {
  echo "usage: $0 [-d depth] [-a arch] <linux> <out-dir> <[name=]path[,path...]>..." >&2
  exit 2
}

depth=2
arch=x86
while getopts d:a: opt; do
  case $opt in
    d) depth=$OPTARG ;;
    a) arch=$OPTARG ;;
    *) usage ;;
  esac
done
shift $((OPTIND - 1))
[ $# -ge 3 ] || usage
linux=$1
out=$2
shift 2
mkdir -p "$out"
out=$(cd "$out" && pwd)

export LC_ALL=C
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git -C "$linux" ls-tree -r --name-only HEAD | sort > "$tmp/all"
upstream=$(git -C "$linux" log -1 --format='%H (%cs)')

# The files the headers included by the files in $1 would be, one per line;
# the caller keeps the ones that exist.
includes() {
  # A non-match makes git grep exit 1, which isn't a failure here.
  xargs git -C "$linux" grep -E '^[[:space:]]*#[[:space:]]*include[[:space:]]*[<"]' HEAD -- < "$1" |
    awk -v arch="$arch" '
      function clean(path,   parts, n, i, kept, k, result) {
        n = split(path, parts, "/")
        k = 0
        for (i = 1; i <= n; i++) {
          if (parts[i] == "" || parts[i] == ".") continue
          if (parts[i] == "..") { if (k > 0) k--; continue }
          kept[++k] = parts[i]
        }
        result = ""
        for (i = 1; i <= k; i++) result = result (i > 1 ? "/" : "") kept[i]
        return result
      }
      {
        # HEAD:<path>:<line>
        line = substr($0, 6)
        colon = index(line, ":")
        file = substr(line, 1, colon - 1)
        text = substr(line, colon + 1)
        if (match(text, /<[^>]+>/)) {
          name = substr(text, RSTART + 1, RLENGTH - 2)
          print "include/" name
          print "include/uapi/" name
          print "arch/" arch "/include/" name
          print "arch/" arch "/include/uapi/" name
          if (name ~ /^asm\//) print "include/asm-generic/" substr(name, 5)
        } else if (match(text, /"[^"]+"/)) {
          name = substr(text, RSTART + 1, RLENGTH - 2)
          dir = file
          sub(/\/[^\/]*$/, "", dir)
          print clean(dir "/" name)
        }
      }' || true
}

for piece in "$@"; do
  case $piece in
    *=*) name=${piece%%=*} paths=${piece#*=} ;;
    *) name=$(echo "${piece%%,*}" | tr / -) paths=$piece ;;
  esac
  # shellcheck disable=SC2086 # paths are split on commas on purpose
  (IFS=,; git -C "$linux" ls-tree -r --name-only HEAD -- $paths) | sort -u > "$tmp/set"
  if [ ! -s "$tmp/set" ]; then
    echo "$name: nothing at $paths in $linux" >&2
    exit 1
  fi
  cp "$tmp/set" "$tmp/frontier"
  level=0
  while [ "$level" -lt "$depth" ] && [ -s "$tmp/frontier" ]; do
    includes "$tmp/frontier" | sort -u | comm -12 - "$tmp/all" | comm -23 - "$tmp/set" > "$tmp/new"
    sort -u "$tmp/set" "$tmp/new" > "$tmp/merged"
    mv "$tmp/merged" "$tmp/set"
    mv "$tmp/new" "$tmp/frontier"
    level=$((level + 1))
  done

  dir=$out/$name
  rm -rf "$dir"
  mkdir -p "$dir"
  rm -f "$tmp"/chunk.*
  split -l 1000 "$tmp/set" "$tmp/chunk."
  for chunk in "$tmp"/chunk.*; do
    # shellcheck disable=SC2046 # kernel paths have no spaces
    git -C "$linux" archive --format=tar HEAD -- $(cat "$chunk") | tar -xf - -C "$dir"
  done
  (
    cd "$dir"
    git init -q
    git add -A
    git -c user.name=bugfinder -c user.email=bugfinder@localhost commit -qm \
      "Linux subset from torvalds/linux $upstream

$paths, and the headers they include, $depth levels deep (arch $arch)."
  )
  echo "$dir: $(wc -l < "$tmp/set" | tr -d ' ') files, $(du -sh "$dir" | cut -f1) ($paths + headers)"
done
