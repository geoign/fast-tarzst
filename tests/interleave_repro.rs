//! Regression test for the 0.6.0 pipeline bug where archives failed
//! `tar --zstd -xf` on Linux with corrupt-header warnings.
//!
//! In unordered mode (the default), directory / symlink / empty-file
//! entries scanned while a multi-chunk file was only partially written
//! were emitted immediately, landing in the middle of the streaming
//! entry's data region. Fixed in 0.6.1 by deferring such entries until
//! the writer is between entries.

use std::fs;
use std::io::Read;
use std::path::Path;

use tar::{Builder, PrefetchConfig};

fn build_tree(root: &Path, large_len: usize, dirs: usize) -> Vec<u8> {
    fs::create_dir_all(root).unwrap();
    // Named "zzz…" so the DFS stack pops it first and it starts streaming
    // while the scanner is still walking the directories.
    let large: Vec<u8> = (0..large_len).map(|i| (i % 251) as u8).collect();
    fs::write(root.join("zzz_large.bin"), &large).unwrap();
    for i in 0..dirs {
        fs::create_dir(root.join(format!("dir_{i:04}"))).unwrap();
    }
    large
}

fn config(preserve_order: bool) -> PrefetchConfig {
    PrefetchConfig {
        workers: 2,
        budget_bytes: 1024 * 1024,
        // 8 KiB chunks -> a 2 MiB file needs 256 chunks, so the writer is
        // mid-entry for a long stretch of the run.
        chunk_bytes: 8 * 1024,
        small_file_max: 4 * 1024,
        preserve_order,
        cancel: None,
    }
}

fn archive_and_verify(preserve_order: bool) {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("src");
    let large = build_tree(&source, 2 * 1024 * 1024, 1500);

    let mut builder = Builder::new(Vec::new());
    builder.follow_symlinks(false);
    builder
        .append_dir_all_prefetched(Path::new("root"), &source, &config(preserve_order))
        .unwrap();
    let bytes = builder.into_inner().unwrap();

    let mut archive = tar::Archive::new(bytes.as_slice());
    let mut seen_large = false;
    let mut entries_total = 0_usize;
    for entry in archive.entries().unwrap() {
        let mut entry = entry.expect("archive framing is broken (unreadable entry)");
        entries_total += 1;
        if entry.path().unwrap() == Path::new("root/zzz_large.bin") {
            let mut contents = Vec::new();
            entry.read_to_end(&mut contents).unwrap();
            assert_eq!(
                contents.len(),
                large.len(),
                "large entry has the wrong length"
            );
            assert!(contents == large, "large entry contents are corrupted");
            seen_large = true;
        }
    }
    assert!(seen_large, "large file entry missing from the archive");
    // root dir + 1500 dirs + 1 file
    assert_eq!(entries_total, 1502, "wrong number of entries");
}

#[test]
fn unordered_pipeline_survives_scan_events_during_streaming() {
    archive_and_verify(false);
}

#[test]
fn ordered_pipeline_survives_scan_events_during_streaming() {
    archive_and_verify(true);
}

#[test]
fn invalid_tuning_leaves_the_destination_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source");
    let destination = temp.path().join("destination");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&destination).unwrap();
    let overflow = usize::MAX.to_string();
    for (name, value) in [
        ("FAST_TARZST_IO_WORKERS", "0"),
        ("FAST_TARZST_BUDGET_MB", "invalid"),
        ("FAST_TARZST_CHUNK_MB", overflow.as_str()),
    ] {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_fast-tarzst"))
            .env_remove("FAST_TARZST_IO_WORKERS")
            .env_remove("FAST_TARZST_BUDGET_MB")
            .env_remove("FAST_TARZST_CHUNK_MB")
            .env(name, value)
            .arg(&source)
            .arg(&destination)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains(name));
        assert!(fs::read_dir(&destination).unwrap().next().is_none());
    }
}

