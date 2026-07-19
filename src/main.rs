use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use chrono::Local;

const COMPRESSION_LEVEL: i32 = 2;
const OUTPUT_BUFFER_SIZE: usize = 4 * 1024 * 1024;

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
    let Some((source_arg, destination_arg)) = parse_arguments()? else {
        return Ok(());
    };

    let source = canonical_directory(&source_arg, "圧縮元")?;
    let destination = canonical_directory(&destination_arg, "保存先")?;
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
    eprintln!(
        "作成中: {} (zstd Lv.{COMPRESSION_LEVEL}, {workers}スレッド)",
        output_path.display()
    );

    let archive_result = create_archive(
        &source,
        &archive_root,
        output_file,
        workers,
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

fn parse_arguments() -> Result<Option<(OsString, OsString)>> {
    let mut args = env::args_os();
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

    if remaining.len() != 2 {
        print_usage(&program);
        bail!("圧縮元ディレクトリと保存先ディレクトリを1つずつ指定してください");
    }

    Ok(Some((remaining[0].clone(), remaining[1].clone())))
}

fn print_usage(program: &OsStr) {
    eprintln!(
        "使用方法: {} <圧縮元ディレクトリ> <保存先ディレクトリ>",
        Path::new(program)
            .file_name()
            .unwrap_or(program)
            .to_string_lossy()
    );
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
    workers: u32,
    cancelled: Arc<AtomicBool>,
) -> Result<()> {
    let buffered_output = BufWriter::with_capacity(OUTPUT_BUFFER_SIZE, output_file);
    let mut encoder = zstd::stream::write::Encoder::new(buffered_output, COMPRESSION_LEVEL)
        .context("Zstandardエンコーダーを初期化できません")?;
    encoder
        .multithread(workers)
        .context("Zstandardのマルチスレッド圧縮を有効にできません")?;
    encoder
        .include_checksum(true)
        .context("Zstandardチェックサムを有効にできません")?;

    let interruptible_encoder = InterruptibleWriter::new(encoder, Arc::clone(&cancelled));
    let mut archive = tar::Builder::new(interruptible_encoder);
    archive.follow_symlinks(false);
    archive
        .append_dir_all(Path::new(archive_root), source)
        .with_context(|| format!("圧縮元の読み込みに失敗しました: {}", source.display()))?;
    archive.finish().context("tarストリームを完了できません")?;

    let interruptible_encoder = archive
        .into_inner()
        .context("tarストリームを取り出せません")?;
    if cancelled.load(Ordering::Relaxed) {
        bail!("処理がキャンセルされました");
    }

    let encoder = interruptible_encoder.into_inner();
    let mut buffered_output = encoder
        .finish()
        .context("Zstandardストリームを完了できません")?;
    buffered_output
        .flush()
        .context("出力ファイルへ書き込めません")?;
    Ok(())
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

        let (output_path, output_file) =
            create_output_file(&destination, source.file_name().unwrap())?;
        create_archive(
            &source,
            source.file_name().unwrap(),
            output_file,
            logical_worker_count(),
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
        Ok(())
    }

    #[test]
    fn rejects_a_destination_inside_the_source() {
        let source = Path::new(r"C:\data");
        assert!(validate_locations(source, Path::new(r"C:\data\backup")).is_err());
        assert!(validate_locations(source, Path::new(r"D:\backup")).is_ok());
    }
}
