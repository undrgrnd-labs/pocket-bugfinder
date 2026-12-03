Find a crash-consistency bug in Linux's FAT driver, fs/fat: a point where power loss (every write the driver issued before it reached the disk, none after) leaves the filesystem in a state that loses data the program already saw succeed, or that a later mount or fsck repairs by throwing data away.

FAT has no journal, so correctness rests on the order writes reach the disk. Work out, for each of these, which blocks are written (FAT sectors and their mirror copies, the directory entry, the data clusters, FSINFO) and in what order, including what writeback, sync_dirty_buffer, mark_buffer_dirty_inode and the `flush`/`sync` mount options force:
- appending to a file across a cluster boundary;
- creating a file and writing it, then fsync;
- truncating a file, and extending it with a seek past the end;
- rename, within a directory and across directories (vfat long names: the slots and the short entry);
- unlink and rmdir.

For each finding, give the syscall sequence, the crash point between two specific writes, what's on disk at that moment, and what's lost. Say what fsync promised and whether it kept the promise: fsync on the file, and fsync on the parent directory.
