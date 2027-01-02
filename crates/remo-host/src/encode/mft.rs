//! Універсальний zero-copy апаратний відеоенкодер Windows Media Foundation Async MFT.
//! Автоматично використовує NVENC (NVIDIA), AMF (AMD) та QSV (Intel) без сторонніх C SDK.

#[cfg(windows)]
mod imp {
    use remo_proto::codec::VideoCodec;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    use tracing::{info, warn};
    use windows::core::{Interface, GUID};
    use windows::Win32::Foundation::VARIANT_TRUE;
    use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter, IDXGIDevice, IDXGIFactory1,
    };
    use windows::Win32::Media::MediaFoundation::{
        IMF2DBuffer, IMFActivate, IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer,
        IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFShutdown, IMFTransform,
        MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
        MFCreateMemoryBuffer, MFCreateSample, MFShutdown, MFStartup, MFTEnum2, MFTEnumEx,
        MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
        MFVideoInterlace_Progressive, MEError, METransformHaveOutput, METransformNeedInput,
        MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS, MFMediaType_Video, MF_E_NOT_FOUND,
        MF_E_NO_EVENTS_AVAILABLE, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
        MF_EVENT_FLAG_NO_WAIT, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
        MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER,
        MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
        MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
        MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
        MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
        MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
        MFT_REGISTER_TYPE_INFO,
    };
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Variant::{
        VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4,
    };

    // GUID-и ICodecAPI для низьколатентного стрімінгу без B-frames.
    const CODECAPI_AV_LOW_LATENCY_MODE: GUID =
        GUID::from_u128(0x9c27891a_ed7a_40e1_88e8_b22727a024ee);
    const CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE: GUID =
        GUID::from_u128(0x1c0608e9_370c_4710_8a58_cb6181c42423);
    const CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT: GUID =
        GUID::from_u128(0x8d390aac_dc5c_4200_b57f_814d04babab2);
    const CODECAPI_AV_ENC_MPV_GOP_SIZE: GUID =
        GUID::from_u128(0x95f31b26_95a4_41aa_9303_246a7fc6eef1);
    const CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME: GUID =
        GUID::from_u128(0x398c1b98_8353_475a_9ef2_8f265d260345);
    const CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE: GUID =
        GUID::from_u128(0xf7222374_2144_4815_b550_a37f8e12ee52);
    const CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE: GUID =
        GUID::from_u128(0x9651eae4_39b9_4ebf_85ef_d7f444ec7465);
    const CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED: GUID =
        GUID::from_u128(0x98332df8_03cd_476b_89fa_3f9e442dec9f);
    // MFT_ENUM_ADAPTER_LUID = {1d39518c-e220-4da8-a07f-ba172552d6b1}
    const MFT_ENUM_ADAPTER_LUID: GUID =
        GUID::from_u128(0x1d39518c_e220_4da8_a07f_ba172552d6b1);
    // MFT_FRIENDLY_NAME_Attribute = {314ffbae-5b41-4c95-9c19-4e7d586face3}
    const MFT_FRIENDLY_NAME_ATTR: GUID =
        GUID::from_u128(0x314ffbae_5b41_4c95_9c19_4e7d586face3);
    // eAVEncCommonRateControlMode_CBR = 0
    const RATE_CONTROL_CBR: u32 = 0;

    fn codec_subtype(codec: VideoCodec) -> GUID {
        match codec {
            VideoCodec::Av1 => MFVideoFormat_AV1,
            VideoCodec::Hevc => MFVideoFormat_HEVC,
            VideoCodec::H264 => MFVideoFormat_H264,
        }
    }

    struct ActivateListGuard {
        ptr: *mut Option<IMFActivate>,
        count: usize,
    }

    impl ActivateListGuard {
        unsafe fn as_mut_slice(&mut self) -> &mut [Option<IMFActivate>] {
            if self.ptr.is_null() || self.count == 0 {
                &mut []
            } else {
                std::slice::from_raw_parts_mut(self.ptr, self.count)
            }
        }
    }

    impl Drop for ActivateListGuard {
        fn drop(&mut self) {
            unsafe {
                if !self.ptr.is_null() {
                    let slice = std::slice::from_raw_parts_mut(self.ptr, self.count);
                    for item in slice {
                        drop(item.take());
                    }
                    CoTaskMemFree(Some(self.ptr as *const c_void));
                }
            }
        }
    }

    struct MfSessionGuard;
    impl Drop for MfSessionGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = MFShutdown();
            }
        }
    }

    unsafe fn device_adapter_luid(d3d_device: &ID3D11Device) -> Option<u64> {
        let dxgi_dev: IDXGIDevice = d3d_device.cast().ok()?;
        let adapter: IDXGIAdapter = dxgi_dev.GetAdapter().ok()?;
        let desc = adapter.GetDesc().ok()?;
        let low = desc.AdapterLuid.LowPart as u64;
        let high = (desc.AdapterLuid.HighPart as u32 as u64) << 32;
        Some(high | low)
    }

    /// Повертає стабільний ключ кешу для поточного набору GPU (версія Remo, PCI ID, версія драйвера UMD;
    /// LUID використовується лише як fallback, коли драйвер не повертає UMD-версію) без завантаження Media Foundation.
    pub fn hw_encoder_cache_fingerprint() -> Option<String> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
            let mut key = format!("v2|remo={}", env!("CARGO_PKG_VERSION"));
            let mut idx = 0u32;
            let mut found_any = false;
            while let Ok(adapter) = factory.EnumAdapters1(idx) {
                idx += 1;
                let Ok(desc) = adapter.GetDesc1() else {
                    continue;
                };
                found_any = true;
                let umd = adapter
                    .CheckInterfaceSupport(&IDXGIDevice::IID)
                    .unwrap_or(0) as u64;
                if umd != 0 {
                    // Версія UMD уже змінюється при оновленні драйвера (навіть без перезавантаження),
                    // тому пропускаємо LUID, щоб кеш не інвалідувався на кожному reboot.
                    key.push_str(&format!(
                        "|{:04x}:{:04x}:{:02x}:{:016x}",
                        desc.VendorId, desc.DeviceId, desc.Revision, umd
                    ));
                } else {
                    key.push_str(&format!(
                        "|luid={:08x}{:08x}:{:04x}:{:04x}:{:02x}:0",
                        desc.AdapterLuid.HighPart as u32,
                        desc.AdapterLuid.LowPart,
                        desc.VendorId,
                        desc.DeviceId,
                        desc.Revision
                    ));
                }
            }
            found_any.then_some(key)
        }
    }

    /// Перевіряє, які апаратні відеоенкодери (AV1, HEVC, H.264) доступні на цьому Windows ПК.
    pub fn probe_mf_hw_encoders() -> Vec<VideoCodec> {
        let mut available = Vec::new();
        unsafe {
            let mf_started = MFStartup(MF_VERSION, 0).is_ok();
            let _mf_guard = mf_started.then_some(MfSessionGuard);
            for codec in VideoCodec::PRIORITY_ORDER {
                let output_info = MFT_REGISTER_TYPE_INFO {
                    guidMajorType: MFMediaType_Video,
                    guidSubtype: codec_subtype(codec),
                };
                let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
                let mut count: u32 = 0;
                let flags =
                    MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
                let res = MFTEnumEx(
                    MFT_CATEGORY_VIDEO_ENCODER,
                    flags,
                    None,
                    Some(&output_info),
                    &mut activates,
                    &mut count,
                );
                let _guard = ActivateListGuard {
                    ptr: activates,
                    count: count as usize,
                };
                if res.is_ok() && count > 0 {
                    available.push(codec);
                }
            }
        }
        available
    }

    unsafe fn activate_friendly_name(activate: &IMFActivate) -> String {
        let mut buf = [0u16; 256];
        let mut len = 0u32;
        if activate
            .GetString(&MFT_FRIENDLY_NAME_ATTR, &mut buf, Some(&mut len))
            .is_ok()
        {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let name = String::from_utf16_lossy(&buf[..end]);
            if !name.is_empty() {
                return name;
            }
        }
        "unknown MFT".to_string()
    }

    fn starts_with_annexb(data: &[u8]) -> bool {
        data.starts_with(&[0, 0, 1]) || data.starts_with(&[0, 0, 0, 1])
    }

    /// Повертає діапазони `[start..end]` тіла кожного Annex-B NAL-юніта (без start-code).
    fn find_annexb_nals(data: &[u8]) -> Vec<(usize, usize)> {
        let mut starts = Vec::new();
        let mut i = 0usize;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 {
                if data[i + 2] == 1 {
                    starts.push((i, i + 3));
                    i += 3;
                    continue;
                }
                if i + 4 <= data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                    starts.push((i, i + 4));
                    i += 4;
                    continue;
                }
            }
            i += 1;
        }
        let mut nals = Vec::with_capacity(starts.len());
        for idx in 0..starts.len() {
            let nal_start = starts[idx].1;
            let nal_end = if idx + 1 < starts.len() {
                starts[idx + 1].0
            } else {
                data.len()
            };
            if nal_start < nal_end {
                nals.push((nal_start, nal_end));
            }
        }
        nals
    }

    struct BitstreamInfo {
        has_keyframe: bool,
        has_complete_param_sets: bool,
        param_sets: Vec<u8>,
    }

    fn inspect_h264(data: &[u8]) -> BitstreamInfo {
        let mut has_idr = false;
        let mut has_sps = false;
        let mut has_pps = false;
        let mut param_sets = Vec::new();
        for (start, end) in find_annexb_nals(data) {
            let nal = &data[start..end];
            let nal_type = nal[0] & 0x1F;
            match nal_type {
                5 => has_idr = true,
                7 => {
                    has_sps = true;
                    param_sets.extend_from_slice(&[0, 0, 0, 1]);
                    param_sets.extend_from_slice(nal);
                }
                8 => {
                    has_pps = true;
                    param_sets.extend_from_slice(&[0, 0, 0, 1]);
                    param_sets.extend_from_slice(nal);
                }
                _ => {}
            }
        }
        BitstreamInfo {
            has_keyframe: has_idr,
            has_complete_param_sets: has_sps && has_pps,
            param_sets,
        }
    }

    fn inspect_hevc(data: &[u8]) -> BitstreamInfo {
        let mut has_irap = false;
        let mut has_vps = false;
        let mut has_sps = false;
        let mut has_pps = false;
        let mut param_sets = Vec::new();
        for (start, end) in find_annexb_nals(data) {
            let nal = &data[start..end];
            if nal.len() < 2 {
                continue;
            }
            let nal_type = (nal[0] >> 1) & 0x3F;
            match nal_type {
                16..=21 => has_irap = true,
                32 => {
                    has_vps = true;
                    param_sets.extend_from_slice(&[0, 0, 0, 1]);
                    param_sets.extend_from_slice(nal);
                }
                33 => {
                    has_sps = true;
                    param_sets.extend_from_slice(&[0, 0, 0, 1]);
                    param_sets.extend_from_slice(nal);
                }
                34 => {
                    has_pps = true;
                    param_sets.extend_from_slice(&[0, 0, 0, 1]);
                    param_sets.extend_from_slice(nal);
                }
                _ => {}
            }
        }
        BitstreamInfo {
            has_keyframe: has_irap,
            has_complete_param_sets: has_vps && has_sps && has_pps,
            param_sets,
        }
    }

    fn read_leb128(data: &[u8]) -> Option<(usize, usize)> {
        let mut value = 0u64;
        for (i, &b) in data.iter().take(8).enumerate() {
            value |= ((b & 0x7F) as u64) << (i * 7);
            if (b & 0x80) == 0 {
                return usize::try_from(value).ok().map(|v| (v, i + 1));
            }
        }
        None
    }

    fn inspect_av1(data: &[u8]) -> BitstreamInfo {
        let mut has_seq_header = false;
        let mut has_keyframe = false;
        let mut param_sets = Vec::new();
        let mut pos = 0usize;
        while pos < data.len() {
            let obu_start = pos;
            let hdr = data[pos];
            pos += 1;
            // Forbidden bit must be 0 in valid OBUs.
            if (hdr & 0x80) != 0 {
                break;
            }
            let obu_type = (hdr >> 3) & 0x0F;
            let has_ext = (hdr & 0x04) != 0;
            let has_size = (hdr & 0x02) != 0;
            if has_ext {
                if pos >= data.len() {
                    break;
                }
                pos += 1;
            }
            if !has_size {
                if obu_type == 1 {
                    has_seq_header = true;
                }
                break;
            }
            let Some((obu_size, consumed)) = read_leb128(&data[pos..]) else {
                break;
            };
            pos += consumed;
            let Some(obu_end) = pos.checked_add(obu_size) else {
                break;
            };
            if obu_end > data.len() {
                break;
            }
            if obu_type == 1 {
                has_seq_header = true;
                param_sets.extend_from_slice(&data[obu_start..obu_end]);
            } else if (obu_type == 3 || obu_type == 6) && pos < obu_end {
                let first = data[pos];
                let show_existing_frame = (first & 0x80) != 0;
                let frame_type = (first >> 5) & 0x03;
                if !show_existing_frame && frame_type == 0 {
                    has_keyframe = true;
                }
            }
            pos = obu_end;
        }
        BitstreamInfo {
            has_keyframe,
            has_complete_param_sets: has_seq_header,
            param_sets,
        }
    }

    fn inspect_bitstream(codec: VideoCodec, data: &[u8]) -> BitstreamInfo {
        match codec {
            VideoCodec::H264 => inspect_h264(data),
            VideoCodec::Hevc => inspect_hevc(data),
            VideoCodec::Av1 => inspect_av1(data),
        }
    }

    pub fn has_param_sets(codec: VideoCodec, data: &[u8]) -> bool {
        inspect_bitstream(codec, data).has_complete_param_sets
    }

    pub(crate) fn normalize_encoded_packet(
        codec: VideoCodec,
        clean_point: bool,
        mut data: Vec<u8>,
        cached_param_sets: &mut Vec<u8>,
    ) -> (Vec<u8>, bool) {
        let info = inspect_bitstream(codec, &data);
        if info.has_complete_param_sets && !info.param_sets.is_empty() {
            *cached_param_sets = info.param_sets;
        }
        let is_keyframe = clean_point || info.has_keyframe;
        if is_keyframe && !info.has_complete_param_sets && !cached_param_sets.is_empty() {
            let mut merged = Vec::with_capacity(cached_param_sets.len() + data.len());
            merged.extend_from_slice(cached_param_sets);
            merged.extend_from_slice(&data);
            data = merged;
        }
        (data, is_keyframe)
    }

    unsafe fn read_sequence_header(transform: &IMFTransform, codec: VideoCodec) -> Vec<u8> {
        let Ok(cur_type) = transform.GetOutputCurrentType(0) else {
            return Vec::new();
        };
        let Ok(sz) = cur_type.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
            return Vec::new();
        };
        if sz == 0 || sz > 64 * 1024 {
            return Vec::new();
        }
        let mut blob = vec![0u8; sz as usize];
        let mut got = 0u32;
        if cur_type
            .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, Some(&mut got))
            .is_err()
            || got == 0
        {
            return Vec::new();
        }
        blob.truncate(got as usize);
        match codec {
            VideoCodec::H264 | VideoCodec::Hevc => {
                if starts_with_annexb(&blob) {
                    blob
                } else {
                    Vec::new()
                }
            }
            VideoCodec::Av1 => {
                let info = inspect_av1(&blob);
                if info.has_complete_param_sets {
                    info.param_sets
                } else {
                    Vec::new()
                }
            }
        }
    }

    unsafe fn activate_adapter_luid(activate: &IMFActivate) -> Option<u64> {
        let mut blob = [0u8; 8];
        let mut got = 0u32;
        if activate
            .GetBlob(&MFT_ENUM_ADAPTER_LUID, &mut blob, Some(&mut got))
            .is_ok()
            && got == 8
        {
            return Some(u64::from_le_bytes(blob));
        }
        activate.GetUINT64(&MFT_ENUM_ADAPTER_LUID).ok()
    }

    unsafe fn enumerate_hw_encoder_activates(
        codec: VideoCodec,
        target_luid: Option<u64>,
    ) -> windows::core::Result<ActivateListGuard> {
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: codec_subtype(codec),
        };
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;

        // Спочатку пробуємо MFTEnum2 з фільтром LUID (правильний формат BLOB = sizeof(LUID)).
        if let Some(luid) = target_luid {
            let mut attrs: Option<IMFAttributes> = None;
            if MFCreateAttributes(&mut attrs, 1).is_ok() {
                if let Some(attr) = attrs {
                    if attr
                        .SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid.to_le_bytes())
                        .is_ok()
                    {
                        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
                        let mut count: u32 = 0;
                        if MFTEnum2(
                            MFT_CATEGORY_VIDEO_ENCODER,
                            flags,
                            None,
                            Some(&output_info),
                            &attr,
                            &mut activates,
                            &mut count,
                        )
                        .is_ok()
                            && count > 0
                            && !activates.is_null()
                        {
                            return Ok(ActivateListGuard {
                                ptr: activates,
                                count: count as usize,
                            });
                        }
                        if !activates.is_null() {
                            drop(ActivateListGuard {
                                ptr: activates,
                                count: count as usize,
                            });
                        }
                    }
                }
            }
        }

        // Запасний шлях: MFTEnum2 без фільтра, далі MFTEnumEx.
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        let res = MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output_info),
            None::<&IMFAttributes>,
            &mut activates,
            &mut count,
        );
        if res.is_ok() && count > 0 && !activates.is_null() {
            return Ok(ActivateListGuard {
                ptr: activates,
                count: count as usize,
            });
        }
        if !activates.is_null() {
            drop(ActivateListGuard {
                ptr: activates,
                count: count as usize,
            });
        }

        let mut activates_ex: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count_ex: u32 = 0;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&output_info),
            &mut activates_ex,
            &mut count_ex,
        )?;
        Ok(ActivateListGuard {
            ptr: activates_ex,
            count: count_ex as usize,
        })
    }

    pub struct MftHardwareEncoder {
        transform: IMFTransform,
        event_gen: IMFMediaEventGenerator,
        codec_api: Option<windows::Win32::Media::MediaFoundation::ICodecAPI>,
        _dxgi_manager: IMFDXGIDeviceManager,
        output_provides_samples: bool,
        output_min_bytes: u32,
        pending_input_tokens: u32,
        frame_duration_hns: i64,
        cached_param_sets: Vec<u8>,
        pub mft_name: String,
        #[allow(dead_code)]
        pub codec: VideoCodec,
        #[allow(dead_code)]
        pub width: u32,
        #[allow(dead_code)]
        pub height: u32,
        #[allow(dead_code)]
        pub fps: u32,
        // ВАЖЛИВО: останнє поле структури — MFShutdown() викликається ЛИШЕ після Drop усіх COM-полів!
        _mf_guard: Option<MfSessionGuard>,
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
                MFStartup(MF_VERSION, 0)?;
                let mut mf_guard = Some(MfSessionGuard);
                let target_luid = device_adapter_luid(d3d_device);

                let mut guard = enumerate_hw_encoder_activates(codec, target_luid)?;
                if guard.count == 0 || guard.ptr.is_null() {
                    return Err(windows::core::Error::new(
                        MF_E_NOT_FOUND,
                        format!("No hardware Media Foundation encoder for {codec:?}"),
                    ));
                }

                // Сортуємо індекси так, щоб адаптер, який збігається з D3D11 LUID, йшов першим.
                let slice = guard.as_mut_slice();
                let mut order: Vec<usize> = (0..slice.len()).collect();
                if let Some(luid) = target_luid {
                    order.sort_by_key(|&i| {
                        let matches = slice[i]
                            .as_ref()
                            .and_then(|a| activate_adapter_luid(a))
                            == Some(luid);
                        if matches { 0u8 } else { 1u8 }
                    });
                }

                let mut last_err = windows::core::Error::new(
                    MF_E_NOT_FOUND,
                    format!("No compatible hardware encoder for {codec:?}"),
                );
                for idx in order {
                    let Some(activate) = slice[idx].take() else {
                        continue;
                    };
                    let mft_name = activate_friendly_name(&activate);
                    let act_luid = activate_adapter_luid(&activate);
                    let luid_matched = target_luid.is_some() && act_luid == target_luid;
                    match init_single_mft(
                        &activate,
                        d3d_device,
                        codec,
                        width,
                        height,
                        fps,
                        bitrate_kbps,
                        mft_name.clone(),
                    ) {
                        Ok(mut enc) => {
                            info!(
                                idx,
                                ?codec,
                                mft = %enc.mft_name,
                                luid_matched,
                                width,
                                height,
                                fps,
                                bitrate_kbps,
                                output_provides_samples = enc.output_provides_samples,
                                output_min_bytes = enc.output_min_bytes,
                                seq_header_bytes = enc.cached_param_sets.len(),
                                "selected hardware MFT video encoder"
                            );
                            enc._mf_guard = mf_guard.take();
                            return Ok(enc);
                        }
                        Err(e) => {
                            warn!(
                                error = %e,
                                idx,
                                ?codec,
                                mft = %mft_name,
                                luid_matched,
                                "MFT candidate failed, trying next"
                            );
                            last_err = e;
                        }
                    }
                }
                Err(last_err)
            }
        }

        pub fn force_keyframe(&self) {
            if let Some(api) = &self.codec_api {
                unsafe {
                    if let Err(e) = set_codec_u32(api, &CODECAPI_AV_ENC_VIDEO_FORCE_KEY_FRAME, 1) {
                        warn!(error = %e, "CODECAPI force_keyframe failed");
                    }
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
                    let _ = set_codec_u32(
                        api,
                        &CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE,
                        bitrate_kbps.saturating_mul(1200),
                    );
                }
            }
        }

        pub fn set_fps(&mut self, fps: u32) {
            let safe_fps = fps.clamp(15, 240);
            self.fps = safe_fps;
            self.frame_duration_hns = 10_000_000 / safe_fps as i64;
            if let Some(api) = &self.codec_api {
                unsafe {
                    let _ = set_codec_u32(
                        api,
                        &CODECAPI_AV_ENC_MPV_GOP_SIZE,
                        safe_fps.saturating_mul(2),
                    );
                }
            }
        }

        unsafe fn renegotiate_output_type(&mut self) -> windows::core::Result<()> {
            let target_subtype = codec_subtype(self.codec);
            let mut chosen: Option<IMFMediaType> = None;
            for idx in 0..16u32 {
                let Ok(cand) = self.transform.GetOutputAvailableType(0, idx) else {
                    break;
                };
                if cand.GetGUID(&MF_MT_SUBTYPE).ok() == Some(target_subtype) {
                    chosen = Some(cand);
                    break;
                }
            }
            let Some(new_type) = chosen else {
                return Err(windows::core::Error::new(
                    MF_E_TRANSFORM_STREAM_CHANGE,
                    "MFT stream change offered no matching output subtype",
                ));
            };
            self.transform.SetOutputType(0, &new_type, 0)?;
            let out_info = self.transform.GetOutputStreamInfo(0)?;
            self.output_provides_samples = (out_info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32)
                != 0;
            let fallback_size = self.width.saturating_mul(self.height).max(256 * 1024);
            self.output_min_bytes = out_info.cbSize.max(fallback_size);
            let seq = read_sequence_header(&self.transform, self.codec);
            if !seq.is_empty() {
                self.cached_param_sets = seq;
            }
            Ok(())
        }

        /// Подає NV12 GPU-текстуру в Async MFT і забирає всі готові Annex-B / OBU пакети.
        pub fn encode_texture(
            &mut self,
            nv12_texture: &ID3D11Texture2D,
            timestamp_us: u64,
            wait_for_output: bool,
            stop: &AtomicBool,
        ) -> windows::core::Result<Vec<super::super::EncodedPacket>> {
            unsafe {
                let sample: IMFSample = MFCreateSample()?;
                let buffer: IMFMediaBuffer =
                    MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, nv12_texture, 0, false)?;
                // Деякі апаратні MFT (включно з NVENC) відхиляють або пропускають DXGI surface buffer з CurrentLength == 0.
                let mut buf_len = 0u32;
                if let Ok(buf2d) = buffer.cast::<IMF2DBuffer>() {
                    if let Ok(len) = buf2d.GetContiguousLength() {
                        buf_len = len;
                    }
                }
                if buf_len == 0 {
                    if let Ok(max_len) = buffer.GetMaxLength() {
                        buf_len = max_len;
                    }
                }
                if buf_len > 0 {
                    let _ = buffer.SetCurrentLength(buf_len);
                }
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime((timestamp_us * 10) as i64)?;
                sample.SetSampleDuration(self.frame_duration_hns)?;

                let mut outputs = Vec::new();
                let mut input_sent = false;
                let mut stream_changes = 0u32;
                let mut empty_polls = 0u32;
                let wait_ms = if wait_for_output { 120 } else { 50 };
                let deadline = Instant::now() + Duration::from_millis(wait_ms);

                while !stop.load(Ordering::Relaxed) {
                    if !input_sent && self.pending_input_tokens > 0 {
                        self.transform.ProcessInput(0, &sample, 0)?;
                        self.pending_input_tokens -= 1;
                        input_sent = true;
                    }

                    let event_res = self
                        .event_gen
                        .GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(MF_EVENT_FLAG_NO_WAIT.0));
                    match event_res {
                        Ok(event) => {
                            let etype = event.GetType()?;
                            if etype == MEError.0 as u32 {
                                let status = event.GetStatus().unwrap_or(windows::Win32::Foundation::E_FAIL);
                                return Err(windows::core::Error::new(
                                    status,
                                    "Media Foundation Async MFT reported MEError",
                                ));
                            } else if etype == METransformNeedInput.0 as u32 {
                                self.pending_input_tokens =
                                    self.pending_input_tokens.saturating_add(1);
                                if !input_sent {
                                    self.transform.ProcessInput(0, &sample, 0)?;
                                    self.pending_input_tokens -= 1;
                                    input_sent = true;
                                }
                            } else if etype == METransformHaveOutput.0 as u32 {
                                let mut out_buf = MFT_OUTPUT_DATA_BUFFER::default();
                                if !self.output_provides_samples {
                                    let s = MFCreateSample()?;
                                    let mem_buf = MFCreateMemoryBuffer(self.output_min_bytes)?;
                                    s.AddBuffer(&mem_buf)?;
                                    out_buf.pSample = std::mem::ManuallyDrop::new(Some(s));
                                }
                                let mut status = 0u32;
                                let res = self.transform.ProcessOutput(
                                    0,
                                    std::slice::from_mut(&mut out_buf),
                                    &mut status,
                                );
                                // Гарантовано звільняємо COM-посилання (sample та events) незалежно від результату.
                                let out_sample = std::mem::ManuallyDrop::into_inner(out_buf.pSample);
                                let _out_events = std::mem::ManuallyDrop::into_inner(out_buf.pEvents);
                                if let Err(e) = res {
                                    if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                                        continue;
                                    }
                                    if e.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                                        stream_changes += 1;
                                        if stream_changes > 3 {
                                            return Err(e);
                                        }
                                        warn!("MFT reported MF_E_TRANSFORM_STREAM_CHANGE; renegotiating output type");
                                        self.renegotiate_output_type()?;
                                        continue;
                                    }
                                    return Err(e);
                                }
                                if let Some(s) = out_sample {
                                    let joined = s.ConvertToContiguousBuffer()?;
                                    let mut ptr: *mut u8 = std::ptr::null_mut();
                                    let mut max_len = 0u32;
                                    let mut cur_len = 0u32;
                                    joined.Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))?;
                                    let data = if cur_len > 0 && !ptr.is_null() {
                                        std::slice::from_raw_parts(ptr, cur_len as usize).to_vec()
                                    } else {
                                        Vec::new()
                                    };
                                    let _ = joined.Unlock();
                                    let clean_point = s
                                        .GetUINT32(
                                            &windows::Win32::Media::MediaFoundation::MFSampleExtension_CleanPoint,
                                        )
                                        .unwrap_or(0)
                                        != 0;
                                    let pkt_ts_us = s
                                        .GetSampleTime()
                                        .ok()
                                        .map(|t| (t.max(0) / 10) as u64)
                                        .unwrap_or(timestamp_us);
                                    if !data.is_empty() {
                                        let (data, is_keyframe) = normalize_encoded_packet(
                                            self.codec,
                                            clean_point,
                                            data,
                                            &mut self.cached_param_sets,
                                        );
                                        outputs.push(super::super::EncodedPacket {
                                            data,
                                            keyframe: is_keyframe,
                                            timestamp_us: pkt_ts_us,
                                        });
                                    }
                                }
                            }
                        }
                        Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                            if (input_sent && !outputs.is_empty()) || Instant::now() >= deadline {
                                break;
                            }
                            if input_sent && !wait_for_output && self.pending_input_tokens > 0 {
                                break;
                            }
                            empty_polls = empty_polls.saturating_add(1);
                            if empty_polls <= 8 {
                                std::thread::yield_now();
                            } else {
                                crate::sleep_high_res(Duration::from_millis(1));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(outputs)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn init_single_mft(
        activate: &IMFActivate,
        d3d_device: &ID3D11Device,
        codec: VideoCodec,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
        mft_name: String,
    ) -> windows::core::Result<MftHardwareEncoder> {
        let transform: IMFTransform = activate.ActivateObject()?;
        // Гарантуємо IMFShutdown::Shutdown() для Async MFT навіть при збої ініціалізації (запобігає витоку сесій NVENC/AMF/QSV).
        struct InitShutdownGuard {
            transform: Option<IMFTransform>,
        }
        impl Drop for InitShutdownGuard {
            fn drop(&mut self) {
                if let Some(t) = self.transform.take() {
                    unsafe {
                        let _ = t.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                        if let Ok(shutdown) = t.cast::<IMFShutdown>() {
                            let _ = shutdown.Shutdown();
                        }
                    }
                }
            }
        }
        let mut init_guard = InitShutdownGuard {
            transform: Some(transform.clone()),
        };

        // Розблокуємо Async MFT.
        if let Ok(attrs) = transform.GetAttributes() {
            let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
        }

        // Прив'язуємо D3D11 device для zero-copy VRAM входу.
        let mut reset_token = 0u32;
        let mut dxgi_manager = None;
        MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)?;
        let dxgi_manager = dxgi_manager.ok_or_else(|| {
            windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "MFCreateDXGIDeviceManager returned null manager",
            )
        })?;
        dxgi_manager.ResetDevice(d3d_device, reset_token)?;
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, dxgi_manager.as_raw() as usize)?;

        let frame_size = ((width as u64) << 32) | (height as u64);
        let frame_rate = ((fps.max(1) as u64) << 32) | 1u64;
        let par_1_1 = (1u64 << 32) | 1u64;

        // Вихідний тип (H.264 / HEVC / AV1 Annex-B).
        let out_type: IMFMediaType = MFCreateMediaType()?;
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &codec_subtype(codec))?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
        out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par_1_1)?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetOutputType(0, &out_type, 0)?;

        // Вхідний тип (NV12).
        let in_type: IMFMediaType = MFCreateMediaType()?;
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, frame_size)?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, frame_rate)?;
        in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, par_1_1)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetInputType(0, &in_type, 0)?;

        // Налаштовуємо ICodecAPI після виставлення типів (деякі драйвери ігнорують раніше).
        let codec_api = transform
            .cast::<windows::Win32::Media::MediaFoundation::ICodecAPI>()
            .ok();
        if let Some(api) = &codec_api {
            if let Err(e) = set_codec_bool(api, &CODECAPI_AV_LOW_LATENCY_MODE, true) {
                warn!(error = %e, "CODECAPI low-latency mode unsupported");
            }
            if let Err(e) =
                set_codec_u32(api, &CODECAPI_AV_ENC_COMMON_RATE_CONTROL_MODE, RATE_CONTROL_CBR)
            {
                warn!(error = %e, "CODECAPI CBR mode unsupported");
            }
            let _ = set_codec_u32(api, &CODECAPI_AV_ENC_MPV_DEFAULT_B_PICTURE_COUNT, 0);
            let _ = set_codec_u32(api, &CODECAPI_AV_ENC_MPV_GOP_SIZE, fps.max(1).saturating_mul(2));
            let _ = set_codec_u32(
                api,
                &CODECAPI_AV_ENC_COMMON_MEAN_BIT_RATE,
                bitrate_kbps.saturating_mul(1000),
            );
            let _ = set_codec_u32(
                api,
                &CODECAPI_AV_ENC_COMMON_MAX_BIT_RATE,
                bitrate_kbps.saturating_mul(1200),
            );
            let _ = set_codec_u32(api, &CODECAPI_AV_ENC_COMMON_QUALITY_VS_SPEED, 20);
        }

        let out_info = transform.GetOutputStreamInfo(0)?;
        let output_provides_samples = (out_info.dwFlags
            & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                as u32)
            != 0;
        let fallback_size = width.saturating_mul(height).max(256 * 1024);
        let output_min_bytes = out_info.cbSize.max(fallback_size);

        let event_gen: IMFMediaEventGenerator = transform.cast()?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        let cached_param_sets = read_sequence_header(&transform, codec);

        init_guard.transform = None;
        Ok(MftHardwareEncoder {
            transform,
            event_gen,
            codec_api,
            _dxgi_manager: dxgi_manager,
            output_provides_samples,
            output_min_bytes,
            pending_input_tokens: 0,
            frame_duration_hns: 10_000_000 / fps.max(1) as i64,
            cached_param_sets,
            mft_name,
            codec,
            width,
            height,
            fps,
            _mf_guard: None,
        })
    }

    impl Drop for MftHardwareEncoder {
        fn drop(&mut self) {
            unsafe {
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                let _ = self
                    .transform
                    .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                let _ = self.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
                if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                    let _ = shutdown.Shutdown();
                }
                // MFShutdown() виконується автоматично при Drop поля `_mf_guard` ПІСЛЯ звільнення всіх COM-полів вище.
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
        let var = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_BOOL,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 {
                        boolVal: if value {
                            VARIANT_TRUE
                        } else {
                            windows::Win32::Foundation::VARIANT_FALSE
                        },
                    },
                }),
            },
        };
        api.SetValue(key, &var)
    }
}

