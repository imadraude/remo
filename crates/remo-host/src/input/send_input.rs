//! Низькорівнева ін'єкція миші та клавіатури на Windows через SendInput (scan codes + relative mouse).

use remo_proto::input::InputEvent;

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::capture::DisplayBounds;
    use remo_proto::input::mouse_btn;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use tracing::warn;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
        MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

    const XBUTTON1: u32 = 0x0001;
    const XBUTTON2: u32 = 0x0002;
    const METRICS_CACHE_TTL: Duration = Duration::from_secs(1);
    static SEND_FAIL_COUNT: AtomicU64 = AtomicU64::new(0);

    #[derive(Clone, Copy)]
    struct VirtualDesktopMetrics {
        left: i32,
        top: i32,
        width: i32,
        height: i32,
    }

    static METRICS_CACHE: OnceLock<Mutex<Option<(Instant, VirtualDesktopMetrics)>>> = OnceLock::new();

    pub fn invalidate_metrics_cache() {
        if let Some(cache) = METRICS_CACHE.get() {
            if let Ok(mut guard) = cache.lock() {
                *guard = None;
            }
        }
    }

    fn virtual_desktop_metrics() -> VirtualDesktopMetrics {
        let cache = METRICS_CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock() {
            if let Some((ts, metrics)) = guard.as_ref() {
                if ts.elapsed() < METRICS_CACHE_TTL {
                    return *metrics;
                }
            }
        }
        let metrics = unsafe {
            VirtualDesktopMetrics {
                left: GetSystemMetrics(SM_XVIRTUALSCREEN),
                top: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
            }
        };
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((Instant::now(), metrics));
        }
        metrics
    }

    fn map_to_virtual_desktop(x_norm: u16, y_norm: u16, bounds: Option<DisplayBounds>) -> (i32, i32) {
        let Some(b) = bounds else {
            return (x_norm as i32, y_norm as i32);
        };
        let m = virtual_desktop_metrics();
        let abs_x =
            b.left + ((x_norm as f64 / 65535.0) * b.width.saturating_sub(1) as f64).round() as i32;
        let abs_y =
            b.top + ((y_norm as f64 / 65535.0) * b.height.saturating_sub(1) as f64).round() as i32;
        let vx = (((abs_x - m.left) as f64 / (m.width - 1).max(1) as f64) * 65535.0).round() as i32;
        let vy = (((abs_y - m.top) as f64 / (m.height - 1).max(1) as f64) * 65535.0).round() as i32;
        (vx.clamp(0, 65535), vy.clamp(0, 65535))
    }

    pub struct InputBatch {
        items: Vec<INPUT>,
    }

    impl Default for InputBatch {
        fn default() -> Self {
            Self::new()
        }
    }

    impl InputBatch {
        pub fn new() -> Self {
            Self {
                items: Vec::with_capacity(16),
            }
        }

        pub fn push(&mut self, event: InputEvent, display_bounds: Option<DisplayBounds>) {
            match event {
                InputEvent::MouseMoveRelative { dx, dy } => self.items.push(INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: dx as i32,
                            dy: dy as i32,
                            mouseData: 0,
                            dwFlags: MOUSEEVENTF_MOVE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }),
                InputEvent::MouseMoveAbsolute { x_norm, y_norm } => {
                    let (dx, dy) = map_to_virtual_desktop(x_norm, y_norm, display_bounds);
                    self.items.push(INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx,
                                dy,
                                mouseData: 0,
                                dwFlags: MOUSEEVENTF_MOVE
                                    | MOUSEEVENTF_ABSOLUTE
                                    | MOUSEEVENTF_VIRTUALDESK,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                }
                InputEvent::MouseButton { button, down } => {
                    let (flags, data) = match (button, down) {
                        (mouse_btn::LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                        (mouse_btn::LEFT, false) => (MOUSEEVENTF_LEFTUP, 0),
                        (mouse_btn::RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                        (mouse_btn::RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0),
                        (mouse_btn::MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                        (mouse_btn::MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                        (mouse_btn::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
                        (mouse_btn::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1),
                        (mouse_btn::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
                        (mouse_btn::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2),
                        _ => return,
                    };
                    self.items.push(INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: 0,
                                dy: 0,
                                mouseData: data,
                                dwFlags: flags,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                }
                InputEvent::MouseWheel { delta_x, delta_y } => {
                    if delta_y != 0 {
                        self.items.push(INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: 0,
                                    dy: 0,
                                    mouseData: delta_y as i32 as u32,
                                    dwFlags: MOUSEEVENTF_WHEEL,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        });
                    }
                    if delta_x != 0 {
                        self.items.push(INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: 0,
                                    dy: 0,
                                    mouseData: delta_x as i32 as u32,
                                    dwFlags: MOUSEEVENTF_HWHEEL,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        });
                    }
                }
                InputEvent::KeyEvent {
                    scan_code,
                    extended,
                    down,
                } => {
                    let mut flags = KEYEVENTF_SCANCODE;
                    if extended {
                        flags |= KEYEVENTF_EXTENDEDKEY;
                    }
                    if !down {
                        flags |= KEYEVENTF_KEYUP;
                    }
                    self.items.push(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                                wScan: scan_code,
                                dwFlags: flags,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    });
                }
                _ => {}
            }
        }

        pub fn flush(&mut self) {
            if self.items.is_empty() {
                return;
            }
            send_slice(&self.items);
            self.items.clear();
        }
    }

    #[allow(dead_code)]
    pub fn inject_mouse_or_key(event: InputEvent, display_bounds: Option<DisplayBounds>) {
        let mut batch = InputBatch::new();
        batch.push(event, display_bounds);
        batch.flush();
    }

    fn send_slice(inputs: &[INPUT]) {
        unsafe {
            let sent = SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
            if sent < inputs.len() as u32 {
                let n = SEND_FAIL_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(500) {
                    warn!(
                        failures = n,
                        sent,
                        requested = inputs.len(),
                        "SendInput sent fewer events than requested (UIPI/UAC/blocked desktop?)"
                    );
                }
            }
        }
    }
}

#[cfg(windows)]
pub use imp::{invalidate_metrics_cache, InputBatch};

#[cfg(not(windows))]
pub struct InputBatch;

#[cfg(not(windows))]
impl InputBatch {
    pub fn new() -> Self {
        Self
    }
    pub fn push(&mut self, _event: InputEvent, _display_bounds: Option<()>) {}
    pub fn flush(&mut self) {}
}
