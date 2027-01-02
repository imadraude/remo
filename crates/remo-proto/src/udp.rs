use thiserror::Error;

use crate::PROTOCOL_VERSION;

/// Безпечний MTU для Wi-Fi/LAN без IP-фрагментації.
pub const MAX_DATAGRAM_BYTES: usize = 1200;

/// Розмір фіксованого бінарного заголовка UDP (використовується як AAD для AEAD).
pub const UDP_HEADER_BYTES: usize = 24;

/// Розмір тегу аутентифікації ChaCha20-Poly1305.
pub const AEAD_TAG_BYTES: usize = 16;

/// Максимальне корисне навантаження одного UDP-шарда.
pub const MAX_SHARD_PAYLOAD_BYTES: usize =
    MAX_DATAGRAM_BYTES - UDP_HEADER_BYTES - AEAD_TAG_BYTES;

/// Прапорці у молодших 4 бітах `version_flags`.
pub mod flags {
    pub const KEYFRAME: u8 = 0b0001;
    pub const END_OF_FRAME: u8 = 0b0010;
    pub const FEC_PARITY: u8 = 0b0100;
    pub const REDUNDANT_STATE: u8 = 0b1000;
}

/// Тип логічного каналу на єдиному UDP-порті.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelType {
    Video = 1,
    Audio = 2,
    Input = 3,
    Feedback = 4,
}

impl TryFrom<u8> for ChannelType {
    type Error = UdpHeaderError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Video),
            2 => Ok(Self::Audio),
            3 => Ok(Self::Input),
            4 => Ok(Self::Feedback),
            other => Err(UdpHeaderError::UnknownChannel(other)),
        }
    }
}

/// Напрям пакета — входить до 12-байтного AEAD nonce для захисту від reflection-атак.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    HostToClient = 0x01,
    ClientToHost = 0x02,
}

/// Формує унікальний 12-байтний AEAD nonce для `(session_key, direction, channel, packet_seq)`.
#[inline]
pub fn make_nonce(direction: Direction, channel: ChannelType, packet_seq: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0] = direction as u8;
    nonce[1] = channel as u8;
    nonce[4..12].copy_from_slice(&packet_seq.to_le_bytes());
    nonce
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum UdpHeaderError {
    #[error("packet too short: {0} bytes (expected at least {UDP_HEADER_BYTES})")]
    TooShort(usize),
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown UDP channel type: {0}")]
    UnknownChannel(u8),
    #[error("payload length {0} exceeds max shard size {MAX_SHARD_PAYLOAD_BYTES}")]
    PayloadTooLarge(usize),
    #[error("invalid block metadata: block_idx={block_idx}, block_count={block_count}")]
    InvalidBlockMeta { block_idx: u8, block_count: u8 },
}

/// Фіксований 24-байтний заголовок UDP (little-endian).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UdpHeader {
    pub version: u8,
    pub flags: u8,
    pub channel: ChannelType,
    pub session_id: u32,
    pub packet_seq: u64,
    pub frame_id: u32,
    pub shard_idx: u8,
    pub data_shards: u8,
    pub parity_shards: u8,
    /// Індекс блоку в межах одного кадру (0..block_count) для multi-block FEC великих IDR.
    pub block_idx: u8,
    /// Загальна кількість блоків у кадрі (1..=16; 1 = стандартний одноблоковий кадр).
    pub block_count: u8,
    pub payload_len: u16,
}

