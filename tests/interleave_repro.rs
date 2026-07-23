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
