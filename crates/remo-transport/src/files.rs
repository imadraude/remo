use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const FILE_CHUNK_BYTES: usize = 64 * 1024;
const STREAM_MAGIC: &[u8; 4] = b"LLFT";

#[derive(Error, Debug)]
pub enum FileTransferError {
    #[error("invalid stream magic header")]
    InvalidMagic,
    #[error("file token mismatch")]
    TokenMismatch,
    #[error("sha256 mismatch: expected {expected}, got {actual}")]
    Sha256Mismatch { expected: String, actual: String },
    #[error("unexpected eof after {got} of {expected} bytes")]
    UnexpectedEof { got: u64, expected: u64 },
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Захищає від path traversal (`../`, абсолютні шляхи, слеші) у імені файлу.
pub fn sanitize_file_name(raw: &str) -> String {
    let mut name = String::new();
    for comp in Path::new(raw).components() {
        if let Component::Normal(part) = comp {
            name = part.to_string_lossy().to_string();
        }
    }
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "received_file.bin".to_string()
    } else {
        trimmed.chars().take(180).collect()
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
    let total_size = meta.len();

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
        writer.write_all(&buf[..n]).await?;
        hasher.update(&buf[..n]);
        sent += n as u64;
        on_progress(sent, total_size);
    }
    writer.flush().await?;
    Ok((sent, hex::encode(hasher.finalize())))
}

/// Приймає файл у тимчасовий `.part`, перевіряє SHA-256 і атомарно перейменовує у `dest_dir`.
pub async fn receive_file_stream<R, F>(
    reader: &mut R,
    expected_token: &[u8; 16],
    expected_sha256_hex: &str,
    dest_dir: &Path,
    raw_file_name: &str,
    mut on_progress: F,
) -> Result<PathBuf, FileTransferError>
where
    R: AsyncRead + Unpin,
    F: FnMut(u64, u64),
{
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic).await?;
    if &magic != STREAM_MAGIC {
        return Err(FileTransferError::InvalidMagic);
    }

    let mut token = [0u8; 16];
    reader.read_exact(&mut token).await?;
    if &token != expected_token {
        return Err(FileTransferError::TokenMismatch);
    }

    let mut size_buf = [0u8; 8];
    reader.read_exact(&mut size_buf).await?;
    let total_size = u64::from_le_bytes(size_buf);

    tokio::fs::create_dir_all(dest_dir).await?;
    let safe_name = sanitize_file_name(raw_file_name);
    let final_path = unique_dest_path(dest_dir, &safe_name);
    let part_path = final_path.with_extension("part");

    let mut file = tokio::fs::File::create(&part_path).await?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; FILE_CHUNK_BYTES];
    let mut received = 0u64;

    while received < total_size {
        let to_read = ((total_size - received) as usize).min(FILE_CHUNK_BYTES);
        let n = reader.read(&mut buf[..to_read]).await?;
        if n == 0 {
            let _ = tokio::fs::remove_file(&part_path).await;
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
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(FileTransferError::Sha256Mismatch {
            expected: expected_sha256_hex.to_ascii_lowercase(),
            actual: actual_hex,
        });
    }

    tokio::fs::rename(&part_path, &final_path).await?;
    Ok(final_path)
}

fn unique_dest_path(dir: &Path, safe_name: &str) -> PathBuf {
    let candidate = dir.join(safe_name);
    if !candidate.exists() {
        return candidate;
    }
    let stem = Path::new(safe_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("file");
    let ext = Path::new(safe_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for i in 1..1000 {
        let p = dir.join(format!("{stem} ({i}){ext}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{stem}-copy{ext}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_traversal_names() {
        assert_eq!(sanitize_file_name("../../evil/secret.txt"), "secret.txt");
        assert_eq!(sanitize_file_name("C:\\Windows\\foo:bar.zip"), "C__Windows_foo_bar.zip");
        assert_eq!(sanitize_file_name("..."), "received_file.bin");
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
