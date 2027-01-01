use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce, Tag};
use remo_proto::udp::{
    make_nonce, Direction, UdpHeader, UdpHeaderError, AEAD_TAG_BYTES, MAX_DATAGRAM_BYTES,
    UDP_HEADER_BYTES,
};
use thiserror::Error;

#[derive(Error, Debug)]
pub enum CryptoError {
    #[error("header error: {0}")]
    Header(#[from] UdpHeaderError),
    #[error("datagram too short: {0}")]
    DatagramTooShort(usize),
    #[error("datagram too large: {0}")]
    DatagramTooLarge(usize),
    #[error("session id mismatch: got {got:#x}, expected {expected:#x}")]
    SessionMismatch { got: u32, expected: u32 },
    #[error("replay or stale packet sequence: {0}")]
    ReplayRejected(u64),
    #[error("AEAD authentication/decryption failed")]
    AuthFailed,
    #[error("AEAD encryption failed")]
    EncryptFailed,
}

/// Ковзне вікно на 64 пакети для захисту від replay-атак і дублікатів на UDP.
#[derive(Clone, Debug, Default)]
pub struct ReplayWindow {
    max_seq: u64,
    bitmap: u64,
    initialized: bool,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    /// Перевіряє, чи пакет новий (допускає переупорядкування в межах 64 пакетів).
    /// У разі успіху оновлює стан вікна.
    pub fn check_and_mark(&mut self, seq: u64) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << shift) | 1;
            }
            self.max_seq = seq;
            true
        } else {
            let diff = self.max_seq - seq;
            if diff >= 64 {
                return false;
            }
            let mask = 1u64 << diff;
            if (self.bitmap & mask) != 0 {
                return false;
            }
            self.bitmap |= mask;
            true
        }
    }
}

/// Шифратор/дешифратор UDP-пакетів (ChaCha20-Poly1305 + 24-байтний заголовок як AAD).
/// Кожен логічний канал (Video/Audio/Input/Feedback) має власне незалежне ReplayWindow.
pub struct PacketCipher {
    cipher: ChaCha20Poly1305,
    session_id: u32,
    tx_direction: Direction,
    rx_direction: Direction,
    replay: [ReplayWindow; 4],
}

impl PacketCipher {
    pub fn new(session_key: &[u8; 32], session_id: u32, is_host: bool) -> Self {
        let (tx_direction, rx_direction) = if is_host {
            (Direction::HostToClient, Direction::ClientToHost)
        } else {
            (Direction::ClientToHost, Direction::HostToClient)
        };
        Self {
            cipher: ChaCha20Poly1305::new(session_key.into()),
            session_id,
            tx_direction,
            rx_direction,
            replay: [
                ReplayWindow::new(),
                ReplayWindow::new(),
                ReplayWindow::new(),
                ReplayWindow::new(),
            ],
        }
    }

    pub fn session_id(&self) -> u32 {
        self.session_id
    }

