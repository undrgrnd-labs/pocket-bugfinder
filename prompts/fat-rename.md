Find a bug in rename and directory-entry handling in Linux's FAT driver (fs/fat/namei_vfat.c, namei_msdos.c, dir.c) that loses a file, loses its data, or leaves two directory entries (or none) pointing at the same clusters.

Look at vfat_rename and msdos_rename (including RENAME_EXCHANGE and RENAME_NOREPLACE), moving a directory into another one (the `..` entry and i_pos updates), renaming over an existing file, fat_add_entries when the directory must grow by a cluster, long-name slot allocation and removal (fat_remove_entries, partial slots after an error), and the inode hash keyed by i_pos (fat_attach, fat_detach) when an entry moves.

For each finding, give the exact sequence of syscalls, the state of the directory entries and FAT chains before and after, and the line that goes wrong. Say whether it needs an error (ENOSPC, EIO) part-way through or happens on a clean run.
