#!/bin/sh
# Reproduces an ext4 EA-inode reference leak: when ext4_xattr_block_set()
# reuses an identical xattr block from mbcache, the extra reference that
# ext4_xattr_inode_lookup_create() took on the EA inode is never dropped.
#
#   sudo ./repro.sh [workdir]
#
# Needs root, a Linux kernel with ext4, e2fsprogs >= 1.44 (ea_inode support)
# and attr (setfattr/getfattr). It only touches loop-mounted image files in
# workdir (default: a new temporary directory).
#
# Two cases, each on a fresh file system with 128-byte inodes (so xattrs
# can't live in the inode and go to an xattr block) and the ea_inode feature
# (so an 8000-byte value goes to an EA inode):
#
#   mbcache    the default mount: the second file reuses the first file's
#              xattr block, and the EA inode's ref count ends up one too high.
#   nombcache  the block cache is off, so nothing is reused: the control.
#
# For each, e2fsck -fn runs twice: with both files present (expect ref count
# 2, should be 1), and after deleting both (expect an EA inode nothing points
# to, never freed). The control should be clean both times.
set -eu

[ "$(id -u)" -eq 0 ] || { echo "run as root (it mounts loop images)" >&2; exit 2; }
PATH=$PATH:/sbin:/usr/sbin
for tool in mkfs.ext4 e2fsck setfattr getfattr mount umount truncate; do
  command -v "$tool" >/dev/null || { echo "missing $tool (install e2fsprogs and attr)" >&2; exit 2; }
done

work=${1:-$(mktemp -d)}
mkdir -p "$work"
mnt=$work/mnt
mkdir -p "$mnt"
cleanup() { mountpoint -q "$mnt" && umount "$mnt"; return 0; }
trap cleanup EXIT

value=$(head -c 8000 /dev/zero | tr '\0' x)

fsck() { # fsck <image> <label>: prints e2fsck's findings; returns 0 if clean
  out=$work/$2.fsck
  status=0
  e2fsck -fn "$1" >"$out" 2>&1 || status=$?
  if [ "$status" -eq 0 ]; then
    echo "    e2fsck: clean"
    return 0
  fi
  echo "    e2fsck: PROBLEMS (exit $status):"
  grep -v '^Pass\|^e2fsck \|^Checking\|^$' "$out" | sed 's/^/      /' | head -20
  return 1
}

run_case() { # run_case <name> <mount options>
  name=$1
  img=$work/$name.img
  echo "== $name (mount -o $2)"
  rm -f "$img"
  truncate -s 64M "$img"
  mkfs.ext4 -q -F -b 4096 -I 128 -O ea_inode "$img"
  mount -o "loop,$2" "$img" "$mnt"

  touch "$mnt/a" "$mnt/b"
  # Anything already in a file's xattr block (an SELinux label, say) sends
  # the second set down a different, correct path, so check there's none.
  if [ -n "$(getfattr --absolute-names -m - -d "$mnt/a" 2>/dev/null)" ]; then
    echo "    new files already carry xattrs (SELinux/Smack labels?):" >&2
    getfattr --absolute-names -m - -d "$mnt/a" >&2
    echo "    remount with -o context=... or disable labelling to reproduce" >&2
    exit 2
  fi
  setfattr -n user.big -v "$value" "$mnt/a"
  setfattr -n user.big -v "$value" "$mnt/b"
  [ "$(getfattr --only-values -n user.big "$mnt/b" | wc -c)" -eq 8000 ]
  umount "$mnt"

  echo "  both files hold the same 8000-byte xattr:"
  fsck "$img" "$name-set" && set_clean=1 || set_clean=0

  mount -o "loop,$2" "$img" "$mnt"
  rm "$mnt/a" "$mnt/b"
  umount "$mnt"
  echo "  after deleting both files:"
  fsck "$img" "$name-deleted" && deleted_clean=1 || deleted_clean=0

  eval "${name}_clean=\$((set_clean && deleted_clean))"
}

echo "kernel $(uname -r), $(e2fsck -V 2>&1 | head -1), images in $work"
run_case mbcache defaults
run_case nombcache nombcache

echo
if [ "$mbcache_clean" -eq 0 ] && [ "$nombcache_clean" -eq 1 ]; then
  echo "REPRODUCED: the leak shows with mbcache and not without it."
  exit 1
elif [ "$mbcache_clean" -eq 1 ]; then
  echo "Not reproduced: e2fsck is clean with mbcache (fixed kernel, or the trigger differs)."
  exit 0
else
  echo "Inconclusive: the nombcache control isn't clean either; see $work/*.fsck."
  exit 3
fi
