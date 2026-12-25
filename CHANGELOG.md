# Changelog

## 0.6.2

- Fixed a hang when cancelling an archive. The tar writer could retry a
  cancelled write indefinitely, preventing partial output from being deleted.
- Validate I/O settings and install the cancellation handler before creating
  the output file. Reject memory settings that overflow when converted to bytes.
- Honor the read-ahead budget even with many workers or a single buffer.
  Count idle buffers against the same limit and initialize bytes before reads.
- Bound the number of scanned entries waiting for the writer, and drain ready
  files without waiting for another event in unordered mode.
- Check the file length after reading the last chunk to detect growth as well
  as truncation. Include the source path in file open and read errors.
- Skip progress counters when `--progress` is off.
- Use PAX records for non-ASCII paths and link targets to prevent Windows
  tar from decoding UTF-8 names using the local code page.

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