#[cfg(windows)]
pub use imp::{
    has_param_sets, hw_encoder_cache_fingerprint, probe_mf_hw_encoders, MftHardwareEncoder,
};

#[cfg(all(test, windows))]
mod tests {
    use super::imp::{has_param_sets, normalize_encoded_packet};
    use remo_proto::codec::VideoCodec;

    #[test]
    fn h264_fallback_keyframe_and_param_set_prepend() {
        let mut cache = Vec::new();
        let idr_with_sps_pps =
            vec![0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1F, 0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0, 0, 1, 0x65, 0x88];
        let (out1, kf1) =
            normalize_encoded_packet(VideoCodec::H264, false, idr_with_sps_pps, &mut cache);
        assert!(kf1, "H.264 IDR NAL 5 must set keyframe even without CleanPoint");
        assert!(has_param_sets(VideoCodec::H264, &out1));
        assert!(!cache.is_empty());

        // Subsequent IDR missing SPS/PPS must have cached SPS/PPS prepended.
        let bare_idr = vec![0, 0, 0, 1, 0x65, 0x99, 0xAA];
        let (out2, kf2) = normalize_encoded_packet(VideoCodec::H264, true, bare_idr, &mut cache);
        assert!(kf2);
        assert!(has_param_sets(VideoCodec::H264, &out2));
        assert!(out2.ends_with(&[0, 0, 0, 1, 0x65, 0x99, 0xAA]));

        // P-frame must NOT trigger keyframe or prepend param sets.
        let p_frame = vec![0, 0, 0, 1, 0x41, 0x12, 0x34];
        let (out3, kf3) =
            normalize_encoded_packet(VideoCodec::H264, false, p_frame.clone(), &mut cache);
        assert!(!kf3);
        assert_eq!(out3, p_frame);
    }

