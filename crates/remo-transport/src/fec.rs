use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use remo_proto::udp::{flags, ChannelType, UdpHeader, MAX_SHARD_PAYLOAD_BYTES};
use reed_solomon_erasure::galois_8::ReedSolomon;
use thiserror::Error;

/// Вирівняний розмір шарда для швидкого кодування/відновлення RS.
/// Залишаємо 4 байти на заголовок довжини блоку всередині `payload` або
/// передаємо рівні шарди безпосередньо до `MAX_SHARD_PAYLOAD_BYTES`.
pub const DATA_SHARD_BYTES: usize = MAX_SHARD_PAYLOAD_BYTES - 4; // 1156 байт корисних даних на шард
pub const MAX_DATA_SHARDS_PER_FRAME: usize = 200; // ~231 КБ на RS-блок; більші IDR ріжуться пропорційно
pub const MAX_PARITY_SHARDS: usize = 50;
pub const MAX_IN_FLIGHT_FRAMES: usize = 4;
pub const IDR_REQUEST_COOLDOWN: Duration = Duration::from_millis(100);

#[derive(Error, Debug)]
pub enum FecError {
    #[error("frame is empty")]
    EmptyFrame,
    #[error("frame too large for single RS block: {0} bytes")]
    FrameTooLarge(usize),
    #[error("reed-solomon error: {0}")]
    ReedSolomon(#[from] reed_solomon_erasure::Error),
}

/// Один готовий до шифрування UDP-шард (data або parity).
#[derive(Clone, Debug)]
pub struct EncodedShard {
    pub header: UdpHeader,
    pub payload: Vec<u8>,
}

/// Пакетувальник відеокадрів із адаптивним Reed-Solomon FEC.
/// У кожен data-шард префіксом кладеться 4-байтна `frame_len: u32 LE` (ідуть у зашифрованому вигляді),
/// тому навіть якщо shard 0 загубиться, будь-який інший data-шард (або відновлений) містить точну довжину кадру.
pub struct VideoPacketizer {
    session_id: u32,
    next_packet_seq: u64,
    next_frame_id: u32,
    fec_percent: u8,
}

impl VideoPacketizer {
    pub fn new(session_id: u32, initial_fec_percent: u8) -> Self {
        Self {
            session_id,
            next_packet_seq: 1,
            next_frame_id: 1,
            fec_percent: initial_fec_percent.clamp(5, 50),
        }
    }

    pub fn set_fec_percent(&mut self, percent: u8) {
        self.fec_percent = percent.clamp(5, 50);
    }

    pub fn fec_percent(&self) -> u8 {
        self.fec_percent
    }

    pub fn next_seq(&mut self) -> u64 {
        let s = self.next_packet_seq;
        self.next_packet_seq = self.next_packet_seq.wrapping_add(1);
        s
    }

    /// Обчислює оптимальну кількість parity-шардів (мінімум 1 для малих кадрів).
    pub fn parity_count_for(&self, data_shards: usize) -> usize {
        let pct = self.fec_percent as usize;
        let calc = (data_shards * pct + 99) / 100;
        let max_allowed = (255 - data_shards).min(MAX_PARITY_SHARDS);
        calc.max(1).min(max_allowed)
    }

    /// Нарізає Annex-B відеокадр на data-шарди та Reed-Solomon parity-шарди.
    /// Для великих кадрів (> 231 КБ) автоматично збільшує `shard_size` не можна через MTU,
    /// тому тут підтримуємо до `200 * 1156 = 231_200` байт на кадр; у разі потреби можна
    /// збільшити через multi-block. Для 1080p60/120 H.264/HEVC/AV1 цього достатньо для P/IDR-кадрів.
    pub fn packetize_frame(
        &mut self,
        frame_bytes: &[u8],
        keyframe: bool,
    ) -> Result<(u32, Vec<EncodedShard>), FecError> {
        if frame_bytes.is_empty() {
            return Err(FecError::EmptyFrame);
        }
        let max_bytes = MAX_DATA_SHARDS_PER_FRAME * DATA_SHARD_BYTES;
        if frame_bytes.len() > max_bytes {
            return Err(FecError::FrameTooLarge(frame_bytes.len()));
        }

        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);

        let data_shards = (frame_bytes.len() + DATA_SHARD_BYTES - 1) / DATA_SHARD_BYTES;
        let parity_shards = self.parity_count_for(data_shards);
        let total_shards = data_shards + parity_shards;

        // Внутрішній розмір шарда: 4-байтний заголовок `frame_len` + рівний зріз даних.
        let inner_shard_len = if data_shards == 1 {
            frame_bytes.len()
        } else {
            DATA_SHARD_BYTES
        };
        let rs_shard_len = 4 + inner_shard_len;
        let frame_len_bytes = (frame_bytes.len() as u32).to_le_bytes();

