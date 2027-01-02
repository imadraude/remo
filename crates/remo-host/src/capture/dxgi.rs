//! Zero-copy захоплення екрана Windows 10/11 через DXGI Desktop Duplication.

#[cfg(windows)]
mod imp {
    use remo_proto::codec::DisplayInfo;
    use std::time::{Duration, Instant};
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
        D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_COLOR_SPACE_TYPE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutput6,
        IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND,
        DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    };

    const COLOR_SPACE_POLL_INTERVAL: Duration = Duration::from_secs(1);

    pub struct DxgiCapturer {
        pub device: ID3D11Device,
        pub context: ID3D11DeviceContext,
        duplication: IDXGIOutputDuplication,
        output6: Option<IDXGIOutput6>,
        staging_gpu: ID3D11Texture2D,
        pub staging_format: DXGI_FORMAT,
        pub color_space: Option<DXGI_COLOR_SPACE_TYPE>,
        last_color_space_check: Instant,
        pub width: u32,
        pub height: u32,
        pub bounds: super::super::DisplayBounds,
        local_output_index: u32,
        adapter_index: u32,
        has_frame: bool,
        last_timestamp_us: u64,
        start_time: Instant,
    }

    impl DxgiCapturer {
        pub fn new(global_output_index: u32) -> windows::core::Result<Self> {
            unsafe {
                let (adapter, adapter_index, local_output_index) =
                    find_adapter_and_output(global_output_index)?;

                let mut device = None;
                let mut context = None;
                let adapter_base: windows::Win32::Graphics::Dxgi::IDXGIAdapter = adapter.cast()?;
                // Пробуємо з VIDEO_SUPPORT, при відмові драйвера — fallback на BGRA_SUPPORT.
                let res = D3D11CreateDevice(
                    Some(&adapter_base),
                    D3D_DRIVER_TYPE_UNKNOWN,
                    windows::Win32::Foundation::HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                );
                if res.is_err() {
                    device = None;
                    context = None;
                    D3D11CreateDevice(
                        Some(&adapter_base),
                        D3D_DRIVER_TYPE_UNKNOWN,
                        windows::Win32::Foundation::HMODULE::default(),
                        D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                        None,
                        D3D11_SDK_VERSION,
                        Some(&mut device),
                        None,
                        Some(&mut context),
                    )?;
                }
                let device = device.unwrap();
                let context = context.unwrap();

                // Обов'язковий захист при спільному використанні D3D11 між DXGI, VideoProcessor і Async MFT.
                if let Ok(mt) = device.cast::<ID3D11Multithread>() {
                    let _ = mt.SetMultithreadProtected(true);
                }

                let (duplication, output6, bounds, color_space) =
                    create_duplication_on_adapter(&device, adapter_index, local_output_index)?;
                let staging_format = DXGI_FORMAT_B8G8R8A8_UNORM;
                let staging_gpu =
                    create_staging_texture(&device, bounds.width, bounds.height, staging_format)?;

                let now = Instant::now();
                Ok(Self {
                    device,
                    context,
                    duplication,
                    output6,
                    staging_gpu,
                    staging_format,
                    color_space,
                    last_color_space_check: now,
                    width: bounds.width,
                    height: bounds.height,
                    bounds,
                    local_output_index,
                    adapter_index,
                    has_frame: false,
                    last_timestamp_us: 0,
                    start_time: now,
                })
            }
        }

        /// Захоплює кадр у GPU VRAM без копіювання в системну RAM.
        /// Повертає `Ok(None)` на таймауті або коли оновився лише курсор (`LastPresentTime == 0`).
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
                        let (dup, output6, bounds, color_space) = create_duplication_on_adapter(
                            &self.device,
                            self.adapter_index,
                            self.local_output_index,
                        )?;
                        if bounds.width != self.width || bounds.height != self.height {
                            self.staging_gpu = create_staging_texture(
                                &self.device,
                                bounds.width,
                                bounds.height,
                                self.staging_format,
                            )?;
                            self.has_frame = false;
                        }
                        self.duplication = dup;
                        self.output6 = output6;
                        self.color_space = color_space;
                        self.last_color_space_check = Instant::now();
                        self.bounds = bounds;
                        self.width = bounds.width;
                        self.height = bounds.height;
                        return Ok(None);
                    }
                    Err(e) => return Err(e),
                }

                // Гарантуємо ReleaseFrame() на всіх шляхах виходу (включно з помилками cast/create_staging_texture).
                struct FrameReleaseGuard<'a>(&'a IDXGIOutputDuplication);
                impl Drop for FrameReleaseGuard<'_> {
                    fn drop(&mut self) {
                        unsafe {
                            let _ = self.0.ReleaseFrame();
                        }
                    }
                }
                let _frame_guard = FrameReleaseGuard(&self.duplication);

                // Якщо оновився лише курсор без нового кадру робочого столу — пропускаємо.
                if frame_info.LastPresentTime == 0 {
                    return Ok(None);
                }

                let Some(res) = resource else {
                    return Ok(None);
                };
                let src_tex: ID3D11Texture2D = res.cast()?;
                let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                src_tex.GetDesc(&mut src_desc);

                // Динамічно підлаштовуємо формат, колірний простір і розмір (наприклад HDR R10G10B10A2 або 10-bit SDR).
                let mut need_cs_refresh = false;
                if src_desc.Width != self.width
                    || src_desc.Height != self.height
                    || src_desc.Format != self.staging_format
                {
                    self.staging_gpu = create_staging_texture(
                        &self.device,
                        src_desc.Width,
                        src_desc.Height,
                        src_desc.Format,
                    )?;
                    self.width = src_desc.Width;
                    self.height = src_desc.Height;
                    self.bounds.width = src_desc.Width;
                    self.bounds.height = src_desc.Height;
                    self.staging_format = src_desc.Format;
                    need_cs_refresh = true;
                } else if self.last_color_space_check.elapsed() >= COLOR_SPACE_POLL_INTERVAL {
                    need_cs_refresh = true;
                }

                // Швидка GPU-to-GPU копія (VRAM → VRAM), щоб одразу звільнити DXGI swapchain.
                self.context.CopyResource(&self.staging_gpu, &src_tex);
                self.has_frame = true;
                drop(_frame_guard);

                if need_cs_refresh {
                    self.refresh_color_space();
                }

                let ts = self.next_timestamp_us();
                Ok(Some(super::super::CapturedFrame {
                    texture: self.staging_gpu.clone(),
                    width: self.width,
                    height: self.height,
                    format: self.staging_format,
                    color_space: self.color_space,
                    timestamp_us: ts,
                }))
            }
        }

        /// Повертає копію посилання на останню власну GPU-текстуру `staging_gpu`
        /// (уже після `ReleaseFrame()`), щоб негайно перекодувати IDR на статичному екрані.
        pub fn clone_last_frame(&mut self) -> Option<super::super::CapturedFrame> {
            if !self.has_frame {
                return None;
            }
            let ts = self.next_timestamp_us();
            Some(super::super::CapturedFrame {
                texture: self.staging_gpu.clone(),
                width: self.width,
                height: self.height,
                format: self.staging_format,
                color_space: self.color_space,
                timestamp_us: ts,
            })
        }

        fn next_timestamp_us(&mut self) -> u64 {
            let now_us = self.start_time.elapsed().as_micros() as u64;
            let ts = now_us.max(self.last_timestamp_us.saturating_add(1));
            self.last_timestamp_us = ts;
            ts
        }

        fn refresh_color_space(&mut self) {
            unsafe {
                if let Some(ref o6) = self.output6 {
                    if let Ok(desc1) = o6.GetDesc1() {
                        self.color_space = Some(desc1.ColorSpace);
                        self.last_color_space_check = Instant::now();
                        return;
                    }
                }
                let (o6, cs) =
                    query_adapter_output_color_space(self.adapter_index, self.local_output_index);
                self.output6 = o6;
                self.color_space = cs;
                self.last_color_space_check = Instant::now();
            }
        }
    }

    unsafe fn create_staging_texture(
        device: &ID3D11Device,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width.max(1),
            Height: height.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex = None;
        device.CreateTexture2D(&desc, None, Some(&mut tex))?;
        Ok(tex.unwrap())
    }

    unsafe fn find_adapter_and_output(
        global_output_index: u32,
    ) -> windows::core::Result<(IDXGIAdapter1, u32, u32)> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut current = 0u32;
        let mut adapter_idx = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
            let mut output_idx = 0u32;
            while let Ok(_output) = adapter.EnumOutputs(output_idx) {
                if current == global_output_index {
                    return Ok((adapter, adapter_idx, output_idx));
                }
                current += 1;
                output_idx += 1;
            }
            adapter_idx += 1;
        }
        Err(windows::core::Error::new(
            DXGI_ERROR_NOT_FOUND,
            format!("Display index {global_output_index} not found"),
        ))
    }

    unsafe fn query_adapter_output_color_space(
        adapter_index: u32,
        local_output_index: u32,
    ) -> (Option<IDXGIOutput6>, Option<DXGI_COLOR_SPACE_TYPE>) {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
            return (None, None);
        };
        let Ok(adapter) = factory.EnumAdapters1(adapter_index) else {
            return (None, None);
        };
        let Ok(output) = adapter.EnumOutputs(local_output_index) else {
            return (None, None);
        };
        let output6: Option<IDXGIOutput6> = output.cast().ok();
        let cs = output6
            .as_ref()
            .and_then(|o| o.GetDesc1().ok().map(|d| d.ColorSpace));
        (output6, cs)
    }

    unsafe fn create_duplication_on_adapter(
        device: &ID3D11Device,
        adapter_index: u32,
        local_output_index: u32,
    ) -> windows::core::Result<(
        IDXGIOutputDuplication,
        Option<IDXGIOutput6>,
        super::super::DisplayBounds,
        Option<DXGI_COLOR_SPACE_TYPE>,
    )> {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let adapter = factory.EnumAdapters1(adapter_index)?;
        let output = adapter.EnumOutputs(local_output_index)?;
        let desc = output.GetDesc()?;
        let output6: Option<IDXGIOutput6> = output.cast().ok();
        let color_space = output6
            .as_ref()
            .and_then(|o| o.GetDesc1().ok().map(|d| d.ColorSpace));
        let output1: IDXGIOutput1 = output.cast()?;
        let dup = output1.DuplicateOutput(device)?;
        let width = (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(0) as u32;
        let height = (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(0) as u32;
        Ok((
            dup,
            output6,
            super::super::DisplayBounds {
                left: desc.DesktopCoordinates.left,
                top: desc.DesktopCoordinates.top,
                width,
                height,
            },
            color_space,
        ))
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
                        let w =
                            (desc.DesktopCoordinates.right - desc.DesktopCoordinates.left).max(0)
                                as u32;
                        let h =
                            (desc.DesktopCoordinates.bottom - desc.DesktopCoordinates.top).max(0)
                                as u32;
                        let name_len = desc
                            .DeviceName
                            .iter()
                            .position(|&c| c == 0)
                            .unwrap_or(desc.DeviceName.len());
                        let name = String::from_utf16_lossy(&desc.DeviceName[..name_len]);
                        let refresh_hz = query_output_refresh_hz(&output, w, h).unwrap_or(60);
                        let primary =
                            desc.DesktopCoordinates.left == 0 && desc.DesktopCoordinates.top == 0;
                        out.push(DisplayInfo {
                            index: global_idx,
                            name,
                            width: w,
                            height: h,
                            refresh_hz,
                            primary,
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

    unsafe fn query_output_refresh_hz(
        output: &windows::Win32::Graphics::Dxgi::IDXGIOutput,
        w: u32,
        h: u32,
    ) -> Option<u32> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_MODE_DESC;
        let mut count = 0u32;
        if output
            .GetDisplayModeList(
                DXGI_FORMAT_B8G8R8A8_UNORM,
                windows::Win32::Graphics::Dxgi::DXGI_ENUM_MODES(0),
                &mut count,
                None,
            )
            .is_err()
            || count == 0
        {
            return None;
        }
        let mut modes = vec![DXGI_MODE_DESC::default(); count as usize];
        if output
            .GetDisplayModeList(
                DXGI_FORMAT_B8G8R8A8_UNORM,
                windows::Win32::Graphics::Dxgi::DXGI_ENUM_MODES(0),
                &mut count,
                Some(modes.as_mut_ptr()),
            )
            .is_err()
        {
            return None;
        }
        modes
            .into_iter()
            .filter(|m| m.Width == w && m.Height == h && m.RefreshRate.Denominator > 0)
            .map(|m| {
                (m.RefreshRate.Numerator as f32 / m.RefreshRate.Denominator as f32).round() as u32
            })
            .max()
    }
}

#[cfg(windows)]
pub use imp::{enumerate_dxgi_displays, DxgiCapturer};
