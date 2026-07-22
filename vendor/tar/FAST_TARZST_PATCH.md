# fast-tarzst local patch

This is the published `tar` crate version 0.4.46 with local performance
extensions in `src/builder.rs`:

- Copies of 1 MiB or larger use a reusable 8 MiB per-thread buffer.
- `Builder::append_dir_all_prefetched` adds a Windows-specific read-ahead
  pipeline driven by a `PrefetchConfig`:
  - A scan thread streams directory entries to the writer instead of
    collecting the whole tree first, so archiving starts immediately and
    cancellation stays responsive during the scan.
  - Worker threads read file contents through a shared pool of reusable
    buffers. Files larger than `small_file_max` are read in `chunk_bytes`
    chunks with positioned reads, so files of any size keep the pool busy
    while memory stays bounded by `budget_bytes`.
  - The writer thread emits entries in deterministic scan order, or, with
    `preserve_order: false`, as soon as their data is ready. A streaming
    file always keeps dispatch priority, so bounded memory cannot deadlock
    against unfinished entries.
  - A shared cancellation flag aborts the scan, the workers, and the
    writer with `ErrorKind::Interrupted`.
- Other platforms and symlink-following mode fall back to the original
  `append_dir_all` implementation. Tar headers and on-disk archive
  compatibility are unchanged.
