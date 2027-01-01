use serde::{Deserialize, Serialize};

/// Підтримувані апаратні відеокодеки у порядку пріоритету ефективності.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VideoCodec {
    /// Найвища ефективність стиснення (RTX 40/50, RX 7000+, Arc, нові SoC).
    Av1,
    /// Висока ефективність і широка підтримка апаратного декодування на Android 10+.
    Hevc,
    /// Універсальний fallback для старішого заліза.
    H264,
}

impl VideoCodec {
    pub const PRIORITY_ORDER: [VideoCodec; 3] = [Self::Av1, Self::Hevc, Self::H264];

    pub fn as_txt_token(self) -> &'static str {
        match self {
            Self::Av1 => "av1",
            Self::Hevc => "hevc",
            Self::H264 => "h264",
        }
    }

    pub fn from_txt_token(token: &str) -> Option<Self> {
        match token.trim().to_ascii_lowercase().as_str() {
            "av1" => Some(Self::Av1),
            "hevc" | "h265" | "h.265" => Some(Self::Hevc),
            "h264" | "h.264" | "avc" => Some(Self::H264),
            _ => None,
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Av1 => "video/av01",
            Self::Hevc => "video/hevc",
            Self::H264 => "video/avc",
        }
    }
}

/// Можливості хоста (Windows ПК).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCapabilities {
    pub device_id: String,
    pub device_name: String,
    pub protocol_version: u8,
    pub hw_encoders: Vec<VideoCodec>,
    pub has_audio: bool,
    pub has_gamepad_driver: bool,
    pub power_control_enabled: bool,
    pub media_port: u16,
    pub file_port: u16,
    pub displays: Vec<DisplayInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub index: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub primary: bool,
}

/// Можливості клієнта (Android-пристрій).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCapabilities {
    pub device_id: String,
    pub device_name: String,
    pub protocol_version: u8,
    pub hw_decoders: Vec<VideoCodec>,
    pub preferred_codec: Option<VideoCodec>,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
}

/// Параметри активної стрім-сесії.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamConfig {
    pub codec: VideoCodec,
    pub display_index: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub audio_enabled: bool,
    pub audio_bitrate_kbps: u32,
    /// Початковий відсоток надлишковості Reed-Solomon FEC (5..=50).
    pub initial_fec_percent: u8,
    /// Захоплювати курсор безпосередньо у відеокадр (true для ігор).
    pub capture_cursor: bool,
}

/// Обирає найефективніший відеокодек, який апаратно підтримують обидві сторони.
/// Якщо клієнт явно вказав `preferred_codec` і він доступний на обох сторонах — береться він.
pub fn negotiate_codec(
    host_encoders: &[VideoCodec],
    client_decoders: &[VideoCodec],
    preferred: Option<VideoCodec>,
) -> Option<VideoCodec> {
    if let Some(pref) = preferred {
        if host_encoders.contains(&pref) && client_decoders.contains(&pref) {
            return Some(pref);
        }
    }
    VideoCodec::PRIORITY_ORDER
        .into_iter()
        .find(|c| host_encoders.contains(c) && client_decoders.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_av1_then_hevc_then_h264() {
        assert_eq!(
            negotiate_codec(
                &[VideoCodec::H264, VideoCodec::Hevc, VideoCodec::Av1],
                &[VideoCodec::Hevc, VideoCodec::Av1],
                None
            ),
            Some(VideoCodec::Av1)
        );
        assert_eq!(
            negotiate_codec(
                &[VideoCodec::H264, VideoCodec::Hevc],
                &[VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264],
                None
            ),
            Some(VideoCodec::Hevc)
        );
        assert_eq!(
            negotiate_codec(
                &[VideoCodec::H264, VideoCodec::Hevc],
                &[VideoCodec::H264],
                None
            ),
            Some(VideoCodec::H264)
        );
    }

    #[test]
    fn respects_mutual_preferred_codec() {
        assert_eq!(
            negotiate_codec(
                &[VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264],
                &[VideoCodec::Av1, VideoCodec::Hevc],
                Some(VideoCodec::Hevc)
            ),
            Some(VideoCodec::Hevc)
        );
        // Якщо preferred не підтримується хостом — відкат за пріоритетом ефективності.
        assert_eq!(
            negotiate_codec(
                &[VideoCodec::Hevc, VideoCodec::H264],
                &[VideoCodec::Av1, VideoCodec::Hevc],
                Some(VideoCodec::Av1)
            ),
            Some(VideoCodec::Hevc)
        );
    }
}
