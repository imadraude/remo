use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use remo_proto::udp::{flags, ChannelType, UdpHeader, MAX_SHARD_PAYLOAD_BYTES};
use reed_solomon_erasure::galois_8::ReedSolomon;
use thiserror::Error;

const MAX_ENCODER_RS_CACHE: usize = 64;
const MAX_DECODER_RS_CACHE: usize = 32;

struct RsCache {
    entries: Vec<((usize, usize), ReedSolomon)>,
    max_entries: usize,
}

impl RsCache {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: Vec::with_capacity(max_entries.min(16)),
            max_entries,
        }
    }

    fn get_or_insert(
        &mut self,
        data_shards: usize,
        parity_shards: usize,
    ) -> Result<&ReedSolomon, reed_solomon_erasure::Error> {
        let key = (data_shards, parity_shards);
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            // Move-to-front keeps hot P-frame / IDR configurations at index 0..3.
            if pos > 0 {
                self.entries[..=pos].rotate_right(1);
            }
            return Ok(&self.entries[0].1);
        }
        let rs = ReedSolomon::new(data_shards, parity_shards)?;
        if self.entries.len() >= self.max_entries {
            self.entries.pop();
        }
        self.entries.insert(0, (key, rs));
        Ok(&self.entries[0].1)
    }
}

/// Вирівняний розмір шарда для швидкого кодування/відновлення RS.
/// Залишаємо 4 байти на заголовок довжини блоку всередині `payload` або
/// передаємо рівні шарди безпосередньо до `MAX_SHARD_PAYLOAD_BYTES`.
pub const DATA_SHARD_BYTES: usize = MAX_SHARD_PAYLOAD_BYTES - 4; // 1156 байт корисних даних на шард
pub const MAX_DATA_SHARDS_PER_FRAME: usize = 200; // ~231 КБ на один RS-блок
pub const MAX_BLOCKS_PER_FRAME: usize = 16; // до 16 RS-блоків = ~3.7 МБ на великий IDR-кадр
pub const MAX_BLOCK_BYTES: usize = MAX_DATA_SHARDS_PER_FRAME * DATA_SHARD_BYTES;
pub const MAX_PARITY_SHARDS: usize = 50;
pub const MAX_IN_FLIGHT_FRAMES: usize = 4;
pub const IDR_REQUEST_COOLDOWN: Duration = Duration::from_millis(100);

#[inline]
fn is_newer_frame(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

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
    rs_cache: RsCache,
    shard_buf: Vec<u8>,
}

