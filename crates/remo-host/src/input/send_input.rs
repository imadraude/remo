//! Низькорівнева ін'єкція миші та клавіатури на Windows через SendInput (scan codes + relative mouse).

use remo_proto::input::InputEvent;

#[cfg(windows)]
mod imp {
    use super::*;
    use remo_proto::input::mouse_btn;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
        MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    };
    const XBUTTON1: u32 = 0x0001;
    const XBUTTON2: u32 = 0x0002;

    pub fn inject_mouse_or_key(event: InputEvent) {
        let mut input = match event {
            InputEvent::MouseMoveRelative { dx, dy } => INPUT {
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
            },
            InputEvent::MouseMoveAbsolute { x_norm, y_norm } => INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: x_norm as i32,
                        dy: y_norm as i32,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            InputEvent::MouseButton { button, down } => {
                let (flags, data) = match (button, down) {
                    (mouse_btn::LEFT, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                    (mouse_btn::LEFT, false) => (MOUSEEVENTF_LEFTUP, 0),
                    (mouse_btn::RIGHT, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                    (mouse_btn::RIGHT, false) => (MOUSEEVENTF_RIGHTUP, 0),
                    (mouse_btn::MIDDLE, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                    (mouse_btn::MIDDLE, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                    (mouse_btn::X1, true) => (MOUSEEVENTF_XDOWN, XBUTTON1 as u32),
                    (mouse_btn::X1, false) => (MOUSEEVENTF_XUP, XBUTTON1 as u32),
                    (mouse_btn::X2, true) => (MOUSEEVENTF_XDOWN, XBUTTON2 as u32),
                    (mouse_btn::X2, false) => (MOUSEEVENTF_XUP, XBUTTON2 as u32),
                    _ => return,
                };
                INPUT {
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
                }
            }
            InputEvent::MouseWheel { delta_x, delta_y } => {
                if delta_y != 0 {
                    let wy = INPUT {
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
                    };
                    unsafe {
                        let _ = SendInput(&[wy], std::mem::size_of::<INPUT>() as i32);
                    }
                }
                if delta_x == 0 {
                    return;
                }
                INPUT {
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
                INPUT {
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
                }
            }
            _ => return,
        };
        unsafe {
            let _ = SendInput(
                std::slice::from_mut(&mut input),
                std::mem::size_of::<INPUT>() as i32,
            );
        }
    }
}

#[cfg(windows)]
pub use imp::inject_mouse_or_key;

#[cfg(not(windows))]
pub fn inject_mouse_or_key(_event: InputEvent) {}