    /// Шифрує `payload` та формує готовий UDP-пакет `[header 24B][ciphertext][tag 16B]`.
    pub fn seal(&self, header: &UdpHeader, payload: &[u8], out: &mut Vec<u8>) -> Result<(), CryptoError> {
        let total = UDP_HEADER_BYTES + payload.len() + AEAD_TAG_BYTES;
        if total > MAX_DATAGRAM_BYTES {
            return Err(CryptoError::DatagramTooLarge(total));
        }
        let mut hdr_bytes = [0u8; UDP_HEADER_BYTES];
        header.encode(&mut hdr_bytes)?;

        out.clear();
        out.reserve(total);
        out.extend_from_slice(&hdr_bytes);
        out.extend_from_slice(payload);

        let nonce = make_nonce(self.tx_direction, header.channel, header.packet_seq);
        let tag = self
            .cipher
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), &hdr_bytes, &mut out[UDP_HEADER_BYTES..])
            .map_err(|_| CryptoError::EncryptFailed)?;
        out.extend_from_slice(&tag);
        Ok(())
    }

    /// Перевіряє AAD, тег Poly1305, `session_id` та replay-вікно, повертає `(header, plaintext)`.
    pub fn open(&mut self, datagram: &[u8], out: &mut Vec<u8>) -> Result<UdpHeader, CryptoError> {
        if datagram.len() < UDP_HEADER_BYTES + AEAD_TAG_BYTES {
            return Err(CryptoError::DatagramTooShort(datagram.len()));
        }
        let hdr_bytes = &datagram[..UDP_HEADER_BYTES];
        let header = UdpHeader::decode(hdr_bytes)?;
        if header.session_id != self.session_id {
            return Err(CryptoError::SessionMismatch {
                got: header.session_id,
                expected: self.session_id,
            });
        }
        let ct_len = datagram.len() - UDP_HEADER_BYTES - AEAD_TAG_BYTES;
        if ct_len != header.payload_len as usize {
            return Err(CryptoError::AuthFailed);
        }

        // Важливо: оновлюємо replay-вікно ЛИШЕ після перевірки AEAD тегу (щоб підроблені пакети не отруїли вікно).
        let ct_slice = &datagram[UDP_HEADER_BYTES..UDP_HEADER_BYTES + ct_len];
        let tag_slice = &datagram[UDP_HEADER_BYTES + ct_len..];
        out.clear();
        out.extend_from_slice(ct_slice);

        let nonce = make_nonce(self.rx_direction, header.channel, header.packet_seq);
        self.cipher
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce),
                hdr_bytes,
                out,
                Tag::from_slice(tag_slice),
            )
            .map_err(|_| CryptoError::AuthFailed)?;

        let ch_idx = (header.channel as usize).saturating_sub(1).min(3);
        if !self.replay[ch_idx].check_and_mark(header.packet_seq) {
            out.clear();
            return Err(CryptoError::ReplayRejected(header.packet_seq));
        }
        Ok(header)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use remo_proto::udp::{ChannelType, flags};

    #[test]
    fn seal_open_replay_and_tamper_checks() {
        let key = [42u8; 32];
        let host = PacketCipher::new(&key, 0x11223344, true);
        let mut client = PacketCipher::new(&key, 0x11223344, false);

        let payload = b"encoded-video-shard";
        let hdr = UdpHeader::new(
            ChannelType::Video,
            flags::KEYFRAME,
            0x11223344,
            10,
            1,
            0,
            1,
            1,
            payload.len() as u16,
        );
        let mut wire = Vec::new();
        host.seal(&hdr, payload, &mut wire).unwrap();

        let mut plain = Vec::new();
        let got_hdr = client.open(&wire, &mut plain).unwrap();
        assert_eq!(got_hdr, hdr);
        assert_eq!(plain, payload);

        // Повторний пакет відхиляється replay-вікном.
        assert!(matches!(
            client.open(&wire, &mut plain),
            Err(CryptoError::ReplayRejected(10))
        ));

        // Переупорядкований пакет у межах вікна (seq = 8) проходить.
        let hdr8 = UdpHeader::new(
            ChannelType::Video,
            0,
            0x11223344,
            8,
            1,
            0,
            1,
            1,
            payload.len() as u16,
        );
        host.seal(&hdr8, payload, &mut wire).unwrap();
        assert!(client.open(&wire, &mut plain).is_ok());

        // Зміна AAD або шифротексту відхиляється і не отруює replay-вікно.
        let hdr12 = UdpHeader::new(
            ChannelType::Video,
            0,
            0x11223344,
            12,
            1,
            0,
            1,
            1,
            payload.len() as u16,
        );
        host.seal(&hdr12, payload, &mut wire).unwrap();
        let mut tampered = wire.clone();
        tampered[25] ^= 0xFF;
        assert!(matches!(
            client.open(&tampered, &mut plain),
            Err(CryptoError::AuthFailed)
        ));
        // Оригінальний пакет seq=12 досі має пройти!
        assert!(client.open(&wire, &mut plain).is_ok());
    }
}
