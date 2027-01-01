//! Zero-copy захоплення екрана Windows 10/11 через DXGI Desktop Duplication.

#[cfg(windows)]
mod imp {
    use remo_proto::codec::DisplayInfo;
    use std::time::Instant;
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication,
        IDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
        DXGI_OUTDUPL_FRAME_INFO,
    };

    pub struct DxgiCapturer {
        pub device: ID3D11Device,
        pub context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
        staging_gpu: ID3D11Texture2D,
        pub width: u32,
        pub height: u32,
        output_index: u32,
        start_time: Instant,
    }

    impl DxgiCapturer {
        pub fn new(output_index: u32) -> windows::core::Result<Self> {
            unsafe {
                let mut device = None;
                let mut context = None;
                let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    windows::Win32::Foundation::HMODULE::default(),
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )?;
                let device = device.unwrap();
                let context = context.unwrap();

                let (duplication, width, height) = create_duplication(&device, output_index)?;
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut staging_gpu = None;
                device.CreateTexture2D(&desc, None, Some(&mut staging_gpu))?;

                Ok(Self {
                    device,
                    context,
                    duplication,
                    staging_gpu: staging_gpu.unwrap(),
                    width,
                    height,
                    output_index,
                    start_time: Instant::now(),
                })
            }
        }

        /// Захоплює кадр у GPU VRAM без копіювання в системну RAM.
        /// Повертає `Ok(None)` на таймауті (екран не оновлювався).
        pub fn acquire_frame(
            &mut self,
            timeout_ms: u32,
        ) -> windows::core::Result<Option<super::super::CapturedFrame>> {
            unsafe {
                let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource = None;
                let hr = self
                    .duplication
                    .AcquireNextFrame(timeout_ms, &mut frame_info, &mut resource);
                match hr {
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                    Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                        // Переініціалізація при UAC, Alt+Tab, зміні роздільності чи exclusive fullscreen.
                        let (dup, w, h) = create_duplication(&self.device, self.output_index)?;
                        if w != self.width || h != self.height {
                            let desc = D3D11_TEXTURE2D_DESC {
                                Width: w,
                                Height: h,
                                MipLevels: 1,
                                ArraySize: 1,
                                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                                Usage: D3D11_USAGE_DEFAULT,
                                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                                CPUAccessFlags: 0,
                                MiscFlags: 0,
                            };
                            let mut staging_gpu = None;
                            self.device.CreateTexture2D(&desc, None, Some(&mut staging_gpu))?;
                            self.staging_gpu = staging_gpu.unwrap();
                        }
                        self.duplication = dup;
                        self.width = w;
                        self.height = h;
                        return Ok(None);
                    }
                    Err(e) => return Err(e),
                }

                let res = resource.unwrap();
                let src_tex: ID3D11Texture2D = res.cast()?;
                // Швидка GPU-to-GPU копія (VRAM → VRAM), щоб одразу звільнити DXGI swapchain.
                self.context.CopyResource(&self.staging_gpu, &src_tex);
                let _ = self.duplication.ReleaseFrame();

                Ok(Some(super::super::CapturedFrame {
                    texture: self.staging_gpu.clone(),
                    width: self.width,
                    height: self.height,
                    timestamp_us: self.start_time.elapsed().as_micros() as u64,
                }))
            }
        }
    }

    unsafe fn create_duplication(
        device: &ID3D11Device,
        target_index: u32,
    ) -> windows::core::Result<(IDXGIOutputDuplication, u32, u32)> {
        let dxgi_device: IDXGIDevice = device.cast()?;
        let adapter: IDXGIAdapter1 = dxgi_device.GetParent()?;
        let output = adapter.EnumOutputs(target_index)?;
        let desc = output.GetDesc()?;
        let output1: IDXGIOutput1 = output.cast()?;
        let dup = output1.DuplicateOutput(device)?;
        let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32;
        let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32;
        Ok((dup, width, height))
    }

    pub fn enumerate_dxgi_displays() -> Vec<DisplayInfo> {
        let mut out = Vec::new();
        unsafe {
            let Ok(factory): Result<IDXGIFactory1, _> = CreateDXGIFactory1() else {
                return out;
            };
            let mut global_idx = 0u32;
            let mut adapter_idx = 0u32;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                let mut output_idx = 0u32;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    if let Ok(desc) = output.GetDesc() {
                        let w = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left) as u32;
                        let h = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top) as u32;
                        let name_len = desc
                            .DeviceName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(desc.DeviceName.len());
                        let name = String::from_utf16_lossy(&desc.DeviceName[..name_len]);
                        out.push(DisplayInfo {
                            index: global_idx,
                            name,
                            width: w,
                            height: h,
                            refresh_hz: 60,
                            primary: global_idx == 0,
                        });
                        global_idx += 1;
                    }
                    output_idx += 1;
                }
                adapter_idx += 1;
            }
        }
        out
    }
}

#[cfg(windows)]
pub use imp::{enumerate_dxgi_displays, DxgiCapturer};
