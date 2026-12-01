use std::collections::BTreeMap;

use chordis_bridge_protocol::{Ack, Command, ErrCode, Response, REPORT_SIZE, SOURCE_ID_UNMAPPED};

use crate::ime::ImeSnapshot;

/// Wait at most 1.5s for a keyboard ACK before assuming the packet was lost.
pub const ACK_TIMEOUT_MS: u64 = 1_500;
/// Short backoff after `ERR(BUSY)`.
pub const BUSY_RETRY_MS: u64 = 50;
/// Backoff schedule (ms) when initial `QUERY` fails (e.g. BLE CCCD not yet subscribed).
const PROBE_BACKOFF_MS: &[u64] = &[2_000, 4_000, 8_000, 15_000];

/// Opaque identifier for a single attached vendor HID interface (USB or BLE).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub u64);

/// Static metadata describing an attached HID interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub name: String,
    pub transport: String,
    pub vendor_id: u16,
    pub product_id: u16,
}

/// Outbound HID write requested by the coordinator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Action {
    pub device_id: DeviceId,
    pub command: Command,
    pub report: [u8; REPORT_SIZE],
}

impl Action {
    fn send(device_id: DeviceId, command: Command) -> Self {
        Self {
            device_id,
            command,
            report: command.encode(),
        }
    }
}

/// Lifecycle state of one HID keyboard session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    /// Waiting for `QUERY -> ACK` handshake verification (retries on BLE startup delay).
    Probing,
    /// Handshake verified; actively synchronizing input source ID updates.
    Ready,
    /// Firmware reported `ERR(BadHeaderOrVersion)`; halted to prevent infinite retries.
    VersionMismatch { firmware_version: u8 },
    /// Bridge is paused (`BYE` sent).
    Paused,
}

/// Read-only status snapshot of a single keyboard session for UI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStatus {
    pub info: DeviceInfo,
    pub phase: SessionPhase,
    pub last_ack: Option<Ack>,
}

/// Read-only aggregate status snapshot for the menu bar / tray UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeStatus {
    pub paused: bool,
    pub chord_layer_disabled: bool,
    pub current_ime: Option<ImeSnapshot>,
    pub sessions: Vec<SessionStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SyncPayload {
    source_id: u8,
    suppress_layer: bool,
}

