# ext4: EA-inode reference leaked when an xattr block is reused from mbcache

Found by the bugfinder fleet's audit run on Linux master `63fdb511` (2026-11-17):
30 DeepSeek V4 Flash hunters, 19 minutes, $6.58 (`runs/bugfinder-1794965324`, finding #1 by
hunter-7, confirmed by hunters 0, 9 and 19). Checked by hand against the source since.

**Status: already known, not merged.** An independent v2 patch by Matthias Goergens
(found by the Sashiko AI review bot; `Fixes: 0a46ef234756 ("ext4: do not create EA inode
under buffer lock")`) adds the same missing drop. It isn't in master as of `63fdb511`.
See [the patch](https://ci.syzbot.org/patches/365e533e-0fc5-4165-9ace-34fe49d63e0a).

## The bug

With the `ea_inode` feature, an xattr value too large for an xattr block is stored in its own
inode (an EA inode). An EA inode's reference count counts the xattr *entries* that point at it;
a shared xattr block counts once, however many inodes share it. `ext4_xattr_release_block()`
drops the block's EA-inode references only when the block itself is freed (`h_refcount` 1 → 0).

`ext4_xattr_block_set()` (fs/ext4/xattr.c):

1. ~line 1924: `ext4_xattr_inode_lookup_create()` finds or creates the EA inode and **takes a
   reference** on it, meant for the entry about to be written.
2. ~line 2036: `ext4_xattr_set_entry()` writes that entry into `s->base`: either the inode's
   existing block, modified in place, or a separate buffer (a clone of a shared block, or a
   new block when the inode had none).
3. `inserted:` looks for an identical block in mbcache. Then one of:
   - **New block** (~2122–2180): `ext4_xattr_inode_inc_ref_all()` gives the new block its own
     reference on every EA inode it names, then drops the extra one from step 1. Balanced.
   - **Reuse a cached block** (`new_bh != bs->bh`, ~2052–2115): bumps the cached block's
     `h_refcount`. The cached block already holds its reference on the EA inode, and the buffer
     from step 2 is thrown away, so the reference from step 1 belongs to nothing. **It is never
     dropped**: `cleanup:` (~2196) drops it only when `error != 0`.

   If the block was modified in place, reusing a cached block is still balanced: the modified
   old block is released, and with `h_refcount` 1 that drops its entry's reference. The leak is
   when `s->base` is a separate buffer: the inode had no xattr block, or shared one.

Result: the EA inode's count is one too high per reuse. When every file using it is gone, its
count stays above zero, so the inode and its data blocks are never freed. `e2fsck` reports the
wrong count. That's a space leak and an fsck-visible inconsistency, not lost file data.

Nothing excludes these blocks from the cache: `ext4_xattr_block_cache_insert()` caches every
block below `EXT4_XATTR_REFCOUNT_MAX`, `ext4_xattr_cmp()` compares `e_value_inum` explicitly,
and mbcache is on by default, `ea_inode` or not (super.c ~5606; off only with `nombcache`).

## Trigger

1. A file system with `ea_inode` and no room for xattrs inside the inode (`mkfs.ext4 -I 128`),
   so entries go to an xattr block.
2. Files `a` and `b` with no xattrs yet (no SELinux/Smack label, or it takes the in-place path).
3. `setfattr -n user.big -v <8000 bytes> a`: the value doesn't fit a 4 KiB block, so EA inode X
   is created; `a` gets a new block B naming X. X's count is 1.
4. The same on `b`: `lookup_create` finds X in the EA-inode cache (count 2); `b` has no block,
   so the entry goes into a fresh buffer, which matches B in mbcache; B is reused
   (`h_refcount` 2). X's count stays **2, but should be 1**.
5. `rm a b`: B goes 2 → 1 → freed, which drops X to 1. X is never freed.

## Reproducing

[repro.sh](repro.sh) does the above on loop images and checks with `e2fsck -fn`, against a
`nombcache` control that should stay clean:

```
sudo ./repro.sh
```

It needs root, e2fsprogs ≥ 1.44 and attr. Exit 1 means reproduced, 0 means not, 3 means
inconclusive. **Not yet run on a real kernel.** Expected with mbcache: e2fsck flags the EA
inode's reference count with both files present, and a leftover EA inode after deleting them.

## Fix

In the reuse branch, when the entry was built in a separate buffer, drop the extra reference
as the new-block path does. This is the condition the upstream patch uses:

```c
		if (new_bh) {
			...
			mb_cache_entry_touch(ea_block_cache, ce);
			mb_cache_entry_put(ea_block_cache, ce);
			ce = NULL;
			/* The reused block holds its own reference; drop ours. */
			if (ea_inode && !(bs->bh && s->base == bs->bh->b_data)) {
				int err2 = ext4_xattr_inode_dec_ref(handle, ea_inode);

				if (err2)
					ext4_warning_inode(ea_inode,
							   "dec ref error=%d", err2);
				ext4_put_ea_inode(ea_inode);
				ea_inode = NULL;
			}
		}
```

This sketch is untested. The upstream patch also handles a failed decrement by undoing the
reuse (`ext4_xattr_reuse_undo()`), and treats one in the new-block path as an error instead
of a warning. Prefer that patch.

## The other finding

Finding #6 (`__es_remove_extent()` can erase some extent-status entries and then fail with
`-EINVAL`) is real but harmless: `__es_check_extent_status()` only lets it erase entries of the
type being cached, which can be rebuilt from disk; delayed extents stop it before anything is
erased. The cost is extra extent-tree lookups.
