use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use chrono::Local;

const DEFAULT_COMPRESSION_LEVEL: i32 = 2;
const MIN_COMPRESSION_LEVEL: i32 = 1;
const MAX_COMPRESSION_LEVEL: i32 = 19;
const OUTPUT_BUFFER_SIZE: usize = 4 * 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
const SMALL_FILE_MAX: usize = 1024 * 1024;
const MIN_IO_WORKERS: usize = 16;
const MAX_IO_WORKERS: usize = 64;
const MIN_PREFETCH_BUDGET: u64 = 512 * 1024 * 1024;
const MAX_PREFETCH_BUDGET: u64 = 4 * 1024 * 1024 * 1024;
const FALLBACK_PREFETCH_BUDGET: u64 = 2 * 1024 * 1024 * 1024;
const ENV_IO_WORKERS: &str = "FAST_TARZST_IO_WORKERS";
const ENV_BUDGET_MB: &str = "FAST_TARZST_BUDGET_MB";
const ENV_CHUNK_MB: &str = "FAST_TARZST_CHUNK_MB";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("エラー: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let Some(arguments) = parse_arguments()? else {
        return Ok(());
    };

    let source = canonical_directory(&arguments.source, "圧縮元")?;
    let destination = canonical_directory(&arguments.destination, "保存先")?;
    validate_locations(&source, &destination)?;

    let archive_root = source
        .file_name()
        .filter(|name| !name.is_empty())
        .context("ドライブのルート自体は圧縮元に指定できません")?
        .to_os_string();

    let options = ArchiveOptions {
        compression_level: arguments.level,
        workers: logical_worker_count(),
        tuning: resolve_io_tuning()?,
        preserve_order: arguments.ordered,
        show_progress: arguments.progress,
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    install_cancel_handler(Arc::clone(&cancelled))?;

    let (output_path, output_file) = create_output_file(&destination, &archive_root)?;
    let tuning = &options.tuning;
    let order_note = if arguments.ordered {
        ", エントリ順序保持"
    } else {
        ""
    };
    eprintln!(
        "作成中: {} (zstd Lv.{}, {}圧縮スレッド, {}先読みスレッド, 先読み上限 {} MiB, チャンク {} MiB{order_note})",
        output_path.display(),
        arguments.level,
        options.workers,
        tuning.io_workers,
        tuning.budget_bytes / (1024 * 1024),
        tuning.chunk_bytes / (1024 * 1024),
    );

    let archive_result = create_archive(&source, &archive_root, output_file, &options, cancelled);

    if let Err(error) = archive_result {
        if let Err(cleanup_error) = fs::remove_file(&output_path)
            && cleanup_error.kind() != io::ErrorKind::NotFound
        {
            return Err(error.context(format!(
                "途中ファイル {} の削除にも失敗しました: {cleanup_error}",
                output_path.display()
            )));
        }
        return Err(error);
    }

    println!("{}", output_path.display());
    Ok(())
}

struct Arguments {
    source: OsString,
    destination: OsString,
    level: i32,
    progress: bool,
    ordered: bool,
}

fn parse_arguments() -> Result<Option<Arguments>> {
    parse_arguments_from(env::args_os())
}