impl SyncPayload {
    fn into_command(self) -> Command {
        Command::Source {
            source_id: self.source_id,
            suppress_layer: self.suppress_layer,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InFlight {
    command: Command,
    sent_at_ms: u64,
}

struct Session {
    info: DeviceInfo,
    phase: SessionPhase,
    in_flight: Option<InFlight>,
    /// Coalesced latest `(source_id, suppress_layer)` waiting to be sent once `in_flight` completes.
    pending_sync: Option<SyncPayload>,
    /// Earliest timestamp (`now_ms`) when the next `QUERY` retry or `BUSY` retry may be sent.
    retry_at_ms: Option<u64>,
    probe_attempts: u32,
    last_ack: Option<Ack>,
}

impl Session {
    fn new(info: DeviceInfo, paused: bool) -> Self {
        Self {
            info,
            phase: if paused {
                SessionPhase::Paused
            } else {
                SessionPhase::Probing
            },
            in_flight: None,
            pending_sync: None,
            retry_at_ms: None,
            probe_attempts: 0,
            last_ack: None,
        }
    }

    fn next_probe_backoff_ms(&self) -> u64 {
        let idx = (self.probe_attempts as usize).min(PROBE_BACKOFF_MS.len() - 1);
        PROBE_BACKOFF_MS[idx]
    }

    fn send(&mut self, command: Command, now_ms: u64) -> Action {
        self.in_flight = Some(InFlight {
            command,
            sent_at_ms: now_ms,
        });
        Action::send(self.info.id, command)
    }

    fn queue_sync(&mut self, payload: SyncPayload, now_ms: u64) -> Option<Action> {
        if self.phase != SessionPhase::Ready {
            return None;
        }
        if self.in_flight.is_some() || self.retry_at_ms.is_some() {
            // Coalesce: keep only the latest (source_id, suppress_layer) while waiting for ACK or BUSY backoff.
            self.pending_sync = Some(payload);
            None
        } else {
            self.pending_sync = None;
            Some(self.send(payload.into_command(), now_ms))
        }
    }

    fn schedule_probe_retry(&mut self, now_ms: u64) {
        self.phase = SessionPhase::Probing;
        self.in_flight = None;
        self.pending_sync = None;
        let delay = self.next_probe_backoff_ms();
        self.probe_attempts = self.probe_attempts.saturating_add(1);
        self.retry_at_ms = Some(now_ms.saturating_add(delay));
    }

    fn status(&self) -> SessionStatus {
        SessionStatus {
            info: self.info.clone(),
            phase: self.phase,
            last_ack: self.last_ack,
        }
    }
}

/// Transport-agnostic multi-keyboard Host Input Source Sync coordinator (v3, minimal bidirectional model).
///
/// Always transmits the resolved numeric `source_id` (`0..=254` or `0xFF`) together with
/// the independent `suppress_layer` flag, and responds to unsolicited keyboard `EVT` reports
/// (`SYNC_REQ` liveness probes and `LAYER_MODE_CHANGED` standalone `&cdis_layer` toggles).
pub struct Coordinator {
    sessions: BTreeMap<DeviceId, Session>,
    current_ime: Option<ImeSnapshot>,
    paused: bool,
    chord_layer_disabled: bool,
}

impl Coordinator {
    pub fn new(initial_ime: Option<ImeSnapshot>) -> Self {
        Self {
            sessions: BTreeMap::new(),
            current_ime: initial_ime,
            paused: false,
            chord_layer_disabled: false,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn is_chord_layer_disabled(&self) -> bool {
        self.chord_layer_disabled
    }

    pub fn current_ime(&self) -> Option<&ImeSnapshot> {
        self.current_ime.as_ref()
    }

    fn current_payload(&self) -> Option<SyncPayload> {
        self.current_ime.as_ref().map(|ime| SyncPayload {
            source_id: ime.source_id,
            suppress_layer: self.chord_layer_disabled,
        })
    }

    /// Enable or disable suppressing the Chord Input layer (`true` = sync true `source_id`
    /// while keeping the keyboard on the default layout). Immediately broadcasts the
    /// updated flag to all `Ready` keyboards.
    pub fn set_chord_layer_disabled(&mut self, disabled: bool, now_ms: u64) -> Vec<Action> {
        if self.chord_layer_disabled == disabled {
            return Vec::new();
        }
        self.chord_layer_disabled = disabled;
        if self.paused {
            return Vec::new();
        }
        let payload = SyncPayload {
            source_id: self
                .current_ime
                .as_ref()
                .map_or(SOURCE_ID_UNMAPPED, |i| i.source_id),
            suppress_layer: disabled,
        };
        self.broadcast_sync(payload, now_ms)
    }

    pub fn status(&self) -> BridgeStatus {
        BridgeStatus {
            paused: self.paused,
            chord_layer_disabled: self.chord_layer_disabled,
            current_ime: self.current_ime.clone(),
            sessions: self.sessions.values().map(Session::status).collect(),
        }
    }

    /// Register a newly attached vendor HID interface. Immediately sends `QUERY`
    /// unless the bridge is currently paused.
    pub fn on_device_attached(&mut self, info: DeviceInfo, now_ms: u64) -> Vec<Action> {
        let id = info.id;
        let mut session = Session::new(info, self.paused);
        let mut actions = Vec::new();
        if !self.paused {
            actions.push(session.send(Command::Query, now_ms));
        }
        self.sessions.insert(id, session);
        actions
    }

    /// Remove a detached HID interface.
    pub fn on_device_detached(&mut self, id: DeviceId) {
        self.sessions.remove(&id);
    }

    /// Handle a transport-level write failure for the command just attempted.
    pub fn on_send_failed(&mut self, id: DeviceId, now_ms: u64) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        if matches!(
            session.phase,
            SessionPhase::VersionMismatch { .. } | SessionPhase::Paused
        ) {
            session.in_flight = None;
            return;
        }
        session.schedule_probe_retry(now_ms);
    }

    /// Process a decoded Input Report (`ACK`, `EVT`, or `ERR`) from one keyboard interface.
    pub fn on_response(
        &mut self,
        id: DeviceId,
        response: Response,
        now_ms: u64,
    ) -> Vec<Action> {
        let payload = self.current_payload();
        let mut actions = Vec::new();

        match response {
            Response::Ack(ack) => {
                let Some(session) = self.sessions.get_mut(&id) else {
                    return Vec::new();
                };
                let completed = session.in_flight.take();
                session.last_ack = Some(ack);
                session.retry_at_ms = None;

                if self.paused {
                    session.phase = SessionPhase::Paused;
                    session.pending_sync = None;
                    return actions;
                }

                match session.phase {
                    SessionPhase::Probing => {
                        if matches!(completed.map(|f| f.command), Some(Command::Query)) {
                            session.phase = SessionPhase::Ready;
                            session.probe_attempts = 0;
                            // Mandatory on connect: atomically sync current source_id + suppress_layer.
                            if let Some(p) = payload {
                                if let Some(action) = session.queue_sync(p, now_ms) {
                                    actions.push(action);
                                }
                            }
                        }
                    }
                    SessionPhase::Ready => {
                        if let Some(next) = session.pending_sync.take() {
                            if let Some(action) = session.queue_sync(next, now_ms) {
                                actions.push(action);
                            }
                        }
                    }
                    SessionPhase::VersionMismatch { .. } | SessionPhase::Paused => {}
                }
            }
            Response::Evt(evt) => {
                if self.paused {
                    return actions;
                }
                let phase = {
                    let Some(session) = self.sessions.get_mut(&id) else {
                        return Vec::new();
                    };
                    if matches!(
                        session.phase,
                        SessionPhase::VersionMismatch { .. } | SessionPhase::Paused
                    ) {
                        return actions;
                    }
                    // Record latest diagnostic snapshot without touching `in_flight`
                    // because EVT is unsolicited and does not complete a pending command.
                    session.last_ack = Some(evt);
                    session.phase
                };

                match phase {
                    SessionPhase::Ready => {
                        if evt.flags.layer_mode_changed {
                            let next_disabled = evt.flags.layer_suppressed;
                            self.chord_layer_disabled = next_disabled;
                            let sync_payload = SyncPayload {
                                source_id: self
                                    .current_ime
                                    .as_ref()
                                    .map_or(SOURCE_ID_UNMAPPED, |i| i.source_id),
                                suppress_layer: next_disabled,
                            };
                            actions.extend(self.broadcast_sync(sync_payload, now_ms));
                        } else if evt.flags.sync_req {
                            let sync_payload = SyncPayload {
                                source_id: self
                                    .current_ime
                                    .as_ref()
                                    .map_or(SOURCE_ID_UNMAPPED, |i| i.source_id),
                                suppress_layer: self.chord_layer_disabled,
                            };
                            if let Some(session) = self.sessions.get_mut(&id) {
                                if let Some(action) = session.queue_sync(sync_payload, now_ms) {
                                    actions.push(action);
                                }
                            }
                        }
                    }
                    SessionPhase::Probing => {
                        if let Some(session) = self.sessions.get_mut(&id) {
                            if session.in_flight.is_none() {
                                session.retry_at_ms = None;
                                actions.push(session.send(Command::Query, now_ms));
                            }
                        }
                    }
                    SessionPhase::VersionMismatch { .. } | SessionPhase::Paused => {}
                }
            }
            Response::Err(err) => {
                let Some(session) = self.sessions.get_mut(&id) else {
                    return Vec::new();
                };
                session.in_flight = None;
                match err.code {
                    ErrCode::BadHeaderOrVersion => {
                        session.phase = SessionPhase::VersionMismatch {
                            firmware_version: err.version,
                        };
                        session.pending_sync = None;
                        session.retry_at_ms = None;
                    }
                    ErrCode::Busy => {
                        if self.paused {
                            return actions;
                        }
                        match session.phase {
                            SessionPhase::Probing => {
                                session.schedule_probe_retry(now_ms);
                            }
                            SessionPhase::Ready => {
                                if let Some(p) = payload {
                                    session.pending_sync = Some(p);
                                    session.retry_at_ms =
                                        Some(now_ms.saturating_add(BUSY_RETRY_MS));
                                }
                            }
                            SessionPhase::VersionMismatch { .. } | SessionPhase::Paused => {}
                        }
                    }
                    ErrCode::BadCommand | ErrCode::Other(_) => {
                        if session.phase == SessionPhase::Ready {
                            if let Some(next) = session.pending_sync.take() {
                                if let Some(action) = session.queue_sync(next, now_ms) {
                                    actions.push(action);
                                }
                            }
                        }
                    }
                }
            }
        }

        actions
    }

    /// Handle a normal OS input source change notification (differential on `source_id`).
    pub fn on_ime_changed(&mut self, snapshot: ImeSnapshot, now_ms: u64) -> Vec<Action> {
        let changed = self
            .current_ime
            .as_ref()
            .map(|prev| prev.source_id != snapshot.source_id)
            .unwrap_or(true);
        let source_id = snapshot.source_id;
        self.current_ime = Some(snapshot);

        if self.paused || !changed {
            return Vec::new();
        }

        self.broadcast_sync(
            SyncPayload {
                source_id,
                suppress_layer: self.chord_layer_disabled,
            },
            now_ms,
        )
    }

    /// Unconditionally broadcast `(source_id, suppress_layer)` to all `Ready` sessions
    /// (even if unchanged). Used on app switch, wake, screen unlock, config reload, and manual Sync Now.
    /// Also nudges any `Probing` session waiting on retry backoff to probe immediately.
    pub fn on_force_resync(&mut self, snapshot: ImeSnapshot, now_ms: u64) -> Vec<Action> {
        let payload = SyncPayload {
            source_id: snapshot.source_id,
            suppress_layer: self.chord_layer_disabled,
        };
        self.current_ime = Some(snapshot);

        if self.paused {
            return Vec::new();
        }

        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            match session.phase {
                SessionPhase::Ready => {
                    if let Some(action) = session.queue_sync(payload, now_ms) {
                        actions.push(action);
                    }
                }
                SessionPhase::Probing if session.in_flight.is_none() => {
                    session.retry_at_ms = None;
                    actions.push(session.send(Command::Query, now_ms));
                }
                _ => {}
            }
        }
        actions
    }

    /// Periodic timer tick: detects ACK timeouts and triggers scheduled `QUERY` / `BUSY` retries.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Action> {
        if self.paused {
            return Vec::new();
        }

        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            if let Some(in_flight) = session.in_flight {
                if now_ms.saturating_sub(in_flight.sent_at_ms) >= ACK_TIMEOUT_MS {
                    session.schedule_probe_retry(now_ms);
                }
                continue;
            }

            if let Some(retry_at) = session.retry_at_ms {
                if now_ms >= retry_at {
                    session.retry_at_ms = None;
                    match session.phase {
                        SessionPhase::Probing => {
                            actions.push(session.send(Command::Query, now_ms));
                        }
                        SessionPhase::Ready => {
                            if let Some(next) = session.pending_sync.take() {
                                if let Some(action) = session.queue_sync(next, now_ms) {
                                    actions.push(action);
                                }
                            }
                        }
                        SessionPhase::VersionMismatch { .. } | SessionPhase::Paused => {}
                    }
                }
            }
        }
        actions
    }

    /// Pause synchronization: sends `BYE` to all `Ready` keyboards so they fall back
    /// to manual mode (`helper_known = false`).
    pub fn pause(&mut self, now_ms: u64) -> Vec<Action> {
        if self.paused {
            return Vec::new();
        }
        self.paused = true;
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            session.pending_sync = None;
            session.retry_at_ms = None;
            match session.phase {
                SessionPhase::Ready => {
                    session.phase = SessionPhase::Paused;
                    actions.push(session.send(Command::Bye, now_ms));
                }
                SessionPhase::Probing => {
                    session.in_flight = None;
                    session.phase = SessionPhase::Paused;
                }
                SessionPhase::VersionMismatch { .. } | SessionPhase::Paused => {}
            }
        }
        actions
    }

