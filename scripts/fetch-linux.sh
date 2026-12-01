#!/bin/sh
# fetch-linux.sh <dir> [path...]: a small git repository at <dir> holding just
# the given paths of Linux's master (by default ext4, jbd2, the block layer and
# the headers between them), to hunt in. One commit; its message names the
# upstream commit it came from.
set -eu
dir=$1
shift
[ $# -gt 0 ] || set -- /fs/ext4/ /fs/jbd2/ /block/ /fs/buffer.c /fs/mpage.c \
  /include/linux/jbd2.h /include/linux/buffer_head.h /include/linux/blkdev.h \
  /include/linux/bio.h /include/linux/blk_types.h /include/trace/events/ext4.h \
  /include/trace/events/jbd2.h /include/uapi/linux/ext4.h
src=$(mktemp -d)
trap 'rm -rf "$src"' EXIT
git clone -q --depth 1 --filter=blob:none --sparse https://github.com/torvalds/linux "$src"
git -C "$src" sparse-checkout set --no-cone "$@"
upstream=$(git -C "$src" log -1 --format='%H (%cs)')
rm -rf "$dir"
mkdir -p "$dir"
(cd "$src" && find . -path ./.git -prune -o -type f -print | tar cf - -T -) | tar xf - -C "$dir"
cd "$dir"
git init -q
git add -A
git -c user.name=bugfinder -c user.email=bugfinder@localhost commit -qm "Linux subset from torvalds/linux $upstream"
echo "$dir: $(git ls-files | wc -l | tr -d ' ') files from $upstream"
