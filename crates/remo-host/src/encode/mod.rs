pub mod color_convert;
pub mod mft;

use std::path::Path;

use remo_proto::codec::VideoCodec;

#[cfg(windows)]
#[derive(Clone, Debug)]
pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub timestamp_us: u64,
}

#[cfg(windows)]
fn parse_cached_encoders(text: &str, expected_key: &str) -> Option<Vec<VideoCodec>> {
    let mut lines = text.lines();
    let key = lines.next()?.trim();
    if key != expected_key {
        return None;
    }
    let codecs_line = lines.next()?.trim();
    if codecs_line.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for tok in codecs_line.split(',') {
        let codec = match tok.trim() {
            "av1" => VideoCodec::Av1,
            "hevc" => VideoCodec::Hevc,
            "h264" => VideoCodec::H264,
            _ => return None,
        };
        if !out.contains(&codec) {
            out.push(codec);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(windows)]
fn write_cached_encoders(cache_path: &Path, key: &str, codecs: &[VideoCodec]) {
    if codecs.is_empty() {
        return;
    }
    let csv = codecs
        .iter()
        .map(|c| c.as_txt_token())
        .collect::<Vec<_>>()
        .join(",");
    let content = format!("{key}\n{csv}\n");
    let tmp = cache_path.with_extension(format!("cache.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, content).is_ok() && std::fs::rename(&tmp, cache_path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Перевіряє доступні апаратні Media Foundation MFT-енкодери з дисковим кешем,
/// прив'язаним до версії Remo, PCI ID та версії драйвера (LUID лише як fallback), уникаючи `MFStartup` + `MFTEnumEx` на кожному запуску.
pub fn probe_hw_encoders_cached(data_dir: &Path) -> Vec<VideoCodec> {
    #[cfg(windows)]
    {
        let cache_path = data_dir.join("hw_encoders.cache");
        let fp = mft::hw_encoder_cache_fingerprint();
        if let Some(ref key) = fp {
            if let Ok(text) = std::fs::read_to_string(&cache_path) {
                if let Some(cached) = parse_cached_encoders(&text, key) {
                    return cached;
                }
            }
        }
        let fresh = mft::probe_mf_hw_encoders();
        if let Some(ref key) = fp {
            write_cached_encoders(&cache_path, key, &fresh);
        }
        fresh
    }
    #[cfg(not(windows))]
    {
        let _ = data_dir;
        vec![VideoCodec::H264]
    }
}

/// Перевіряє доступні апаратні Media Foundation MFT-енкодери у порядку ефективності (AV1 → HEVC → H.264).
#[allow(dead_code)]
pub fn probe_hw_encoders() -> Vec<VideoCodec> {
    #[cfg(windows)]
    {
        mft::probe_mf_hw_encoders()
    }
    #[cfg(not(windows))]
    {
        vec![VideoCodec::H264]
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn encoder_cache_roundtrip_and_invalidation() {
        let key = "v2|remo=0.1.1|10de:1f99:a1:002000000010085c";
        let text = format!("{key}\nav1,hevc,h264\n");
        assert_eq!(
            parse_cached_encoders(&text, key),
            Some(vec![VideoCodec::Av1, VideoCodec::Hevc, VideoCodec::H264])
        );
        // Driver/LUID change invalidates cache (including legacy v1 keys).
        assert_eq!(parse_cached_encoders(&text, "v1|other"), None);
        assert_eq!(
            parse_cached_encoders(&text, "v2|remo=0.1.1|10de:1f99:a1:002000000010085d"),
            None
        );
        // Empty or unknown token invalidates cache.
        assert_eq!(parse_cached_encoders(&format!("{key}\n\n"), key), None);
        assert_eq!(parse_cached_encoders(&format!("{key}\nvp9\n"), key), None);

        // Live DXGI fingerprint is deterministic and omits AdapterLuid when UMD version is present.
        let fp1 = mft::hw_encoder_cache_fingerprint().expect("at least one DXGI adapter");
        let fp2 = mft::hw_encoder_cache_fingerprint().expect("at least one DXGI adapter");
        assert_eq!(fp1, fp2);
        assert!(fp1.starts_with("v2|remo="), "unexpected fp: {fp1}");
        for seg in fp1.split('|').skip(2) {
            if !seg.ends_with(":0") {
                assert!(!seg.starts_with("luid="), "unexpected LUID in non-zero UMD segment: {seg}");
            }
        }
    }
}
