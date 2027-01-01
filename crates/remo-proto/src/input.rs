use serde::{Deserialize, Serialize};

/// Кнопки миші (бітова маска).
pub mod mouse_btn {
    pub const LEFT: u8 = 1 << 0;
    pub const RIGHT: u8 = 1 << 1;
    pub const MIDDLE: u8 = 1 << 2;
    pub const X1: u8 = 1 << 3;
    pub const X2: u8 = 1 << 4;
}

/// Кнопки Xbox 360 геймпада (XINPUT_GAMEPAD_*).
pub mod gamepad_btn {
    pub const DPAD_UP: u16 = 0x0001;
    pub const DPAD_DOWN: u16 = 0x0002;
    pub const DPAD_LEFT: u16 = 0x0004;
    pub const DPAD_RIGHT: u16 = 0x0008;
    pub const START: u16 = 0x0010;
    pub const BACK: u16 = 0x0020;
    pub const LEFT_THUMB: u16 = 0x0040;
    pub const RIGHT_THUMB: u16 = 0x0080;
    pub const LEFT_SHOULDER: u16 = 0x0100;
    pub const RIGHT_SHOULDER: u16 = 0x0200;
    pub const GUIDE: u16 = 0x0400;
    pub const A: u16 = 0x1000;
    pub const B: u16 = 0x2000;
    pub const X: u16 = 0x4000;
    pub const Y: u16 = 0x8000;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GamepadState {
    pub slot: u8,
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

impl GamepadState {
    pub const fn neutral(slot: u8) -> Self {
        Self {
            slot,
            buttons: 0,
            left_trigger: 0,
            right_trigger: 0,
            thumb_lx: 0,
            thumb_ly: 0,
            thumb_rx: 0,
            thumb_ry: 0,
        }
    }
}

/// Окрема подія вводу від клієнта до хоста.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputEvent {
    /// Відносне зміщення миші (критично для 3D/FPS ігор).
    MouseMoveRelative { dx: i16, dy: i16 },
    /// Абсолютна позиція (0..=65535) для десктопного тач-режиму.
    MouseMoveAbsolute { x_norm: u16, y_norm: u16 },
    /// Зміна стану кнопки миші (маска з `mouse_btn`).
    MouseButton { button: u8, down: bool },
    /// Колесо прокрутки (стандартні кроки Windows WHEEL_DELTA = 120).
    MouseWheel { delta_x: i16, delta_y: i16 },
    /// Апаратний scan-код клавіатури (PS/2 Set 1, щоб працював DirectInput/Raw Input).
    KeyEvent {
        scan_code: u16,
        extended: bool,
        down: bool,
    },
    /// Повний стан віртуального контролера Xbox 360.
    Gamepad(GamepadState),
    /// Keepalive для input watchdog (підтверджує, що клієнт живий).
    Heartbeat,
}

/// UDP-пакет вводу: містить нові події + актуальну маску натиснутих кнопок миші,
/// що гарантує відновлення стану навіть після втраченого пакета.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputPacket {
    pub client_timestamp_us: u64,
    pub pressed_mouse_mask: u8,
    pub events: Vec<InputEvent>,
}

/// Зворотний зв'язок від хоста або клієнта на UDP каналі `Feedback`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FeedbackEvent {
    /// Запит миттєвого IDR/keyframe після невідновлюваної втрати FEC.
    RequestIdr { last_good_frame_id: u32 },
    /// Вібрація віртуального геймпада (Host → Client).
    Rumble {
        slot: u8,
        large_motor: u8,
        small_motor: u8,
    },
    /// Телеметрія для адаптивного FEC та бітрейту.
    ReceiverStats {
        last_frame_id: u32,
        loss_permille: u16,
        fec_recovered_frames: u32,
        dropped_frames: u32,
        jitter_us: u32,
    },
    /// Мітка часу для вимірювання RTT без TCP.
    Ping { timestamp_us: u64 },
    Pong { echoed_timestamp_us: u64 },
}
