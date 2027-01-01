use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use remo_proto::input::{mouse_btn, GamepadState, InputEvent, InputPacket};

/// Максимальний час тиші від клієнта, після якого хост примусово відпускає всі затиснуті клавіші/кнопки.
pub const WATCHDOG_TIMEOUT: Duration = Duration::from_millis(500);

/// Об'єднує часті відносні переміщення миші в один пакет, а натискання клавіш/кнопок відправляє одразу.
#[derive(Debug, Default)]
pub struct InputCoalescer {
    pending_rel_dx: i32,
    pending_rel_dy: i32,
    pending_events: Vec<InputEvent>,
    pressed_mouse_mask: u8,
}

impl InputCoalescer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Додає подію. Повертає `true`, якщо пакет бажано відправити негайно (клавіша, клік, геймпад).
    pub fn push(&mut self, event: InputEvent) -> bool {
        match event {
            InputEvent::MouseMoveRelative { dx, dy } => {
                self.pending_rel_dx += dx as i32;
                self.pending_rel_dy += dy as i32;
                false
            }
            InputEvent::MouseButton { button, down } => {
                if down {
                    self.pressed_mouse_mask |= button;
                } else {
                    self.pressed_mouse_mask &= !button;
                }
                self.flush_rel_mouse_into_queue();
                self.pending_events.push(event);
                true
            }
            other => {
                self.flush_rel_mouse_into_queue();
                self.pending_events.push(other);
                true
            }
        }
    }

    fn flush_rel_mouse_into_queue(&mut self) {
        while self.pending_rel_dx != 0 || self.pending_rel_dy != 0 {
            let dx = self.pending_rel_dx.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            let dy = self.pending_rel_dy.clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            self.pending_rel_dx -= dx as i32;
            self.pending_rel_dy -= dy as i32;
            self.pending_events
                .push(InputEvent::MouseMoveRelative { dx, dy });
        }
    }

    /// Формує пакет для відправки або повертає `None`, якщо накопичених подій немає.
    pub fn drain_packet(&mut self, client_timestamp_us: u64) -> Option<InputPacket> {
        self.flush_rel_mouse_into_queue();
        if self.pending_events.is_empty() {
            return None;
        }
        let events = std::mem::take(&mut self.pending_events);
        Some(InputPacket {
            client_timestamp_us,
            pressed_mouse_mask: self.pressed_mouse_mask,
            events,
        })
    }

    pub fn heartbeat_packet(&self, client_timestamp_us: u64) -> InputPacket {
        InputPacket {
            client_timestamp_us,
            pressed_mouse_mask: self.pressed_mouse_mask,
            events: vec![InputEvent::Heartbeat],
        }
    }
}

/// Захист від «залипання» клавіш/кнопок/стіків при обриві Wi-Fi на хості.
#[derive(Debug)]
pub struct InputWatchdog {
    timeout: Duration,
    last_activity: Option<Instant>,
    pressed_keys: BTreeSet<(u16, bool)>,
    pressed_mouse_mask: u8,
    active_gamepads: BTreeMap<u8, GamepadState>,
}

impl Default for InputWatchdog {
    fn default() -> Self {
        Self::new(WATCHDOG_TIMEOUT)
    }
}

