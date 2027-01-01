use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::codec::{ClientCapabilities, HostCapabilities, StreamConfig};
use crate::MAX_CONTROL_FRAME_BYTES;

/// Медіакоманди у стилі KDE Connect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaCommand {
    PlayPause,
    Next,
    Previous,
    Stop,
    VolumeUp,
    VolumeDown,
    ToggleMute,
    SetVolumePercent(u8),
}

/// Стан гучності ПК.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeState {
    pub percent: u8,
    pub muted: bool,
    pub now_playing_title: Option<String>,
    pub now_playing_artist: Option<String>,
    pub is_playing: bool,
}

/// Команди керування живленням (працюють лише якщо явно увімкнені на хості).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PowerCommand {
    LockWorkstation,
    TurnOffDisplay,
    Sleep,
}

/// Сповіщення, що пересилається з Android у Windows Toast (або навпаки).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationEvent {
    pub id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub timestamp_unix_ms: u64,
    pub silent: bool,
}

/// Метадані пропозиції передачі файлу (сам потік даних іде через TCP `file_port`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOffer {
    pub transfer_id: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
    pub mime_type: String,
}

/// Основні повідомлення надійного mTLS TCP control-каналу (порт 48900).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlMessage {
    // --- Handshake та спарювання ---
    ClientHello(ClientCapabilities),
    HostHello(HostCapabilities),
    PairRequest {
        device_id: String,
        device_name: String,
    },
    /// Обидві сторони звіряють 6-значний PIN (SAS), виведений із TLS exporter.
    PairSasConfirm {
        sas_pin: String,
        accepted: bool,
    },
    PairResult {
        paired: bool,
        reason: Option<String>,
    },

    // --- Стрім-сесія ---
    SessionStart {
        config: StreamConfig,
        /// 256-бітний ефемерний ключ для ChaCha20-Poly1305 на UDP каналі.
        session_key: [u8; 32],
    },
    SessionReady {
        session_id: u32,
        actual_config: StreamConfig,
        media_port: u16,
    },
    SessionStop,
    UpdateStreamParams {
        bitrate_kbps: Option<u32>,
        fps: Option<u32>,
        fec_percent: Option<u8>,
    },
    ForceIdr,

    // --- Keepalive ---
    KeepAlive {
        timestamp_us: u64,
    },
    KeepAliveAck {
        echoed_timestamp_us: u64,
    },

    // --- Функції KDE Connect ---
    ClipboardText {
        text: String,
        sha256_hex: String,
    },
    MediaCommand(MediaCommand),
    VolumeState(VolumeState),
    Notification(NotificationEvent),
    PowerCommand(PowerCommand),
    FileOffer(FileOffer),
    FileDecision {
        transfer_id: String,
        accepted: bool,
        file_token: Option<[u8; 16]>,
    },
    FileComplete {
        transfer_id: String,
        verified_ok: bool,
        error: Option<String>,
    },
    FileCancel {
        transfer_id: String,
    },

    // --- Помилки ---
    Error {
        code: String,
        message: String,
    },
}

#[derive(Error, Debug)]
pub enum ControlCodecError {
    #[error("control frame too large: {0} bytes (max {MAX_CONTROL_FRAME_BYTES})")]
    FrameTooLarge(usize),
    #[error("serialization error: {0}")]
    Encode(#[from] postcard::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Кодує повідомлення у формат `[u32 LE len][postcard payload]`.
pub fn encode_control_message(msg: &ControlMessage) -> Result<Vec<u8>, ControlCodecError> {
    let payload = postcard::to_stdvec(msg)?;
    if payload.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(ControlCodecError::FrameTooLarge(payload.len()));
    }
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_control_payload(payload: &[u8]) -> Result<ControlMessage, ControlCodecError> {
    if payload.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(ControlCodecError::FrameTooLarge(payload.len()));
    }
    Ok(postcard::from_bytes(payload)?)
}

#[cfg(feature = "tokio-io")]
pub async fn write_control_frame<W>(
    writer: &mut W,
    msg: &ControlMessage,
) -> Result<(), ControlCodecError>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;
    let buf = encode_control_message(msg)?;
    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(feature = "tokio-io")]
pub async fn read_control_frame<R>(reader: &mut R) -> Result<ControlMessage, ControlCodecError>
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_CONTROL_FRAME_BYTES {
        return Err(ControlCodecError::FrameTooLarge(len));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    decode_control_payload(&payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_message_roundtrip() {
        let msg = ControlMessage::ClipboardText {
            text: "Привіт, Remo!".into(),
            sha256_hex: "abc".into(),
        };
        let encoded = encode_control_message(&msg).unwrap();
        let len = u32::from_le_bytes(encoded[0..4].try_into().unwrap()) as usize;
        assert_eq!(len + 4, encoded.len());
        let decoded = decode_control_payload(&encoded[4..]).unwrap();
        assert_eq!(msg, decoded);
    }
}
