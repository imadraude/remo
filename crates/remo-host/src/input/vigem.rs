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
    use std::time::{Duration, Instant};
    use tracing::{info, warn};
    use vigem_client::{Client, TargetId, XButtons, XGamepad, Xbox360Wired};

    const RECONNECT_COOLDOWN: Duration = Duration::from_secs(10);

    /// Перевіряє наявність сервісу ViGEmBus у реєстрі без SetupAPI та відкриття драйвера на старті.
    pub fn is_driver_installed_fast() -> bool {
        use windows::core::w;
        use windows::Win32::System::Registry::{
            RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD,
        };
        let mut start_type: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                w!(r"SYSTEM\CurrentControlSet\Services\ViGEmBus"),
                w!("Start"),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut start_type as *mut u32 as *mut std::ffi::c_void),
                Some(&mut size),
            )
        };
        // Start: 0=Boot, 1=System, 2=Auto, 3=Demand, 4=Disabled.
        status.is_ok() && start_type <= 3
    }

    pub struct GamepadBackend {
        pads: HashMap<u8, Xbox360Wired<Client>>,
        last_connect_failure: Option<Instant>,
        rumble_tx: mpsc::Sender<RumbleFeedback>,
    }

    impl GamepadBackend {
        /// Лінива ініціалізація: не відкриває з'єднання з ViGEmBus до першого ненульового вводу геймпада.
        pub fn new(rumble_tx: mpsc::Sender<RumbleFeedback>) -> Self {
            Self {
                pads: HashMap::new(),
                last_connect_failure: None,
                rumble_tx,
            }
        }

        pub fn update(&mut self, state: GamepadState) {
            if state.slot >= 4 {
                return;
            }
            if !self.pads.contains_key(&state.slot) {
                if state == GamepadState::neutral(state.slot) {
                    return;
                }
                if self
                    .last_connect_failure
                    .is_some_and(|t| t.elapsed() < RECONNECT_COOLDOWN)
                {
                    return;
                }
                let pad_client = match Client::connect() {
                    Ok(c) => {
                        self.last_connect_failure = None;
                        c
                    }
                    Err(err) => {
                        if self.last_connect_failure.is_none() {
                            warn!(error = %err, "ViGEmBus not available; virtual gamepad disabled");
                        }
                        self.last_connect_failure = Some(Instant::now());
                        return;
                    }
                };
                let mut target = Xbox360Wired::new(pad_client, TargetId::XBOX360_WIRED);
                if target.plugin().is_err() {
                    self.last_connect_failure = Some(Instant::now());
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
            for (_slot, mut pad) in self.pads.drain() {
                let neutral = XGamepad::default();
                let _ = pad.update(&neutral);
                let _ = pad.unplug();
            }
        }
    }
}

#[cfg(windows)]
pub use imp::{is_driver_installed_fast, GamepadBackend};

#[cfg(not(windows))]
pub fn is_driver_installed_fast() -> bool {
    false
}

#[cfg(not(windows))]
pub struct GamepadBackend;

#[cfg(not(windows))]
impl GamepadBackend {
    pub fn new(_rumble_tx: mpsc::Sender<RumbleFeedback>) -> Self {
        Self
    }
    pub fn update(&mut self, _state: GamepadState) {}
    pub fn release_all(&mut self) {}
}