fn parse_arguments_from<I, S>(args: I) -> Result<Option<Arguments>>
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let mut args = args.into_iter().map(Into::into);
    let program = args.next().unwrap_or_else(|| OsString::from("fast-tarzst"));
    let remaining: Vec<OsString> = args.collect();

    if remaining.len() == 1 && matches!(remaining[0].to_str(), Some("-h" | "--help" | "/?")) {
        print_usage(&program);
        return Ok(None);
    }

    if remaining.len() == 1 && remaining[0] == OsStr::new("--version") {
        println!("fast-tarzst {}", env!("CARGO_PKG_VERSION"));
        return Ok(None);
    }

    let mut level = DEFAULT_COMPRESSION_LEVEL;
    let mut progress = false;
    let mut ordered = false;
    let mut paths = Vec::new();
    let mut index = 0;
    let mut parse_options = true;
    while index < remaining.len() {
        let argument = &remaining[index];
        if parse_options && argument == OsStr::new("--") {
            parse_options = false;
        } else if parse_options && matches!(argument.to_str(), Some("-l" | "--level")) {
            index += 1;
            let value = remaining
                .get(index)
                .context("--level の後に圧縮レベルを指定してください")?;
            level = parse_compression_level(value)?;
        } else if parse_options && argument == OsStr::new("--progress") {
            progress = true;
        } else if parse_options && argument == OsStr::new("--ordered") {
            ordered = true;
        } else if parse_options {
            if let Some(value) = argument
                .to_str()
                .and_then(|value| value.strip_prefix("--level="))
            {
                level = parse_compression_level(OsStr::new(value))?;
            } else if argument
                .to_str()
                .is_some_and(|value| value.starts_with('-'))
            {
                bail!("不明なオプションです: {}", argument.to_string_lossy());
            } else {
                paths.push(argument.clone());
            }
        } else {
            paths.push(argument.clone());
        }
        index += 1;
    }

    if paths.len() != 2 {
        print_usage(&program);
        bail!("圧縮元ディレクトリと保存先ディレクトリを1つずつ指定してください");
    }

    Ok(Some(Arguments {
        source: paths[0].clone(),
        destination: paths[1].clone(),
        level,
        progress,
        ordered,
    }))
}

fn print_usage(program: &OsStr) {
    eprintln!(
        "使用方法: {} [--level {MIN_COMPRESSION_LEVEL}-{MAX_COMPRESSION_LEVEL}] [--progress] [--ordered] <圧縮元ディレクトリ> <保存先ディレクトリ>",
        Path::new(program)
            .file_name()
            .unwrap_or(program)
            .to_string_lossy()
    );
}

fn parse_compression_level(value: &OsStr) -> Result<i32> {
    let display = value.to_string_lossy();
    let level = display
        .parse::<i32>()
        .with_context(|| format!("圧縮レベルは整数で指定してください: {display}"))?;
    if !(MIN_COMPRESSION_LEVEL..=MAX_COMPRESSION_LEVEL).contains(&level) {
        bail!(
            "圧縮レベルは {MIN_COMPRESSION_LEVEL} から {MAX_COMPRESSION_LEVEL} の範囲で指定してください: {level}"
        );
    }
    Ok(level)
}

fn canonical_directory(path: &OsStr, label: &str) -> Result<PathBuf> {
    let original = Path::new(path);
    let canonical = dunce::canonicalize(original)
        .with_context(|| format!("{label}を開けません: {}", original.display()))?;

    if !canonical.is_dir() {
        bail!(
            "{label}はディレクトリではありません: {}",
            original.display()
        );
    }

    Ok(canonical)
}

fn validate_locations(source: &Path, destination: &Path) -> Result<()> {
    if destination == source || destination.starts_with(source) {
        bail!(
            "保存先を圧縮元と同じ場所、または圧縮元の内部には指定できません: {}",
            destination.display()
        );
    }
    Ok(())
}

fn create_output_file(destination: &Path, archive_root: &OsStr) -> Result<(PathBuf, File)> {
    let timestamp = Local::now().format("%Y%m%d-%H%M%S");

    for sequence in 0..10_000_u32 {
        let suffix = if sequence == 0 {
            format!("_{timestamp}.tar.zst")
        } else {
            format!("_{timestamp}_{sequence}.tar.zst")
        };
        let mut file_name = archive_root.to_os_string();
        file_name.push(suffix);
        let output_path = destination.join(file_name);

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&output_path)
        {
            Ok(file) => return Ok((output_path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("出力ファイルを作成できません: {}", output_path.display())
                });
            }
        }
    }

    bail!("同一時刻の出力ファイルが多すぎるため、ファイル名を決定できません")
}

fn logical_worker_count() -> u32 {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(u32::MAX as usize) as u32
}

/// Resolved sizes for the read-ahead pipeline. Defaults scale with the
/// machine (logical CPUs and total RAM); each knob can be overridden with an
/// environment variable for latency-bound sources such as network drives.
#[derive(Clone, Copy)]
struct IoTuning {
    io_workers: usize,
    budget_bytes: usize,
    chunk_bytes: usize,
    small_file_max: usize,
}

