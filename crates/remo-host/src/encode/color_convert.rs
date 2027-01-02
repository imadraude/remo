//! GPU-конвертація BGRA8/R10G10B10A2 → NV12 (та масштабування) через ID3D11VideoProcessor
//! з кільцевим буфером NV12-текстур, щоб Async MFT ніколи не читав кадр, який уже перезаписується.

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};
    use windows::core::Interface;
    use windows::Win32::Foundation::{E_OUTOFMEMORY, RECT};
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D, ID3D11VideoContext,
        ID3D11VideoContext1, ID3D11VideoDevice, ID3D11VideoProcessor,
        ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
        ID3D11VideoProcessorOutputView, D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_RENDER_TARGET,
        D3D11_BIND_VIDEO_ENCODER, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_TEX2D_VPIV,
        D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
        D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
    };
    use windows::Win32::Graphics::Dxgi::{
        DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_DRIVER_INTERNAL_ERROR,
        DXGI_ERROR_WAIT_TIMEOUT,
    };

    fn is_fatal_gpu_error(code: windows::core::HRESULT) -> bool {
        code == DXGI_ERROR_DEVICE_REMOVED
            || code == DXGI_ERROR_DEVICE_RESET
            || code == DXGI_ERROR_DRIVER_INTERNAL_ERROR
            || code == E_OUTOFMEMORY
    }
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P2020,
        DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE,
        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_FORMAT, DXGI_FORMAT_NV12,
        DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_RATIONAL,
        DXGI_SAMPLE_DESC,
    };

    const NV12_POOL_SIZE: usize = 6;

    /// Визначає колірний простір вхідного кадру на основі `DXGI_FORMAT` і `IDXGIOutput6::GetDesc1().ColorSpace`,
    /// щоб 10-бітний SDR-дисплей (`R10G10B10A2_UNORM` + `G22_NONE_P709`) не трактувався як HDR10 PQ BT.2020.
    pub(crate) fn resolve_input_color_space(
        src_format: DXGI_FORMAT,
        output_color_space: Option<DXGI_COLOR_SPACE_TYPE>,
    ) -> DXGI_COLOR_SPACE_TYPE {
        if src_format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            return DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709;
        }
        if src_format == DXGI_FORMAT_R10G10B10A2_UNORM {
            return match output_color_space {
                Some(cs)
                    if cs == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
                        || cs == DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
                        || cs == DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020
                        || cs == DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P2020
                        || cs == DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709
                        || cs == DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709 =>
                {
                    cs
                }
                _ => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            };
        }
        match output_color_space {
            Some(cs) if cs == DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709 => cs,
            _ => DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        }
    }

    struct Nv12Slot {
        tex: ID3D11Texture2D,
        out_view: ID3D11VideoProcessorOutputView,
        fence: Option<ID3D11Query>,
        fence_pending: bool,
    }

    pub struct D3d11ColorConverter {
        context: ID3D11DeviceContext,
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        nv12_pool: Vec<Nv12Slot>,
        next_slot: usize,
        // Тримаємо strong-ref на текстуру поруч з input view, щоб уникнути ABA reuse адреси COM-об'єкта.
        cached_input: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
        src_w: u32,
        src_h: u32,
        src_format: DXGI_FORMAT,
        src_color_space: DXGI_COLOR_SPACE_TYPE,
        dst_w: u32,
        dst_h: u32,
    }

    impl D3d11ColorConverter {
        #[allow(clippy::too_many_arguments)]
        pub fn new(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            src_w: u32,
            src_h: u32,
            src_format: DXGI_FORMAT,
            src_color_space: Option<DXGI_COLOR_SPACE_TYPE>,
            dst_w: u32,
            dst_h: u32,
            fps: u32,
        ) -> windows::core::Result<Self> {
            unsafe {
                let video_device: ID3D11VideoDevice = device.cast()?;
                let video_context: ID3D11VideoContext = context.cast()?;

                let content_desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                    InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                    InputFrameRate: DXGI_RATIONAL {
                        Numerator: fps.max(1),
                        Denominator: 1,
                    },
                    InputWidth: src_w,
                    InputHeight: src_h,
                    OutputFrameRate: DXGI_RATIONAL {
                        Numerator: fps.max(1),
                        Denominator: 1,
                    },
                    OutputWidth: dst_w,
                    OutputHeight: dst_h,
                    Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                };
                let enumerator = video_device.CreateVideoProcessorEnumerator(&content_desc)?;
                let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

                // NV12 вимагає парних розмірів; додаємо D3D11_BIND_VIDEO_ENCODER з fallback на RENDER_TARGET.
                let aligned_w = dst_w.max(2) & !1;
                let aligned_h = dst_h.max(2) & !1;
                let base_desc = D3D11_TEXTURE2D_DESC {
                    Width: aligned_w,
                    Height: aligned_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER).0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                };
                let query_desc = D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                };

                let mut nv12_pool = Vec::with_capacity(NV12_POOL_SIZE);
                let mut use_encoder_flag = true;
                for _ in 0..NV12_POOL_SIZE {
                    let mut desc = base_desc;
                    if !use_encoder_flag {
                        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                    }
                    let mut tex = None;
                    let mut res = device.CreateTexture2D(&desc, None, Some(&mut tex));
                    if res.is_err() && use_encoder_flag {
                        use_encoder_flag = false;
                        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                        tex = None;
                        res = device.CreateTexture2D(&desc, None, Some(&mut tex));
                    }
                    res?;
                    let mut tex = tex.unwrap();
                    let mut out_view = None;
                    let mut vp_res = video_device.CreateVideoProcessorOutputView(
                        &tex,
                        &enumerator,
                        &out_desc,
                        Some(&mut out_view),
                    );
                    if vp_res.is_err() && use_encoder_flag {
                        use_encoder_flag = false;
                        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                        let mut fallback_tex = None;
                        device.CreateTexture2D(&desc, None, Some(&mut fallback_tex))?;
                        tex = fallback_tex.unwrap();
                        out_view = None;
                        vp_res = video_device.CreateVideoProcessorOutputView(
                            &tex,
                            &enumerator,
                            &out_desc,
                            Some(&mut out_view),
                        );
                    }
                    vp_res?;
                    let mut fence = None;
                    let _ = device.CreateQuery(&query_desc, Some(&mut fence));
                    nv12_pool.push(Nv12Slot {
                        tex,
                        out_view: out_view.unwrap(),
                        fence,
                        fence_pending: false,
                    });
                }

                // Налаштовуємо коректний color space для HDR (scRGB R16F / HDR10 R10G10B10A2) та SDR → BT.709 NV12.
                let in_cs = resolve_input_color_space(src_format, src_color_space);
                if let Ok(vc1) = video_context.cast::<ID3D11VideoContext1>() {
                    vc1.VideoProcessorSetStreamColorSpace1(&processor, 0, in_cs);
                    vc1.VideoProcessorSetOutputColorSpace1(
                        &processor,
                        DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
                    );
                }

                let src_rect = RECT {
                    left: 0,
                    top: 0,
                    right: src_w as i32,
                    bottom: src_h as i32,
                };
                let dst_rect = RECT {
                    left: 0,
                    top: 0,
                    right: aligned_w as i32,
                    bottom: aligned_h as i32,
                };
                video_context.VideoProcessorSetStreamSourceRect(
                    &processor,
                    0,
                    true,
                    Some(&src_rect),
                );
                video_context.VideoProcessorSetStreamDestRect(
                    &processor,
                    0,
                    true,
                    Some(&dst_rect),
                );
                video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));

                Ok(Self {
                    context: context.clone(),
                    video_device,
                    video_context,
                    enumerator,
                    processor,
                    nv12_pool,
                    next_slot: 0,
                    cached_input: None,
                    src_w,
                    src_h,
                    src_format,
                    src_color_space: in_cs,
                    dst_w: aligned_w,
                    dst_h: aligned_h,
                })
            }
        }

        pub fn matches(
            &self,
            src_w: u32,
            src_h: u32,
            src_format: DXGI_FORMAT,
            src_color_space: Option<DXGI_COLOR_SPACE_TYPE>,
        ) -> bool {
            self.src_w == src_w
                && self.src_h == src_h
                && self.src_format == src_format
                && self.src_color_space == resolve_input_color_space(src_format, src_color_space)
        }

        #[allow(dead_code)]
        pub fn dimensions(&self) -> (u32, u32, u32, u32) {
            (self.src_w, self.src_h, self.dst_w, self.dst_h)
        }

        /// Конвертує `src_bgra` у наступну вільну `NV12` текстуру кільцевого буфера з event-fence синхронізацією.
        pub fn convert_next(
            &mut self,
            src_bgra: &ID3D11Texture2D,
        ) -> windows::core::Result<ID3D11Texture2D> {
            unsafe {
                let pool_len = self.nv12_pool.len();
                let mut chosen_idx: Option<usize> = None;

                // 1. Швидкий non-blocking пошук вже вільного слота у кільцевому буфері.
                for offset in 0..pool_len {
                    let idx = (self.next_slot + offset) % pool_len;
                    let slot = &mut self.nv12_pool[idx];
                    if !slot.fence_pending {
                        chosen_idx = Some(idx);
                        break;
                    }
                    if let Some(ref q) = slot.fence {
                        let mut done = 0i32;
                        let hr = self.context.GetData(
                            q,
                            Some(&mut done as *mut i32 as *mut std::ffi::c_void),
                            std::mem::size_of::<i32>() as u32,
                            D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                        );
                        match hr {
                            Ok(()) if done != 0 => {
                                slot.fence_pending = false;
                                chosen_idx = Some(idx);
                                break;
                            }
                            Ok(()) => {}
                            Err(e) if is_fatal_gpu_error(e.code()) => {
                                return Err(e);
                            }
                            Err(_) => {
                                slot.fence_pending = false;
                                chosen_idx = Some(idx);
                                break;
                            }
                        }
                    } else {
                        slot.fence_pending = false;
                        chosen_idx = Some(idx);
                        break;
                    }
                }

                // 2. Якщо всі слоти ще зайняті GPU/MFT — гарантовано флашимо команди й чекаємо без busy-spin;
                // при таймауті НЕ скидаємо fence_pending, щоб не перезаписати NV12 у роботі GPU/MFT.
                let slot_idx = match chosen_idx {
                    Some(idx) => idx,
                    None => {
                        self.context.Flush();
                        let deadline = Instant::now() + Duration::from_millis(50);
                        let mut polls = 0u32;
                        loop {
                            let mut found = None;
                            for offset in 0..pool_len {
                                let idx = (self.next_slot + offset) % pool_len;
                                let slot = &mut self.nv12_pool[idx];
                                let Some(ref q) = slot.fence else {
                                    slot.fence_pending = false;
                                    found = Some(idx);
                                    break;
                                };
                                let mut done = 0i32;
                                let hr = self.context.GetData(
                                    q,
                                    Some(&mut done as *mut i32 as *mut std::ffi::c_void),
                                    std::mem::size_of::<i32>() as u32,
                                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                                );
                                match hr {
                                    Ok(()) if done != 0 => {
                                        slot.fence_pending = false;
                                        found = Some(idx);
                                        break;
                                    }
                                    Ok(()) => {}
                                    Err(e) if is_fatal_gpu_error(e.code()) => {
                                        return Err(e);
                                    }
                                    Err(_) => {
                                        slot.fence_pending = false;
                                        found = Some(idx);
                                        break;
                                    }
                                }
                            }
                            if let Some(idx) = found {
                                break idx;
                            }
                            if Instant::now() >= deadline {
                                return Err(windows::core::Error::new(
                                    DXGI_ERROR_WAIT_TIMEOUT,
                                    "All NV12 pool slots still in flight on GPU",
                                ));
                            }
                            polls = polls.saturating_add(1);
                            if polls <= 4 {
                                std::thread::yield_now();
                            } else {
                                crate::sleep_high_res(Duration::from_micros(500));
                            }
                        }
                    }
                };

                self.next_slot = (slot_idx + 1) % pool_len;

                // Кешуємо ID3D11VideoProcessorInputView для незмінної staging-текстури.
                let need_new_view = !matches!(
                    self.cached_input.as_ref(),
                    Some((tex, _)) if tex.as_raw() == src_bgra.as_raw()
                );
                if need_new_view {
                    let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                        FourCC: 0,
                        ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPIV {
                                MipSlice: 0,
                                ArraySlice: 0,
                            },
                        },
                    };
                    let mut in_view: Option<ID3D11VideoProcessorInputView> = None;
                    self.video_device.CreateVideoProcessorInputView(
                        src_bgra,
                        &self.enumerator,
                        &in_desc,
                        Some(&mut in_view),
                    )?;
                    self.cached_input = Some((src_bgra.clone(), in_view.unwrap()));
                }
                let in_view = self.cached_input.as_ref().unwrap().1.clone();
                let slot = &mut self.nv12_pool[slot_idx];

                let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(Some(in_view)),
                    ..Default::default()
                };
                let res = self.video_context.VideoProcessorBlt(
                    &self.processor,
                    &slot.out_view,
                    0,
                    std::slice::from_ref(&stream),
                );
                // Гарантовано звільняємо тимчасове COM-посилання (кешований view лишається у `cached_input`).
                std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
                res?;
                if let Some(ref q) = slot.fence {
                    self.context.End(q);
                    slot.fence_pending = true;
                }
                self.context.Flush();
                Ok(slot.tex.clone())
            }
        }
    }
}

