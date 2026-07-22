# fast-tarzst local patch

This is the published `tar` crate version 0.4.46 with two local performance
extensions in `src/builder.rs`:

- Copies of 1 MiB or larger use a reusable 8 MiB per-thread buffer.
- `Builder::append_dir_all_prefetched` adds a Windows-specific bounded,
  ordered read-ahead pipeline. The caller selects the worker count, window,
  and maximum buffered file size. Other platforms and symlink-following mode
  fall back to the original `append_dir_all` implementation.

The fast-tarzst caller uses 16 workers, a 128-entry window, and a 16 MiB
per-file limit. Larger files use the original direct streaming path. Tar
headers and on-disk archive compatibility are unchanged.
