use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use chordis_bridge_core::{
    generate_slots_from_os, Action, BridgeStatus, Config, Coordinator, DeviceId, DeviceInfo,
    ImeSnapshot, InputSourceConfig, InputSourceSlot, OsInputSourceContext, SessionPhase,
    TraceRequest,
};
use chordis_bridge_protocol::{
    decode_response, DecodeError, Response, PROFILE_ID_NONE, REPORT_SIZE, SOURCE_ID_UNMAPPED,
    VERSION,
};

use crate::ime::ImeTrigger;
use crate::log;
use crate::transport::{HidEvent, HidTransport};

#[derive(Default)]
struct SessionLogState {
    logged_tx_error: bool,
    logged_decode_error: bool,
}

/// Main-thread bridge controller connecting OS input source observation, `Coordinator`,
/// and the OS HID transport.
pub struct BridgeRuntime {
    start: Instant,
    config_path: Option<PathBuf>,
    config: Config,
    os_context: OsInputSourceContext,
    auto_slots: Vec<InputSourceSlot>,
    coordinator: Coordinator,
    session_logs: BTreeMap<DeviceId, SessionLogState>,
}

impl BridgeRuntime {
    pub fn new(
        config_path: Option<PathBuf>,
        cli_disable_chord_layer: Option<bool>,
        os_context: OsInputSourceContext,
    ) -> Self {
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

        let auto_slots = generate_slots_from_os(&os_context);
        let initial_disabled = cli_disable_chord_layer.unwrap_or(config.disable_chord_layer);
        let mut coordinator = Coordinator::new(None);
        let _ = coordinator.set_chord_layer_disabled(initial_disabled, 0);
        let _ = coordinator.set_preferred_profile(config.profile.clone(), 0);

        Self {
            start: Instant::now(),
            config_path: resolved_path,
            config,
            os_context,
            auto_slots,
            coordinator,
            session_logs: BTreeMap::new(),
        }
    }

    pub fn config_path(&self) -> Option<&PathBuf> {
        self.config_path.as_ref()
    }

    pub fn status(&self) -> BridgeStatus {
        self.coordinator.status()
    }

    /// Active slot mappings: explicit `config.toml` slots when present, otherwise
    /// auto-generated slots from currently enabled OS input sources.
    pub fn effective_slots(&self) -> &[InputSourceSlot] {
        if self.config.has_explicit_slots() {
            &self.config.input_sources.slots
        } else {
            &self.auto_slots
        }
    }

    pub fn using_auto_slots(&self) -> bool {
        !self.config.has_explicit_slots()
    }

    pub fn os_localized_names(&self) -> BTreeMap<String, String> {
        self.os_context.localized_names()
    }

    /// Refresh cached OS input source context and recompute in-memory auto slots.
    pub fn refresh_os_context(&mut self, os_context: OsInputSourceContext) {
        self.auto_slots = generate_slots_from_os(&os_context);
        self.os_context = os_context;
    }

    /// Generate a commented `config.toml` from currently enabled OS input sources and
    /// write it to the configured path (backing up any existing file to `.bak`).
    pub fn generate_and_save_config(
        &mut self,
        os_context: OsInputSourceContext,
    ) -> Result<PathBuf, String> {
        self.refresh_os_context(os_context);
        let path = self
            .config_path
            .clone()
            .ok_or_else(|| "cannot determine config file path".to_string())?;

        if path.exists() {
            let mut backup = path.clone().into_os_string();
            backup.push(".bak");
            let backup_path = PathBuf::from(backup);
            fs::copy(&path, &backup_path).map_err(|err| {
                format!(
                    "failed to back up {} to {}: {err}",
                    path.display(),
                    backup_path.display()
                )
            })?;
            log::info(&format!(
                "backed up existing config to {}",
                backup_path.display()
            ));
        }

        let generated = Config {
            disable_chord_layer: self.config.disable_chord_layer,
            profile: self.config.profile.clone(),
            input_sources: InputSourceConfig {
                slots: self.auto_slots.clone(),
            },
        };
        let names = self.os_context.localized_names();
        generated.write_rendered(&path, &names)?;
        self.config = generated;
        log::info(&format!(
            "generated {} input source slot(s) into {}",
            self.config.input_sources.slots.len(),
            path.display()
        ));
        Ok(path)
    }

