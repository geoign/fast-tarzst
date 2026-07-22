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
const MAX_IO_WORKERS: usize = 16;
const PREFETCH_WINDOW: usize = 128;
const MAX_BUFFERED_FILE_SIZE: u64 = 16 * 1024 * 1024;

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

    let (output_path, output_file) = create_output_file(&destination, &archive_root)?;
    let cancelled = Arc::new(AtomicBool::new(false));
    install_cancel_handler(Arc::clone(&cancelled))?;

    let workers = logical_worker_count();
    let io_workers = io_worker_count();
    eprintln!(
        "作成中: {} (zstd Lv.{}, {workers}圧縮スレッド, {io_workers}先読みスレッド)",
        output_path.display(),
        arguments.level
    );

    let archive_result = create_archive(
        &source,
        &archive_root,
        output_file,
        arguments.level,
        workers,
        arguments.progress,
        Arc::clone(&cancelled),
    );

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
    }))
}

fn print_usage(program: &OsStr) {
    eprintln!(
        "使用方法: {} [--level {MIN_COMPRESSION_LEVEL}-{MAX_COMPRESSION_LEVEL}] [--progress] <圧縮元ディレクトリ> <保存先ディレクトリ>",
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

fn io_worker_count() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(MAX_IO_WORKERS)
}

fn install_cancel_handler(cancelled: Arc<AtomicBool>) -> Result<()> {
    ctrlc::set_handler(move || {
        cancelled.store(true, Ordering::Relaxed);
    })
    .context("Ctrl+Cハンドラーを設定できません")
}

fn create_archive(
    source: &Path,
    archive_root: &OsStr,
    output_file: File,
    compression_level: i32,
    workers: u32,
    show_progress: bool,
    cancelled: Arc<AtomicBool>,
) -> Result<()> {
    let input_bytes = Arc::new(AtomicU64::new(0));
    let output_bytes = Arc::new(AtomicU64::new(0));
    let mut progress_reporter = ProgressReporter::start(
        show_progress,
        Arc::clone(&input_bytes),
        Arc::clone(&output_bytes),
    );

    let buffered_output = BufWriter::with_capacity(OUTPUT_BUFFER_SIZE, output_file);
    let counted_output = CountingWriter::new(buffered_output, output_bytes);
    let mut encoder = zstd::stream::write::Encoder::new(counted_output, compression_level)
        .context("Zstandardエンコーダーを初期化できません")?;
    encoder
        .multithread(workers)
        .context("Zstandardのマルチスレッド圧縮を有効にできません")?;
    encoder
        .include_checksum(true)
        .context("Zstandardチェックサムを有効にできません")?;

    let counted_encoder = CountingWriter::new(encoder, input_bytes);
    let interruptible_encoder = InterruptibleWriter::new(counted_encoder, Arc::clone(&cancelled));
    let mut archive = tar::Builder::new(interruptible_encoder);
    let io_workers = io_worker_count();
    archive.follow_symlinks(false);
    archive
        .append_dir_all_prefetched(
            Path::new(archive_root),
            source,
            io_workers,
            PREFETCH_WINDOW,
            MAX_BUFFERED_FILE_SIZE,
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
    progress_reporter.stop();
    Ok(())
}

struct CountingWriter<W> {
    inner: W,
    bytes: Arc<AtomicU64>,
}

impl<W> CountingWriter<W> {
    fn new(inner: W, bytes: Arc<AtomicU64>) -> Self {
        Self { inner, bytes }
    }

    fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buffer)?;
        self.bytes.fetch_add(written as u64, Ordering::Relaxed);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct ProgressReporter {
    stop_sender: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl ProgressReporter {
    fn start(enabled: bool, input_bytes: Arc<AtomicU64>, output_bytes: Arc<AtomicU64>) -> Self {
        if !enabled {
            return Self {
                stop_sender: None,
                thread: None,
            };
        }

        let (stop_sender, stop_receiver) = mpsc::channel();
        let started = Instant::now();
        let thread = thread::spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                stop_receiver.recv_timeout(PROGRESS_INTERVAL)
            {
                eprintln!(
                    "FAST_TARZST_PROGRESS {} {} {}",
                    input_bytes.load(Ordering::Relaxed),
                    output_bytes.load(Ordering::Relaxed),
                    started.elapsed().as_millis()
                );
            }
        });

        Self {
            stop_sender: Some(stop_sender),
            thread: Some(thread),
        }
    }

    fn stop(&mut self) {
        self.stop_sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ProgressReporter {
    fn drop(&mut self) {
        self.stop();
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
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "処理がキャンセルされました",
            ))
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
        let large_contents = vec![0x5a_u8; MAX_BUFFERED_FILE_SIZE as usize + 1];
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
            DEFAULT_COMPRESSION_LEVEL,
            logical_worker_count(),
            false,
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
    fn rejects_a_destination_inside_the_source() {
        let source = Path::new(r"C:\data");
        assert!(validate_locations(source, Path::new(r"C:\data\backup")).is_err());
        assert!(validate_locations(source, Path::new(r"D:\backup")).is_ok());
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
    fn rejects_a_compression_level_outside_the_supported_range() {
        assert!(
            parse_arguments_from(["fast-tarzst", "--level=20", r"C:\input", r"D:\output"]).is_err()
        );
    }
}
