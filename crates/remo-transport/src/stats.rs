/// Зріз телеметрії для оверлею на Android та адаптації FEC/бітрейту на хості.
#[derive(Clone, Copy, Debug, Default)]
pub struct StreamStatsSnapshot {
    pub rtt_us: u32,
    pub jitter_us: u32,
    pub loss_permille: u16,
    pub fec_recovered_frames: u32,
    pub dropped_frames: u32,
    pub fps: f32,
    pub bitrate_kbps: u32,
}

/// Оцінювач втрат пакетів (EWMA) для динамічного підлаштування надлишковості FEC.
#[derive(Clone, Debug)]
pub struct LossEstimator {
    ewma_loss: f32,
    min_fec_percent: u8,
    max_fec_percent: u8,
}

impl Default for LossEstimator {
    fn default() -> Self {
        Self::new(10, 35)
    }
}

impl LossEstimator {
    pub fn new(min_fec_percent: u8, max_fec_percent: u8) -> Self {
        Self {
            ewma_loss: 0.0,
            min_fec_percent,
            max_fec_percent,
        }
    }

    /// Оновлює оцінку за виміряним відсотком втрат у проміле (0..=1000).
    pub fn observe_loss_permille(&mut self, permille: u16) {
        let sample = (permille as f32 / 1000.0).clamp(0.0, 1.0);
        // Швидко реагуємо на погіршення (α = 0.4), плавно знижуємо при стабілізації (α = 0.1).
        let alpha = if sample > self.ewma_loss { 0.4 } else { 0.1 };
        self.ewma_loss = alpha * sample + (1.0 - alpha) * self.ewma_loss;
    }

    /// Рекомендований відсоток FEC-паритету: тримаємо запас ~2x від поточних втрат + 8% буфера.
    pub fn recommended_fec_percent(&self) -> u8 {
        let pct = (self.ewma_loss * 200.0 + 8.0).round() as u8;
        pct.clamp(self.min_fec_percent, self.max_fec_percent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fec_adapts_up_and_down() {
        let mut est = LossEstimator::new(10, 35);
        assert_eq!(est.recommended_fec_percent(), 10);
        for _ in 0..10 {
            est.observe_loss_permille(100); // 10% втрат
        }
        assert!(est.recommended_fec_percent() >= 25);
        for _ in 0..40 {
            est.observe_loss_permille(0);
        }
        assert_eq!(est.recommended_fec_percent(), 10);
    }
}