        let mut shards: Vec<Vec<u8>> = Vec::with_capacity(total_shards);
        for i in 0..data_shards {
            let start = i * inner_shard_len;
            let end = (start + inner_shard_len).min(frame_bytes.len());
            let mut buf = vec![0u8; rs_shard_len];
            buf[0..4].copy_from_slice(&frame_len_bytes);
            buf[4..4 + (end - start)].copy_from_slice(&frame_bytes[start..end]);
            shards.push(buf);
        }
        for _ in 0..parity_shards {
            shards.push(vec![0u8; rs_shard_len]);
        }

        let rs = ReedSolomon::new(data_shards, parity_shards)?;
        rs.encode(&mut shards)?;

        let mut out = Vec::with_capacity(total_shards);
        for (idx, payload) in shards.into_iter().enumerate() {
            let mut fl = 0u8;
            if keyframe {
                fl |= flags::KEYFRAME;
            }
            if idx >= data_shards {
                fl |= flags::FEC_PARITY;
            }
            if idx + 1 == total_shards {
                fl |= flags::END_OF_FRAME;
            }
            let header = UdpHeader::new(
                ChannelType::Video,
                fl,
                self.session_id,
                self.next_seq(),
                frame_id,
                idx as u8,
                data_shards as u8,
                parity_shards as u8,
                payload.len() as u16,
            );
            out.push(EncodedShard { header, payload });
        }

        Ok((frame_id, out))
    }
}

#[derive(Clone, Debug)]
pub struct ReassembledFrame {
    pub frame_id: u32,
    pub keyframe: bool,
    pub recovered_with_fec: bool,
    pub data: Vec<u8>,
}

struct PartialFrame {
    keyframe: bool,
    data_shards: usize,
    parity_shards: usize,
    rs_shard_len: usize,
    shards: Vec<Option<Vec<u8>>>,
    received_count: usize,
    missing_data: usize,
}

/// Збирач відеокадрів із переупорядкуванням і відновленням втрачених пакетів через Reed-Solomon.
pub struct FrameReassembler {
    in_flight: BTreeMap<u32, PartialFrame>,
    last_completed_frame_id: Option<u32>,
    last_idr_request: Option<Instant>,
    pub fec_recovered_frames: u32,
    pub dropped_frames: u32,
    pub total_completed_frames: u64,
}

impl Default for FrameReassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameReassembler {
    pub fn new() -> Self {
        Self {
            in_flight: BTreeMap::new(),
            last_completed_frame_id: None,
            last_idr_request: None,
            fec_recovered_frames: 0,
            dropped_frames: 0,
            total_completed_frames: 0,
        }
    }

    pub fn last_completed_frame_id(&self) -> u32 {
        self.last_completed_frame_id.unwrap_or(0)
    }