    pub fn reload_config(&mut self, transport: &dyn HidTransport) {
        if let Some(path) = &self.config_path {
            match Config::load_or_default(path) {
                Ok(cfg) => {
                    let disable_changed =
                        cfg.disable_chord_layer != self.coordinator.is_chord_layer_disabled();
                    let disabled = cfg.disable_chord_layer;
                    let profile_changed =
                        cfg.profile.as_ref() != self.coordinator.preferred_profile();
                    let next_profile = cfg.profile.clone();
                    self.config = cfg;
                    self.log(&format!("reloaded config from {}", path.display()));
                    let now = self.now_ms();
                    if disable_changed {
                        let actions = self.coordinator.set_chord_layer_disabled(disabled, now);
                        self.dispatch(actions, transport);
                    }
                    if profile_changed {
                        let actions = self.coordinator.set_preferred_profile(next_profile, now);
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
            if next {
                "disabled (default layout)"
            } else {
                "enabled"
            }
        ));
        let actions = self.coordinator.set_chord_layer_disabled(next, now);
        self.dispatch(actions, transport);
    }

    pub fn toggle_session_chord_layer_disabled(
        &mut self,
        device_id: DeviceId,
        transport: &dyn HidTransport,
    ) {
        let current = self
            .coordinator
            .status()
            .sessions
            .iter()
            .find(|s| s.info.id == device_id)
            .map(|s| s.suppress_layer);
        let Some(cur) = current else {
            return;
        };
        let next = !cur;
        let now = self.now_ms();
        log::info(&format!(
            "dev={} chord input layer {}",
            device_id.0,
            if next {
                "disabled (default layout)"
            } else {
                "enabled"
            }
        ));
        let actions = self
            .coordinator
            .set_session_chord_layer_disabled(device_id, next, now);
        self.dispatch(actions, transport);
    }

    pub fn set_session_profile(
        &mut self,
        device_id: DeviceId,
        profile_id: u8,
        transport: &dyn HidTransport,
    ) {
        let now = self.now_ms();
        if profile_id == PROFILE_ID_NONE {
            log::info(&format!(
                "dev={} reset profile to keyboard default",
                device_id.0
            ));
        } else {
            log::info(&format!(
                "dev={} switch profile -> #{}",
                device_id.0, profile_id
            ));
        }
        let actions = self
            .coordinator
            .set_session_profile(device_id, profile_id, now);
        self.dispatch(actions, transport);
    }

    pub fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    pub fn set_initial_ime(&mut self, snapshot: ImeSnapshot) {
        let now = self.now_ms();
        self.log(&format!(
            "initial source: {} [{}] (os_id={}, mode={})",
            format_source_id(snapshot.source_id),
            snapshot.badge,
            snapshot.os_source_id,
            if self.using_auto_slots() {
                "auto"
            } else {
                "config"
            }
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
                    "source changed: {} [{}] (os_id={})",
                    format_source_id(snapshot.source_id),
                    snapshot.badge,
                    snapshot.os_source_id
                ));
                self.coordinator.on_ime_changed(snapshot, now)
            }
            ImeTrigger::EnabledSourcesChanged => {
                self.log(&format!(
                    "enabled sources changed: {} [{}] (os_id={})",
                    format_source_id(snapshot.source_id),
                    snapshot.badge,
                    snapshot.os_source_id
                ));
                self.coordinator.on_force_resync(snapshot, now)
            }
            ImeTrigger::ForceResync(reason) => {
                self.log(&format!(
                    "source resync ({reason}): {} [{}] (os_id={})",
                    format_source_id(snapshot.source_id),
                    snapshot.badge,
                    snapshot.os_source_id
                ));
                self.coordinator.on_force_resync(snapshot, now)
            }
        };
        self.dispatch(actions, transport);
    }

    #[cfg(test)]
    pub fn is_trace_active(&self) -> bool {
        self.coordinator.is_trace_active()
    }

