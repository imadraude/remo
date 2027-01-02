pub mod dxgi;

use remo_proto::codec::DisplayInfo;

/// Результат захоплення кадру.
/// На Windows містить посилання/клонований GPU `ID3D11Texture2D` без копіювання в RAM.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayBounds {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

#[cfg(windows)]
pub struct CapturedFrame {
    pub texture: windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    pub color_space: Option<windows::Win32::Graphics::Dxgi::Common::DXGI_COLOR_SPACE_TYPE>,
    pub timestamp_us: u64,
}

#[cfg(windows)]
const DISPLAY_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(2);

pub fn enumerate_displays() -> Vec<DisplayInfo> {
    #[cfg(windows)]
    {
        use std::sync::{Mutex, OnceLock};
        use std::time::Instant;

        type DisplayCache = Mutex<Option<(Instant, Vec<DisplayInfo>)>>;
        static CACHE: OnceLock<DisplayCache> = OnceLock::new();
        let cache = CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock() {
            if let Some((ts, list)) = guard.as_ref() {
                if ts.elapsed() < DISPLAY_CACHE_TTL {
                    return list.clone();
                }
            }
        }
        let fresh = dxgi::enumerate_dxgi_displays();
        if !fresh.is_empty() {
            if let Ok(mut guard) = cache.lock() {
                *guard = Some((Instant::now(), fresh.clone()));
            }
        }
        fresh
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
