use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use remo_proto::input::{mouse_btn, GamepadState, InputEvent, InputPacket};

/// Максимальний час тиші від клієнта, після якого хост примусово відпускає всі затиснуті клавіші/кнопки.
pub const WATCHDOG_TIMEOUT: Duration = Duration::from_millis(500);
/// Ліміт одночасно відстежуваних клавіш для захисту від шторму `SendInput` при збої/атаці.
pub const MAX_PRESSED_KEYS: usize = 256;

/// Об'єднує часті відносні переміщення миші в один пакет, а натискання клавіш/кнопок відправляє одразу.
#[derive(Debug, Default)]
pub struct InputCoalescer {
    pending_rel_dx: i32,
    pending_rel_dy: i32,
    pending_events: Vec<InputEvent>,
    pressed_mouse_mask: u8,
    drained_start_mask: u8,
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

    /// Формує пакет для відправки разом із точною початковою маскою кнопок миші.
    pub fn drain_packet_with_start_mask(
        &mut self,
        client_timestamp_us: u64,
    ) -> Option<(u8, InputPacket)> {
        self.flush_rel_mouse_into_queue();
        if self.pending_events.is_empty() {
            return None;
        }
        let start_mask = self.drained_start_mask;
        self.drained_start_mask = self.pressed_mouse_mask;
        let events = std::mem::take(&mut self.pending_events);
        Some((
            start_mask,
            InputPacket {
                client_timestamp_us,
                pressed_mouse_mask: self.pressed_mouse_mask,
                events,
            },
        ))
    }

