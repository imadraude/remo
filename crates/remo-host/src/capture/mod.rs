pub mod dxgi;

use remo_proto::codec::DisplayInfo;

/// Результат захоплення кадру.
/// На Windows містить посилання/клонований GPU `ID3D11Texture2D` без копіювання в RAM.
#[cfg(windows)]
pub struct CapturedFrame {
    pub texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
}

#[cfg(not(windows))]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub timestamp_us: u64,
}

pub fn enumerate_displays() -> Vec<DisplayInfo> {
    #[cfg(windows)]
    {
        dxgi::enumerate_dxgi_displays()
    }
    #[cfg(not(windows))]
    {
        vec![DisplayInfo {
            index: 0,
            name: "Synthetic Display".to_string(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            primary: true,
        }]
    }
}