#[cfg(windows)]
#[test]
fn one_buffer_budget_round_trips_mixed_entries() {
    let temp = tempfile::tempdir().unwrap();
    let files = [0, 1, 1024, 1025, 4095, 4096, 4097, 16385, 17];
    for len in files {
        fs::write(temp.path().join(len.to_string()), vec![len as u8; len]).unwrap();
    }
    for ordered in [false, true] {
        let mut builder = Builder::new(Vec::new());
        builder.follow_symlinks(false);
        let config = PrefetchConfig {
            budget_bytes: 4096,
            small_file_max: 1024,
            ..config(ordered)
        };
        builder
            .append_dir_all_prefetched("root", temp.path(), &config)
            .unwrap();
        let bytes = builder.into_inner().unwrap();
        let mut archive = tar::Archive::new(bytes.as_slice());
        let mut seen = std::collections::BTreeSet::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            if entry.header().entry_type().is_file() {
                let name = entry.path().unwrap().file_name().unwrap().to_owned();
                let len = name.to_str().unwrap().parse::<usize>().unwrap();
                let mut contents = Vec::new();
                entry.read_to_end(&mut contents).unwrap();
                assert_eq!(contents, vec![len as u8; len]);
                assert!(seen.insert(len));
            }
        }
        assert_eq!(seen, files.into_iter().collect());
    }
}

#[cfg(windows)]
#[test]
fn non_ascii_names_are_marked_as_utf8_with_pax() {
    let temp = tempfile::tempdir().unwrap();
    let long_name = format!("{}.txt", "火山".repeat(20));
    fs::create_dir(temp.path().join("資料")).unwrap();
    fs::write(temp.path().join("資料").join(&long_name), b"payload").unwrap();
    fs::write(temp.path().join("日本.txt"), []).unwrap();
    for ordered in [false, true] {
        let mut builder = Builder::new(Vec::new());
        builder.follow_symlinks(false);
        builder
            .append_dir_all_prefetched("root", temp.path(), &config(ordered))
            .unwrap();
        let bytes = builder.into_inner().unwrap();
        let mut archive = tar::Archive::new(bytes.as_slice());
        let mut paths = std::collections::BTreeSet::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            if let Some(fields) = entry.pax_extensions().unwrap() {
                let path = fields
                    .map(Result::unwrap)
                    .find(|f| f.key_bytes() == b"path")
                    .unwrap();
                paths.insert(path.value().unwrap().to_owned());
            }
        }
        assert_eq!(
            paths,
            [
                "root/資料".to_owned(),
                format!("root/資料/{long_name}"),
                "root/日本.txt".to_owned(),
            ]
            .into_iter()
            .collect()
        );
    }
}

#[cfg(windows)]
#[test]
fn detects_size_changes_between_chunk_reads() {
    use std::io::{self, Write};

    // With room for just one chunk, this write happens before the next
    // read can start. No sleeps or assumptions about worker scheduling.
    struct ResizeOnFirstChunk<'a> {
        file: &'a Path,
        new_len: u64,
        changed: bool,
    }
    impl Write for ResizeOnFirstChunk<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if !self.changed && data.len() == 4096 {
                fs::OpenOptions::new()
                    .write(true)
                    .open(self.file)?
                    .set_len(self.new_len)?;
                self.changed = true;
            }
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("changing.bin");
    for new_len in [4096, 8193] {
        fs::write(&file, [42; 8192]).unwrap();
        let mut builder = Builder::new(ResizeOnFirstChunk {
            file: &file,
            new_len,
            changed: false,
        });
        builder.follow_symlinks(false);
        let config = PrefetchConfig {
            budget_bytes: 4096,
            ..config(false)
        };
        let error = builder
            .append_dir_all_prefetched("root", temp.path(), &config)
            .unwrap_err();
        assert!(builder.get_ref().changed);
        assert!(error.to_string().contains("changing.bin"), "{error}");
    }
}