    #[test]
    fn hevc_fallback_irap_and_vps_sps_pps_prepend() {
        let mut cache = Vec::new();
        let vps = [0x40, 0x01, 0x0C]; // NAL 32
        let sps = [0x42, 0x01, 0x01]; // NAL 33
        let pps = [0x44, 0x01, 0xC1]; // NAL 34
        let idr = [0x26, 0x01, 0xAF]; // NAL 19 (IDR_W_RADL)
        let mut first = Vec::new();
        for n in [&vps[..], &sps[..], &pps[..], &idr[..]] {
            first.extend_from_slice(&[0, 0, 0, 1]);
            first.extend_from_slice(n);
        }
        let (out1, kf1) = normalize_encoded_packet(VideoCodec::Hevc, false, first, &mut cache);
        assert!(kf1);
        assert!(has_param_sets(VideoCodec::Hevc, &out1));

        let mut bare_idr = vec![0, 0, 0, 1];
        bare_idr.extend_from_slice(&idr);
        let (out2, kf2) = normalize_encoded_packet(VideoCodec::Hevc, false, bare_idr, &mut cache);
        assert!(kf2);
        assert!(has_param_sets(VideoCodec::Hevc, &out2));
    }

    #[test]
    fn av1_seq_header_and_keyframe_obu_detection() {
        let mut cache = Vec::new();
        // OBU_SEQUENCE_HEADER (type=1, has_size=1 -> 0x0A), size=2, payload=[0x11, 0x22]
        // OBU_FRAME (type=6, has_size=1 -> 0x32), size=2, payload=[0x00 (show_existing=0, frame_type=KEY), 0x55]
        let kf = vec![0x0A, 0x02, 0x11, 0x22, 0x32, 0x02, 0x00, 0x55];
        let (out1, is_kf1) = normalize_encoded_packet(VideoCodec::Av1, false, kf, &mut cache);
        assert!(is_kf1);
        assert!(has_param_sets(VideoCodec::Av1, &out1));

        // Keyframe OBU without seq header gets cached seq header prepended.
        let bare_kf = vec![0x32, 0x02, 0x00, 0x66];
        let (out2, is_kf2) = normalize_encoded_packet(VideoCodec::Av1, false, bare_kf, &mut cache);
        assert!(is_kf2);
        assert!(has_param_sets(VideoCodec::Av1, &out2));
        assert!(out2.starts_with(&[0x0A, 0x02, 0x11, 0x22]));
    }
}
