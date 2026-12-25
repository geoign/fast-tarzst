# fast-tarzst

*Languages: **English** | [日本語](README.ja.md)*

A fast `tar.zst` archiver CLI for Windows. It generates the tar stream for a
given directory and compresses it directly at the selected Zstandard level. No
intermediate tar file is created.

## Features

- Zstandard compression levels 1 through 19 (default 2)
- All available logical CPUs are used by the compression workers
- Writes the `.tar.zst` straight to the destination you name
- Tar generation and Zstandard compression run on the fly
- The source directory itself is stored at the archive root
- A Zstandard frame checksum is generated
- 16 to 64 I/O workers, scaled to logical CPU count, read files of every size ahead in parallel
- Large files are read in chunks, so parallelism no longer drops off with file size
- Read-ahead memory is bounded by a byte budget defaulting to one eighth of physical RAM (512 MiB to 4 GiB)
- Read-ahead buffers are pooled and reused for the whole run instead of being allocated per file
- The directory scan runs concurrently with compression, so there is no pre-scan wait
- Entries are written as their data becomes ready by default; `--ordered` restores the previous deterministic order
- Partial output is deleted on Ctrl+C and on ordinary errors, and cancellation works at every stage including the scan and read-ahead
- NTFS ACLs and alternate data streams are not preserved

## Usage

```powershell
fast-tarzst.exe "C:\source" "D:\destination"
```

To select a compression level:

```powershell
fast-tarzst.exe --level 10 "C:\source" "D:\destination"
```

To pin entry emission to the previous deterministic order (scan order):

```powershell
fast-tarzst.exe --ordered "C:\source" "D:\destination"
```

With the default completion-order emission, entry order inside the archive may
differ between runs. The files and metadata are identical and extraction
results do not differ, but pass `--ordered` when you need a byte-identical
archive from identical input.

To report processed size, output size, and elapsed time once per second in a
machine-readable form:

```powershell
fast-tarzst.exe --progress "C:\source" "D:\destination"
```

Progress reports the size actually processed rather than a percentage or a
time remaining. Without `--progress`, no monitoring thread or counter is
created.

Read-ahead parallelism and memory scale to the machine automatically, and can
be overridden with environment variables:

- `FAST_TARZST_IO_WORKERS`: read-ahead thread count (default twice the logical CPU count, clamped to 16-64)
- `FAST_TARZST_BUDGET_MB`: read-ahead memory ceiling in MiB (default one eighth of physical RAM, clamped to 512-4096)
- `FAST_TARZST_CHUNK_MB`: read chunk for large files in MiB (default 4-16, capped at the configured budget)

The budget covers active and idle file buffers. Zstandard, directory metadata
and other process memory are separate. A small budget may limit how many
workers can read at once.

Raising `FAST_TARZST_IO_WORKERS` helps where opening a file is slow, such as
network drives and cloud storage.

Output names are generated in this form:

```text
source-name_YYYYMMDD-HHMMSS.tar.zst
```

If a file of the same name already exists for the same second, a suffix such
as `_1` or `_2` is appended; existing files are never overwritten.

If the destination is the source itself or lies below it, the run is refused
so that the archive being written cannot be swallowed into itself.

## Extracting on Windows

Starting with 0.6.2, PAX records identify non-ASCII names as UTF-8.

```powershell
tar.exe -xf "source-name_YYYYMMDD-HHMMSS.tar.zst"
```

If Windows tar misreads names in older archives, use
`tar.exe --options hdrcharset=UTF-8 -xf "archive.tar.zst"`.

## Extracting on Linux

Install the `zstd` command that GNU tar uses, then extract:

```bash
sudo apt-get install zstd
tar --zstd -xf source-name_YYYYMMDD-HHMMSS.tar.zst
```

## Building

```powershell
cargo build --release
```

The result is `target\release\fast-tarzst.exe`. Neither Rust nor an external
`tar.exe` or `zstd.exe` is needed at run time.

Tar generation uses the bundled `tar` crate 0.4.46. A local patch has multiple
I/O workers read files of every size ahead in chunks on Windows. Writing into
the tar stream itself is handled by a single thread, and Zstandard compression
uses all logical CPUs. No intermediate tar file is created, and the archive
format and extraction compatibility are the same as any other tar.zst.

## Notes

- The read-ahead memory ceiling defaults to one eighth of physical RAM (512 MiB to 4 GiB). Actual use varies with the file size distribution.
- With the default completion-order emission, entry order inside the archive is nondeterministic. Pass `--ordered` when byte-level reproducibility is required.
- Archive a stable source tree. A short read or a size mismatch when reading the final chunk causes an error. Same-size edits and changes after a read can go undetected.
- A power loss or a forced process termination can leave a partially written `.tar.zst` behind.
- Symlinks and junctions are not followed; they are stored as links.

## Related project

- [WinQuickZst](https://github.com/geoign/winquickzst) — an Explorer right-click GUI tool that bundles this CLI as its engine.

## License

MIT ([LICENSE](LICENSE)), except for `vendor/tar`, which is a modified copy of
the third-party `tar` crate and remains under MIT OR Apache-2.0. See
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