fn resolve_io_tuning() -> Result<IoTuning> {
    let logical = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1);

    let io_workers = match env_override_usize(ENV_IO_WORKERS)? {
        Some(0) => bail!("{ENV_IO_WORKERS} には 1 以上の整数を指定してください"),
        Some(value) => value,
        None => (logical * 2).clamp(MIN_IO_WORKERS, MAX_IO_WORKERS),
    };

    let budget_bytes = env_override_bytes(ENV_BUDGET_MB)?.unwrap_or_else(default_prefetch_budget);
    let chunk_bytes = env_override_bytes(ENV_CHUNK_MB)?
        .unwrap_or_else(|| default_chunk_bytes(budget_bytes))
        .min(budget_bytes);

    Ok(IoTuning {
        io_workers,
        budget_bytes,
        chunk_bytes,
        small_file_max: SMALL_FILE_MAX,
    })
}

fn env_override_bytes(name: &str) -> Result<Option<usize>> {
    let Some(mib) = env_override_usize(name)? else {
        return Ok(None);
    };
    if mib == 0 {
        bail!("{name} には 1 以上の整数を指定してください");
    }
    let bytes = mib
        .checked_mul(1024 * 1024)
        .filter(|&bytes| bytes <= isize::MAX as usize)
        .with_context(|| format!("{name} の値が大きすぎます: {mib}"))?;
    Ok(Some(bytes))
}

fn env_override_usize(name: &str) -> Result<Option<usize>> {
    let Some(value) = env::var_os(name) else {
        return Ok(None);
    };
    let display = value.to_string_lossy();
    let parsed = display
        .parse::<usize>()
        .with_context(|| format!("{name} には整数を指定してください: {display}"))?;
    Ok(Some(parsed))
}

fn default_prefetch_budget() -> usize {
    let budget = total_physical_memory()
        .map(|total| total / 8)
        .unwrap_or(FALLBACK_PREFETCH_BUDGET)
        .clamp(MIN_PREFETCH_BUDGET, MAX_PREFETCH_BUDGET);
    budget.min(usize::MAX as u64) as usize
}

fn default_chunk_bytes(budget_bytes: usize) -> usize {
    const GIB: usize = 1024 * 1024 * 1024;
    const MIB: usize = 1024 * 1024;
    if budget_bytes >= 2 * GIB {
        16 * MIB
    } else if budget_bytes >= GIB {
        8 * MIB
    } else {
        4 * MIB
    }
}

#[cfg(windows)]
fn total_physical_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: `status` is a valid out buffer whose dwLength field is set.
    let succeeded = unsafe { GlobalMemoryStatusEx(&mut status) };
    (succeeded != 0).then_some(status.ullTotalPhys)
}

#[cfg(not(windows))]
fn total_physical_memory() -> Option<u64> {
    None
}

fn install_cancel_handler(cancelled: Arc<AtomicBool>) -> Result<()> {
    ctrlc::set_handler(move || {
        cancelled.store(true, Ordering::Relaxed);
    })
    .context("Ctrl+Cハンドラーを設定できません")
}

struct ArchiveOptions {
    compression_level: i32,
    workers: u32,
    tuning: IoTuning,
    preserve_order: bool,
    show_progress: bool,
}

