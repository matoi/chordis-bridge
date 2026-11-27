use std::collections::BTreeMap;

use chordis_bridge_protocol::{
    Ack, Command, ErrCode, Response, REPORT_SIZE,
};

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
    /// Handshake verified; actively synchronizing IME updates.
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
struct InFlight {
    command: Command,
    sent_at_ms: u64,
}

struct Session {
    info: DeviceInfo,
    phase: SessionPhase,
    in_flight: Option<InFlight>,
    /// Coalesced latest IME state waiting to be sent once `in_flight` completes.
    pending_ime: Option<bool>,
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
            pending_ime: None,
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

    fn queue_ime(&mut self, ime_on: bool, now_ms: u64) -> Option<Action> {
        if self.phase != SessionPhase::Ready {
            return None;
        }
        if self.in_flight.is_some() || self.retry_at_ms.is_some() {
            // Coalesce: keep only the latest IME state while waiting for ACK or BUSY backoff.
            self.pending_ime = Some(ime_on);
            None
        } else {
            self.pending_ime = None;
            Some(self.send(Command::Ime(ime_on), now_ms))
        }
    }

    fn schedule_probe_retry(&mut self, now_ms: u64) {
        self.phase = SessionPhase::Probing;
        self.in_flight = None;
        self.pending_ime = None;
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

/// Transport-agnostic multi-keyboard Host IME Sync coordinator (S2 model).
///
/// Every method is deterministic and returns outbound [`Action`]s instead of
/// performing I/O directly, allowing full unit testing without real HID hardware.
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

    fn effective_chord_on(&self) -> Option<bool> {
        if self.chord_layer_disabled {
            Some(false)
        } else {
            self.current_ime.as_ref().map(|ime| ime.chord_on)
        }
    }

    /// Enable or disable suppressing the Chord Input layer (`true` = always send `IME 0`
    /// so the keyboard stays on the default layout even when OS IME is ON).
    pub fn set_chord_layer_disabled(&mut self, disabled: bool, now_ms: u64) -> Vec<Action> {
        if self.chord_layer_disabled == disabled {
            return Vec::new();
        }
        self.chord_layer_disabled = disabled;
        if self.paused {
            return Vec::new();
        }
        if let Some(target) = self.effective_chord_on() {
            self.broadcast_ime(target, now_ms)
        } else {
            Vec::new()
        }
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

    /// Process a decoded Input Report (`ACK` or `ERR`) from one keyboard interface.
    pub fn on_response(
        &mut self,
        id: DeviceId,
        response: Response,
        now_ms: u64,
    ) -> Vec<Action> {
        let target_ime = self.effective_chord_on();
        let Some(session) = self.sessions.get_mut(&id) else {
            return Vec::new();
        };
        let mut actions = Vec::new();

        match response {
            Response::Ack(ack) => {
                let completed = session.in_flight.take();
                session.last_ack = Some(ack);
                session.retry_at_ms = None;

                if self.paused {
                    session.phase = SessionPhase::Paused;
                    session.pending_ime = None;
                    return actions;
                }

                match session.phase {
                    SessionPhase::Probing => {
                        if matches!(completed.map(|f| f.command), Some(Command::Query)) {
                            session.phase = SessionPhase::Ready;
                            session.probe_attempts = 0;
                            // Immediately push effective IME state once handshake succeeds.
                            if let Some(ime_on) = target_ime {
                                if let Some(action) = session.queue_ime(ime_on, now_ms) {
                                    actions.push(action);
                                }
                            }
                        }
                    }
                    SessionPhase::Ready => {
                        if let Some(next_ime) = session.pending_ime.take() {
                            if let Some(action) = session.queue_ime(next_ime, now_ms) {
                                actions.push(action);
                            }
                        }
                    }
                    SessionPhase::VersionMismatch { .. } | SessionPhase::Paused => {}
                }
            }
            Response::Err(err) => {
                session.in_flight = None;
                match err.code {
                    ErrCode::BadHeaderOrVersion => {
                        session.phase = SessionPhase::VersionMismatch {
                            firmware_version: err.version,
                        };
                        session.pending_ime = None;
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
                                if let Some(ime_on) = target_ime {
                                    session.pending_ime = Some(ime_on);
                                    session.retry_at_ms = Some(now_ms.saturating_add(BUSY_RETRY_MS));
                                }
                            }
                            SessionPhase::VersionMismatch { .. } | SessionPhase::Paused => {}
                        }
                    }
                    ErrCode::BadCommand | ErrCode::Other(_) => {
                        if session.phase == SessionPhase::Ready {
                            if let Some(next_ime) = session.pending_ime.take() {
                                if let Some(action) = session.queue_ime(next_ime, now_ms) {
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

    /// Handle a normal OS IME change notification (differential: broadcasts only if
    /// the effective Chord Input state changed compared to the previous snapshot).
    pub fn on_ime_changed(&mut self, snapshot: ImeSnapshot, now_ms: u64) -> Vec<Action> {
        let prev_effective = self.effective_chord_on();
        self.current_ime = Some(snapshot);
        let next_effective = self.effective_chord_on();

        if self.paused || prev_effective == next_effective {
            return Vec::new();
        }

        match next_effective {
            Some(chord_on) => self.broadcast_ime(chord_on, now_ms),
            None => Vec::new(),
        }
    }

    /// Unconditionally broadcast the effective IME state to all `Ready` sessions
    /// (even if unchanged). Used on app switch, wake, screen unlock, and manual Sync Now.
    /// Also nudges any `Probing` session waiting on retry backoff to probe immediately.
    pub fn on_force_resync(&mut self, snapshot: ImeSnapshot, now_ms: u64) -> Vec<Action> {
        self.current_ime = Some(snapshot);

        if self.paused {
            return Vec::new();
        }

        let target = self.effective_chord_on().unwrap_or(false);
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            match session.phase {
                SessionPhase::Ready => {
                    if let Some(action) = session.queue_ime(target, now_ms) {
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
                            if let Some(next_ime) = session.pending_ime.take() {
                                if let Some(action) = session.queue_ime(next_ime, now_ms) {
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
            session.pending_ime = None;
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

    /// Resume synchronization from paused state: re-runs `QUERY -> IME` for all paused sessions.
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
                session.pending_ime = None;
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
                session.pending_ime = None;
            }
        }
        actions
    }

    fn broadcast_ime(&mut self, chord_on: bool, now_ms: u64) -> Vec<Action> {
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            if let Some(action) = session.queue_ime(chord_on, now_ms) {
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

    fn ime(on: bool) -> ImeSnapshot {
        ImeSnapshot {
            id: if on {
                "com.apple.inputmethod.Kotoeri.RomajiTyping.Japanese".to_string()
            } else {
                "com.apple.keylayout.ABC".to_string()
            },
            localized_name: None,
            chord_on: on,
        }
    }

    fn ack(state_on: bool, sender: Sender) -> Response {
        Response::Ack(Ack {
            version: VERSION,
            state_on,
            flags: AckFlags {
                me: true,
                pt_word: false,
                pending_off: false,
                raw: 0x01,
            },
            sender,
        })
    }

    #[test]
    fn handshake_sends_query_then_initial_ime() {
        let mut coord = Coordinator::new(Some(ime(true)));
        let actions = coord.on_device_attached(dev(1, "KobitoKey", "USB"), 100);
        assert_eq!(actions, vec![Action::send(DeviceId(1), Command::Query)]);
        assert_eq!(coord.status().sessions[0].phase, SessionPhase::Probing);

        let actions = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 110);
        assert_eq!(actions, vec![Action::send(DeviceId(1), Command::Ime(true))]);
        assert_eq!(coord.status().sessions[0].phase, SessionPhase::Ready);

        // ACK completes in-flight command without extra traffic.
        let actions = coord.on_response(DeviceId(1), ack(true, Sender::Usb), 120);
        assert!(actions.is_empty());
    }

    #[test]
    fn coalesces_rapid_ime_changes_while_waiting_for_ack() {
        let mut coord = Coordinator::new(Some(ime(false)));
        let _ = coord.on_device_attached(dev(1, "KobitoKey", "BLE"), 0);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Ble(0)), 10);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Ble(0)), 20);

        // First change sends immediately.
        let a1 = coord.on_ime_changed(ime(true), 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), Command::Ime(true))]);

        // Rapid flips while in-flight coalesce down to the latest value (true -> false -> true -> false).
        assert!(coord.on_ime_changed(ime(false), 105).is_empty());
        assert!(coord.on_ime_changed(ime(true), 110).is_empty());
        assert!(coord.on_ime_changed(ime(false), 115).is_empty());

        // When ACK arrives, only the final state (false) is flushed.
        let a2 = coord.on_response(DeviceId(1), ack(true, Sender::Ble(0)), 130);
        assert_eq!(a2, vec![Action::send(DeviceId(1), Command::Ime(false))]);
    }

    #[test]
    fn differential_vs_force_resync() {
        let mut coord = Coordinator::new(Some(ime(false)));
        let _ = coord.on_device_attached(dev(1, "KobitoKey", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 20);

        // Same logical IME state via normal TIS change sends nothing.
        assert!(coord.on_ime_changed(ime(false), 100).is_empty());

        // Force resync (app switch / wake / unlock) unconditionally sends IME(false).
        let a = coord.on_force_resync(ime(false), 200);
        assert_eq!(a, vec![Action::send(DeviceId(1), Command::Ime(false))]);
    }

    #[test]
    fn ble_initial_query_timeout_retries_with_backoff() {
        let mut coord = Coordinator::new(Some(ime(true)));
        let _ = coord.on_device_attached(dev(1, "roBa", "BLE"), 0);

        // Before 1500ms timeout: nothing happens.
        assert!(coord.tick(1_499).is_empty());
        // At 1500ms: timeout triggers retry scheduled at +2000ms (t=3500ms).
        assert!(coord.tick(1_500).is_empty());
        assert!(coord.tick(3_499).is_empty());

        let retry = coord.tick(3_500);
        assert_eq!(retry, vec![Action::send(DeviceId(1), Command::Query)]);

        // Once BLE CCCD is ready and ACK arrives, session becomes Ready and pushes IME(true).
        let a = coord.on_response(DeviceId(1), ack(false, Sender::Ble(1)), 3_520);
        assert_eq!(a, vec![Action::send(DeviceId(1), Command::Ime(true))]);
        assert_eq!(coord.status().sessions[0].phase, SessionPhase::Ready);
    }

    #[test]
    fn version_mismatch_halts_without_infinite_retry() {
        let mut coord = Coordinator::new(Some(ime(true)));
        let _ = coord.on_device_attached(dev(1, "FutureKB", "USB"), 0);

        let err = Response::Err(ErrResponse {
            version: 2,
            state_on: false,
            code: ErrCode::BadHeaderOrVersion,
            sender: Sender::Usb,
        });
        assert!(coord.on_response(DeviceId(1), err, 10).is_empty());
        assert_eq!(
            coord.status().sessions[0].phase,
            SessionPhase::VersionMismatch {
                firmware_version: 2
            }
        );

        // Neither tick, IME change, force resync, nor pause/resume retries a mismatched device.
        assert!(coord.tick(60_000).is_empty());
        assert!(coord.on_ime_changed(ime(false), 60_100).is_empty());
        assert!(coord.on_force_resync(ime(true), 60_200).is_empty());
        assert!(coord.pause(60_300).is_empty());
        assert!(coord.resume(60_400).is_empty());
    }

    #[test]
    fn pause_sends_bye_and_resume_reprobes() {
        let mut coord = Coordinator::new(Some(ime(true)));
        let _ = coord.on_device_attached(dev(1, "KB1", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(true, Sender::Usb), 20);

        let bye = coord.pause(100);
        assert_eq!(bye, vec![Action::send(DeviceId(1), Command::Bye)]);
        assert!(coord.is_paused());

        // IME changes while paused are stored but not transmitted.
        assert!(coord.on_ime_changed(ime(false), 150).is_empty());

        // Resume re-runs QUERY -> IME(false).
        let q = coord.resume(200);
        assert_eq!(q, vec![Action::send(DeviceId(1), Command::Query)]);
        let sync = coord.on_response(DeviceId(1), ack(true, Sender::Usb), 210);
        assert_eq!(sync, vec![Action::send(DeviceId(1), Command::Ime(false))]);
    }

    #[test]
    fn multiple_keyboards_are_independent() {
        let mut coord = Coordinator::new(Some(ime(false)));
        let _ = coord.on_device_attached(dev(1, "KB-USB", "USB"), 0);
        let _ = coord.on_device_attached(dev(2, "KB-BLE", "BLE"), 0);

        // KB1 becomes ready; KB2 is still probing.
        let a1 = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 10);
        assert_eq!(a1, vec![Action::send(DeviceId(1), Command::Ime(false))]);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 20);

        // IME flip immediately updates KB1 without waiting for KB2.
        let a2 = coord.on_ime_changed(ime(true), 50);
        assert_eq!(a2, vec![Action::send(DeviceId(1), Command::Ime(true))]);

        // Later KB2 finishes probing and immediately catches up to IME(true).
        let a3 = coord.on_response(DeviceId(2), ack(false, Sender::Ble(0)), 80);
        assert_eq!(a3, vec![Action::send(DeviceId(2), Command::Ime(true))]);

        // Detaching KB1 leaves KB2 intact.
        coord.on_device_detached(DeviceId(1));
        assert_eq!(coord.status().sessions.len(), 1);
        assert_eq!(coord.status().sessions[0].info.id, DeviceId(2));
    }

    #[test]
    fn err_busy_retries_latest_ime_after_short_backoff() {
        let mut coord = Coordinator::new(Some(ime(false)));
        let _ = coord.on_device_attached(dev(1, "KB", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 20);

        let _ = coord.on_ime_changed(ime(true), 100);
        let busy = Response::Err(ErrResponse {
            version: VERSION,
            state_on: false,
            code: ErrCode::Busy,
            sender: Sender::Usb,
        });
        assert!(coord.on_response(DeviceId(1), busy, 110).is_empty());
        assert!(coord.tick(110 + BUSY_RETRY_MS - 1).is_empty());
        let retry = coord.tick(110 + BUSY_RETRY_MS);
        assert_eq!(retry, vec![Action::send(DeviceId(1), Command::Ime(true))]);
    }

    #[test]
    fn disable_chord_layer_forces_off_and_restores_on_reenable() {
        let mut coord = Coordinator::new(Some(ime(true)));
        let _ = coord.on_device_attached(dev(1, "LiNEA40", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(true, Sender::Usb), 20);

        // Enabling disable_chord_layer while IME is ON immediately sends IME(false).
        let a1 = coord.set_chord_layer_disabled(true, 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), Command::Ime(false))]);
        assert!(coord.status().chord_layer_disabled);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 110);

        // Normal IME flips to OFF/ON do not turn Chord Input back ON.
        assert!(coord.on_ime_changed(ime(false), 120).is_empty());
        assert!(coord.on_ime_changed(ime(true), 130).is_empty());

        // Force resync sends IME(false) even while OS IME is ON.
        let a2 = coord.on_force_resync(ime(true), 140);
        assert_eq!(a2, vec![Action::send(DeviceId(1), Command::Ime(false))]);
        let _ = coord.on_response(DeviceId(1), ack(false, Sender::Usb), 150);

        // Newly attached keyboard while disabled also receives IME(false).
        let _ = coord.on_device_attached(dev(2, "KobitoKey", "BLE"), 200);
        let a3 = coord.on_response(DeviceId(2), ack(false, Sender::Ble(0)), 210);
        assert_eq!(a3, vec![Action::send(DeviceId(2), Command::Ime(false))]);
        let _ = coord.on_response(DeviceId(2), ack(false, Sender::Ble(0)), 220);

        // Unchecking disable_chord_layer immediately restores IME(true) for all Ready keyboards.
        let a4 = coord.set_chord_layer_disabled(false, 300);
        assert_eq!(
            a4,
            vec![
                Action::send(DeviceId(1), Command::Ime(true)),
                Action::send(DeviceId(2), Command::Ime(true)),
            ]
        );
    }
}
