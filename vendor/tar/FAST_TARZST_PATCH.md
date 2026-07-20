# fast-tarzst local patch

This is the published `tar` crate version 0.4.46 with one performance-only
change in `src/builder.rs`: copies of 1 MiB or larger use a reusable 8 MiB
per-thread buffer, while smaller entries retain the standard copy path. Archive
headers, traversal, metadata handling, sparse-file handling, and the public API
are unchanged.
