use std::path::PathBuf;
use std::time::Instant;

use chordis_bridge_core::{Action, BridgeStatus, Config, Coordinator, ImeSnapshot};
use chordis_bridge_protocol::decode_response;

use crate::ime::ImeTrigger;
use crate::log;
use crate::transport::{HidEvent, HidTransport};

/// Main-thread bridge controller connecting OS IME observation, `Coordinator`,
/// and the OS HID transport.
pub struct BridgeRuntime {
    start: Instant,
    config_path: Option<PathBuf>,
    config: Config,
    coordinator: Coordinator,
}

impl BridgeRuntime {
    pub fn new(config_path: Option<PathBuf>, cli_disable_chord_layer: Option<bool>) -> Self {
        let resolved_path = config_path.or_else(Config::default_path);
        let config = match &resolved_path {
            Some(path) => match Config::load_or_default(path) {
                Ok(cfg) => cfg,
                Err(err) => {
                    log::info(&format!("{err} (falling back to defaults)"));
                    Config::default()
                }
            },
            None => Config::default(),
        };

        let initial_disabled = cli_disable_chord_layer.unwrap_or(config.disable_chord_layer);
        let mut coordinator = Coordinator::new(None);
        let _ = coordinator.set_chord_layer_disabled(initial_disabled, 0);

        Self {
            start: Instant::now(),
            config_path: resolved_path,
            config,
            coordinator,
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

    pub fn reload_config(&mut self, transport: &dyn HidTransport) {
        if let Some(path) = &self.config_path {
            match Config::load_or_default(path) {
                Ok(cfg) => {
                    let disable_changed =
                        cfg.disable_chord_layer != self.coordinator.is_chord_layer_disabled();
                    let disabled = cfg.disable_chord_layer;
                    self.config = cfg;
                    self.log(&format!("reloaded config from {}", path.display()));
                    if disable_changed {
                        let now = self.now_ms();
                        let actions = self.coordinator.set_chord_layer_disabled(disabled, now);
                        self.dispatch(actions, transport);
                    }
                }
                Err(err) => {
                    log::info(&err);
                }
            }
        }
    }

    pub fn toggle_chord_layer_disabled(&mut self, transport: &dyn HidTransport) {
        let next = !self.coordinator.is_chord_layer_disabled();
        let now = self.now_ms();
        log::info(&format!(
            "chord input layer {}",
            if next { "disabled (default layout)" } else { "enabled" }
        ));
        let actions = self.coordinator.set_chord_layer_disabled(next, now);
        self.dispatch(actions, transport);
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
                log::info(&format!(
                    "attached {} [{}] (id={}, VID={:04X} PID={:04X})",
                    info.name, info.transport, info.id.0, info.vendor_id, info.product_id
                ));
                let actions = self.coordinator.on_device_attached(info, now);
                self.dispatch(actions, transport);
            }
            HidEvent::Detached(device_id) => {
                log::info(&format!("detached device id={}", device_id.0));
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
            log::info("resumed");
            self.coordinator.resume(now)
        } else {
            log::info("paused");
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
        log::debug(msg);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use chordis_bridge_core::DeviceId;
    use chordis_bridge_protocol::REPORT_SIZE;

    use super::*;

    struct NoopTransport;

    impl HidTransport for NoopTransport {
        fn send_report(
            &self,
            _device_id: DeviceId,
            _report: &[u8; REPORT_SIZE],
        ) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn toggle_chord_layer_does_not_overwrite_config_file() {
        let path = std::env::temp_dir().join(format!(
            "chordis-bridge-runtime-test-{}.toml",
            std::process::id()
        ));
        let original = "# user comment\ndisable_chord_layer = false\n";
        fs::write(&path, original).expect("write test config");

        let mut runtime = BridgeRuntime::new(Some(path.clone()), None);
        assert!(!runtime.status().chord_layer_disabled);

        runtime.toggle_chord_layer_disabled(&NoopTransport);
        assert!(runtime.status().chord_layer_disabled);
        assert_eq!(fs::read_to_string(&path).expect("read config"), original);

        let _ = fs::remove_file(&path);
    }
}