fn create_archive(
    source: &Path,
    archive_root: &OsStr,
    output_file: File,
    options: &ArchiveOptions,
    cancelled: Arc<AtomicBool>,
) -> Result<()> {
    let tuning = &options.tuning;
    let progress = options
        .show_progress
        .then(ProgressReporter::start)
        .transpose()?;

    let buffered_output = BufWriter::with_capacity(OUTPUT_BUFFER_SIZE, output_file);
    let counted_output =
        CountingWriter::new(buffered_output, progress.as_ref().map(|p| &*p.output_bytes));
    let mut encoder = zstd::stream::write::Encoder::new(counted_output, options.compression_level)
        .context("Zstandardエンコーダーを初期化できません")?;
    encoder
        .multithread(options.workers)
        .context("Zstandardのマルチスレッド圧縮を有効にできません")?;
    encoder
        .include_checksum(true)
        .context("Zstandardチェックサムを有効にできません")?;

    let counted_encoder = CountingWriter::new(encoder, progress.as_ref().map(|p| &*p.input_bytes));
    let interruptible_encoder = InterruptibleWriter::new(counted_encoder, Arc::clone(&cancelled));
    let mut archive = tar::Builder::new(interruptible_encoder);
    archive.follow_symlinks(false);
    archive
        .append_dir_all_prefetched(
            Path::new(archive_root),
            source,
            &tar::PrefetchConfig {
                workers: tuning.io_workers,
                budget_bytes: tuning.budget_bytes,
                chunk_bytes: tuning.chunk_bytes,
                small_file_max: tuning.small_file_max,
                preserve_order: options.preserve_order,
                cancel: Some(Arc::clone(&cancelled)),
            },
        )
        .with_context(|| format!("圧縮元の読み込みに失敗しました: {}", source.display()))?;
    archive.finish().context("tarストリームを完了できません")?;

    let interruptible_encoder = archive
        .into_inner()
        .context("tarストリームを取り出せません")?;
    if cancelled.load(Ordering::Relaxed) {
        bail!("処理がキャンセルされました");
    }

    let encoder = interruptible_encoder.into_inner().into_inner();
    let counted_output = encoder
        .finish()
        .context("Zstandardストリームを完了できません")?;
    let mut buffered_output = counted_output.into_inner();
    buffered_output
        .flush()
        .context("出力ファイルへ書き込めません")?;
    if cancelled.load(Ordering::Relaxed) {
        bail!("処理がキャンセルされました");
    }
    Ok(())
}

struct CountingWriter<'a, W> {
    inner: W,
    bytes: Option<&'a AtomicU64>,
}

impl<'a, W> CountingWriter<'a, W> {
    fn new(inner: W, bytes: Option<&'a AtomicU64>) -> Self {
        Self { inner, bytes }
    }

    fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for CountingWriter<'_, W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buffer)?;
        if let Some(bytes) = self.bytes {
            bytes.fetch_add(written as u64, Ordering::Relaxed);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct ProgressReporter {
    input_bytes: Arc<AtomicU64>,
    output_bytes: Arc<AtomicU64>,
    stop_sender: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ProgressReporter {
    fn start() -> io::Result<Self> {
        let input_bytes = Arc::new(AtomicU64::new(0));
        let output_bytes = Arc::new(AtomicU64::new(0));
        let input = Arc::clone(&input_bytes);
        let output = Arc::clone(&output_bytes);
        let (stop_sender, stop_receiver) = mpsc::channel();
        let started = Instant::now();
        let thread = thread::Builder::new().spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                stop_receiver.recv_timeout(PROGRESS_INTERVAL)
            {
                eprintln!(
                    "FAST_TARZST_PROGRESS {} {} {}",
                    input.load(Ordering::Relaxed),
                    output.load(Ordering::Relaxed),
                    started.elapsed().as_millis()
                );
            }
        })?;

        Ok(Self {
            input_bytes,
            output_bytes,
            stop_sender: Some(stop_sender),
            thread: Some(thread),
        })
    }
}

impl Drop for ProgressReporter {
    fn drop(&mut self) {
        self.stop_sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct InterruptibleWriter<W> {
    inner: W,
    cancelled: Arc<AtomicBool>,
}

impl<W> InterruptibleWriter<W> {
    fn new(inner: W, cancelled: Arc<AtomicBool>) -> Self {
        Self { inner, cancelled }
    }

    fn into_inner(self) -> W {
        self.inner
    }

    fn check_cancelled(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            // write_all retries Interrupted forever, including in tar::Builder::drop.
            Err(io::Error::other("処理がキャンセルされました"))
        } else {
            Ok(())
        }
    }
}

impl<W: Write> Write for InterruptibleWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.check_cancelled()?;
        self.inner.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.check_cancelled()?;
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Read;

    fn test_tuning() -> IoTuning {
        IoTuning {
            io_workers: 4,
            budget_bytes: 8 * 1024 * 1024,
            chunk_bytes: 1024 * 1024,
            small_file_max: 256 * 1024,
        }
    }

