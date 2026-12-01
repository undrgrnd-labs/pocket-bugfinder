#!/bin/sh
# Reproduces an ext4 migration bug: when ext4_ext_swap_inode_data() fails
# after it has already given the inode its new extent tree (freeing the old
# indirect blocks failed), ext4_ext_migrate() frees that tree's index block
# anyway. The inode is left pointing at a block the bitmap says is free.
#
#   sudo ./repro.sh [workdir]
#
# Needs root, e2fsprogs and chattr, and for the failing case a kernel built
# with inject-test-only.patch, CONFIG_FUNCTION_ERROR_INJECTION and
# CONFIG_FAIL_FUNCTION, so free_dind_blocks() can be made to fail as a read
# error of the double-indirect block would. Without it, only the control runs.
# It only touches loop-mounted image files in workdir (default: a new
# temporary directory).
#
# Each case builds a file system without extents, writes a sparse file with
# 10 separate 4 KiB blocks spread over 9 MiB (indirect-mapped, with a
# double-indirect block; 10 extents, so its extent tree needs an index
# block), turns the extents feature on and runs chattr +e on the file:
#
#   control   no injection: the migration succeeds, e2fsck is clean.
#   injected  free_dind_blocks() fails with -EIO: chattr fails, yet the file
#             now uses an extent tree whose index block is marked free.
set -eu

[ "$(id -u)" -eq 0 ] || { echo "run as root (it mounts loop images)" >&2; exit 2; }
PATH=$PATH:/sbin:/usr/sbin
for tool in mkfs.ext4 tune2fs debugfs e2fsck chattr mount umount truncate dd; do
  command -v "$tool" >/dev/null || { echo "missing $tool (install e2fsprogs)" >&2; exit 2; }
done

work=${1:-$(mktemp -d)}
mkdir -p "$work"
mnt=$work/mnt
mkdir -p "$mnt"
ff=/sys/kernel/debug/fail_function
cleanup() {
  [ -w "$ff/inject" ] && echo > "$ff/inject" 2>/dev/null
  mountpoint -q "$mnt" && umount "$mnt"
  return 0
}
trap cleanup EXIT

can_inject() {
  [ -d "$ff" ] || mount -t debugfs none /sys/kernel/debug 2>/dev/null || true
  [ -r "$ff/injectable" ] && grep -q '^free_dind_blocks' "$ff/injectable"
}

inject_on() {
  echo free_dind_blocks > "$ff/inject"
  printf '%#x' -5 > "$ff/free_dind_blocks/retval" # -EIO
  echo 100 > "$ff/probability"
  echo 0 > "$ff/interval"
  echo -1 > "$ff/times"
  echo 0 > "$ff/space"
  echo 1 > "$ff/verbose"
}

run_case() { # run_case <name> <inject: 0|1>; sets <name>_bad=1 if the inode points at a free block
  name=$1
  img=$work/$name.img
  echo "== $name"
  rm -f "$img"
  truncate -s 128M "$img"
  mkfs.ext4 -q -F -b 4096 -O ^extents,^64bit "$img"
  mount -o loop "$img" "$mnt"
  for i in 0 1 2 3 4 5 6 7 8 9; do
    dd if=/dev/urandom of="$mnt/f" bs=4096 count=1 seek=$((i * 256)) conv=notrunc status=none
  done
  umount "$mnt"
  debugfs -R "stat /f" "$img" 2>/dev/null | grep -q '(DIND)' ||
    { echo "  expected /f to have a double-indirect block" >&2; exit 3; }
  tune2fs -q -O extents "$img"

  mount -o loop "$img" "$mnt"
  [ "$2" -eq 1 ] && inject_on
  status=0
  chattr +e "$mnt/f" 2>"$work/$name.chattr" || status=$?
  [ "$2" -eq 1 ] && echo > "$ff/inject"
  umount "$mnt"
  echo "  chattr +e: exit $status $(cat "$work/$name.chattr")"

  debugfs -R "stat /f" "$img" 2>/dev/null >"$work/$name.stat"
  index=$(sed -n 's/.*(ETB0):\([0-9]*\).*/\1/p' "$work/$name.stat" | head -1)
  eval "${name}_bad=0"
  if [ -z "$index" ]; then
    echo "  /f has no extent index block (still indirect, or depth 0)"
  else
    used=$(debugfs -R "testb $index" "$img" 2>/dev/null)
    echo "  /f's extent index block: $used"
    case $used in *"not in use"*) eval "${name}_bad=1" ;; esac
  fi
  if e2fsck -fn "$img" >"$work/$name.fsck" 2>&1; then
    echo "  e2fsck: clean"
  else
    echo "  e2fsck: PROBLEMS:"
    grep -v '^Pass\|^e2fsck \|^Checking\|^$' "$work/$name.fsck" | sed 's/^/    /' | head -20
  fi
}

echo "kernel $(uname -r), $(e2fsck -V 2>&1 | head -1), images in $work"
run_case control 0
if ! can_inject; then
  echo
  echo "Can't inject: this kernel doesn't list free_dind_blocks in $ff/injectable."
  echo "Build it with inject-test-only.patch, CONFIG_FUNCTION_ERROR_INJECTION and CONFIG_FAIL_FUNCTION."
  exit 2
fi
run_case injected 1

echo
if [ "$control_bad" -eq 0 ] && [ "$injected_bad" -eq 1 ]; then
  echo "REPRODUCED: after the failed migration, the file's extent index block is marked free."
  exit 1
elif [ "$injected_bad" -eq 0 ]; then
  echo "Not reproduced: the index block is still in use (fixed kernel, or the injection didn't fire)."
  exit 0
else
  echo "Inconclusive: the control is broken too; see $work/*.fsck."
  exit 3
fi
