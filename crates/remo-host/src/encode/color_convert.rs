//! GPU-конвертація BGRA8 → NV12 (та масштабування) через ID3D11VideoProcessor без копіювання в RAM.

#[cfg(windows)]
mod imp {
    use windows::core::Interface;
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Direct3D11::{
        ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext,
        ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
        ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET,
        D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
        D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
        D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
    };

    pub struct D3d11ColorConverter {
        video_device: ID3D11VideoDevice,
        video_context: ID3D11VideoContext,
        enumerator: ID3D11VideoProcessorEnumerator,
        processor: ID3D11VideoProcessor,
        pub nv12_texture: ID3D11Texture2D,
        out_view: ID3D11VideoProcessorOutputView,
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
    }

    impl D3d11ColorConverter {
        pub fn new(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            src_w: u32,
            src_h: u32,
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
                        Numerator: fps,
                        Denominator: 1,
                    },
                    InputWidth: src_w,
                    InputHeight: src_h,
                    OutputFrameRate: DXGI_RATIONAL {
                        Numerator: fps,
                        Denominator: 1,
                    },
                    OutputWidth: dst_w,
                    OutputHeight: dst_h,
                    Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
                };
                let enumerator = video_device.CreateVideoProcessorEnumerator(&content_desc)?;
                let processor = video_device.CreateVideoProcessor(&enumerator, 0)?;

                // NV12 вимагає парних розмірів.
                let aligned_w = dst_w & !1;
                let aligned_h = dst_h & !1;
                let nv12_desc = D3D11_TEXTURE2D_DESC {
                    Width: aligned_w,
                    Height: aligned_h,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut nv12_texture = None;
                device.CreateTexture2D(&nv12_desc, None, Some(&mut nv12_texture))?;
                let nv12_texture = nv12_texture.unwrap();

                let out_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                    ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                    },
                };
                let mut out_view = None;
                video_device.CreateVideoProcessorOutputView(
                    &nv12_texture,
                    &enumerator,
                    &out_desc,
                    Some(&mut out_view),
                )?;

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
                video_context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&src_rect));
                video_context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dst_rect));
                video_context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&dst_rect));

                Ok(Self {
                    video_device,
                    video_context,
                    enumerator,
                    processor,
                    nv12_texture,
                    out_view: out_view.unwrap(),
                    src_w,
                    src_h,
                    dst_w: aligned_w,
                    dst_h: aligned_h,
                })
            }
        }

        pub fn dimensions(&self) -> (u32, u32, u32, u32) {
            (self.src_w, self.src_h, self.dst_w, self.dst_h)
        }

        /// Конвертує `src_bgra` у `self.nv12_texture` повністю на GPU.
        pub fn convert(&self, src_bgra: &ID3D11Texture2D) -> windows::core::Result<()> {
            unsafe {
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

                let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                    Enable: true.into(),
                    pInputSurface: std::mem::ManuallyDrop::new(in_view),
                    ..Default::default()
                };
                let res = self
                    .video_context
                    .VideoProcessorBlt(&self.processor, &self.out_view, 0, &[stream]);
                // Звільняємо ManuallyDrop посилання після blt.
                let _ = res;
                res
            }
        }
    }
}

#[cfg(windows)]
pub use imp::D3d11ColorConverter;
