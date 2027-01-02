use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const FILE_CHUNK_BYTES: usize = 512 * 1024;
/// Верхня межа розміру файлу для захисту від вичерпання диска (16 ГіБ).
pub const MAX_FILE_TRANSFER_BYTES: u64 = 16 * 1024 * 1024 * 1024;
const STREAM_MAGIC: &[u8; 4] = b"LLFT";

#[derive(Error, Debug)]
pub enum FileTransferError {
    #[error("invalid stream magic header")]
    InvalidMagic,
    #[error("file token mismatch")]
    TokenMismatch,
    #[error("file size {actual} exceeds expected {expected}")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error("file size {0} exceeds maximum allowed {MAX_FILE_TRANSFER_BYTES}")]
    FileTooLarge(u64),
    #[error("sha256 mismatch: expected {expected}, got {actual}")]
    Sha256Mismatch { expected: String, actual: String },
    #[error("unexpected eof after {got} of {expected} bytes")]
    UnexpectedEof { got: u64, expected: u64 },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

fn is_windows_reserved_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let next = idx + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    &s[..end]
}

fn truncate_file_name_utf8_bytes(name: &str, max_bytes: usize) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }
    // Preserve short extension (<= 32 bytes) when truncating long multibyte names.
    if let Some(dot) = name.rfind('.') {
        let ext = &name[dot..];
        let stem = &name[..dot];
        if !stem.is_empty() && ext.len() > 1 && ext.len() <= 32 && ext.len() < max_bytes {
            let max_stem = max_bytes - ext.len();
            let prefix = truncate_utf8_prefix(stem, max_stem)
                .trim_end_matches(|c: char| c == '.' || c.is_whitespace());
            if !prefix.is_empty() {
                return format!("{prefix}{ext}");
            }
        }
    }
    truncate_utf8_prefix(name, max_bytes).to_string()
}

/// Захищає від path traversal (`../`, абсолютні шляхи, слеші, зарезервовані імена Windows) у імені файлу.
pub fn sanitize_file_name(raw: &str) -> String {
    // Однаково обробляємо `/` і `\` на Linux та Windows.
    let normalized = raw.replace('\\', "/");
    let last_segment = normalized
        .split('/')
        .rev()
        .find(|seg| !seg.is_empty() && *seg != "." && *seg != "..")
        .unwrap_or("");
    let cleaned: String = last_segment
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if trimmed.is_empty() {
        return "received_file.bin".to_string();
    }
    let truncated = truncate_file_name_utf8_bytes(trimmed, 180);
    let truncated = truncated.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if truncated.is_empty() {
        return "received_file.bin".to_string();
    }
    let stem = truncated.split('.').next().unwrap_or("").trim();
    if is_windows_reserved_name(stem) {
        format!("_{truncated}")
    } else {
        truncated.to_string()
    }
}

/// Обчислює SHA-256 файлу та повертає `(size_bytes, hex_digest)`.
pub async fn hash_file_sha256(path: &Path) -> Result<(u64, String), FileTransferError> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; FILE_CHUNK_BYTES];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex::encode(hasher.finalize())))
}

/// Надсилає файл через виділений mTLS-потік (`TCP 48902`), не блокуючи відео/ввід.
/// Формат: `[LLFT 4B][token 16B][size u64 LE][raw bytes...]`.
pub async fn send_file_stream<W, F>(
    writer: &mut W,
    token: &[u8; 16],
    source_path: &Path,
    mut on_progress: F,
) -> Result<(u64, String), FileTransferError>
where
    W: AsyncWrite + Unpin,
    F: FnMut(u64, u64),
{
    let meta = tokio::fs::metadata(source_path).await?;
    if !meta.is_file() {
        return Err(FileTransferError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "source path is not a regular file",
        )));
    }
    let total_size = meta.len();
    if total_size > MAX_FILE_TRANSFER_BYTES {
        return Err(FileTransferError::FileTooLarge(total_size));
    }

    writer.write_all(STREAM_MAGIC).await?;
    writer.write_all(token).await?;
    writer.write_all(&total_size.to_le_bytes()).await?;

    let mut file = tokio::fs::File::open(source_path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; FILE_CHUNK_BYTES];
    let mut sent = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        let next = sent.saturating_add(n as u64);
        if next > total_size {
            return Err(FileTransferError::SizeMismatch {
                expected: total_size,
                actual: next,
            });
        }
        writer.write_all(&buf[..n]).await?;
        hasher.update(&buf[..n]);
        sent = next;
        on_progress(sent, total_size);
    }
    if sent != total_size {
        return Err(FileTransferError::UnexpectedEof {
            got: sent,
            expected: total_size,
        });
    }
    writer.flush().await?;
    Ok((sent, hex::encode(hasher.finalize())))
}

