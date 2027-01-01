//! Універсальний zero-copy апаратний відеоенкодер Windows Media Foundation Async MFT.
//! Автоматично використовує NVENC (NVIDIA), AMF (AMD) та QSV (Intel) без сторонніх C SDK.

use remo_proto::codec::VideoCodec;

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use windows::core::{Interface, GUID};
    use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
    use windows::Win32::Media::MediaFoundation::{
        IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer, IMFMediaEventGenerator,
        IMFMediaType, IMFSample, IMFTransform, MFCreateDXGIDeviceManager,
        MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateSample, MFStartup,
        MFTEnumEx, MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC,
        MFVideoFormat_NV12, MFVideoInterlace_Progressive, MF_API_VERSION,
        MF_E_TRANSFORM_NEED_MORE_INPUT, MF_MT_AVG_BITRATE,
        MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
        MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
        MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER,
        MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
        MFT_REGISTER_TYPE_INFO, METransformHaveOutput, METransformNeedInput,
        MFMediaType_Video, MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS,
    };
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_UI4};

    // GUID-и ICodecAPI для низьколатентного стрімінгу без B-frames.
    const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
        GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
    const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
        GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
    const CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
        GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
    const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
        GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
    const CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE: GUID =
        GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
    const CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE: GUID =
        GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
    const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: GUID =
        GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
    // eAVEncCommonRateControlMode_CBR = 0
    const RATE_CONTROL_CBR: u32 = 0;

    fn codec_subtype(codec: VideoCodec) -> GUID {
        match codec {
            VideoCodec::Av1 => MFVideoFormat_AV1,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
            VideoCodec::H264 => MFVideoFormat_H264,
        }
    }

    /// Перевіряє, які апаратні відеоенкодери (AV1, HEVC, H.264) доступні на цьому Windows ПК.
    pub fn probe_mf_hw_encoders() -> Vec<VideoCodec> {
        let mut available = Vec::new();
        unsafe {
            let _ = MFStartup(MF_VERSION, 0);
            for codec in VideoCodec::PRIORITY_ORDER {
                let output_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: codec_subtype(codec),
                };
                let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
                let res = MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(&output_info),
                    &mut activates,
                    &mut count,
                );
                if res.is_ok() && count > 0 {
                    available.push(codec);
                }
                if !activates.is_null() {
                    let slice = std::slice::from_raw_parts_mut(activates, count as usize);
                    for item in slice {
                        drop(item.take());
                    }
                    CoTaskMemFree(Some(activates as *const c_void));
                }
            }
        }
        available
    }

    pub struct MftHardwareEncoder {
        transform: IMFTransform,
        event_gen: IMFMediaEventGenerator,
        codec_api: Option<windows::Win32::Media::MediaFoundation::ICodecAPI>,
        _dxgi_manager: IMFDXGIDeviceManager,
        output_provides_samples: bool,
        frame_duration_hns: i64,
        pub codec: VideoCodec,
        pub width: u32,
        pub height: u32,
        pub fps: u32,
    }

    impl MftHardwareEncoder {
        pub fn new(
            d3d_device: &ID3D11Device,
            codec: VideoCodec,
            width: u32,
            height: u32,
            fps: u32,
            bitrate_kbps: u32,
        ) -> windows::core::Result<Self> {
            unsafe {
                let _ = MFStartup(MF_API_VERSION, 0);

                let output_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: codec_subtype(codec),
                };
                let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
                MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(&output_info),
                    &mut activates,
                    &mut count,
                )?;
                if count == 0 || activates.is_null() {
                    return Err(windows::core::Error::from_win32());
                }

                let slice = std::slice::from_raw_parts_mut(activates, count as usize);
                let activate = slice[0].take().unwrap();
                for item in slice.iter_mut().skip(1) {
                    drop(item.take());
                }
                CoTaskMemFree(Some(activates as *const c_void));

                let transform: IMFTransform = activate.ActivateObject()?;

                // Розблокуємо Async MFT.
                if let Ok(attrs) = transform.GetAttributes() {
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                }

                // Прив'язуємо D3D11 device для zero-copy VRAM входу.
                let mut reset_token = 0u32;
                let mut dxgi_manager = None;
                MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)?;
                let dxgi_manager = dxgi_manager.unwrap();
                dxgi_manager.ResetDevice(d3d_device, reset_token)?;
                transform.ProcessMessage(
                    MFT_MESSAGE_SET_D3D_MANAGER,
                    dxgi_manager.as_raw() as usize,
                )?;

                // Налаштовуємо ICodecAPI: low latency, CBR, без B-frames, швидкість.
                let codec_api = transform
                    .cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
                    .ok();
                if let Some(api) = &codec_api {
                    let _ = set_codec_bool(api, &CODECAPI_AV_LOW_LATENCY_MODE, true);
                    let _ = set_codec_u32(api, &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, RATE_CONTROL_CBR);
                    let _ = set_codec_u32(api, &CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT, 0);
                    let _ = set_codec_u32(api, &CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE, bitrate_kbps.saturating_mul(1000));
                    let _ = set_codec_u32(api, &CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE, bitrate_kbps.saturating_mul(1200));
                    // 0 = max speed, 100 = max quality. Для ігор ставимо 20.
                    let _ = set_codec_u32(api, &CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, 20);
                }

                let frame_size = ((width as u64) << 32) | (height as u64);
                let frame_rate = ((fps as u64) << 32) | 1u64;

                // Вихідний тип (H.264 / HEVC / AV1 Annex-B).
                let out_type: IMFMediaType = MFCreateMediaType()?;
                out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                out_type.SetGUID(&MF_MT_SUBTYPE, &codec_subtype(codec))?;
                out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
                out_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
                out_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
                out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                transform.SetOutputType(0, &out_type, 0)?;

                // Вхідний тип (NV12).
                let in_type: IMFMediaType = MFCreateMediaType()?;
                in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
                in_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
                in_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
                in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                transform.SetInputType(0, &in_type, 0)?;

                let out_info = transform.GetOutputStreamInfo(0)?;
                let output_provides_samples =
                    (out_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;

                let event_gen: IMFMediaEventGenerator = transform.cast()?;
                transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

                Ok(Self {
                    transform,
                    event_gen,
                    codec_api,
                    _dxgi_manager: dxgi_manager,
                    output_provides_samples,
                    frame_duration_hns: 10_000_000 / fps.max(1) as i64,
                    codec,
                    width,
                    height,
                    fps,
                })
            }
        }

        pub fn force_keyframe(&self) {
            if let Some(api) = &self.codec_api {
                unsafe {
                    let _ = set_codec_u32(api, &CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, 1);
                }
            }
        }

        pub fn set_bitrate_kbps(&self, bitrate_kbps: u32) {
            if let Some(api) = &self.codec_api {
                unsafe {
                    let _ = set_codec_u32(
                        api,
                        &CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE,
                        bitrate_kbps.saturating_mul(1000),
                    );
                }
            }
        }

        /// Подає NV12 GPU-текстуру безпосередньо в апаратний енкодер і повертає готовий Annex-B кадр.
        pub fn encode_texture(
            &self,
            nv12_texture: &ID3D11Texture2D,
            timestamp_us: u64,
        ) -> windows::core::Result<Option<super::super::EncodedPacket>> {
            unsafe {
                let sample: IMFSample = MFCreateSample()?;
                let buffer: IMFMediaBuffer = MFCreateDXGISurfaceBuffer(
                    &ID3D11Texture2D::IID,
                    nv12_texture,
                    0,
                    false,
                )?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime((timestamp_us * 10) as i64)?;
                sample.SetSampleDuration(self.frame_duration_hns)?;

                // Async MFT: чекаємо `METransformNeedInput`, або забираємо готовий `METransformHaveOutput`.
                let mut input_sent = false;
                for _ in 0..8 {
                    let event = self.event_gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0))?;
                    let etype = event.GetType()?;
                    if etype == METransformNeedInput.0 as u32 && !input_sent {
                        self.transform.ProcessInput(0, &sample, 0)?;
                        input_sent = true;
                    } else if etype == METransformHaveOutput.0 as u32 {
                        let mut out_buf = MFT_OUTPUT_DATA_BUFFER::default();
                        if !self.output_provides_samples {
                            let s = MFCreateSample()?;
                            out_buf.pSample = std::mem::ManuallyDrop::new(Some(s));
                        }
                        let mut status = 0u32;
                        let res = self.transform.ProcessOutput(
                            0,
                            std::slice::from_mut(&mut out_buf),
                            &mut status,
                        );
                        if let Err(e) = res {
                            if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                                continue;
                            }
                            return Err(e);
                        }
                        if let Some(out_sample) = std::mem::ManuallyDrop::into_inner(out_buf.pSample) {
                            let joined = out_sample.ConvertToContiguousBuffer()?;
                            let mut ptr: *mut u8 = std::ptr::null_mut();
                            let mut max_len = 0u32;
                            let mut cur_len = 0u32;
                            joined.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))?;
                            let data = std::slice::from_raw_parts(ptr, cur_len as usize).to_vec();
                            let _ = joined.Unlock();
                            let is_keyframe = out_sample
                                .GetUINT32(&windows::Win32::Media::MediaFoundation::MFSampleExtension_CleanPoint)
                                .unwrap_or(0)
                                != 0;
                            if input_sent {
                                return Ok(Some(super::super::EncodedPacket {
                                    data,
                                    keyframe: is_keyframe,
                                    timestamp_us,
                                }));
                            }
                        }
                    }
                }
                Ok(None)
            }
        }
    }

    impl Drop for MftHardwareEncoder {
        fn drop(&mut self) {
            unsafe {
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            }
        }
    }

    unsafe fn set_codec_u32(
        api: &windows::Win32::Media::MediaFoundation::ICodecAPI,
        key: &GUID,
        value: u32,
    ) -> windows::core::Result<()> {
        let var = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_UI4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 { ulVal: value },
                }),
            },
        };
        api.SetValue(key, &var)
    }

    unsafe fn set_codec_bool(
        api: &windows::Win32::Media::MediaFoundation::ICodecAPI,
        key: &GUID,
        value: bool,
    ) -> windows::core::Result<()> {
        set_codec_u32(api, key, if value { 1 } else { 0 })
    }
}

#[cfg(windows)]
pub use imp::{probe_mf_hw_encoders, MftHardwareEncoder};
