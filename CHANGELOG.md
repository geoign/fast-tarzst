# Changelog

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