    pub fn set_trace_request(
        &mut self,
        request: Option<TraceRequest>,
        transport: &dyn HidTransport,
    ) {
        let now = self.now_ms();
        let actions = self.coordinator.set_trace_request(request, now);
        self.dispatch(actions, transport);
    }

    pub fn handle_hid(
        &mut self,
        event: HidEvent,
        transport: &dyn HidTransport,
    ) -> Option<(DeviceInfo, [u8; REPORT_SIZE])> {
        let now = self.now_ms();
        match event {
            HidEvent::Attached(info) => {
                log::info(&format!(
                    "attached {} [{}] (id={}, VID={:04X} PID={:04X})",
                    info.name, info.transport, info.id.0, info.vendor_id, info.product_id
                ));
                self.session_logs.insert(info.id, SessionLogState::default());
                let actions = self.coordinator.on_device_attached(info, now);
                self.dispatch(actions, transport);
                None
            }
            HidEvent::Detached(device_id) => {
                log::info(&format!("detached device id={}", device_id.0));
                self.session_logs.remove(&device_id);
                self.coordinator.on_device_detached(device_id);
                None
            }
            HidEvent::Report { device_id, data } => match decode_response(&data) {
                Ok(rsp) => {
                    if let Response::Trace(ev) = rsp {
                        let info = self.session_info(device_id).unwrap_or_else(|| DeviceInfo {
                            id: device_id,
                            name: format!("Chordis HID #{}", device_id.0),
                            transport: "HID".to_string(),
                            vendor_id: 0,
                            product_id: 0,
                        });
                        let actions = self.coordinator.on_response(device_id, rsp, now);
                        self.dispatch(actions, transport);
                        return Some((info, ev.encode()));
                    }
                    self.log(&format!("rx dev={} {:?}", device_id.0, rsp));
                    if let Response::Evt(evt) = rsp {
                        if evt.flags.layer_mode_changed {
                            log::info(&format!(
                                "keyboard dev={} toggled Chord Input layer mode: {}",
                                device_id.0,
                                if evt.flags.layer_suppressed {
                                    "disabled (default layout)"
                                } else {
                                    "enabled"
                                }
                            ));
                        }
                        if evt.flags2.profile_changed {
                            log::info(&format!(
                                "keyboard dev={} switched profile -> #{}",
                                device_id.0, evt.profile_id
                            ));
                        }
                    }
                    let prev_phase = self.session_phase(device_id);
                    let actions = self.coordinator.on_response(device_id, rsp, now);
                    let new_phase = self.session_phase(device_id);
                    if new_phase != prev_phase {
                        self.log_phase_transition(device_id, new_phase);
                    }
                    self.dispatch(actions, transport);
                    None
                }
                Err(DecodeError::TruncatedReport { received, expected }) => {
                    if self
                        .coordinator
                        .on_truncated_report(device_id, received, expected)
                    {
                        let label = self.format_device_label(device_id);
                        let is_ble = self
                            .session_info(device_id)
                            .is_some_and(|i| i.transport.eq_ignore_ascii_case("BLE"));
                        if is_ble {
                            log::info(&format!(
                                "dev={} {label}: received truncated {received}B v{VERSION} report (expected {expected}B) — BLE HID Report Map cache is stale; forget and re-pair this keyboard in Bluetooth settings",
                                device_id.0
                            ));
                        } else {
                            log::info(&format!(
                                "dev={} {label}: received truncated {received}B v{VERSION} report (expected {expected}B); reconnect device",
                                device_id.0
                            ));
                        }
                    } else {
                        self.log(&format!(
                            "rx dev={} truncated report ({received}B/{expected}B): {:02X?}",
                            device_id.0, data
                        ));
                    }
                    None
                }
                Err(err) => {
                    self.log(&format!(
                        "rx dev={} invalid report ({err}): {:02X?}",
                        device_id.0, data
                    ));
                    let entry = self.session_logs.entry(device_id).or_default();
                    if !entry.logged_decode_error {
                        entry.logged_decode_error = true;
                        log::info(&format!(
                            "dev={} rx invalid report ({err}) (further decode errors suppressed until ready)",
                            device_id.0
                        ));
                    }
                    None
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

    fn session_info(&self, device_id: DeviceId) -> Option<DeviceInfo> {
        self.coordinator
            .status()
            .sessions
            .into_iter()
            .find(|s| s.info.id == device_id)
            .map(|s| s.info)
    }

    fn session_phase(&self, device_id: DeviceId) -> Option<SessionPhase> {
        self.coordinator
            .status()
            .sessions
            .into_iter()
            .find(|s| s.info.id == device_id)
            .map(|s| s.phase)
    }

    fn format_device_label(&self, device_id: DeviceId) -> String {
        match self.session_info(device_id) {
            Some(info) => format!("{} [{}]", info.name, info.transport),
            None => format!("Chordis HID #{}", device_id.0),
        }
    }

    fn log_phase_transition(&mut self, device_id: DeviceId, new_phase: Option<SessionPhase>) {
        match new_phase {
            Some(SessionPhase::Ready) => {
                if let Some(entry) = self.session_logs.get_mut(&device_id) {
                    entry.logged_tx_error = false;
                    entry.logged_decode_error = false;
                }
                let status = self.coordinator.status();
                if let Some(s) = status.sessions.iter().find(|s| s.info.id == device_id) {
                    let sender = s
                        .last_ack
                        .map(|a| a.sender.to_string())
                        .unwrap_or_else(|| "unknown".to_string());
                    log::info(&format!(
                        "ready {} [{}] (id={}, {sender})",
                        s.info.name, s.info.transport, device_id.0
                    ));
                }
            }
            Some(SessionPhase::VersionMismatch { firmware_version }) => {
                let label = self.format_device_label(device_id);
                log::info(&format!(
                    "dev={} {label}: protocol version mismatch (firmware v{firmware_version}, expected v{VERSION}); halted",
                    device_id.0
                ));
            }
            Some(SessionPhase::ReportSizeMismatch { received, expected }) => {
                let label = self.format_device_label(device_id);
                let is_ble = self
                    .session_info(device_id)
                    .is_some_and(|i| i.transport.eq_ignore_ascii_case("BLE"));
                let detail = match received {
                    Some(n) => format!("received {n}B, expected {expected}B"),
                    None => format!("firmware v{VERSION} rejected report length (expected {expected}B)"),
                };
                if is_ble {
                    log::info(&format!(
                        "dev={} {label}: {detail} — BLE HID Report Map cache is stale; forget and re-pair this keyboard in Bluetooth settings",
                        device_id.0
                    ));
                } else {
                    log::info(&format!(
                        "dev={} {label}: {detail}; reconnect device",
                        device_id.0
                    ));
                }
            }
            _ => {}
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
                let entry = self.session_logs.entry(action.device_id).or_default();
                if !entry.logged_tx_error {
                    entry.logged_tx_error = true;
                    log::info(&format!(
                        "dev={} tx failed ({:?}): {err} (further tx errors suppressed until ready)",
                        action.device_id.0, action.command
                    ));
                }
                self.coordinator.on_send_failed(action.device_id, now);
            }
        }
    }

    fn log(&self, msg: &str) {
        log::debug(msg);
    }
}

pub fn format_source_id(source_id: u8) -> String {
    if source_id == SOURCE_ID_UNMAPPED {
        "unmapped".to_string()
    } else {
        format!("#{source_id}")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use chordis_bridge_core::{DeviceId, MacosInputSourceProps};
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

    fn sample_os_ctx() -> OsInputSourceContext {
        OsInputSourceContext {
            enabled_sources: vec![
                MacosInputSourceProps {
                    id: "com.apple.keylayout.ABC".to_string(),
                    localized_name: Some("ABC".to_string()),
                    is_ascii_capable: true,
                    languages: vec!["en".to_string()],
                },
                MacosInputSourceProps {
                    id: "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_string(),
                    localized_name: Some("ひらがな".to_string()),
                    is_ascii_capable: false,
                    languages: vec!["ja".to_string()],
                },
            ],
            default_ascii_source_id: Some("com.apple.keylayout.ABC".to_string()),
            preferred_language_source_ids: vec![
                "com.apple.keylayout.ABC".to_string(),
                "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_string(),
            ],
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

        let mut runtime = BridgeRuntime::new(Some(path.clone()), None, sample_os_ctx());
        assert!(!runtime.status().chord_layer_disabled);
        assert!(runtime.using_auto_slots());
        assert_eq!(runtime.effective_slots().len(), 2);

        runtime.toggle_chord_layer_disabled(&NoopTransport);
        assert!(runtime.status().chord_layer_disabled);
        assert_eq!(fs::read_to_string(&path).expect("read config"), original);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn generate_and_save_config_creates_backup_and_switches_to_explicit_mode() {
        let path = std::env::temp_dir().join(format!(
            "chordis-bridge-gen-test-{}.toml",
            std::process::id()
        ));
        let backup = PathBuf::from(format!("{}.bak", path.display()));
        let original = "disable_chord_layer = true\n";
        fs::write(&path, original).expect("write original config");

        let mut runtime = BridgeRuntime::new(Some(path.clone()), None, sample_os_ctx());
        assert!(runtime.using_auto_slots());

        let saved = runtime
            .generate_and_save_config(sample_os_ctx())
            .expect("generate succeeds");
        assert_eq!(saved, path);
        assert!(!runtime.using_auto_slots());
        assert_eq!(runtime.effective_slots().len(), 2);
        assert_eq!(fs::read_to_string(&backup).expect("read backup"), original);

        let reloaded = Config::load_or_default(&path).expect("reload generated config");
        assert!(reloaded.disable_chord_layer);
        assert_eq!(reloaded.input_sources.slots.len(), 2);

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&backup);
    }

    #[test]
    fn truncated_v4_report_sets_report_size_mismatch_and_suppresses_repeat_errors() {
        use std::cell::Cell;

        struct CountingTransport {
            sends: Cell<usize>,
            fail: Cell<bool>,
        }

        impl HidTransport for CountingTransport {
            fn send_report(
                &self,
                _device_id: DeviceId,
                _report: &[u8; REPORT_SIZE],
            ) -> Result<(), String> {
                self.sends.set(self.sends.get() + 1);
                if self.fail.get() {
                    Err("simulated write failure".to_string())
                } else {
                    Ok(())
                }
            }
        }

        let transport = CountingTransport {
            sends: Cell::new(0),
            fail: Cell::new(true),
        };
        let mut runtime = BridgeRuntime::new(None, None, sample_os_ctx());
        let dev_id = DeviceId(6);
        let info = DeviceInfo {
            id: dev_id,
            name: "LiNEA40".to_string(),
            transport: "BLE".to_string(),
            vendor_id: 0x1D50,
            product_id: 0x615E,
        };

        // Initial attach fails to send -> logged_tx_error becomes true (suppresses repeats).
        let _ = runtime.handle_hid(HidEvent::Attached(info), &transport);
        assert_eq!(transport.sends.get(), 1);
        assert!(runtime.session_logs[&dev_id].logged_tx_error);

        // Invalid garbage report sets logged_decode_error once.
        let _ = runtime.handle_hid(
            HidEvent::Report {
                device_id: dev_id,
                data: vec![0x00; 8],
            },
            &transport,
        );
        assert!(runtime.session_logs[&dev_id].logged_decode_error);

        // Truncated 8-byte v4 ACK transitions session to ReportSizeMismatch and halts retries.
        transport.fail.set(false);
        let _ = runtime.handle_hid(
            HidEvent::Report {
                device_id: dev_id,
                data: vec![0x43, 0x53, 0x04, 0x01, 0x00, 0x11, 0x10, 0x00],
            },
            &transport,
        );
        assert_eq!(
            runtime.status().sessions[0].phase,
            SessionPhase::ReportSizeMismatch {
                received: Some(8),
                expected: REPORT_SIZE,
            }
        );

        // Detach cleans up per-session log suppression state.
        let _ = runtime.handle_hid(HidEvent::Detached(dev_id), &transport);
        assert!(!runtime.session_logs.contains_key(&dev_id));
    }
}
