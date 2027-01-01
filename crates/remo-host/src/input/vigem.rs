//! Віртуальний геймпад Xbox 360 через ViGEmBus (vigem-client, pure Rust).
//! Ізольований інтерфейс дозволяє замінити драйвер у майбутньому без зміни решти коду.

use remo_proto::input::GamepadState;
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug)]
pub struct RumbleFeedback {
    pub slot: u8,
    pub large_motor: u8,
    pub small_motor: u8,
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::collections::HashMap;
    use tracing::{info, warn};
    use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

    pub struct GamepadBackend {
        client: Option<Client>,
        pads: HashMap<u8, Xbox360Wired<Client>>,
        rumble_tx: mpsc::Sender<RumbleFeedback>,
    }

    impl GamepadBackend {
        pub fn new(rumble_tx: mpsc::Sender<RumbleFeedback>) -> Self {
            match Client::connect() {
                Ok(client) => {
                    info!("ViGEmBus driver detected — virtual Xbox 360 gamepads enabled");
                    Self {
                        client: Some(client),
                        pads: HashMap::new(),
                        rumble_tx,
                    }
                }
                Err(err) => {
                    warn!(error = %err, "ViGEmBus not installed; virtual gamepad disabled");
                    Self {
                        client: None,
                        pads: HashMap::new(),
                        rumble_tx,
                    }
                }
            }
        }

        pub fn is_available(&self) -> bool {
            self.client.is_some()
        }

        pub fn update(&mut self, state: GamepadState) {
            if self.client.is_none() || state.slot >= 4 {
                return;
            }
            if !self.pads.contains_key(&state.slot) {
                let Ok(pad_client) = Client::connect() else {
                    return;
                };
                let mut target = Xbox360Wired::new(pad_client, TargetId::XBOX360_WIRED);
                if target.plugin().is_err() {
                    return;
                }
                let slot = state.slot;
                let tx = self.rumble_tx.clone();
                if let Ok(req) = target.request_notification() {
                    req.spawn_thread(move |_req, notif| {
                        let _ = tx.try_send(RumbleFeedback {
                            slot,
                            large_motor: notif.large_motor,
                            small_motor: notif.small_motor,
                        });
                    });
                }
                info!(slot, "virtual Xbox 360 controller plugged in");
                self.pads.insert(slot, target);
            }

            if let Some(pad) = self.pads.get_mut(&state.slot) {
                let report = XGamepad {
                    buttons: XButtons(state.buttons),
                    left_trigger: state.left_trigger,
                    right_trigger: state.right_trigger,
                    thumb_lx: state.thumb_lx,
                    thumb_ly: state.thumb_ly,
                    thumb_rx: state.thumb_rx,
                    thumb_ry: state.thumb_ry,
                };
                let _ = pad.update(&report);
            }
        }

        pub fn release_all(&mut self) {
            for (slot, pad) in &mut self.pads {
                let neutral = XGamepad::default();
                let _ = pad.update(&neutral);
                let _ = slot;
            }
        }
    }
}

#[cfg(windows)]
pub use imp::GamepadBackend;

#[cfg(not(windows))]
pub struct GamepadBackend;

#[cfg(not(windows))]
impl GamepadBackend {
    pub fn new(_rumble_tx: mpsc::Sender<RumbleFeedback>) -> Self {
        Self
    }
    pub fn is_available(&self) -> bool {
        false
    }
    pub fn update(&mut self, _state: GamepadState) {}
    pub fn release_all(&mut self) {}
}
