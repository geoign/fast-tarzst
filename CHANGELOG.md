# Changelog

## 0.6.1

- Fixed archive corruption in the default (unordered) emit mode: directory,
  symlink, and empty-file headers scanned while a chunked file entry was only
  partially written were emitted into the middle of that entry's data region,
  shifting all subsequent tar framing by 512 bytes ("Damaged tar archive /
  bad header checksum" on extraction). Such entries are now deferred until
  the writer is between entries. `--ordered` mode was unaffected.
- Added a regression test that archives a multi-chunk file while the scanner
  is still streaming directory entries.

## 0.6.0

- Reworked the read-ahead pipeline: files of every size now stream through
  the worker pool in chunks (4-16 MiB), removing the throughput cliff above
  the former 16 MiB whole-buffer limit.
- Read-ahead buffers are pooled and reused for the whole archive run instead
  of being allocated and freed per file.
- The directory scan now streams entries into the pipeline instead of
  collecting the whole tree first, so compression starts immediately and
  Ctrl+C stays responsive during the scan.
- Entries are now written as their data becomes ready, which hides the
  latency of slow individual files; the new `--ordered` flag restores the
  previous deterministic scan order when byte-identical archives are needed.
- I/O worker count, prefetch memory budget, and chunk size now scale with
  logical CPUs and total RAM, and can be overridden with the
  `FAST_TARZST_IO_WORKERS`, `FAST_TARZST_BUDGET_MB`, and
  `FAST_TARZST_CHUNK_MB` environment variables.

## 0.5.0

- Added a Windows-specific, bounded parallel read-ahead pipeline for directory
  archives while preserving ordered tar output.
- Up to 16 I/O workers prefetch files of 16 MiB or smaller through a 128-entry
  window; larger files continue to stream directly without a temporary file.
- Reused directory-enumeration metadata and detected files truncated during
  prefetch instead of producing an invalid tar entry.
- Kept Zstandard multithreading, direct destination output, checksums, and
  cancellation cleanup unchanged.

## 0.4.0

- Added optional low-overhead `--progress` telemetry for processed bytes,
  compressed output bytes, and elapsed time.
- Progress reporting does not pre-scan the source tree and remains disabled by
  default for direct CLI use.

## 0.3.0

- Vendored `tar` crate 0.4.46 and replaced its large-entry copy path with a
  reusable 8 MiB per-thread buffer.
- Kept the standard copy path for entries smaller than 1 MiB to avoid
  regressing workloads containing many small files.
- Preserved the existing tar stream format, direct output, Zstandard checksum,
  and multithreaded compression behavior.

## 0.2.0

- Added selectable Zstandard compression levels 1 through 19, defaulting to 2.
