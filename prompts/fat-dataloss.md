Find a data-loss or corruption bug in Linux's FAT (vfat/msdos) driver, fs/fat: a path where data a program wrote and the kernel acknowledged (write returned, fsync or sync succeeded, or the file was closed and the system unmounted cleanly) is lost, truncated, or replaced, or where the on-disk filesystem is left inconsistent.

Places to look:
- FAT chain updates: fat_alloc_clusters, fat_free_clusters, fat_chain_add, fat_ent_write and the FAT mirroring to the backup copies; a cluster freed while still in a chain, linked into two chains, or lost.
- Truncate and extend: fat_truncate_blocks, fat_cont_expand, i_disksize vs i_size, and what happens to the tail of the last cluster.
- Writeback and sync: fat_write_begin/end, fat_get_block, sync_dirty_buffer and mark_buffer_dirty_inode on directory and FAT blocks, fat_sync_inode, the `flush` and `sync` mount options, and the order the FAT, directory entry and data reach the disk.
- Directory entries: fat_add_entries, fat_remove_entries, vfat rename across directories, long-name slots, the dirty-volume bit and FSINFO free-cluster counts.
- Error paths: a failed allocation or I/O error part-way through that leaves chains, sizes or directory entries half-updated.

For each finding, give the exact sequence of syscalls (and crash or unmount point, if any) that loses data, the code path, and the line where it goes wrong. Say whether it needs a crash, an I/O error, a full disk, or happens on a clean run.