    /// Resume synchronization from paused state: re-runs `QUERY -> SOURCE(id, flags)`
    /// for all paused sessions.
    pub fn resume(&mut self, now_ms: u64) -> Vec<Action> {
        if !self.paused {
            return Vec::new();
        }
        self.paused = false;
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            if session.phase == SessionPhase::Paused {
                session.phase = SessionPhase::Probing;
                session.in_flight = None;
                session.pending_sync = None;
                session.retry_at_ms = None;
                session.probe_attempts = 0;
                actions.push(session.send(Command::Query, now_ms));
            }
        }
        actions
    }

    /// Graceful shutdown: emit fire-and-forget `BYE` to all `Ready` keyboards.
    pub fn shutdown(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            if session.phase == SessionPhase::Ready {
                actions.push(Action::send(session.info.id, Command::Bye));
                session.phase = SessionPhase::Paused;
                session.in_flight = None;
                session.pending_sync = None;
            }
        }
        actions
    }

    fn broadcast_sync(&mut self, payload: SyncPayload, now_ms: u64) -> Vec<Action> {
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            if let Some(action) = session.queue_sync(payload, now_ms) {
                actions.push(action);
            }
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chordis_bridge_protocol::{AckFlags, ErrResponse, Sender, VERSION};

    fn dev(id: u64, name: &str, transport: &str) -> DeviceInfo {
        DeviceInfo {
            id: DeviceId(id),
            name: name.to_string(),
            transport: transport.to_string(),
            vendor_id: 0x1D50,
            product_id: 0x615E,
        }
    }

    fn snap(source_id: u8) -> ImeSnapshot {
        let (os_source_id, badge) = match source_id {
            0 => ("com.apple.keylayout.ABC", "A"),
            1 => ("com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese", "あ"),
            2 => ("com.apple.inputmethod.Korean.2SetKorean", "한"),
            SOURCE_ID_UNMAPPED => ("com.example.Unknown", "?"),
            _ => ("com.example.Other", "X"),
        };
        ImeSnapshot {
            os_source_id: os_source_id.to_string(),
            localized_name: None,
            source_id,
            badge: badge.to_string(),
        }
    }

    fn cmd_source(source_id: u8, suppress_layer: bool) -> Command {
        Command::Source {
            source_id,
            suppress_layer,
        }
    }

    fn ack(source_id: u8, sender: Sender) -> Response {
        Response::Ack(Ack {
            version: VERSION,
            source_id,
            flags: AckFlags {
                me: true,
                pt_word: false,
                pending_off: false,
                layer_suppressed: false,
                source_registered: true,
                no_source_layers: false,
                sync_req: false,
                layer_mode_changed: false,
                raw: 0x11,
            },
            sender,
            active_layer: if source_id == 0 || source_id == SOURCE_ID_UNMAPPED {
                0
            } else {
                1
            },
        })
    }

    fn evt(
        source_id: u8,
        sender: Sender,
        layer_suppressed: bool,
        sync_req: bool,
        layer_mode_changed: bool,
    ) -> Response {
        Response::Evt(Ack {
            version: VERSION,
            source_id,
            flags: AckFlags {
                me: true,
                pt_word: false,
                pending_off: false,
                layer_suppressed,
                source_registered: true,
                no_source_layers: false,
                sync_req,
                layer_mode_changed,
                raw: 0,
            },
            sender,
            active_layer: if layer_suppressed || source_id == 0 {
                0
            } else {
                1
            },
        })
    }

    #[test]
    fn handshake_sends_query_then_initial_source_id() {
        let mut coord = Coordinator::new(Some(snap(2)));
        let actions = coord.on_device_attached(dev(1, "KobitoKey", "USB"), 100);
        assert_eq!(actions, vec![Action::send(DeviceId(1), Command::Query)]);
        assert_eq!(coord.status().sessions[0].phase, SessionPhase::Probing);

        let actions = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 110);
        assert_eq!(actions, vec![Action::send(DeviceId(1), cmd_source(2, false))]);
        assert_eq!(coord.status().sessions[0].phase, SessionPhase::Ready);

        // ACK completes in-flight command without extra traffic.
        let actions = coord.on_response(DeviceId(1), ack(2, Sender::Usb), 120);
        assert!(actions.is_empty());
    }

    #[test]
    fn syncs_three_or_more_sources_and_unmapped_differentially() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KobitoKey", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 20);

        // 0 -> 1
        assert_eq!(
            coord.on_ime_changed(snap(1), 30),
            vec![Action::send(DeviceId(1), cmd_source(1, false))]
        );
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 35);

        // 1 -> 2
        assert_eq!(
            coord.on_ime_changed(snap(2), 40),
            vec![Action::send(DeviceId(1), cmd_source(2, false))]
        );
        let _ = coord.on_response(DeviceId(1), ack(2, Sender::Usb), 45);

        // 2 -> 2 (no-op)
        assert!(coord.on_ime_changed(snap(2), 50).is_empty());

        // 2 -> unmapped (0xFF)
        assert_eq!(
            coord.on_ime_changed(snap(SOURCE_ID_UNMAPPED), 60),
            vec![Action::send(
                DeviceId(1),
                cmd_source(SOURCE_ID_UNMAPPED, false)
            )]
        );
    }

    #[test]
    fn coalesces_rapid_source_and_suppress_changes_while_waiting_for_ack() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KobitoKey", "BLE"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Ble(0)), 10);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Ble(0)), 20);

        // First change sends immediately.
        let a1 = coord.on_ime_changed(snap(1), 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(1, false))]);

        // Rapid flips + suppress toggle while in-flight coalesce down to the latest pair.
        assert!(coord.on_ime_changed(snap(2), 105).is_empty());
        assert!(coord.set_chord_layer_disabled(true, 108).is_empty());
        assert!(coord.on_ime_changed(snap(3), 110).is_empty());

        // When ACK arrives, only the final (source_id=3, suppress_layer=true) is flushed.
        let a2 = coord.on_response(DeviceId(1), ack(1, Sender::Ble(0)), 130);
        assert_eq!(a2, vec![Action::send(DeviceId(1), cmd_source(3, true))]);
    }

    #[test]
    fn differential_vs_force_resync() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KobitoKey", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 20);

        // Same logical source ID via normal TIS change sends nothing.
        assert!(coord.on_ime_changed(snap(0), 100).is_empty());

        // Force resync unconditionally sends SOURCE.
        let a = coord.on_force_resync(snap(0), 200);
        assert_eq!(a, vec![Action::send(DeviceId(1), cmd_source(0, false))]);
    }

    #[test]
    fn ble_initial_query_timeout_retries_with_backoff() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "roBa", "BLE"), 0);

        assert!(coord.tick(1_499).is_empty());
        assert!(coord.tick(1_500).is_empty());
        assert!(coord.tick(3_499).is_empty());

        let retry = coord.tick(3_500);
        assert_eq!(retry, vec![Action::send(DeviceId(1), Command::Query)]);

        let a = coord.on_response(DeviceId(1), ack(0, Sender::Ble(1)), 3_520);
        assert_eq!(a, vec![Action::send(DeviceId(1), cmd_source(1, false))]);
        assert_eq!(coord.status().sessions[0].phase, SessionPhase::Ready);
    }

    #[test]
    fn v1_firmware_version_mismatch_halts_without_infinite_retry() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "LegacyV1KB", "USB"), 0);

        let err = Response::Err(ErrResponse {
            version: 1,
            source_id: 0,
            code: ErrCode::BadHeaderOrVersion,
            sender: Sender::Usb,
        });
        assert!(coord.on_response(DeviceId(1), err, 10).is_empty());
        assert_eq!(
            coord.status().sessions[0].phase,
            SessionPhase::VersionMismatch {
                firmware_version: 1
            }
        );

        assert!(coord.tick(60_000).is_empty());
        assert!(coord.on_ime_changed(snap(0), 60_100).is_empty());
        assert!(coord.on_force_resync(snap(1), 60_200).is_empty());
        assert!(coord.pause(60_300).is_empty());
        assert!(coord.resume(60_400).is_empty());
    }

    #[test]
    fn pause_sends_bye_and_resume_reprobes() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "KB1", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 20);

        let bye = coord.pause(100);
        assert_eq!(bye, vec![Action::send(DeviceId(1), Command::Bye)]);
        assert!(coord.is_paused());

        assert!(coord.on_ime_changed(snap(2), 150).is_empty());

        let q = coord.resume(200);
        assert_eq!(q, vec![Action::send(DeviceId(1), Command::Query)]);
        let sync = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 210);
        assert_eq!(sync, vec![Action::send(DeviceId(1), cmd_source(2, false))]);
    }

    #[test]
    fn multiple_keyboards_are_independent() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KB-USB", "USB"), 0);
        let _ = coord.on_device_attached(dev(2, "KB-BLE", "BLE"), 0);

        let a1 = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(0, false))]);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 20);

        let a2 = coord.on_ime_changed(snap(2), 50);
        assert_eq!(a2, vec![Action::send(DeviceId(1), cmd_source(2, false))]);

        let a3 = coord.on_response(DeviceId(2), ack(0, Sender::Ble(0)), 80);
        assert_eq!(a3, vec![Action::send(DeviceId(2), cmd_source(2, false))]);

        coord.on_device_detached(DeviceId(1));
        assert_eq!(coord.status().sessions.len(), 1);
        assert_eq!(coord.status().sessions[0].info.id, DeviceId(2));
    }

    #[test]
    fn err_busy_retries_latest_source_after_short_backoff() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KB", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 20);

        let _ = coord.on_ime_changed(snap(2), 100);
        let busy = Response::Err(ErrResponse {
            version: VERSION,
            source_id: 0,
            code: ErrCode::Busy,
            sender: Sender::Usb,
        });
        assert!(coord.on_response(DeviceId(1), busy, 110).is_empty());
        assert!(coord.tick(110 + BUSY_RETRY_MS - 1).is_empty());
        let retry = coord.tick(110 + BUSY_RETRY_MS);
        assert_eq!(retry, vec![Action::send(DeviceId(1), cmd_source(2, false))]);
    }

    #[test]
    fn disable_chord_layer_syncs_true_source_id_with_suppress_flag() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "LiNEA40", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 20);

        let a1 = coord.set_chord_layer_disabled(true, 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(1, true))]);
        assert!(coord.status().chord_layer_disabled);
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 110);

        let a2 = coord.on_ime_changed(snap(2), 120);
        assert_eq!(a2, vec![Action::send(DeviceId(1), cmd_source(2, true))]);
        let _ = coord.on_response(DeviceId(1), ack(2, Sender::Usb), 125);

        let _ = coord.on_device_attached(dev(2, "KobitoKey", "BLE"), 200);
        let a4 = coord.on_response(DeviceId(2), ack(0, Sender::Ble(0)), 210);
        assert_eq!(a4, vec![Action::send(DeviceId(2), cmd_source(2, true))]);
        let _ = coord.on_response(DeviceId(2), ack(2, Sender::Ble(0)), 220);

        let a5 = coord.set_chord_layer_disabled(false, 300);
        assert_eq!(
            a5,
            vec![
                Action::send(DeviceId(1), cmd_source(2, false)),
                Action::send(DeviceId(2), cmd_source(2, false)),
            ]
        );
    }

    #[test]
    fn evt_sync_req_replies_unconditionally_to_sender() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.set_chord_layer_disabled(true, 0);
        let _ = coord.on_device_attached(dev(1, "KB-USB", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 20);

        let _ = coord.on_device_attached(dev(2, "KB-BLE", "BLE"), 30);
        let _ = coord.on_response(DeviceId(2), ack(0, Sender::Ble(0)), 40);
        let _ = coord.on_response(DeviceId(2), ack(1, Sender::Ble(0)), 50);

        // Unsolicited SYNC_REQ from KB-USB replies with current (source_id=1, suppress=true)
        // only to KB-USB, even though OS source_id did not change.
        let reply = coord.on_response(DeviceId(1), evt(1, Sender::Usb, true, true, false), 100);
        assert_eq!(reply, vec![Action::send(DeviceId(1), cmd_source(1, true))]);
    }

    #[test]
    fn evt_layer_mode_changed_syncs_bridge_and_broadcasts_all_ready() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "KB-USB", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 20);

        let _ = coord.on_device_attached(dev(2, "KB-BLE", "BLE"), 30);
        let _ = coord.on_response(DeviceId(2), ack(0, Sender::Ble(0)), 40);
        let _ = coord.on_response(DeviceId(2), ack(1, Sender::Ble(0)), 50);

        assert!(!coord.is_chord_layer_disabled());

        // Keyboard toggled &cdis_layer DISABLE -> updates bridge state & broadcasts to all Ready devices.
        let a1 = coord.on_response(DeviceId(1), evt(1, Sender::Usb, true, true, true), 100);
        assert!(coord.is_chord_layer_disabled());
        assert_eq!(
            a1,
            vec![
                Action::send(DeviceId(1), cmd_source(1, true)),
                Action::send(DeviceId(2), cmd_source(1, true)),
            ]
        );
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 110);
        let _ = coord.on_response(DeviceId(2), ack(1, Sender::Ble(0)), 115);

        // Keyboard toggled &cdis_layer ENABLE -> flips back to false.
        let a2 = coord.on_response(DeviceId(2), evt(1, Sender::Ble(0), false, true, true), 200);
        assert!(!coord.is_chord_layer_disabled());
        assert_eq!(
            a2,
            vec![
                Action::send(DeviceId(1), cmd_source(1, false)),
                Action::send(DeviceId(2), cmd_source(1, false)),
            ]
        );
    }

    #[test]
    fn evt_while_in_flight_coalesces_without_clearing_in_flight_and_probing_nudges() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KB", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 20);

        // Start an in-flight SOURCE 1.
        let a1 = coord.on_ime_changed(snap(1), 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(1, false))]);

        // Unsolicited EVT(SYNC_REQ) arrives before ACK -> queued into pending_sync, not sent twice.
        let a2 = coord.on_response(DeviceId(1), evt(1, Sender::Usb, false, true, false), 105);
        assert!(a2.is_empty());

        // Once the ACK arrives, the queued SYNC_REQ reply is flushed.
        let a3 = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 110);
        assert_eq!(a3, vec![Action::send(DeviceId(1), cmd_source(1, false))]);

        // Paused ignores EVT completely.
        let _ = coord.pause(200);
        let a4 = coord.on_response(DeviceId(1), evt(1, Sender::Usb, true, true, true), 210);
        assert!(a4.is_empty());
        assert!(!coord.is_chord_layer_disabled());

        // Probing device waiting in backoff gets nudged immediately on EVT.
        let _ = coord.resume(300);
        let _ = coord.on_device_attached(dev(2, "BLE-KB", "BLE"), 300);
        coord.on_send_failed(DeviceId(2), 310); // now Probing with retry_at_ms scheduled
        let a5 = coord.on_response(DeviceId(2), evt(0, Sender::Ble(0), false, true, false), 320);
        assert_eq!(a5, vec![Action::send(DeviceId(2), Command::Query)]);
    }
}