/// Зчитує заголовок файлового потоку `[LLFT 4B][token 16B][size u64 LE]`.
pub async fn read_file_stream_header<R>(reader: &mut R) -> Result<([u8; 16], u64), FileTransferError>
where
    R: AsyncRead + Unpin,
{
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).await?;
    if &magic != STREAM_MAGIC {
        return Err(FileTransferError::InvalidMagic);
    }

    let mut token = [0u8; 16];
    reader.read_exact(&mut token).await?;

    let mut size_buf = [0u8; 8];
    reader.read_exact(&mut size_buf).await?;
    let total_size = u64::from_le_bytes(size_buf);
    if total_size > MAX_FILE_TRANSFER_BYTES {
        return Err(FileTransferError::FileTooLarge(total_size));
    }
    Ok((token, total_size))
}

/// Приймає тіло файлу після заголовка у унікальний `.part`, перевіряє розмір і SHA-256 та перейменовує у `dest_dir`.
#[allow(clippy::too_many_arguments)]
pub async fn receive_file_stream_body<R, F>(
    reader: &mut R,
    token: &[u8; 16],
    total_size: u64,
    expected_size: Option<u64>,
    expected_sha256_hex: &str,
    dest_dir: &Path,
    raw_file_name: &str,
    mut on_progress: F,
) -> Result<PathBuf, FileTransferError>
where
    R: AsyncRead + Unpin,
    F: FnMut(u64, u64),
{
    if total_size > MAX_FILE_TRANSFER_BYTES {
        return Err(FileTransferError::FileTooLarge(total_size));
    }
    if let Some(exp) = expected_size {
        if total_size != exp {
            return Err(FileTransferError::SizeMismatch {
                expected: exp,
                actual: total_size,
            });
        }
    }

    tokio::fs::create_dir_all(dest_dir).await?;
    let safe_name = sanitize_file_name(raw_file_name);
    // Унікальний суфікс запобігає колізіям для паралельних файлів із однаковим stem (photo.jpg / photo.png).
    let part_name = format!("{safe_name}.{}.part", hex::encode(&token[..8]));
    let part_path = dest_dir.join(part_name);

    struct PartGuard {
        path: PathBuf,
        active: bool,
    }
    impl Drop for PartGuard {
        fn drop(&mut self) {
            if self.active {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part_path)
        .await?;
    let mut guard = PartGuard {
        path: part_path.clone(),
        active: true,
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; FILE_CHUNK_BYTES];
    let mut received = 0u64;

    while received < total_size {
        let to_read = ((total_size - received) as usize).min(FILE_CHUNK_BYTES);
        let n = reader.read(&mut buf[..to_read]).await?;
        if n == 0 {
            drop(file);
            return Err(FileTransferError::UnexpectedEof {
                got: received,
                expected: total_size,
            });
        }
        file.write_all(&buf[..n]).await?;
        hasher.update(&buf[..n]);
        received += n as u64;
        on_progress(received, total_size);
    }
    file.flush().await?;
    drop(file);

    let actual_hex = hex::encode(hasher.finalize());
    if !actual_hex.eq_ignore_ascii_case(expected_sha256_hex) {
        return Err(FileTransferError::Sha256Mismatch {
            expected: expected_sha256_hex.to_ascii_lowercase(),
            actual: actual_hex,
        });
    }

    // Атомарне резервування цільового імені без перезапису паралельно збереженого файлу.
    let final_path = commit_unique_file(&part_path, dest_dir, &safe_name, token).await?;
    guard.active = false;
    Ok(final_path)
}

async fn commit_unique_file(
    part_path: &Path,
    dest_dir: &Path,
    safe_name: &str,
    token: &[u8; 16],
) -> Result<PathBuf, FileTransferError> {
    let stem = Path::new(safe_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(safe_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();

    for i in 0..1000u32 {
        let candidate = if i == 0 {
            dest_dir.join(safe_name)
        } else {
            dest_dir.join(format!("{stem} ({i}){ext}"))
        };
        match tokio::fs::hard_link(part_path, &candidate).await {
            Ok(()) => {
                let _ = tokio::fs::remove_file(part_path).await;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => break,
        }
    }
    let tok_hex = hex::encode(&token[..8]);
    for attempt in 0..10_000u32 {
        let candidate = if attempt == 0 {
            dest_dir.join(format!("{stem}-{tok_hex}{ext}"))
        } else {
            dest_dir.join(format!("{stem}-{tok_hex}-{attempt}{ext}"))
        };
        if matches!(
            tokio::fs::symlink_metadata(&candidate).await,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound
        ) {
            tokio::fs::rename(part_path, &candidate).await?;
            return Ok(candidate);
        }
    }
    Err(FileTransferError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique destination filename",
    )))
}

/// Приймає файл у тимчасовий `.part`, перевіряє SHA-256 і атомарно перейменовує у `dest_dir`.
pub async fn receive_file_stream<R, F>(
    reader: &mut R,
    expected_token: &[u8; 16],
    expected_sha256_hex: &str,
    dest_dir: &Path,
    raw_file_name: &str,
    on_progress: F,
) -> Result<PathBuf, FileTransferError>
where
    R: AsyncRead + Unpin,
    F: FnMut(u64, u64),
{
    let (token, total_size) = read_file_stream_header(reader).await?;
    if &token != expected_token {
        return Err(FileTransferError::TokenMismatch);
    }
    receive_file_stream_body(
        reader,
        &token,
        total_size,
        None,
        expected_sha256_hex,
        dest_dir,
        raw_file_name,
        on_progress,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_traversal_names() {
        assert_eq!(sanitize_file_name("../../evil/secret.txt"), "secret.txt");
        assert_eq!(sanitize_file_name("C:\\Windows\\foo:bar.zip"), "foo_bar.zip");
        assert_eq!(sanitize_file_name("..."), "received_file.bin");
        assert_eq!(sanitize_file_name("CON.txt"), "_CON.txt");
        assert_eq!(sanitize_file_name("CON .txt"), "_CON .txt");
        assert_eq!(sanitize_file_name("nul"), "_nul");
        assert_eq!(sanitize_file_name("foo. ."), "foo");
        assert_eq!(sanitize_file_name("  ..bar.  . "), "bar");
    }

    #[test]
    fn truncates_multibyte_names_by_utf8_bytes_preserving_ext() {
        let cyr = format!("{}.pdf", "ф".repeat(150)); // 300+ bytes
        let safe_cyr = sanitize_file_name(&cyr);
        assert!(safe_cyr.len() <= 180, "len={}", safe_cyr.len());
        assert!(safe_cyr.ends_with(".pdf"));

        let emoji = format!("{}.png", "🎮".repeat(80)); // 320+ bytes
        let safe_emoji = sanitize_file_name(&emoji);
        assert!(safe_emoji.len() <= 180, "len={}", safe_emoji.len());
        assert!(safe_emoji.ends_with(".png"));
    }

    #[tokio::test]
    async fn send_file_stream_rejects_directory() {
        let dir = std::env::temp_dir().join(format!("remo_ft_dir_{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let (mut client, _server) = tokio::io::duplex(1024);
        let res = send_file_stream(&mut client, &[1u8; 16], &dir, |_, _| {}).await;
        assert!(res.is_err());
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    #[tokio::test]
    async fn streams_and_verifies_sha256() {
        let dir = std::env::temp_dir().join(format!("remo_ft_test_{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let src = dir.join("sample.bin");
        let data: Vec<u8> = (0..150_000).map(|i| (i * 31 % 256) as u8).collect();
        tokio::fs::write(&src, &data).await.unwrap();
        let (_, expected_hash) = hash_file_sha256(&src).await.unwrap();

        let token = [7u8; 16];
        let (mut client, mut server) = tokio::io::duplex(32 * 1024);
        let send_path = src.clone();
        let send_task = tokio::spawn(async move {
            send_file_stream(&mut client, &token, &send_path, |_, _| {}).await
        });

        let out_dir = dir.join("downloads");
        let saved = receive_file_stream(
            &mut server,
            &token,
            &expected_hash,
            &out_dir,
            "../../sample.bin",
            |_, _| {},
        )
        .await
        .unwrap();

        let (sent_bytes, sent_hash) = send_task.await.unwrap().unwrap();
        assert_eq!(sent_bytes, data.len() as u64);
        assert_eq!(sent_hash, expected_hash);
        assert_eq!(saved.file_name().unwrap(), "sample.bin");
        assert_eq!(tokio::fs::read(&saved).await.unwrap(), data);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
