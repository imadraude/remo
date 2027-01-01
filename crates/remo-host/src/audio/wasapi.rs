//! Захоплення системного звуку Windows через WASAPI Loopback (48 кГц stereo).

#[cfg(windows)]
mod imp {
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
    };

    pub struct WasapiLoopback {
        audio_client: IAudioClient,
        capture_client: IAudioCaptureClient,
        pub sample_rate: u32,
        pub channels: u16,
        bits_per_sample: u16,
        block_align: u16,
    }

    impl WasapiLoopback {
        pub fn start() -> windows::core::Result<Self> {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let enumerator: IMMDeviceEnumerator =
                    CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
                let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
                let audio_client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
                let mix_fmt: *mut WAVEFORMATEX = audio_client.GetMixFormat()?;
                let fmt = *mix_fmt;

                // Буфер 20 мс у 100-нс одиницях для мінімальної аудіозатримки.
                let buffer_duration_hns = 200_000i64;
                audio_client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK,
                    buffer_duration_hns,
                    0,
                    mix_fmt,
                    None,
                )?;
                CoTaskMemFree(Some(mix_fmt as *const std::ffi::c_void));

                let capture_client: IAudioCaptureClient = audio_client.GetService()?;
                audio_client.Start()?;

                Ok(Self {
                    audio_client,
                    capture_client,
                    sample_rate: fmt.nSamplesPerSec,
                    channels: fmt.nChannels,
                    bits_per_sample: fmt.wBitsPerSample,
                    block_align: fmt.nBlockAlign,
                })
            }
        }

        /// Зчитує доступні семпли та конвертує у interleaved `i16` PCM (stereo).
        pub fn read_pcm_i16(&self, out: &mut Vec<i16>) -> windows::core::Result<usize> {
            out.clear();
            unsafe {
                let mut next_len = self.capture_client.GetNextPacketSize()?;
                while next_len > 0 {
                    let mut data_ptr = std::ptr::null_mut();
                    let mut frames = 0u32;
                    let mut flags = 0u32;
                    self.capture_client
                        .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)?;

                    let sample_count = frames as usize * self.channels as usize;
                    if (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null() {
                        out.resize(out.len() + sample_count, 0);
                    } else if self.bits_per_sample == 32 {
                        let floats = std::slice::from_raw_parts(data_ptr as *const f32, sample_count);
                        out.reserve(sample_count);
                        for &s in floats {
                            out.push((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16);
                        }
                    } else if self.bits_per_sample == 16 {
                        let ints = std::slice::from_raw_parts(data_ptr as *const i16, sample_count);
                        out.extend_from_slice(ints);
                    } else {
                        let bytes = frames as usize * self.block_align as usize;
                        let _ = bytes;
                        out.resize(out.len() + sample_count, 0);
                    }

                    self.capture_client.ReleaseBuffer(frames)?;
                    next_len = self.capture_client.GetNextPacketSize()?;
                }
            }
            Ok(out.len())
        }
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