    /// Обробляє вхідний розшифрований відеошард.
    /// Повертає `(Option<ReassembledFrame>, need_idr_request)`.
    pub fn push_shard(
        &mut self,
        header: &UdpHeader,
        payload: &[u8],
        now: Instant,
    ) -> (Option<ReassembledFrame>, bool) {
        if header.data_shards == 0 || payload.len() < 4 {
            return (None, false);
        }
        let data_shards = header.data_shards as usize;
        let parity_shards = header.parity_shards as usize;
        let total = data_shards + parity_shards;
        let idx = header.shard_idx as usize;
        if idx >= total || total > 255 {
            return (None, false);
        }

        // Ігноруємо запізнілі шарди для вже завершених або відкинутих кадрів.
        if let Some(last) = self.last_completed_frame_id {
            if header.frame_id <= last {
                return (None, false);
            }
        }

        let mut need_idr = false;
        // Витісняємо занадто старі незавершені кадри, якщо надійшли новіші.
        while self.in_flight.len() >= MAX_IN_FLIGHT_FRAMES
            && !self.in_flight.contains_key(&header.frame_id)
        {
            if let Some((&oldest_id, _)) = self.in_flight.iter().next() {
                if oldest_id < header.frame_id {
                    self.in_flight.remove(&oldest_id);
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    need_idr |= self.can_request_idr(now);
                } else {
                    return (None, need_idr);
                }
            }
        }

        let entry = self
            .in_flight
            .entry(header.frame_id)
            .or_insert_with(|| PartialFrame {
                keyframe: header.has_flag(flags::KEYFRAME),
                data_shards,
                parity_shards,
                rs_shard_len: payload.len(),
                shards: vec![None; total],
                received_count: 0,
                missing_data: data_shards,
            });

        // Захист від некоректних/неконсистентних шардів.
        if entry.data_shards != data_shards
            || entry.parity_shards != parity_shards
            || entry.rs_shard_len != payload.len()
        {
            return (None, need_idr);
        }

        if entry.shards[idx].is_none() {
            entry.shards[idx] = Some(payload.to_vec());
            entry.received_count += 1;
            if idx < data_shards {
                entry.missing_data = entry.missing_data.saturating_sub(1);
            }
        }

        // Якщо зібрано достатньо шардів (>= data_shards) — відновлюємо кадр негайно!
        if entry.received_count >= entry.data_shards {
            let mut pf = self.in_flight.remove(&header.frame_id).unwrap();
            let recovered_with_fec = pf.missing_data > 0;
            if recovered_with_fec {
                let rs = match ReedSolomon::new(pf.data_shards, pf.parity_shards) {
                    Ok(r) => r,
                    Err(_) => {
                        self.dropped_frames = self.dropped_frames.saturating_add(1);
                        return (None, self.can_request_idr(now));
                    }
                };
                if rs.reconstruct(&mut pf.shards).is_err() {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return (None, self.can_request_idr(now));
                }
                self.fec_recovered_frames = self.fec_recovered_frames.saturating_add(1);
            }

            let first = match &pf.shards[0] {
                Some(s) if s.len() >= 4 => s,
                _ => {
                    self.dropped_frames = self.dropped_frames.saturating_add(1);
                    return (None, self.can_request_idr(now));
                }
            };
            let frame_len = u32::from_le_bytes([first[0], first[1], first[2], first[3]]) as usize;
            let max_possible = pf.data_shards * (pf.rs_shard_len - 4);
            if frame_len == 0 || frame_len > max_possible {
                self.dropped_frames = self.dropped_frames.saturating_add(1);
                return (None, self.can_request_idr(now));
            }

            let mut frame_data = Vec::with_capacity(frame_len);
            for i in 0..pf.data_shards {
                if let Some(shard) = &pf.shards[i] {
                    let remaining = frame_len - frame_data.len();
                    let take = remaining.min(shard.len() - 4);
                    frame_data.extend_from_slice(&shard[4..4 + take]);
                    if frame_data.len() == frame_len {
                        break;
                    }
                }
            }

            // Якщо ми пропустили попередні кадри, позначаємо їх як dropped і просимо IDR.
            if let Some(prev) = self.last_completed_frame_id {
                if header.frame_id > prev + 1 && !pf.keyframe {
                    let gap = header.frame_id - prev - 1;
                    self.dropped_frames = self.dropped_frames.saturating_add(gap);
                    need_idr |= self.can_request_idr(now);
                }
            }
            // Відкидаємо старі незавершені кадри з меншим id.
            let stale_keys: Vec<u32> = self
                .in_flight
                .keys()
                .copied()
                .filter(|&k| k < header.frame_id)
                .collect();
            for k in stale_keys {
                self.in_flight.remove(&k);
            }

            self.last_completed_frame_id = Some(header.frame_id);
            self.total_completed_frames += 1;
            return (
                Some(ReassembledFrame {
                    frame_id: header.frame_id,
                    keyframe: pf.keyframe,
                    recovered_with_fec,
                    data: frame_data,
                }),
                need_idr,
            );
        }

        (None, need_idr)
    }

    fn can_request_idr(&mut self, now: Instant) -> bool {
        match self.last_idr_request {
            Some(prev) if now.duration_since(prev) < IDR_REQUEST_COOLDOWN => false,
            _ => {
                self.last_idr_request = Some(now);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fec_recovers_missing_data_shards() {
        let mut p = VideoPacketizer::new(0x100, 20); // 20% parity
        let payload: Vec<u8> = (0..18_000).map(|i| (i % 251) as u8).collect();
        let (frame_id, shards) = p.packetize_frame(&payload, true).unwrap();
        let data_n = shards[0].header.data_shards as usize;
        let parity_n = shards[0].header.parity_shards as usize;
        assert!(parity_n >= 3);

        // Викидаємо `parity_n` data-шардів (включно з shard 0) і перемішуємо порядок.
        let mut rx = FrameReassembler::new();
        let now = Instant::now();
        let mut completed = None;
        for shard in shards.into_iter().skip(parity_n).rev() {
            let (frame, _need_idr) = rx.push_shard(&shard.header, &shard.payload, now);
            if frame.is_some() {
                completed = frame;
                break;
            }
        }

        let got = completed.expect("frame must be recovered via FEC");
        assert_eq!(got.frame_id, frame_id);
        assert!(got.keyframe);
        assert!(got.recovered_with_fec);
        assert_eq!(got.data, payload);
        assert_eq!(rx.fec_recovered_frames, 1);
        assert!(data_n > 10);
    }

    #[test]
    fn small_single_shard_frame_roundtrip_with_loss() {
        let mut p = VideoPacketizer::new(1, 15);
        let payload = b"\x00\x00\x00\x01\x67sps\x00\x00\x00\x01\x68pps".to_vec();
        let (_, shards) = p.packetize_frame(&payload, true).unwrap();
        assert_eq!(shards.len(), 2); // 1 data + 1 parity

        let mut rx = FrameReassembler::new();
        // Віддаємо ТІЛЬКИ parity-шард!
        let (frame, _) = rx.push_shard(&shards[1].header, &shards[1].payload, Instant::now());
        let got = frame.expect("parity shard alone should reconstruct 1-shard frame");
        assert_eq!(got.data, payload);
        assert!(got.recovered_with_fec);
    }
}