    #[test]
    fn creates_readable_archive_with_the_source_directory_at_the_root() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let source = temporary.path().join("入力 データ");
        let destination = temporary.path().join("output");
        fs::create_dir_all(source.join("nested"))?;
        fs::create_dir(&destination)?;
        fs::write(source.join("hello.txt"), "こんにちは、Linux\n")?;
        fs::write(
            source.join("nested").join("image.bin"),
            [0_u8, 1, 2, 3, 255],
        )?;
        // Spans several read-ahead chunks with the tuning above.
        let large_contents = vec![0x5a_u8; 2 * 1024 * 1024 + 1];
        fs::write(source.join("large.bin"), &large_contents)?;
        for index in 0..257 {
            fs::write(
                source.join(format!("small-{index:03}.txt")),
                format!("entry {index}\n"),
            )?;
        }

        let (output_path, output_file) =
            create_output_file(&destination, source.file_name().unwrap())?;
        create_archive(
            &source,
            source.file_name().unwrap(),
            output_file,
            &ArchiveOptions {
                compression_level: DEFAULT_COMPRESSION_LEVEL,
                workers: logical_worker_count(),
                tuning: test_tuning(),
                preserve_order: true,
                show_progress: false,
            },
            Arc::new(AtomicBool::new(false)),
        )?;

        let decoder = zstd::stream::read::Decoder::new(File::open(&output_path)?)?;
        let mut archive = tar::Archive::new(decoder);
        let mut files = BTreeMap::new();
        for entry in archive.entries()? {
            let mut entry = entry?;
            if entry.header().entry_type().is_file() {
                let path = entry.path()?.into_owned();
                let mut contents = Vec::new();
                entry.read_to_end(&mut contents)?;
                files.insert(path, contents);
            }
        }

        assert_eq!(
            files.get(Path::new("入力 データ/hello.txt")),
            Some(&"こんにちは、Linux\n".as_bytes().to_vec())
        );
        assert_eq!(
            files.get(Path::new("入力 データ/nested/image.bin")),
            Some(&vec![0_u8, 1, 2, 3, 255])
        );
        assert_eq!(
            files.get(Path::new("入力 データ/large.bin")),
            Some(&large_contents)
        );
        assert_eq!(files.len(), 260);
        assert_eq!(
            files.get(Path::new("入力 データ/small-256.txt")),
            Some(&b"entry 256\n".to_vec())
        );
        Ok(())
    }

    #[test]
    fn cancellation_is_not_retried_by_write_all() {
        let mut writer = InterruptibleWriter::new(Vec::new(), Arc::new(AtomicBool::new(true)));
        let error = writer.write(b"data").unwrap_err();
        assert_ne!(error.kind(), io::ErrorKind::Interrupted);
        assert!(writer.into_inner().is_empty());
    }

    #[test]
    fn rejects_a_destination_inside_the_source() {
        let source = Path::new("data");
        assert!(validate_locations(source, source).is_err());
        assert!(validate_locations(source, &source.join("backup")).is_err());
        assert!(validate_locations(source, Path::new("data-backup")).is_ok());
    }

    #[test]
    fn accepts_an_explicit_compression_level() -> Result<()> {
        let arguments =
            parse_arguments_from(["fast-tarzst", "--level", "10", r"C:\input", r"D:\output"])?
                .context("arguments should be present")?;

        assert_eq!(arguments.level, 10);
        assert_eq!(arguments.source, OsStr::new(r"C:\input"));
        assert_eq!(arguments.destination, OsStr::new(r"D:\output"));
        assert!(!arguments.progress);
        Ok(())
    }

    #[test]
    fn accepts_progress_output() -> Result<()> {
        let arguments =
            parse_arguments_from(["fast-tarzst", "--progress", r"C:\input", r"D:\output"])?
                .context("arguments should be present")?;

        assert!(arguments.progress);
        Ok(())
    }

    #[test]
    fn accepts_ordered_output() -> Result<()> {
        let arguments =
            parse_arguments_from(["fast-tarzst", "--ordered", r"C:\input", r"D:\output"])?
                .context("arguments should be present")?;

        assert!(arguments.ordered);
        Ok(())
    }

    #[test]
    fn rejects_a_compression_level_outside_the_supported_range() {
        assert!(
            parse_arguments_from(["fast-tarzst", "--level=20", r"C:\input", r"D:\output"]).is_err()
        );
    }
}