    /// Формує пакет для відправки або повертає `None`, якщо накопичених подій немає.
    pub fn drain_packet(&mut self, client_timestamp_us: u64) -> Option<InputPacket> {
        self.drain_packet_with_start_mask(client_timestamp_us)
            .map(|(_, pkt)| pkt)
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
    last_input_seq: Option<u64>,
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
            last_input_seq: None,
            pressed_keys: BTreeSet::new(),
            pressed_mouse_mask: 0,
            active_gamepads: BTreeMap::new(),
        }
    }

    /// Реєструє вхідний пакет із перевіркою монотонності `packet_seq`, записуючи корекції в `corrections`.
    /// Повертає `false` для застарілих або переупорядкованих UDP-пакетів.
    pub fn observe_packet_with_seq_into(
        &mut self,
        seq: u64,
        packet: &InputPacket,
        now: Instant,
        corrections: &mut Vec<InputEvent>,
    ) -> bool {
        corrections.clear();
        if let Some(prev) = self.last_input_seq {
            if (seq.wrapping_sub(prev) as i64) <= 0 {
                return false;
            }
        }
        self.last_input_seq = Some(seq);
        self.observe_packet_into(packet, now, corrections);
        true
    }

    /// Реєструє вхідний пакет із перевіркою монотонності `packet_seq`.
    /// Повертає `None` для застарілих або переупорядкованих UDP-пакетів.
    pub fn observe_packet_with_seq(
        &mut self,
        seq: u64,
        packet: &InputPacket,
        now: Instant,
    ) -> Option<Vec<InputEvent>> {
        let mut corrections = Vec::new();
        self.observe_packet_with_seq_into(seq, packet, now, &mut corrections)
            .then_some(corrections)
    }

    /// Реєструє вхідний пакет та записує додаткові події корекції кнопок миші в `corrections`,
    /// якщо бітова маска не співпала через попередньо втрачений пакет.
    pub fn observe_packet_into(
        &mut self,
        packet: &InputPacket,
        now: Instant,
        corrections: &mut Vec<InputEvent>,
    ) {
        self.last_activity = Some(now);
        corrections.clear();
        for ev in &packet.events {
            match *ev {
                InputEvent::KeyEvent {
                    scan_code,
                    extended,
                    down,
                } => {
                    if down {
                        if self.pressed_keys.len() < MAX_PRESSED_KEYS {
                            self.pressed_keys.insert((scan_code, extended));
                        }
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
    }

    /// Реєструє вхідний пакет та повертає додаткові події корекції кнопок миші,
    /// якщо бітова маска не співпала через попередньо втрачений пакет.
    pub fn observe_packet(&mut self, packet: &InputPacket, now: Instant) -> Vec<InputEvent> {
        let mut corrections = Vec::new();
        self.observe_packet_into(packet, now, &mut corrections);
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

    #[test]
    fn observe_packet_with_seq_drops_out_of_order_and_duplicates() {
        let mut wd = InputWatchdog::new(Duration::from_millis(500));
        let t0 = Instant::now();
        let down_pkt = InputPacket {
            client_timestamp_us: 10,
            pressed_mouse_mask: mouse_btn::LEFT,
            events: vec![
                InputEvent::KeyEvent {
                    scan_code: 0x11,
                    extended: false,
                    down: true,
                },
                InputEvent::MouseButton {
                    button: mouse_btn::LEFT,
                    down: true,
                },
            ],
        };
        let up_pkt = InputPacket {
            client_timestamp_us: 20,
            pressed_mouse_mask: 0,
            events: vec![
                InputEvent::KeyEvent {
                    scan_code: 0x11,
                    extended: false,
                    down: false,
                },
                InputEvent::MouseButton {
                    button: mouse_btn::LEFT,
                    down: false,
                },
            ],
        };
        // Packet 2 arrives BEFORE packet 1.
        assert!(wd.observe_packet_with_seq(2, &up_pkt, t0).is_some());
        // Late packet 1 and duplicate packet 2 must be dropped so W/LMB do not stick.
        assert!(wd.observe_packet_with_seq(1, &down_pkt, t0).is_none());
        assert!(wd.observe_packet_with_seq(2, &up_pkt, t0).is_none());
        assert!(wd.release_all().is_empty());
        // Packet 3 proceeds normally.
        assert!(wd.observe_packet_with_seq(3, &down_pkt, t0).is_some());
        assert_eq!(wd.release_all().len(), 2);
    }

    #[test]
    fn drain_packet_with_start_mask_preserves_exact_initial_mask_on_duplicates() {
        let mut c = InputCoalescer::new();
        // Redundant UP when button was never pressed -> start_mask must stay 0.
        c.push(InputEvent::MouseButton {
            button: mouse_btn::LEFT,
            down: false,
        });
        let (start, pkt) = c.drain_packet_with_start_mask(1).unwrap();
        assert_eq!(start, 0);
        assert_eq!(pkt.pressed_mouse_mask, 0);

        // Press LEFT, drain -> start 0, end LEFT.
        c.push(InputEvent::MouseButton {
            button: mouse_btn::LEFT,
            down: true,
        });
        let (start, pkt) = c.drain_packet_with_start_mask(2).unwrap();
        assert_eq!(start, 0);
        assert_eq!(pkt.pressed_mouse_mask, mouse_btn::LEFT);

        // Duplicate DOWN then UP -> start MUST be LEFT, not 0.
        c.push(InputEvent::MouseButton {
            button: mouse_btn::LEFT,
            down: true,
        });
        c.push(InputEvent::MouseButton {
            button: mouse_btn::LEFT,
            down: false,
        });
        let (start, pkt) = c.drain_packet_with_start_mask(3).unwrap();
        assert_eq!(start, mouse_btn::LEFT);
        assert_eq!(pkt.pressed_mouse_mask, 0);
    }

    #[test]
    fn observe_packet_with_seq_into_clears_reused_corrections_buf() {
        let mut wd = InputWatchdog::new(Duration::from_millis(500));
        let t0 = Instant::now();
        let mut corrections = Vec::new();

        // Packet 2 claims LEFT is pressed even though event list is empty -> correction generated.
        let pkt_mismatch = InputPacket {
            client_timestamp_us: 1,
            pressed_mouse_mask: mouse_btn::LEFT,
            events: vec![],
        };
        assert!(wd.observe_packet_with_seq_into(2, &pkt_mismatch, t0, &mut corrections));
        assert_eq!(
            corrections,
            vec![InputEvent::MouseButton {
                button: mouse_btn::LEFT,
                down: true
            }]
        );

        // Stale packet 1 must return false AND clear previous contents of `corrections`.
        assert!(!wd.observe_packet_with_seq_into(1, &pkt_mismatch, t0, &mut corrections));
        assert!(corrections.is_empty());

        // Matching packet 3 must succeed with empty corrections.
        assert!(wd.observe_packet_with_seq_into(3, &pkt_mismatch, t0, &mut corrections));
        assert!(corrections.is_empty());
    }
}
