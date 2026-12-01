# ext4: a failed indirect-to-extent migration frees the extent tree the inode now uses

Found by a rerun of the bugfinder fleet's ext4 audit on Linux master `63fdb511` (2026-11-17):
30 DeepSeek V4 Flash hunters, 16 minutes, $3.81 (`runs/bugfinder-1795126187`, finding #19 by
hunter-29, confirmed by hunters 7, 25, 26 and 27). Checked by hand against the source since. Of
the run's four findings, this is the one that holds up. #1 and #21, also in `migrate.c`, are
wrong: their error paths either can't be reached or don't skip the cleanup they claim to skip.

**Status: not fixed in master** as of `63fdb511`. The newest `migrate.c` change is from
October and unrelated. Mailing-list patches still in review weren't searched.

## The bug

`chattr +e` (or `EXT4_IOC_MIGRATE`) converts an indirect-mapped file to extents with
`ext4_ext_migrate()` (fs/ext4/migrate.c). It builds the extent tree in a temporary inode, then
calls `ext4_ext_swap_inode_data()` to move it over:

1. ~line 323: sets `EXT4_INODE_EXTENTS` and `memcpy`s `tmp_inode`'s `i_data`, the root of the
   new extent tree, into the file's inode. From here on, the file *is* that extent tree,
   including any index blocks `tmp_inode` allocated for it.
2. ~line 336: adds `tmp_inode->i_blocks` (those index blocks) to the file's `i_blocks`.
3. ~line 344: `free_ind_block()` frees the old indirect blocks, then line 345 marks the inode
   dirty. **If `free_ind_block()` fails, or marking the inode dirty does, the function returns
   the error**, with the new tree already in place.

Back in `ext4_ext_migrate()` (~line 560):

```c
		retval = ext4_ext_swap_inode_data(handle, inode, tmp_inode);
		if (retval)
			/*
			 * if we fail to swap inode data free the extent
			 * details of the tmp inode
			 */
			free_ext_block(handle, tmp_inode);
```

`free_ext_block()` frees `tmp_inode`'s extent index blocks: the same blocks the file's tree
now points to. The handle goes on to commit, so on disk the file uses an extent tree whose
index blocks the bitmap says are free. The blocks were freed with `EXT4_FREE_BLOCKS_FORGET`,
so their contents may never even reach the disk. The next allocation that picks them up
overwrites the file's block map. Reads then fail with a corrupted extent tree, or worse, hand
back another file's blocks.

## When it happens

All of these at once:

- **An indirect-mapped file** (made before the file system had extents, or with
  `-O ^extents`) that someone converts with `chattr +e`. The file's owner can do that.
- **More than 4 extents**, so the new tree needs an index block. With 3 or 4 extents, the tree
  fits in the inode, `free_ext_block()` frees nothing, and there's no harm.
- **The free of the old indirect blocks fails partway.** `free_ind_block()` can fail in
  three ways:
  - `ext4_journal_ensure_credits()` fails. That only happens once the journal is already
    aborted, and then nothing more is committed, so it's harmless.
  - `ext4_sb_bread()` fails on a double- or triple-indirect block. So the file must be over
    about 4 MiB (at 4 KiB blocks). In practice this means an I/O error, since the block was
    read once already during the build and has since been evicted from the cache. A read
    error here doesn't raise `ext4_error`, so the transaction still commits.
  - `ext4_mark_inode_dirty()` fails right after.

So the realistic trigger is a transient read error during a migration. It's rare, and
needs a migration of an old-format file, but it turns a recoverable read error into lasting
metadata corruption, which is worse than the error itself.

## Reproducing

The read error has to land at one exact point, so the repro injects it.
[inject-test-only.patch](inject-test-only.patch) is a two-line, test-only kernel change. It
marks `free_dind_blocks()` `noinline` and `ALLOW_ERROR_INJECTION`, so the `fail_function`
fault injector can make it return `-EIO`, as a failed read of the double-indirect block would.
Build a test kernel with it, `CONFIG_FUNCTION_ERROR_INJECTION` and `CONFIG_FAIL_FUNCTION`.
Use a VM: this damages only loop images, but it's a debug kernel. Then:

```
sudo ./repro.sh
```

[repro.sh](repro.sh) builds a file system without extents and writes a sparse file with 10
separate 4 KiB blocks over 9 MiB, which gives it a double-indirect block and 10 extents. It
then enables the extents feature and runs `chattr +e` twice, each on a fresh image:

- **Control** (no injection): the migration succeeds, the index block is in use, `e2fsck` is
  clean.
- **Injected:** `chattr` fails with an I/O error, `debugfs testb` shows the file's extent
  index block (`ETB0`) is **not in use**, and `e2fsck -fn` reports block bitmap differences
  and likely a bad extent tree.

It needs root and e2fsprogs. Exit 1 means reproduced, 0 means not, 2 means it couldn't
inject (only the control ran), 3 means inconclusive. **Not yet run on a real kernel.**

Without the patch, the same thing should follow from a real read error on the
double-indirect block while `chattr +e` runs, for example with dm-flakey or dm-dust after
dropping caches. That's racy, though, because the block is read once while building and has
to be evicted before the free.

## Fix

Once `i_data` has been copied, the swap has happened. Failing to free the old indirect blocks
should leak them, not undo the swap. A sketch, untested:

```c
	/*
	 * The inode now uses tmp_inode's extent tree. If freeing the old
	 * indirect blocks fails, they leak, and e2fsck reclaims them;
	 * the caller must not free the new tree.
	 */
	retval = free_ind_block(handle, inode, i_data);
	if (retval)
		ext4_error_inode_err(inode, __func__, __LINE__, 0, -retval,
				     "couldn't free indirect blocks after migrating");
	retval = ext4_mark_inode_dirty(handle, inode);
	...
```

Alternatively, `ext4_ext_migrate()` could tell a failure before the `memcpy` from one after,
and call `free_ext_block()` only for the former. In both cases, after a late failure the
temporary inode must still be reset (`i_blocks = 0`, `ext4_ext_tree_init()`), as the existing
cleanup does, so evicting it doesn't free the tree either.