impl UdpHeader {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        channel: ChannelType,
        flags: u8,
        session_id: u32,
        packet_seq: u64,
        frame_id: u32,
        shard_idx: u8,
        data_shards: u8,
        parity_shards: u8,
        payload_len: u16,
    ) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            flags: flags & 0x0F,
            channel,
            session_id,
            packet_seq,
            frame_id,
            shard_idx,
            data_shards,
            parity_shards,
            block_idx: 0,
            block_count: 1,
            payload_len,
        }
    }

    pub fn with_block(mut self, block_idx: u8, block_count: u8) -> Self {
        self.block_idx = block_idx;
        self.block_count = block_count.max(1);
        self
    }

    #[inline]
    pub fn has_flag(&self, flag: u8) -> bool {
        (self.flags & flag) != 0
    }

    pub fn encode(&self, out: &mut [u8; UDP_HEADER_BYTES]) -> Result<(), UdpHeaderError> {
        if self.payload_len as usize > MAX_SHARD_PAYLOAD_BYTES {
            return Err(UdpHeaderError::PayloadTooLarge(self.payload_len as usize));
        }
        out[0] = (self.version << 4) | (self.flags & 0x0F);
        out[1] = self.channel as u8;
        out[2..6].copy_from_slice(&self.session_id.to_le_bytes());
        out[6..14].copy_from_slice(&self.packet_seq.to_le_bytes());
        out[14..18].copy_from_slice(&self.frame_id.to_le_bytes());
        out[18] = self.shard_idx;
        out[19] = self.data_shards;
        out[20] = self.parity_shards;
        if self.block_count == 0 || self.block_count > 16 || self.block_idx >= self.block_count {
            return Err(UdpHeaderError::InvalidBlockMeta {
                block_idx: self.block_idx,
                block_count: self.block_count,
            });
        }
        out[21] = ((self.block_count - 1) << 4) | (self.block_idx & 0x0F);
        out[22..24].copy_from_slice(&self.payload_len.to_le_bytes());
        Ok(())
    }

    pub fn decode(buf: &[u8]) -> Result<Self, UdpHeaderError> {
        if buf.len() < UDP_HEADER_BYTES {
            return Err(UdpHeaderError::TooShort(buf.len()));
        }
        let version = buf[0] >> 4;
        if version != PROTOCOL_VERSION {
            return Err(UdpHeaderError::UnsupportedVersion(version));
        }
        let flags = buf[0] & 0x0F;
        let channel = ChannelType::try_from(buf[1])?;
        let session_id = u32::from_le_bytes([buf[2], buf[3], buf[4], buf[5]]);
        let packet_seq = u64::from_le_bytes([
            buf[6], buf[7], buf[8], buf[9], buf[10], buf[11], buf[12], buf[13],
        ]);
        let frame_id = u32::from_le_bytes([buf[14], buf[15], buf[16], buf[17]]);
        let shard_idx = buf[18];
        let data_shards = buf[19];
        let parity_shards = buf[20];
        let block_meta = buf[21];
        let block_idx = block_meta & 0x0F;
        let block_count = (block_meta >> 4) + 1;
        if block_idx >= block_count {
            return Err(UdpHeaderError::InvalidBlockMeta {
                block_idx,
                block_count,
            });
        }
        let payload_len = u16::from_le_bytes([buf[22], buf[23]]);
        if payload_len as usize > MAX_SHARD_PAYLOAD_BYTES {
            return Err(UdpHeaderError::PayloadTooLarge(payload_len as usize));
        }
        Ok(Self {
            version,
            flags,
            channel,
            session_id,
            packet_seq,
            frame_id,
            shard_idx,
            data_shards,
            parity_shards,
            block_idx,
            block_count,
            payload_len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_roundtrip() {
        let h = UdpHeader::new(
            ChannelType::Video,
            flags::KEYFRAME | flags::FEC_PARITY,
            0xDEAD_BEEF,
            123_456_789,
            42,
            3,
            10,
            2,
            1100,
        );
        let mut raw = [0u8; UDP_HEADER_BYTES];
        h.encode(&mut raw).unwrap();
        let decoded = UdpHeader::decode(&raw).unwrap();
        assert_eq!(h, decoded);
        assert!(decoded.has_flag(flags::KEYFRAME));
        assert!(decoded.has_flag(flags::FEC_PARITY));
        assert!(!decoded.has_flag(flags::END_OF_FRAME));
    }

    #[test]
    fn nonce_differs_by_direction_and_channel() {
        let a = make_nonce(Direction::HostToClient, ChannelType::Video, 7);
        let b = make_nonce(Direction::ClientToHost, ChannelType::Video, 7);
        let c = make_nonce(Direction::HostToClient, ChannelType::Audio, 7);
        assert_ne!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn rejects_v1_header_and_roundtrips_v2_multiblock() {
        let h = UdpHeader::new(
            ChannelType::Video,
            flags::KEYFRAME,
            0x0102_0304,
            99,
            12,
            2,
            10,
            2,
            512,
        )
        .with_block(1, 3);
        assert_eq!(h.version, 2);
        let mut raw = [0u8; UDP_HEADER_BYTES];
        h.encode(&mut raw).unwrap();
        assert_eq!(raw[0] >> 4, 2);
        assert_eq!(raw[21], (2 << 4) | 1);
        assert_eq!(UdpHeader::decode(&raw).unwrap(), h);

        // Legacy v1 header must be rejected loudly.
        let mut v1_raw = raw;
        v1_raw[0] = (1 << 4) | flags::KEYFRAME;
        assert_eq!(
            UdpHeader::decode(&v1_raw),
            Err(UdpHeaderError::UnsupportedVersion(1))
        );
    }
}