impl VideoPacketizer {
    pub fn new(session_id: u32, initial_fec_percent: u8) -> Self {
        Self {
            session_id,
            next_packet_seq: 1,
            next_frame_id: 1,
            fec_percent: initial_fec_percent.clamp(5, 50),
            rs_cache: RsCache::new(MAX_ENCODER_RS_CACHE),
            shard_buf: Vec::new(),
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
        let calc = (data_shards * pct).div_ceil(100);
        let max_allowed = (255 - data_shards).min(MAX_PARITY_SHARDS);
        calc.max(1).min(max_allowed)
    }

    /// Нарізає Annex-B відеокадр на один або кілька (до 16) Reed-Solomon FEC-блоків,
    /// повторно використовуючи кеш матриць Vandermonde та плоский буфер шардів,
    /// і передає кожен шард у `on_shard` без проміжних `Vec<u8>` алокацій.
    pub fn packetize_frame_with<F>(
        &mut self,
        frame_bytes: &[u8],
        keyframe: bool,
        mut on_shard: F,
    ) -> Result<(u32, usize), FecError>
    where
        F: FnMut(&UdpHeader, &[u8]),
    {
        if frame_bytes.is_empty() {
            return Err(FecError::EmptyFrame);
        }
        let max_bytes = MAX_BLOCKS_PER_FRAME * MAX_BLOCK_BYTES;
        if frame_bytes.len() > max_bytes {
            return Err(FecError::FrameTooLarge(frame_bytes.len()));
        }

        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.wrapping_add(1);

        let block_count = frame_bytes.len().div_ceil(MAX_BLOCK_BYTES);
        let mut total_emitted = 0usize;

        for (block_idx, block_bytes) in frame_bytes.chunks(MAX_BLOCK_BYTES).enumerate() {
            let data_shards = block_bytes.len().div_ceil(DATA_SHARD_BYTES);
            let parity_shards = self.parity_count_for(data_shards);
            let total_shards = data_shards + parity_shards;
            total_emitted += total_shards;

            // Внутрішній розмір шарда: 4-байтний заголовок `block_len` + рівний зріз даних.
            let inner_shard_len = if data_shards == 1 {
                block_bytes.len()
            } else {
                DATA_SHARD_BYTES
            };
            let rs_shard_len = 4 + inner_shard_len;
            let block_len_bytes = (block_bytes.len() as u32).to_le_bytes();
            let total_buf_bytes = total_shards * rs_shard_len;

            if self.shard_buf.len() < total_buf_bytes {
                self.shard_buf.resize(total_buf_bytes, 0);
            }
            let buf = &mut self.shard_buf[..total_buf_bytes];

            for i in 0..data_shards {
                let start = i * inner_shard_len;
                let end = (start + inner_shard_len).min(block_bytes.len());
                let copy_len = end - start;
                let dst = &mut buf[i * rs_shard_len..(i + 1) * rs_shard_len];
                dst[0..4].copy_from_slice(&block_len_bytes);
                dst[4..4 + copy_len].copy_from_slice(&block_bytes[start..end]);
                if 4 + copy_len < rs_shard_len {
                    dst[4 + copy_len..].fill(0);
                }
            }
            buf[data_shards * rs_shard_len..].fill(0);

            {
                let mut shard_slices: Vec<&mut [u8]> = buf.chunks_exact_mut(rs_shard_len).collect();
                let rs = self.rs_cache.get_or_insert(data_shards, parity_shards)?;
                rs.encode(&mut shard_slices)?;
            }

            let is_last_block = block_idx + 1 == block_count;
            for idx in 0..total_shards {
                let payload = &buf[idx * rs_shard_len..(idx + 1) * rs_shard_len];
                let mut fl = 0u8;
                if keyframe {
                    fl |= flags::KEYFRAME;
                }
                if idx >= data_shards {
                    fl |= flags::FEC_PARITY;
                }
                if is_last_block && idx + 1 == total_shards {
                    fl |= flags::END_OF_FRAME;
                }
                let seq = self.next_packet_seq;
                self.next_packet_seq = self.next_packet_seq.wrapping_add(1);
                let header = UdpHeader::new(
                    ChannelType::Video,
                    fl,
                    self.session_id,
                    seq,
                    frame_id,
                    idx as u8,
                    data_shards as u8,
                    parity_shards as u8,
                    payload.len() as u16,
                )
                .with_block(block_idx as u8, block_count as u8);
                on_shard(&header, payload);
            }
        }

        Ok((frame_id, total_emitted))
    }

    /// Нарізає Annex-B відеокадр на один або кілька (до 16) Reed-Solomon FEC-блоків.
    /// Звичайні кадри ≤ 231 КБ кодуються в один блок (`block_count = 1`),
    /// великі 1080p/1440p/4K IDR-кадри автоматично діляться на кілька блоків до ~3.7 МБ.
    pub fn packetize_frame(
        &mut self,
        frame_bytes: &[u8],
        keyframe: bool,
    ) -> Result<(u32, Vec<EncodedShard>), FecError> {
        let mut out = Vec::new();
        let (frame_id, _) = self.packetize_frame_with(frame_bytes, keyframe, |header, payload| {
            out.push(EncodedShard {
                header: *header,
                payload: payload.to_vec(),
            });
        })?;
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

enum PartialBlock {
    InProgress {
        data_shards: usize,
        parity_shards: usize,
        rs_shard_len: usize,
        shards: Vec<Option<Vec<u8>>>,
        received_count: usize,
        missing_data: usize,
    },
    Complete {
        data: Vec<u8>,
        recovered_with_fec: bool,
    },
    Failed,
}

struct PartialFrame {
    keyframe: bool,
    block_count: usize,
    blocks: BTreeMap<u8, PartialBlock>,
    completed_blocks: usize,
}

/// Збирач відеокадрів із переупорядкуванням, multi-block підтримкою і відновленням втрат через Reed-Solomon.
pub struct FrameReassembler {
    in_flight: BTreeMap<u32, PartialFrame>,
    last_completed_frame_id: Option<u32>,
    /// Верхня межа `frame_id`, для якої вже пораховані пропуски (уникає подвійного підрахунку).
    last_accounted_frame_id: Option<u32>,
    failed_frames: std::collections::VecDeque<u32>,
    last_idr_request: Option<Instant>,
    pub fec_recovered_frames: u32,
    pub dropped_frames: u32,
    pub total_completed_frames: u64,
    rs_cache: RsCache,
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
            last_accounted_frame_id: None,
            failed_frames: std::collections::VecDeque::with_capacity(16),
            last_idr_request: None,
            fec_recovered_frames: 0,
            dropped_frames: 0,
            total_completed_frames: 0,
            rs_cache: RsCache::new(MAX_DECODER_RS_CACHE),
        }
    }

    fn mark_failed(&mut self, frame_id: u32) {
        if self.failed_frames.len() >= 16 {
            self.failed_frames.pop_front();
        }
        self.failed_frames.push_back(frame_id);
    }

    pub fn last_completed_frame_id(&self) -> u32 {
        self.last_completed_frame_id.unwrap_or(0)
    }

    fn account_dropped_up_to(&mut self, target_id: u32, include_target: bool) -> u32 {
        let mut newly_dropped = 0u32;
        if let Some(prev) = self.last_accounted_frame_id {
            if is_newer_frame(target_id, prev) {
                let diff = target_id.wrapping_sub(prev);
                newly_dropped = if include_target {
                    diff
                } else {
                    diff.saturating_sub(1)
                };
                self.dropped_frames = self.dropped_frames.saturating_add(newly_dropped);
                self.last_accounted_frame_id = Some(target_id);
            }
        } else {
            if include_target {
                self.dropped_frames = self.dropped_frames.saturating_add(1);
                newly_dropped = 1;
            }
            self.last_accounted_frame_id = Some(target_id);
        }
        newly_dropped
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
        let block_count = header.block_count as usize;
        let block_idx = header.block_idx;
        if idx >= total || total > 255 || block_count == 0 || block_count > MAX_BLOCKS_PER_FRAME || block_idx as usize >= block_count {
            return (None, false);
        }

        // Ігноруємо запізнілі шарди для вже завершених, відкинутих або провалених кадрів.
        if let Some(last) = self.last_completed_frame_id {
            if !is_newer_frame(header.frame_id, last) {
                return (None, false);
            }
        }
        if self.failed_frames.contains(&header.frame_id) {
            return (None, false);
        }

        let mut need_idr = false;
        // Витісняємо занадто старі незавершені кадри, якщо надійшли новіші.
        while self.in_flight.len() >= MAX_IN_FLIGHT_FRAMES
            && !self.in_flight.contains_key(&header.frame_id)
        {
            let Some(oldest_id) = self
                .in_flight
                .keys()
                .copied()
                .min_by(|&a, &b| (a.wrapping_sub(b) as i32).cmp(&0))
            else {
                break;
            };
            if is_newer_frame(header.frame_id, oldest_id) {
                self.in_flight.remove(&oldest_id);
                self.mark_failed(oldest_id);
                self.account_dropped_up_to(oldest_id, true);
                need_idr |= self.can_request_idr(now);
            } else {
                return (None, need_idr);
            }
        }

        let entry = self
            .in_flight
            .entry(header.frame_id)
            .or_insert_with(|| PartialFrame {
                keyframe: header.has_flag(flags::KEYFRAME),
                block_count,
                blocks: BTreeMap::new(),
                completed_blocks: 0,
            });

        if entry.block_count != block_count {
            return (None, need_idr);
        }

        let block = entry
            .blocks
            .entry(block_idx)
            .or_insert_with(|| PartialBlock::InProgress {
                data_shards,
                parity_shards,
                rs_shard_len: payload.len(),
                shards: vec![None; total],
                received_count: 0,
                missing_data: data_shards,
            });

        let mut block_failed = false;
        let mut newly_completed_block = None;

        if let PartialBlock::InProgress {
            data_shards: b_data,
            parity_shards: b_parity,
            rs_shard_len: b_len,
            shards,
            received_count,
            missing_data,
        } = block
        {
            if *b_data != data_shards || *b_parity != parity_shards || *b_len != payload.len() {
                return (None, need_idr);
            }
            if shards[idx].is_none() {
                shards[idx] = Some(payload.to_vec());
                *received_count += 1;
                if idx < data_shards {
                    *missing_data = missing_data.saturating_sub(1);
                }
            }
            if *received_count >= *b_data {
                let recovered_with_fec = *missing_data > 0;
                if recovered_with_fec {
                    match self
                        .rs_cache
                        .get_or_insert(*b_data, *b_parity)
                        .and_then(|rs| rs.reconstruct(shards))
                    {
                        Ok(()) => {}
                        Err(_) => block_failed = true,
                    }
                }
                if !block_failed {
                    let first = shards[0].as_deref();
                    if let Some(f) = first.filter(|s| s.len() >= 4) {
                        let block_len = u32::from_le_bytes([f[0], f[1], f[2], f[3]]) as usize;
                        let max_possible = *b_data * (*b_len - 4);
                        if block_len == 0 || block_len > max_possible {
                            block_failed = true;
                        } else {
                            let mut block_data = Vec::with_capacity(block_len);
                            for shard in shards.iter().take(*b_data).flatten() {
                                let remaining = block_len - block_data.len();
                                let take = remaining.min(shard.len() - 4);
                                block_data.extend_from_slice(&shard[4..4 + take]);
                                if block_data.len() == block_len {
                                    break;
                                }
                            }
                            newly_completed_block = Some((block_data, recovered_with_fec));
                        }
                    } else {
                        block_failed = true;
                    }
                }
            }
        }

        if block_failed {
            *block = PartialBlock::Failed;
            self.in_flight.remove(&header.frame_id);
            self.mark_failed(header.frame_id);
            self.account_dropped_up_to(header.frame_id, true);
            return (None, self.can_request_idr(now));
        }

        if let Some((data, recovered_with_fec)) = newly_completed_block {
            *block = PartialBlock::Complete {
                data,
                recovered_with_fec,
            };
            entry.completed_blocks += 1;
        }

        if entry.completed_blocks == entry.block_count {
            let pf = self.in_flight.remove(&header.frame_id).unwrap();
            let mut frame_data = Vec::new();
            let mut recovered_any = false;
            for b_idx in 0..pf.block_count as u8 {
                match pf.blocks.get(&b_idx) {
                    Some(PartialBlock::Complete {
                        data,
                        recovered_with_fec,
                    }) => {
                        frame_data.extend_from_slice(data);
                        recovered_any |= *recovered_with_fec;
                    }
                    _ => {
                        self.account_dropped_up_to(header.frame_id, true);
                        return (None, self.can_request_idr(now));
                    }
                }
            }
            if recovered_any {
                self.fec_recovered_frames = self.fec_recovered_frames.saturating_add(1);
            }

            if !pf.keyframe {
                let gaps = self.account_dropped_up_to(header.frame_id, false);
                if gaps > 0 {
                    need_idr |= self.can_request_idr(now);
                }
            } else {
                // Для keyframe оновлюємо watermark без хибного IDR-запиту.
                self.account_dropped_up_to(header.frame_id, false);
            }

            // Відкидаємо старі незавершені кадри з меншим id.
            let stale_keys: Vec<u32> = self
                .in_flight
                .keys()
                .copied()
                .filter(|&k| !is_newer_frame(k, header.frame_id))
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
                    recovered_with_fec: recovered_any,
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

    #[test]
    fn multi_block_large_idr_roundtrip_with_loss() {
        let mut p = VideoPacketizer::new(7, 15);
        // 500 КБ > старого ліміту 231 КБ (розбивається на 3 RS-блоки).
        let payload: Vec<u8> = (0..500_000).map(|i| ((i * 17 + 3) % 251) as u8).collect();
        let (frame_id, shards) = p.packetize_frame(&payload, true).unwrap();
        assert_eq!(shards[0].header.block_count, 3);

        let mut rx = FrameReassembler::new();
        let now = Instant::now();
        let mut completed = None;
        // Викидаємо по 2 перших data-шарди в кожному блоці.
        for s in shards {
            if s.header.shard_idx < 2 {
                continue;
            }
            let (frame, _) = rx.push_shard(&s.header, &s.payload, now);
            if frame.is_some() {
                completed = frame;
            }
        }
        let got = completed.expect("multi-block IDR must reassemble with FEC");
        assert_eq!(got.frame_id, frame_id);
        assert!(got.keyframe);
        assert!(got.recovered_with_fec);
        assert_eq!(got.data, payload);
    }

    #[test]
    fn dropped_frames_not_double_counted_on_eviction() {
        let mut p = VideoPacketizer::new(1, 15);
        let mut rx = FrameReassembler::new();
        let now = Instant::now();
        let small = vec![1u8; 2000]; // 2 data + 1 parity

        let (_, s1) = p.packetize_frame(&small, true).unwrap();
        assert!(rx.push_shard(&s1[0].header, &s1[0].payload, now).0.is_none());
        assert!(rx.push_shard(&s1[1].header, &s1[1].payload, now).0.is_some());

        // Кадри 2..=5 залишаються неповними (лише 1 шард з 2) -> кадр 2 витісниться при приході 6.
        for _ in 2..=5 {
            let (_, s) = p.packetize_frame(&small, false).unwrap();
            rx.push_shard(&s[0].header, &s[0].payload, now);
        }
        let (_, s6) = p.packetize_frame(&small, false).unwrap();
        assert!(rx.push_shard(&s6[0].header, &s6[0].payload, now).0.is_none());
        assert!(rx.push_shard(&s6[1].header, &s6[1].payload, now).0.is_some());
        // Пропущені рівно 4 кадри: 2, 3, 4, 5 (без подвійного обліку кадру 2).
        assert_eq!(rx.dropped_frames, 4);
    }

    #[test]
    fn watermark_does_not_regress_or_double_count_after_failed_newer_frame() {
        let mut p = VideoPacketizer::new(1, 15);
        let mut rx = FrameReassembler::new();
        let now = Instant::now();
        let small = vec![7u8; 2000]; // 2 data + 1 parity

        // Frame 1 completes -> watermark = 1, dropped = 0.
        let (_, s1) = p.packetize_frame(&small, true).unwrap();
        assert!(rx.push_shard(&s1[0].header, &s1[0].payload, now).0.is_none());
        assert!(rx.push_shard(&s1[1].header, &s1[1].payload, now).0.is_some());

        // Frame 2 arrives partially.
        let (_, s2) = p.packetize_frame(&small, false).unwrap();
        assert!(rx.push_shard(&s2[0].header, &s2[0].payload, now).0.is_none());

        // Frame 3 arrives with a corrupted block_len (all 0 bytes in length header) -> block_failed!
        let (_, mut s3) = p.packetize_frame(&small, false).unwrap();
        s3[0].payload[0..4].fill(0);
        s3[1].payload[0..4].fill(0);
        assert!(rx.push_shard(&s3[0].header, &s3[0].payload, now).0.is_none());
        assert!(rx.push_shard(&s3[1].header, &s3[1].payload, now).0.is_none());
        // Watermark is now 3, dropped = 2 (frames 2 and 3).
        assert_eq!(rx.dropped_frames, 2);

        // Now frame 2 completes late (before frame 4 arrives). Must NOT regress watermark 3 -> 2.
        assert!(rx.push_shard(&s2[1].header, &s2[1].payload, now).0.is_some());
        assert_eq!(rx.dropped_frames, 2);

        // Now frame 4 completes -> frame 3 was ALREADY accounted for, so dropped must stay 2!
        let (_, s4) = p.packetize_frame(&small, false).unwrap();
        assert!(rx.push_shard(&s4[0].header, &s4[0].payload, now).0.is_none());
        assert!(rx.push_shard(&s4[1].header, &s4[1].payload, now).0.is_some());
        assert_eq!(rx.dropped_frames, 2);
    }

    #[test]
    fn rs_cache_evicts_and_flat_buffer_has_no_stale_bytes() {
        let mut p = VideoPacketizer::new(9, 15);
        let mut rx = FrameReassembler::new();
        let now = Instant::now();

        // Populate more than MAX_ENCODER_RS_CACHE distinct (data_shards, parity_shards) entries
        // and shrink/grow frame sizes repeatedly to verify zero stale padding and bounded cache.
        for data_n in 1..=(MAX_ENCODER_RS_CACHE + 10) {
            let len = data_n * DATA_SHARD_BYTES - 17;
            let fill = ((data_n * 37) % 251) as u8;
            let payload: Vec<u8> = (0..len).map(|i| fill.wrapping_add((i % 29) as u8)).collect();
            let mut emitted = Vec::new();
            let (fid, count) = p
                .packetize_frame_with(&payload, data_n == 1, |h, s| {
                    emitted.push((*h, s.to_vec()));
                })
                .unwrap();
            assert_eq!(count, emitted.len());
            assert!(p.rs_cache.entries.len() <= MAX_ENCODER_RS_CACHE);
            // Drop shard 0 so RS reconstruction exercises cached decoder matrix too.
            let mut got = None;
            for (h, s) in emitted.into_iter().skip(1) {
                if let (Some(f), _) = rx.push_shard(&h, &s, now) {
                    got = Some(f);
                }
            }
            let frame = got.expect("frame must reconstruct with FEC");
            assert_eq!(frame.frame_id, fid);
            assert_eq!(frame.data, payload);
        }
        assert!(rx.rs_cache.entries.len() <= MAX_DECODER_RS_CACHE);

        // Large frame followed by tiny 1-shard frame with unaligned tail must not leak bytes.
        let tiny = vec![0xA5u8; 7];
        let (fid_tiny, shards) = p.packetize_frame(&tiny, false).unwrap();
        let (recovered, _) = rx.push_shard(&shards[1].header, &shards[1].payload, now);
        let recovered = recovered.expect("tiny parity-only frame must recover");
        assert_eq!(recovered.frame_id, fid_tiny);
        assert_eq!(recovered.data, tiny);
    }
}
