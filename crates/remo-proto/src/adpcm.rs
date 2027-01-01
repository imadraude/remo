//! Надлегкий аудіокодек IMA-ADPCM (48 кГц stereo, стиснення 4:1 -> ~384 кбіт/с, нульова алгоритмічна затримка).
//! Працює без зовнішніх C-бібліотек на Windows, Android і Linux як базовий low-latency транспорт;
//! інтерфейс дозволяє замінити або доповнити Opus без зміни протоколу.

const INDEX_TABLE: [i8; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Clone, Copy, Debug, Default)]
struct ChannelState {
    predictor: i32,
    step_index: usize,
}

impl ChannelState {
    fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.step_index];
        let mut diff = sample as i32 - self.predictor;
        let mut code: u8 = 0;
        if diff < 0 {
            code = 8;
            diff = -diff;
        }
        let mut vpdiff = step >> 3;
        if diff >= step {
            code |= 4;
            diff -= step;
            vpdiff += step;
        }
        let s2 = step >> 1;
        if diff >= s2 {
            code |= 2;
            diff -= s2;
            vpdiff += s2;
        }
        if diff >= (step >> 2) {
            code |= 1;
            vpdiff += step >> 2;
        }
        if (code & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(i16::MIN as i32, i16::MAX as i32);
        let next_idx = self.step_index as i32 + INDEX_TABLE[code as usize] as i32;
        self.step_index = next_idx.clamp(0, 88) as usize;
        code
    }

    fn decode_nibble(&mut self, code: u8) -> i16 {
        let step = STEP_TABLE[self.step_index];
        let mut vpdiff = step >> 3;
        if (code & 4) != 0 {
            vpdiff += step;
        }
        if (code & 2) != 0 {
            vpdiff += step >> 1;
        }
        if (code & 1) != 0 {
            vpdiff += step >> 2;
        }
        if (code & 8) != 0 {
            self.predictor -= vpdiff;
        } else {
            self.predictor += vpdiff;
        }
        self.predictor = self.predictor.clamp(i16::MIN as i32, i16::MAX as i32);
        let next_idx = self.step_index as i32 + INDEX_TABLE[(code & 0x0F) as usize] as i32;
        self.step_index = next_idx.clamp(0, 88) as usize;
        self.predictor as i16
    }
}

/// Кодує один self-contained стерео-блок `i16` PCM (L, R, L, R...) у IMA-ADPCM.
/// Заголовок 8 байт містить стан обох каналів — втрата попереднього UDP-пакета не ламає наступні!
pub fn encode_stereo_block(pcm_interleaved: &[i16], out: &mut Vec<u8>) {
    let frames = pcm_interleaved.len() / 2;
    out.clear();
    out.reserve(8 + frames);
    if frames == 0 {
        return;
    }

    let mut left = ChannelState {
        predictor: pcm_interleaved[0] as i32,
        step_index: 0,
    };
    let mut right = ChannelState {
        predictor: pcm_interleaved[1] as i32,
        step_index: 0,
    };
    out.extend_from_slice(&(left.predictor as i16).to_le_bytes());
    out.push(left.step_index as u8);
    out.push(0);
    out.extend_from_slice(&(right.predictor as i16).to_le_bytes());
    out.push(right.step_index as u8);
    out.push(0);

    for chunk in pcm_interleaved[2..frames * 2].as_chunks::<2>().0 {
        let ln = left.encode_sample(chunk[0]);
        let rn = right.encode_sample(chunk[1]);
        out.push((rn << 4) | (ln & 0x0F));
    }
}

/// Декодує self-contained стерео-блок IMA-ADPCM назад у interleaved `i16` PCM.
pub fn decode_stereo_block(data: &[u8], out: &mut Vec<i16>) {
    out.clear();
    if data.len() < 8 {
        return;
    }
    let l_pred = i16::from_le_bytes([data[0], data[1]]);
    let l_idx = (data[2] as usize).min(88);
    let r_pred = i16::from_le_bytes([data[4], data[5]]);
    let r_idx = (data[6] as usize).min(88);

    let mut left = ChannelState {
        predictor: l_pred as i32,
        step_index: l_idx,
    };
    let mut right = ChannelState {
        predictor: r_pred as i32,
        step_index: r_idx,
    };

    out.reserve(2 + (data.len() - 8) * 2);
    out.push(l_pred);
    out.push(r_pred);
    for &b in &data[8..] {
        let l = left.decode_nibble(b & 0x0F);
        let r = right.decode_nibble(b >> 4);
        out.push(l);
        out.push(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adpcm_stereo_roundtrip_and_compression() {
        // 240 стерео-фреймів (5 мс при 48 кГц) = 960 байт PCM -> ~247 байт ADPCM!
        let mut pcm = Vec::with_capacity(480);
        for i in 0..240 {
            let t = i as f32 / 48_000.0;
            let l = ((t * 440.0 * std::f32::consts::TAU).sin() * 12000.0) as i16;
            let r = ((t * 660.0 * std::f32::consts::TAU).sin() * 10000.0) as i16;
            pcm.push(l);
            pcm.push(r);
        }
        let mut enc = Vec::new();
        encode_stereo_block(&pcm, &mut enc);
        assert!(enc.len() < pcm.len() * 2 / 3); // ~4:1

        let mut dec = Vec::new();
        decode_stereo_block(&enc, &mut dec);
        assert_eq!(dec.len(), pcm.len());
        // Перевіряємо SNR і максимальну похибку після початкової адаптації кроку (перші 20 семплів).
        let (sq_sig, sq_err) = pcm
            .iter()
            .zip(dec.iter())
            .fold((0.0f64, 0.0f64), |(s, e), (&a, &b)| {
                let af = a as f64;
                let df = af - b as f64;
                (s + af * af, e + df * df)
            });
        let snr_db = 10.0 * (sq_sig / sq_err.max(1.0)).log10();
        let steady_max_err = pcm[40..]
            .iter()
            .zip(dec[40..].iter())
            .map(|(a, b)| (*a as i32 - *b as i32).abs())
            .max()
            .unwrap();
        assert!(snr_db > 20.0, "ADPCM SNR too low: {snr_db:.2} dB");
        assert!(steady_max_err < 1200, "unexpected steady ADPCM error: {steady_max_err}");
    }
}
