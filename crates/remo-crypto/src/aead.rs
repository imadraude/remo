use remo_proto::udp::{
    make_nonce, Direction, UdpHeader, UdpHeaderError, AEAD_TAG_BYTES, MAX_DATAGRAM_BYTES,
    UDP_HEADER_BYTES,
};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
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

const REPLAY_WINDOW_WORDS: usize = 16; // 16 * 64 = 1024 пакетів (вистачає для multi-block IDR)
const REPLAY_WINDOW_BITS: u64 = (REPLAY_WINDOW_WORDS * 64) as u64;

/// Ковзне вікно на 1024 пакети для захисту від replay-атак і дублікатів на UDP.
#[derive(Clone, Debug, Default)]
pub struct ReplayWindow {
    max_seq: u64,
    bitmap: [u64; REPLAY_WINDOW_WORDS],
    initialized: bool,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    fn shift_left(&mut self, shift: usize) {
        let word_shift = shift / 64;
        let bit_shift = shift % 64;
        if word_shift >= REPLAY_WINDOW_WORDS {
            self.bitmap = [0u64; REPLAY_WINDOW_WORDS];
            return;
        }
        for i in (0..REPLAY_WINDOW_WORDS).rev() {
            let mut v = 0u64;
            if i >= word_shift {
                v |= self.bitmap[i - word_shift] << bit_shift;
                if bit_shift > 0 && i > word_shift {
                    v |= self.bitmap[i - word_shift - 1] >> (64 - bit_shift);
                }
            }
            self.bitmap[i] = v;
        }
    }

    /// Перевіряє, чи пакет новий (допускає переупорядкування в межах 1024 пакетів).
    /// У разі успіху оновлює стан вікна.
    pub fn check_and_mark(&mut self, seq: u64) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = [0u64; REPLAY_WINDOW_WORDS];
            self.bitmap[0] = 1;
            return true;
        }
        if seq > self.max_seq {
            let shift = seq - self.max_seq;
            if shift >= REPLAY_WINDOW_BITS {
                self.bitmap = [0u64; REPLAY_WINDOW_WORDS];
            } else {
                self.shift_left(shift as usize);
            }
            self.bitmap[0] |= 1;
            self.max_seq = seq;
            true
        } else {
            let diff = self.max_seq - seq;
            if diff >= REPLAY_WINDOW_BITS {
                return false;
            }
            let word = (diff / 64) as usize;
            let mask = 1u64 << (diff % 64);
            if (self.bitmap[word] & mask) != 0 {
                return false;
            }
            self.bitmap[word] |= mask;
            true
        }
    }
}

/// Шифратор/дешифратор UDP-пакетів (ChaCha20-Poly1305 + 24-байтний заголовок як AAD).
/// Кожен логічний канал (Video/Audio/Input/Feedback) має власне незалежне ReplayWindow.
pub struct PacketCipher {
    cipher: LessSafeKey,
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
        let unbound = UnboundKey::new(&CHACHA20_POLY1305, session_key)
            .expect("32-byte ChaCha20-Poly1305 key is always valid");
        Self {
            cipher: LessSafeKey::new(unbound),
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

        let nonce = Nonce::assume_unique_for_key(make_nonce(
            self.tx_direction,
            header.channel,
            header.packet_seq,
        ));
        let tag = match self.cipher.seal_in_place_separate_tag(
            nonce,
            Aad::from(&hdr_bytes),
            &mut out[UDP_HEADER_BYTES..],
        ) {
            Ok(t) => t,
            Err(_) => {
                out.clear();
                return Err(CryptoError::EncryptFailed);
            }
        };
        out.extend_from_slice(tag.as_ref());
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
        let ct_and_tag = &datagram[UDP_HEADER_BYTES..];
        out.clear();
        out.extend_from_slice(ct_and_tag);

        let nonce = Nonce::assume_unique_for_key(make_nonce(
            self.rx_direction,
            header.channel,
            header.packet_seq,
        ));
        let plain_len = match self
            .cipher
            .open_in_place(nonce, Aad::from(hdr_bytes), out.as_mut_slice())
        {
            Ok(plain) => plain.len(),
            Err(_) => {
                out.clear();
                return Err(CryptoError::AuthFailed);
            }
        };
        out.truncate(plain_len);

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

        // Exact historical v1 wire compatibility vector captured from chacha20poly1305 0.10.1.
        let v1_bytes = hex::decode(
            "1101040302012a0000000000000007000000010201001000a9a4205ccc032ea815d5ea256ac18fe14d79a58ec02d15023faf6c1cad692c9f",
        )
        .unwrap();
        let mut client_vec = PacketCipher::new(&key, 0x01020304, false);
        assert!(matches!(
            client_vec.open(&v1_bytes, &mut plain),
            Err(CryptoError::Header(UdpHeaderError::UnsupportedVersion(1)))
        ));
        let mut v1_ct = v1_bytes[UDP_HEADER_BYTES..].to_vec();
        let v1_plain = client_vec
            .cipher
            .open_in_place(
                Nonce::assume_unique_for_key(make_nonce(
                    Direction::HostToClient,
                    ChannelType::Video,
                    42,
                )),
                Aad::from(&v1_bytes[..UDP_HEADER_BYTES]),
                &mut v1_ct,
            )
            .unwrap();
        assert_eq!(v1_plain, b"0123456789abcdef");

        let vec_hdr = UdpHeader::new(
            ChannelType::Video,
            flags::KEYFRAME,
            0x01020304,
            42,
            7,
            1,
            2,
            1,
            16,
        );
        let vec_payload = b"0123456789abcdef";
        host.seal(&vec_hdr, vec_payload, &mut wire).unwrap();
        // Failed auth on matching session_id must clear `out` so callers never observe unauthenticated bytes.
        let mut bad = wire.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(matches!(client_vec.open(&bad, &mut plain), Err(CryptoError::AuthFailed)));
        assert!(plain.is_empty());
        // Original unmodified current-version packet decrypts cleanly via ring.
        let got_vec_hdr = client_vec.open(&wire, &mut plain).unwrap();
        assert_eq!(got_vec_hdr, vec_hdr);
        assert_eq!(plain, vec_payload);

        // Переупорядкування на 250 пакетів (більше старого вікна 64, типово для великих IDR) має пройти.
        let mut rw = ReplayWindow::new();
        assert!(rw.check_and_mark(300));
        assert!(rw.check_and_mark(50));
        assert!(!rw.check_and_mark(50)); // дублікат
        assert!(rw.check_and_mark(1500));
        assert!(!rw.check_and_mark(300)); // за межами вікна 1024
        assert!(rw.check_and_mark(1500 - 1023));
        assert!(!rw.check_and_mark(1500 - 1024));
    }
}