#[cfg(windows)]
pub use imp::D3d11ColorConverter;

#[cfg(all(test, windows))]
mod tests {
    use super::imp::resolve_input_color_space;
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020,
        DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
        DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020, DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709,
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    };

    #[test]
    fn resolves_r10g10b10a2_color_space_from_output_desc1() {
        assert_eq!(
            resolve_input_color_space(
                DXGI_FORMAT_R10G10B10A2_UNORM,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020),
            ),
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020
        );
        assert_eq!(
            resolve_input_color_space(
                DXGI_FORMAT_R10G10B10A2_UNORM,
                Some(DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020),
            ),
            DXGI_COLOR_SPACE_RGB_STUDIO_G2084_NONE_P2020
        );
        // 10-bit SDR monitor must NOT be mapped as HDR10 PQ BT.2020.
        assert_eq!(
            resolve_input_color_space(
                DXGI_FORMAT_R10G10B10A2_UNORM,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709),
            ),
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        );
        assert_eq!(
            resolve_input_color_space(
                DXGI_FORMAT_R10G10B10A2_UNORM,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020),
            ),
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P2020
        );
        // Missing IDXGIOutput6 metadata falls back safely to SDR BT.709.
        assert_eq!(
            resolve_input_color_space(DXGI_FORMAT_R10G10B10A2_UNORM, None),
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        );
    }

    #[test]
    fn resolves_scrgb_and_bgra_color_spaces() {
        assert_eq!(
            resolve_input_color_space(
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020),
            ),
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
        );
        assert_eq!(
            resolve_input_color_space(DXGI_FORMAT_R16G16B16A16_FLOAT, None),
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709
        );
        assert_eq!(
            resolve_input_color_space(
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Some(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020),
            ),
            DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709
        );
        assert_eq!(
            resolve_input_color_space(
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Some(DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709),
            ),
            DXGI_COLOR_SPACE_RGB_STUDIO_G22_NONE_P709
        );
    }
}
