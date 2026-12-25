# fast-tarzst local patch

This is the published `tar` crate version 0.4.46 with local performance
extensions in `src/builder.rs` and `src/pax.rs`.

- Copies of 1 MiB or larger use a reusable 8 MiB per-thread buffer.
- `Builder::append_dir_all_prefetched` adds a Windows-specific read-ahead
  pipeline driven by a `PrefetchConfig`:
  - A scan thread streams directory entries to the writer instead of
    collecting the whole tree first, so archiving starts immediately and
    cancellation stays responsive during the scan.
  - Worker threads read file contents through a writer-managed pool of reusable
    buffers. Files larger than `small_file_max` are read in `chunk_bytes`
    chunks with positioned reads, so files of any size keep the pool busy
    while memory stays bounded by `budget_bytes`. This includes idle buffers.
    The effective chunk size is capped at the budget. Workers initialize the
    portion needed for each read and check the file size on the last chunk.
  - The writer thread emits entries in deterministic scan order, or, with
    `preserve_order: false`, as soon as their data is ready. A streaming
    file always keeps dispatch priority. The scanner may have at most 4096
    entries awaiting emission, even when the writer is busy with a large file.
  - A shared cancellation flag aborts the scan, the workers, and the
    writer with `ErrorKind::Interrupted`.
  - Entries with non-ASCII paths or link targets use local PAX `path` and
    `linkpath` records so readers can identify UTF-8 names independently of
    the Windows code page. ASCII entries retain the GNU header path.
- Other platforms and symlink-following mode fall back to the original
  `append_dir_all` implementation.
