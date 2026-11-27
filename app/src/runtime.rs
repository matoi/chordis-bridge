use std::path::PathBuf;
use std::time::Instant;

use chordis_bridge_core::{Action, BridgeStatus, Config, Coordinator, ImeSnapshot};
use chordis_bridge_protocol::decode_response;

use crate::ime::ImeTrigger;
use crate::transport::{HidEvent, HidTransport};

/// Main-thread bridge controller connecting OS IME observation, `Coordinator`,
/// and the OS HID transport.
pub struct BridgeRuntime {
    start: Instant,
    debug: bool,
    config_path: Option<PathBuf>,
    config: Config,
    coordinator: Coordinator,
}

impl BridgeRuntime {
    pub fn new(config_path: Option<PathBuf>, debug: bool) -> Self {
        let resolved_path = config_path.or_else(Config::default_path);
        let config = match &resolved_path {
            Some(path) => match Config::load_or_default(path) {
                Ok(cfg) => cfg,
                Err(err) => {
                    eprintln!("chordis-bridge: {err} (falling back to defaults)");
                    Config::default()
                }
            },
            None => Config::default(),
        };

        Self {
            start: Instant::now(),
            debug,
            config_path: resolved_path,
            config,
            coordinator: Coordinator::new(None),
        }
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn config_path(&self) -> Option<&PathBuf> {
        self.config_path.as_ref()
    }

    pub fn status(&self) -> BridgeStatus {
        self.coordinator.status()
    }

    pub fn reload_config(&mut self) {
        if let Some(path) = &self.config_path {
            match Config::load_or_default(path) {
                Ok(cfg) => {
                    self.config = cfg;
                    self.log(&format!("reloaded config from {}", path.display()));
                }
                Err(err) => {
                    eprintln!("chordis-bridge: {err}");
                }
            }
        }
    }

    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    pub fn set_initial_ime(&mut self, snapshot: ImeSnapshot) {
        let now = self.now_ms();
        self.log(&format!(
            "initial IME: {} (id={})",
            if snapshot.chord_on { "ON" } else { "OFF" },
            snapshot.id
        ));
        let _ = self.coordinator.on_ime_changed(snapshot, now);
    }

    pub fn handle_ime(
        &mut self,
        trigger: ImeTrigger,
        snapshot: ImeSnapshot,
        transport: &dyn HidTransport,
    ) {
        let now = self.now_ms();
        let actions = match trigger {
            ImeTrigger::SourceChanged => {
                self.log(&format!(
                    "IME changed: {} (id={})",
                    if snapshot.chord_on { "ON" } else { "OFF" },
                    snapshot.id
                ));
                self.coordinator.on_ime_changed(snapshot, now)
            }
            ImeTrigger::ForceResync(reason) => {
                self.log(&format!(
                    "IME resync ({reason}): {} (id={})",
                    if snapshot.chord_on { "ON" } else { "OFF" },
                    snapshot.id
                ));
                self.coordinator.on_force_resync(snapshot, now)
            }
        };
        self.dispatch(actions, transport);
    }

    pub fn handle_hid(&mut self, event: HidEvent, transport: &dyn HidTransport) {
        let now = self.now_ms();
        match event {
            HidEvent::Attached(info) => {
                eprintln!(
                    "chordis-bridge: attached {} [{}] (id={}, VID={:04X} PID={:04X})",
                    info.name, info.transport, info.id.0, info.vendor_id, info.product_id
                );
                let actions = self.coordinator.on_device_attached(info, now);
                self.dispatch(actions, transport);
            }
            HidEvent::Detached(device_id) => {
                eprintln!("chordis-bridge: detached device id={}", device_id.0);
                self.coordinator.on_device_detached(device_id);
            }
            HidEvent::Report { device_id, data } => match decode_response(&data) {
                Ok(rsp) => {
                    self.log(&format!("rx dev={} {:?}", device_id.0, rsp));
                    let actions = self.coordinator.on_response(device_id, rsp, now);
                    self.dispatch(actions, transport);
                }
                Err(err) => {
                    self.log(&format!(
                        "rx dev={} invalid report ({err}): {:02X?}",
                        device_id.0, data
                    ));
                }
            },
        }
    }

    pub fn tick(&mut self, transport: &dyn HidTransport) {
        let now = self.now_ms();
        let actions = self.coordinator.tick(now);
        self.dispatch(actions, transport);
    }

    pub fn toggle_pause(&mut self, transport: &dyn HidTransport) {
        let now = self.now_ms();
        let actions = if self.coordinator.is_paused() {
            eprintln!("chordis-bridge: resumed");
            self.coordinator.resume(now)
        } else {
            eprintln!("chordis-bridge: paused");
            self.coordinator.pause(now)
        };
        self.dispatch(actions, transport);
    }

    pub fn shutdown(&mut self, transport: &dyn HidTransport) {
        let actions = self.coordinator.shutdown();
        for action in actions {
            self.log(&format!("tx dev={} {:?}", action.device_id.0, action.command));
            let _ = transport.send_report(action.device_id, &action.report);
        }
    }

    fn dispatch(&mut self, actions: Vec<Action>, transport: &dyn HidTransport) {
        let now = self.now_ms();
        for action in actions {
            self.log(&format!("tx dev={} {:?}", action.device_id.0, action.command));
            if let Err(err) = transport.send_report(action.device_id, &action.report) {
                self.log(&format!(
                    "tx failed dev={} {:?}: {err}",
                    action.device_id.0, action.command
                ));
                self.coordinator.on_send_failed(action.device_id, now);
            }
        }
    }

    fn log(&self, msg: &str) {
        if self.debug {
            eprintln!("chordis-bridge: {msg}");
        }
    }
}
