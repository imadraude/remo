pub mod color_convert;
pub mod mft;

use remo_proto::codec::VideoCodec;

#[cfg(windows)]
#[derive(Clone, Debug)]
pub struct EncodedPacket {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub timestamp_us: u64,
}

/// Перевіряє доступні апаратні Media Foundation MFT-енкодери у порядку ефективності (AV1 → HEVC → H.264).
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