impl InputWatchdog {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            last_activity: None,
            pressed_keys: BTreeSet::new(),
            pressed_mouse_mask: 0,
            active_gamepads: BTreeMap::new(),
        }
    }

    /// Реєструє вхідний пакет та повертає додаткові події корекції кнопок миші,
    /// якщо бітова маска не співпала через попередньо втрачений пакет.
    pub fn observe_packet(&mut self, packet: &InputPacket, now: Instant) -> Vec<InputEvent> {
        self.last_activity = Some(now);
        let mut corrections = Vec::new();
        for ev in &packet.events {
            match *ev {
                InputEvent::KeyEvent {
                    scan_code,
                    extended,
                    down,
                } => {
                    if down {
                        self.pressed_keys.insert((scan_code, extended));
                    } else {
                        self.pressed_keys.remove(&(scan_code, extended));
                    }
                }
                InputEvent::MouseButton { button, down } => {
                    if down {
                        self.pressed_mouse_mask |= button;
                    } else {
                        self.pressed_mouse_mask &= !button;
                    }
                }
                InputEvent::Gamepad(state) => {
                    if state == GamepadState::neutral(state.slot) {
                        self.active_gamepads.remove(&state.slot);
                    } else {
                        self.active_gamepads.insert(state.slot, state);
                    }
                }
                _ => {}
            }
        }

        // Синхронізуємо фактичний стан кнопок миші з переданою надлишковою маскою.
        let diff = self.pressed_mouse_mask ^ packet.pressed_mouse_mask;
        if diff != 0 {
            for bit in [
                mouse_btn::LEFT,
                mouse_btn::RIGHT,
                mouse_btn::MIDDLE,
                mouse_btn::X1,
                mouse_btn::X2,
            ] {
                if (diff & bit) != 0 {
                    let down = (packet.pressed_mouse_mask & bit) != 0;
                    corrections.push(InputEvent::MouseButton { button: bit, down });
                }
            }
            self.pressed_mouse_mask = packet.pressed_mouse_mask;
        }
        corrections
    }

    /// Якщо клієнт мовчить довше `timeout`, повертає повний список подій для відпускання всього вводу.
    pub fn poll_timeout(&mut self, now: Instant) -> Vec<InputEvent> {
        let Some(last) = self.last_activity else {
            return Vec::new();
        };
        if now.duration_since(last) < self.timeout {
            return Vec::new();
        }
        self.release_all()
    }

    pub fn release_all(&mut self) -> Vec<InputEvent> {
        self.last_activity = None;
        let mut events = Vec::new();
        for (scan_code, extended) in std::mem::take(&mut self.pressed_keys) {
            events.push(InputEvent::KeyEvent {
                scan_code,
                extended,
                down: false,
            });
        }
        for bit in [
            mouse_btn::LEFT,
            mouse_btn::RIGHT,
            mouse_btn::MIDDLE,
            mouse_btn::X1,
            mouse_btn::X2,
        ] {
            if (self.pressed_mouse_mask & bit) != 0 {
                events.push(InputEvent::MouseButton {
                    button: bit,
                    down: false,
                });
            }
        }
        self.pressed_mouse_mask = 0;
        for slot in std::mem::take(&mut self.active_gamepads).into_keys() {
            events.push(InputEvent::Gamepad(GamepadState::neutral(slot)));
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_relative_mouse_and_flushes_on_click() {
        let mut c = InputCoalescer::new();
        assert!(!c.push(InputEvent::MouseMoveRelative { dx: 3, dy: -2 }));
        assert!(!c.push(InputEvent::MouseMoveRelative { dx: 7, dy: 5 }));
        assert!(c.push(InputEvent::MouseButton {
            button: mouse_btn::LEFT,
            down: true
        }));
        let pkt = c.drain_packet(100).unwrap();
        assert_eq!(pkt.pressed_mouse_mask, mouse_btn::LEFT);
        assert_eq!(
            pkt.events,
            vec![
                InputEvent::MouseMoveRelative { dx: 10, dy: 3 },
                InputEvent::MouseButton {
                    button: mouse_btn::LEFT,
                    down: true
                }
            ]
        );
    }

    #[test]
    fn watchdog_releases_stuck_keys_and_gamepad() {
        let mut wd = InputWatchdog::new(Duration::from_millis(500));
        let t0 = Instant::now();
        let pkt = InputPacket {
            client_timestamp_us: 1,
            pressed_mouse_mask: mouse_btn::LEFT,
            events: vec![
                InputEvent::KeyEvent {
                    scan_code: 0x11, // W
                    extended: false,
                    down: true,
                },
                InputEvent::MouseButton {
                    button: mouse_btn::LEFT,
                    down: true,
                },
                InputEvent::Gamepad(GamepadState {
                    slot: 0,
                    buttons: 0x1000,
                    left_trigger: 200,
                    right_trigger: 0,
                    thumb_lx: 30000,
                    thumb_ly: 0,
                    thumb_rx: 0,
                    thumb_ry: 0,
                }),
            ],
        };
        assert!(wd.observe_packet(&pkt, t0).is_empty());
        assert!(wd.poll_timeout(t0 + Duration::from_millis(200)).is_empty());
        let releases = wd.poll_timeout(t0 + Duration::from_millis(600));
        assert_eq!(releases.len(), 3);
        assert!(releases.contains(&InputEvent::KeyEvent {
            scan_code: 0x11,
            extended: false,
            down: false
        }));
        assert!(releases.contains(&InputEvent::MouseButton {
            button: mouse_btn::LEFT,
            down: false
        }));
        assert!(releases.contains(&InputEvent::Gamepad(GamepadState::neutral(0))));
    }
}
