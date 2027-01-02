//! Захоплення системного звуку Windows через WASAPI Loopback із приведенням до 48 кГц stereo `i16`.

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const TARGET_SAMPLE_RATE: f64 = 48_000.0;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
    const WAVE_FORMAT_PCM: u16 = 0x0001;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    // KSDATAFORMAT_SUBTYPE_IEEE_FLOAT = {00000003-0000-0010-8000-00aa00389b71}
    const SUBTYPE_IEEE_FLOAT_BYTES: [u8; 16] = [
        0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];
    // KSDATAFORMAT_SUBTYPE_PCM = {00000001-0000-0010-8000-00aa00389b71}
    const SUBTYPE_PCM_BYTES: [u8; 16] = [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ];

    #[derive(Clone, Copy, Debug)]
    enum SampleEncoding {
        Float32,
        Int32,
        Int24,
        Int16,
        Unknown,
    }

    struct ComGuard(bool);
    impl ComGuard {
        fn init_mta() -> Self {
            unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                // S_OK (0) або S_FALSE (1) вимагають парного CoUninitialize.
                Self(hr.0 == 0 || hr.0 == 1)
            }
        }
    }
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct EventHandleGuard(HANDLE);
    impl Drop for EventHandleGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.0.is_invalid() && !self.0.0.is_null() {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    pub struct WasapiLoopback {
        audio_client: IAudioClient,
        capture_client: IAudioCaptureClient,
        event_handle: Option<EventHandleGuard>,
        pub sample_rate: u32,
        pub channels: u16,
        encoding: SampleEncoding,
        block_align: u16,
        // Стан стрімінг-ресемплера до 48 кГц.
        resample_phase: f64,
        prev_frame: (f32, f32),
        has_prev: bool,
        stereo_scratch: Vec<(f32, f32)>,
        // Тримаємо останнім полем, щоб CoUninitialize викликався після звільнення COM-інтерфейсів.
        _com_guard: ComGuard,
    }

    impl WasapiLoopback {
        pub fn start() -> windows::core::Result<Self> {
            unsafe {
                let com_guard = ComGuard::init_mta();
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let mut audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let mix_fmt: *mut WAVEFORMATEX = audio_client.GetMixFormat()?;
                struct CoTaskMemGuard(*mut WAVEFORMATEX);
                impl Drop for CoTaskMemGuard {
                    fn drop(&mut self) {
                        unsafe {
                            if !self.0.is_null() {
                                CoTaskMemFree(Some(self.0 as *const std::ffi::c_void));
                            }
                        }
                    }
                }
                let _fmt_guard = CoTaskMemGuard(mix_fmt);
                let fmt = *mix_fmt;

                let encoding = detect_sample_encoding(mix_fmt, &fmt);

                // Буфер 20 мс у 100-нс одиницях для мінімальної аудіозатримки.
                // Пробуємо EVENTCALLBACK (Win10 1703+: нуль пробуджень у тиші), із fallback на свіжий IAudioClient для polling.
                let buffer_duration_hns = 200_000i64;
                let event_flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
                let mut event_handle: Option<EventHandleGuard> = None;
                let ev_init = CreateEventW(None, false, false, None).ok().and_then(|h| {
                    if h.is_invalid() || h.0.is_null() {
                        return None;
                    }
                    Some(EventHandleGuard(h))
                });
                let use_event = if let Some(ev) = ev_init {
                    if audio_client
                        .Initialize(
                            AUDCLNT_SHAREMODE_SHARED,
                            event_flags,
                            buffer_duration_hns,
                            0,
                            mix_fmt,
                            None,
                        )
                        .is_ok()
                        && audio_client.SetEventHandle(ev.0).is_ok()
                    {
                        event_handle = Some(ev);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !use_event {
                    // IAudioClient::Initialize не можна викликати повторно на тому самому інстансі
                    // (повертає AUDCLNT_E_ALREADY_INITIALIZED, якщо Initialize пройшов, а SetEventHandle — ні).
                    drop(audio_client);
                    audio_client = device.Activate(CLSCTX_ALL, None)?;
                    audio_client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_LOOPBACK,
                        buffer_duration_hns,
                        0,
                        mix_fmt,
                        None,
                    )?;
                }
                drop(_fmt_guard);

                let capture_client: IAudioCaptureClient = audio_client.GetService()?;
                audio_client.Start()?;

                Ok(Self {
                    audio_client,
                    capture_client,
                    event_handle,
                    sample_rate: fmt.nSamplesPerSec,
                    channels: fmt.nChannels,
                    encoding,
                    block_align: fmt.nBlockAlign,
                    resample_phase: 0.0,
                    prev_frame: (0.0, 0.0),
                    has_prev: false,
                    stereo_scratch: Vec::with_capacity(2048),
                    _com_guard: com_guard,
                })
            }
        }

        /// Чекає наступного аудіопакета (event-driven без polling у тиші, з fallback для старих ОС).
        pub fn wait_for_data(&self, timeout_ms: u32) {
            if let Some(ref ev) = self.event_handle {
                unsafe {
                    let _ = WaitForSingleObject(ev.0, timeout_ms);
                }
            } else {
                crate::sleep_high_res(std::time::Duration::from_millis(5));
            }
        }

        pub fn is_event_driven(&self) -> bool {
            self.event_handle.is_some()
        }

        /// Зчитує доступні семпли, виконує downmix у stereo та ресемплінг до 48 кГц `i16` PCM.
        pub fn read_pcm_i16(&mut self, out: &mut Vec<i16>) -> windows::core::Result<usize> {
            out.clear();
            self.stereo_scratch.clear();
            let ch = self.channels as usize;
            let stride = self.block_align as usize;
            let direct_48k = self.sample_rate == 48_000 || self.sample_rate == 0;

            unsafe {
                let mut next_len = self.capture_client.GetNextPacketSize()?;
                while next_len > 0 {
                    let mut data_ptr = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    self.capture_client
                        .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)?;

                    let frames_usize = frames as usize;
                    if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0
                        || data_ptr.is_null()
                        || ch == 0
                    {
                        if direct_48k {
                            out.resize(out.len() + frames_usize * 2, 0);
                        } else {
                            self.stereo_scratch
                                .resize(self.stereo_scratch.len() + frames_usize, (0.0, 0.0));
                        }
                    } else {
                        let raw = std::slice::from_raw_parts(
                            data_ptr as *const u8,
                            frames_usize * stride,
                        );
                        if direct_48k {
                            out.reserve(frames_usize * 2);
                            decode_frames(raw, frames_usize, ch, stride, self.encoding, |l, r| {
                                out.push((l.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
                                out.push((r.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
                            });
                        } else {
                            self.stereo_scratch.reserve(frames_usize);
                            decode_frames(raw, frames_usize, ch, stride, self.encoding, |l, r| {
                                self.stereo_scratch.push((l, r));
                            });
                        }
                    }

                    self.capture_client.ReleaseBuffer(frames)?;
                    next_len = self.capture_client.GetNextPacketSize()?;
                }
            }

            if direct_48k {
                return Ok(out.len());
            }

            if self.stereo_scratch.is_empty() {
                return Ok(0);
            }

            // Потокова лінійна інтерполяція з `self.sample_rate` у 48 000 Гц.
            let step = self.sample_rate as f64 / TARGET_SAMPLE_RATE;
            let src = &self.stereo_scratch;
            if !self.has_prev {
                self.prev_frame = src[0];
                self.has_prev = true;
                // Починаємо з індексу 1 (src[0]), щоб не дублювати перший семпл.
                self.resample_phase = 1.0;
            }
            let total_in = src.len();
            let est_out = ((total_in as f64 / step).ceil() as usize + 2) * 2;
            out.reserve(est_out);

            while self.resample_phase < total_in as f64 {
                let idx = self.resample_phase.floor() as isize;
                let frac = (self.resample_phase - idx as f64) as f32;
                let a = if idx <= 0 {
                    self.prev_frame
                } else {
                    src[(idx - 1) as usize]
                };
                let b = src[idx.clamp(0, total_in as isize - 1) as usize];
                let l = a.0 + (b.0 - a.0) * frac;
                let r = a.1 + (b.1 - a.1) * frac;
                out.push((l.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
                out.push((r.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
                self.resample_phase += step;
            }
            self.resample_phase -= total_in as f64;
            self.prev_frame = *src.last().unwrap();
            Ok(out.len())
        }
    }

    #[inline]
    fn decode_frames(
        raw: &[u8],
        frames: usize,
        ch: usize,
        stride: usize,
        encoding: SampleEncoding,
        mut emit: impl FnMut(f32, f32),
    ) {
        match encoding {
            SampleEncoding::Float32 => {
                for f in 0..frames {
                    let base = f * stride;
                    let (l, r) = super::downmix_frame_to_stereo(ch, |c| {
                        let off = base + c * 4;
                        if off + 4 <= raw.len() {
                            f32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
                        } else {
                            0.0
                        }
                    });
                    emit(l, r);
                }
            }
            SampleEncoding::Int32 => {
                const INV: f32 = 1.0 / i32::MAX as f32;
                for f in 0..frames {
                    let base = f * stride;
                    let (l, r) = super::downmix_frame_to_stereo(ch, |c| {
                        let off = base + c * 4;
                        if off + 4 <= raw.len() {
                            i32::from_le_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]])
                                as f32
                                * INV
                        } else {
                            0.0
                        }
                    });
                    emit(l, r);
                }
            }
            SampleEncoding::Int24 => {
                const INV: f32 = 1.0 / 8_388_607.0;
                for f in 0..frames {
                    let base = f * stride;
                    let (l, r) = super::downmix_frame_to_stereo(ch, |c| {
                        let off = base + c * 3;
                        if off + 3 <= raw.len() {
                            let val = ((raw[off + 2] as i8 as i32) << 16)
                                | ((raw[off + 1] as i32) << 8)
                                | raw[off] as i32;
                            val as f32 * INV
                        } else {
                            0.0
                        }
                    });
                    emit(l, r);
                }
            }
            SampleEncoding::Int16 => {
                const INV: f32 = 1.0 / i16::MAX as f32;
                for f in 0..frames {
                    let base = f * stride;
                    let (l, r) = super::downmix_frame_to_stereo(ch, |c| {
                        let off = base + c * 2;
                        if off + 2 <= raw.len() {
                            i16::from_le_bytes([raw[off], raw[off + 1]]) as f32 * INV
                        } else {
                            0.0
                        }
                    });
                    emit(l, r);
                }
            }
            SampleEncoding::Unknown => {
                for _ in 0..frames {
                    emit(0.0, 0.0);
                }
            }
        }
    }

    unsafe fn detect_sample_encoding(
        mix_fmt: *const WAVEFORMATEX,
        fmt: &WAVEFORMATEX,
    ) -> SampleEncoding {
        let tag = fmt.wFormatTag;
        let bits = fmt.wBitsPerSample;
        if tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
            return SampleEncoding::Float32;
        }
        if tag == WAVE_FORMAT_PCM {
            return match bits {
                16 => SampleEncoding::Int16,
                24 => SampleEncoding::Int24,
                32 => SampleEncoding::Int32,
                _ => SampleEncoding::Unknown,
            };
        }
        if tag == WAVE_FORMAT_EXTENSIBLE && fmt.cbSize >= 22 {
            // SubFormat GUID у WAVEFORMATEXTENSIBLE знаходиться за зміщенням 24 байти (після 18B WAVEFORMATEX + 6B).
            let raw = std::slice::from_raw_parts(mix_fmt as *const u8, 40);
            let subtype = &raw[24..40];
            if subtype == SUBTYPE_IEEE_FLOAT_BYTES && bits == 32 {
                return SampleEncoding::Float32;
            }
            if subtype == SUBTYPE_PCM_BYTES {
                return match bits {
                    16 => SampleEncoding::Int16,
                    24 => SampleEncoding::Int24,
                    32 => SampleEncoding::Int32,
                    _ => SampleEncoding::Unknown,
                };
            }
        }
        SampleEncoding::Unknown
    }

    impl Drop for WasapiLoopback {
        fn drop(&mut self) {
            unsafe {
                let _ = self.audio_client.Stop();
            }
        }
    }
}

#[cfg(windows)]
pub use imp::WasapiLoopback;

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn downmix_frame_to_stereo(ch: usize, sample_at: impl Fn(usize) -> f32) -> (f32, f32) {
    match ch {
        0 => (0.0, 0.0),
        1 => {
            let m = sample_at(0);
            (m, m)
        }
        2 => (sample_at(0), sample_at(1)),
        // Quad (4.0): [FL, FR, BL, BR] — без фантомного center у ch2 та втрати ch3.
        4 => {
            let fl = sample_at(0);
            let fr = sample_at(1);
            let bl = sample_at(2) * 0.707;
            let br = sample_at(3) * 0.707;
            ((fl + bl) * 0.58, (fr + br) * 0.58)
        }
        n => {
            // Нормалізований downmix 3.0 / 5.1 / 7.1 (захист від кліпінгу на піках).
            let fl = sample_at(0);
            let fr = sample_at(1);
            let fc = if n > 2 { sample_at(2) * 0.707 } else { 0.0 };
            let bl = if n > 4 { sample_at(4) * 0.5 } else { 0.0 };
            let br = if n > 5 { sample_at(5) * 0.5 } else { 0.0 };
            let sl = if n > 6 { sample_at(6) * 0.5 } else { 0.0 };
            let sr = if n > 7 { sample_at(7) * 0.5 } else { 0.0 };
            let gain = 0.5;
            ((fl + fc + bl + sl) * gain, (fr + fc + br + sr) * gain)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quad_downmix_maps_rear_left_and_rear_right_independently() {
        let only_bl = [0.0f32, 0.0, 1.0, 0.0];
        let (l, r) = downmix_frame_to_stereo(4, |i| only_bl[i]);
        assert!(l > 0.3 && r == 0.0, "BL leaked to right: l={l}, r={r}");

        let only_br = [0.0f32, 0.0, 0.0, 1.0];
        let (l, r) = downmix_frame_to_stereo(4, |i| only_br[i]);
        assert!(l == 0.0 && r > 0.3, "BR ignored or leaked: l={l}, r={r}");
    }

    #[cfg(windows)]
    #[test]
    fn wasapi_loopback_starts_and_reads_without_error() {
        let mut lb = match WasapiLoopback::start() {
            Ok(l) => l,
            Err(e) => {
                // Headless CI or VM without an active audio render endpoint.
                eprintln!("skipping live WASAPI test (no audio endpoint): {e}");
                return;
            }
        };
        assert!(lb.sample_rate > 0);
        assert!(lb.channels > 0);
        eprintln!(
            "WASAPI live: sample_rate={} channels={} event_driven={}",
            lb.sample_rate,
            lb.channels,
            lb.is_event_driven()
        );
        lb.wait_for_data(50);
        let mut pcm = Vec::new();
        lb.read_pcm_i16(&mut pcm).expect("read_pcm_i16 must succeed");
    }
}
