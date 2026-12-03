use std::collections::BTreeMap;

use chordis_bridge_protocol::{
    Ack, Command, ErrCode, ProfileChunk, Response, PROFILE_ID_NONE, REPORT_SIZE, SOURCE_ID_UNMAPPED,
    TRACE_DEFAULT_LEASE_SEC, VERSION,
};

use crate::config::ProfileSelector;
use crate::ime::ImeSnapshot;

/// Wait at most 1.5s for a keyboard ACK before assuming the packet was lost.
pub const ACK_TIMEOUT_MS: u64 = 1_500;
/// Short backoff after `ERR(BUSY)`.
pub const BUSY_RETRY_MS: u64 = 50;
/// Refresh interval (ms) for active timing trace leases (lease duration = 60s).
pub const TRACE_LEASE_RENEW_MS: u64 = 25_000;
/// Backoff schedule (ms) when initial `QUERY` fails (e.g. BLE CCCD not yet subscribed).
const PROBE_BACKOFF_MS: &[u64] = &[2_000, 4_000, 8_000, 15_000];

/// Desired timing trace subscription across connected keyboards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceRequest {
    pub categories: u8,
    pub anonymize: bool,
    /// Optional substring filter matched case-insensitively against device name, transport, or numeric id.
    pub device_filter: Option<String>,
}

impl TraceRequest {
    pub fn matches_device(&self, info: &DeviceInfo) -> bool {
        let Some(filter) = self.device_filter.as_deref() else {
            return true;
        };
        let needle = filter.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return true;
        }
        if info.id.0.to_string() == needle {
            return true;
        }
        info.name.to_ascii_lowercase().contains(&needle)
            || info.transport.to_ascii_lowercase().contains(&needle)
    }
}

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

/// Cached metadata for one `zmk,chord-input-profile` reported by a keyboard via `GET_PROFILE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardProfile {
    pub index: u8,
    pub profile_id: u8,
    pub label: String,
    pub is_default: bool,
    pub suppress_layer_default: bool,
    pub has_any_layer: bool,
    pub is_endpoint_default: bool,
}

impl KeyboardProfile {
    /// Human-readable short display name (DT `label`, or `"Profile #<id>"` when empty).
    pub fn display_name(&self) -> String {
        let trimmed = self.label.trim();
        if trimmed.is_empty() {
            format!("Profile #{}", self.profile_id)
        } else {
            trimmed.to_string()
        }
    }

    pub fn matches_selector(&self, selector: &ProfileSelector) -> bool {
        match selector {
            ProfileSelector::Id(id) => self.profile_id == *id,
            ProfileSelector::Label(label) => {
                !self.label.is_empty() && self.label == label.as_str()
            }
        }
    }
}

/// Lifecycle state of one HID keyboard session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPhase {
    /// Waiting for `QUERY -> ACK` handshake verification (retries on BLE startup delay).
    Probing,
    /// Handshake verified; actively synchronizing input source ID and profile updates.
    Ready,
    /// Firmware reported `ERR(BadHeaderOrVersion)`; halted to prevent infinite retries.
    VersionMismatch { firmware_version: u8 },
    /// OS HID stack truncated a v4 report (e.g. stale macOS BLE GATT Report Map cache from
    /// older 8-byte firmware); halted to prevent infinite retries until re-paired / re-attached.
    ReportSizeMismatch {
        received: Option<usize>,
        expected: usize,
    },
    /// Bridge is paused (`BYE` sent).
    Paused,
}

/// Read-only status snapshot of a single keyboard session for UI rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStatus {
    pub info: DeviceInfo,
    pub phase: SessionPhase,
    pub last_ack: Option<Ack>,
    pub suppress_layer: bool,
    pub profiles: Vec<KeyboardProfile>,
    pub fetching_profiles: bool,
}

impl SessionStatus {
    /// Resolve the display label for the keyboard's currently active profile, if any.
    pub fn active_profile_name(&self) -> Option<String> {
        let ack = self.last_ack?;
        if ack.profile_id == PROFILE_ID_NONE {
            return None;
        }
        if let Some(p) = self.profiles.iter().find(|p| p.profile_id == ack.profile_id) {
            Some(p.display_name())
        } else {
            Some(format!("Profile #{}", ack.profile_id))
        }
    }
}

/// Read-only aggregate status snapshot for the menu bar / tray UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeStatus {
    pub paused: bool,
    pub chord_layer_disabled: bool,
    pub trace_active: bool,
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

#[derive(Debug, Clone)]
struct ProfileFetchState {
    total: u8,
    next_index: u8,
    next_chunk: u8,
    partial_bytes: Vec<u8>,
    fetched: Vec<KeyboardProfile>,
    auto_apply_preferred: bool,
}

impl ProfileFetchState {
    fn new(total: u8, auto_apply_preferred: bool) -> Self {
        Self {
            total,
            next_index: 0,
            next_chunk: 0,
            partial_bytes: Vec::new(),
            fetched: Vec::with_capacity(total as usize),
            auto_apply_preferred,
        }
    }

    fn next_command(&self) -> Option<Command> {
        if self.next_index < self.total {
            Some(Command::GetProfile {
                index: self.next_index,
                chunk: self.next_chunk,
            })
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TraceCtlPayload {
    enable: bool,
    anonymize: bool,
    categories: u8,
}

impl TraceCtlPayload {
    fn into_command(self) -> Command {
        Command::TraceCtl {
            enable: self.enable,
            anonymize: self.anonymize,
            categories: self.categories,
            lease_sec: if self.enable {
                TRACE_DEFAULT_LEASE_SEC
            } else {
                0
            },
        }
    }
}

struct Session {
    info: DeviceInfo,
    phase: SessionPhase,
    suppress_layer: bool,
    in_flight: Option<InFlight>,
    /// Coalesced latest `(source_id, suppress_layer)` waiting to be sent once `in_flight` completes.
    pending_sync: Option<SyncPayload>,
    /// Pending explicit or auto-applied `CMD_SET_PROFILE` waiting for the wire.
    pending_profile: Option<u8>,
    /// Pending `CMD_TRACE_CTL` waiting for the wire.
    pending_trace: Option<TraceCtlPayload>,
    /// Whether this session has been enabled for timing trace (and needs disable on stop).
    trace_enabled: bool,
    /// Timestamp (`now_ms`) to refresh the firmware timing trace lease.
    trace_renew_at_ms: Option<u64>,
    /// Background `GET_PROFILE` state (runs after initial `SOURCE` completes).
    profile_fetch: Option<ProfileFetchState>,
    /// Cached profiles reported by this keyboard.
    profiles: Vec<KeyboardProfile>,
    /// Earliest timestamp (`now_ms`) when the next `QUERY` retry or `BUSY` retry may be sent.
    retry_at_ms: Option<u64>,
    probe_attempts: u32,
    last_ack: Option<Ack>,
}

impl Session {
    fn new(info: DeviceInfo, paused: bool, default_suppress_layer: bool) -> Self {
        Self {
            info,
            phase: if paused {
                SessionPhase::Paused
            } else {
                SessionPhase::Probing
            },
            suppress_layer: default_suppress_layer,
            in_flight: None,
            pending_sync: None,
            pending_profile: None,
            pending_trace: None,
            trace_enabled: false,
            trace_renew_at_ms: None,
            profile_fetch: None,
            profiles: Vec::new(),
            retry_at_ms: None,
            probe_attempts: 0,
            last_ack: None,
        }
    }

    fn supports_trace(&self) -> bool {
        self.last_ack.is_some_and(|a| a.flags2.cap_trace)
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

    /// Dispatch the highest-priority pending command when idle:
    /// 1. `SOURCE` (lowest-latency input source sync)
    /// 2. `SET_PROFILE` (user/config profile selection)
    /// 3. `TRACE_CTL` (timing trace start/stop/lease refresh)
    /// 4. `GET_PROFILE` (background profile metadata/label fetch)
    fn flush_next(&mut self, now_ms: u64) -> Option<Action> {
        if self.phase != SessionPhase::Ready
            || self.in_flight.is_some()
            || self.retry_at_ms.is_some()
        {
            return None;
        }
        if let Some(sync) = self.pending_sync.take() {
            return Some(self.send(sync.into_command(), now_ms));
        }
        if let Some(pid) = self.pending_profile.take() {
            return Some(self.send(Command::SetProfile { profile_id: pid }, now_ms));
        }
        if let Some(trace) = self.pending_trace.take() {
            self.trace_enabled = trace.enable;
            self.trace_renew_at_ms = trace
                .enable
                .then(|| now_ms.saturating_add(TRACE_LEASE_RENEW_MS));
            return Some(self.send(trace.into_command(), now_ms));
        }
        if let Some(cmd) = self
            .profile_fetch
            .as_ref()
            .and_then(ProfileFetchState::next_command)
        {
            return Some(self.send(cmd, now_ms));
        }
        None
    }

    fn queue_sync(&mut self, payload: SyncPayload, now_ms: u64) -> Option<Action> {
        if self.phase != SessionPhase::Ready {
            return None;
        }
        self.pending_sync = Some(payload);
        self.flush_next(now_ms)
    }

    fn queue_set_profile(&mut self, profile_id: u8, now_ms: u64) -> Option<Action> {
        if self.phase != SessionPhase::Ready {
            return None;
        }
        self.pending_profile = Some(profile_id);
        self.flush_next(now_ms)
    }

    fn queue_trace_ctl(&mut self, payload: TraceCtlPayload, now_ms: u64) -> Option<Action> {
        if self.phase != SessionPhase::Ready {
            return None;
        }
        self.pending_trace = Some(payload);
        self.flush_next(now_ms)
    }

    fn schedule_probe_retry(&mut self, now_ms: u64) {
        self.phase = SessionPhase::Probing;
        self.in_flight = None;
        self.pending_sync = None;
        self.pending_profile = None;
        self.pending_trace = None;
        self.trace_enabled = false;
        self.trace_renew_at_ms = None;
        self.profile_fetch = None;
        let delay = self.next_probe_backoff_ms();
        self.probe_attempts = self.probe_attempts.saturating_add(1);
        self.retry_at_ms = Some(now_ms.saturating_add(delay));
    }

    fn handle_profile_chunk(
        &mut self,
        chunk: ProfileChunk,
        preferred_profile: Option<&ProfileSelector>,
    ) {
        let Some(fetch) = self.profile_fetch.as_mut() else {
            return;
        };
        if chunk.index != fetch.next_index || chunk.flags.chunk != fetch.next_chunk {
            return;
        }
        if chunk.flags.chunk == 0 {
            fetch.partial_bytes.clear();
        }
        fetch.partial_bytes.extend_from_slice(chunk.chunk_bytes());

        if chunk.flags.has_more && chunk.flags.chunk == 0 {
            fetch.next_chunk = 1;
            return;
        }

        let label = String::from_utf8_lossy(&fetch.partial_bytes).into_owned();
        fetch.partial_bytes.clear();
        fetch.fetched.push(KeyboardProfile {
            index: chunk.index,
            profile_id: chunk.profile_id,
            label,
            is_default: chunk.flags.is_default,
            suppress_layer_default: chunk.flags.suppress_layer_default,
            has_any_layer: chunk.flags.has_any_layer,
            is_endpoint_default: chunk.flags.is_endpoint_default,
        });
        fetch.next_index = fetch.next_index.saturating_add(1);
        fetch.next_chunk = 0;

        if fetch.next_index >= fetch.total {
            let auto_apply = fetch.auto_apply_preferred;
            let completed = self.profile_fetch.take().unwrap();
            self.profiles = completed.fetched;

            if auto_apply {
                if let Some(selector) = preferred_profile {
                    if let Some(matched) =
                        self.profiles.iter().find(|p| p.matches_selector(selector))
                    {
                        let current_pid = self.last_ack.map(|a| a.profile_id);
                        if current_pid != Some(matched.profile_id) && self.pending_profile.is_none()
                        {
                            self.pending_profile = Some(matched.profile_id);
                        }
                    }
                }
            }
        }
    }

    fn status(&self) -> SessionStatus {
        SessionStatus {
            info: self.info.clone(),
            phase: self.phase,
            last_ack: self.last_ack,
            suppress_layer: self.suppress_layer,
            profiles: self.profiles.clone(),
            fetching_profiles: self.profile_fetch.is_some(),
        }
    }
}

/// Transport-agnostic multi-keyboard Host Input Source Sync coordinator (v4).
///
/// Handshake prioritizes low-latency input sync:
/// `QUERY -> ACK -> SOURCE (immediate) -> background GET_PROFILE -> optional SET_PROFILE`.
/// Each keyboard session independently tracks `suppress_layer` and cached profiles, and
/// mirrors unsolicited keyboard `EVT` notifications (`SYNC_REQ`, `LAYER_MODE_CHANGED`,
/// `PROFILE_CHANGED`).
pub struct Coordinator {
    sessions: BTreeMap<DeviceId, Session>,
    current_ime: Option<ImeSnapshot>,
    paused: bool,
    default_chord_layer_disabled: bool,
    preferred_profile: Option<ProfileSelector>,
    trace_request: Option<TraceRequest>,
}

impl Coordinator {
    pub fn new(initial_ime: Option<ImeSnapshot>) -> Self {
        Self {
            sessions: BTreeMap::new(),
            current_ime: initial_ime,
            paused: false,
            default_chord_layer_disabled: false,
            preferred_profile: None,
            trace_request: None,
        }
    }

    pub fn is_trace_active(&self) -> bool {
        self.trace_request.is_some()
    }

    /// Enable, update, or disable timing trace across matching `Ready` keyboards that
    /// advertise `FLAG2_CAP_TRACE`.
    pub fn set_trace_request(
        &mut self,
        request: Option<TraceRequest>,
        now_ms: u64,
    ) -> Vec<Action> {
        self.trace_request = request;
        if self.paused {
            return Vec::new();
        }
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            if session.phase != SessionPhase::Ready {
                continue;
            }
            let want = self
                .trace_request
                .as_ref()
                .filter(|req| session.supports_trace() && req.matches_device(&session.info));
            if let Some(req) = want {
                let payload = TraceCtlPayload {
                    enable: true,
                    anonymize: req.anonymize,
                    categories: req.categories,
                };
                if let Some(action) = session.queue_trace_ctl(payload, now_ms) {
                    actions.push(action);
                }
            } else if session.trace_enabled
                || session.pending_trace.is_some_and(|p| p.enable)
                || session.last_ack.is_some_and(|a| a.flags2.trace_active)
            {
                let payload = TraceCtlPayload {
                    enable: false,
                    anonymize: false,
                    categories: 0,
                };
                if let Some(action) = session.queue_trace_ctl(payload, now_ms) {
                    actions.push(action);
                }
            }
        }
        actions
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Aggregate chord-layer-disabled state for status-bar title rendering:
    /// prefers the active (`me == true`) `Ready` session, falling back to any `Ready`
    /// session and finally the configured default.
    pub fn is_chord_layer_disabled(&self) -> bool {
        if let Some(s) = self
            .sessions
            .values()
            .find(|s| s.phase == SessionPhase::Ready && s.last_ack.is_some_and(|a| a.flags.me))
        {
            return s.suppress_layer;
        }
        if let Some(s) = self
            .sessions
            .values()
            .find(|s| s.phase == SessionPhase::Ready)
        {
            return s.suppress_layer;
        }
        self.default_chord_layer_disabled
    }

    pub fn current_ime(&self) -> Option<&ImeSnapshot> {
        self.current_ime.as_ref()
    }

    pub fn preferred_profile(&self) -> Option<&ProfileSelector> {
        self.preferred_profile.as_ref()
    }

    fn current_source_id(&self) -> u8 {
        self.current_ime
            .as_ref()
            .map_or(SOURCE_ID_UNMAPPED, |i| i.source_id)
    }

    /// Update the configured default `disable_chord_layer` and apply it to all `Ready` sessions.
    pub fn set_chord_layer_disabled(&mut self, disabled: bool, now_ms: u64) -> Vec<Action> {
        self.default_chord_layer_disabled = disabled;
        let source_id = self.current_source_id();
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            let changed = session.suppress_layer != disabled;
            session.suppress_layer = disabled;
            if !self.paused && changed {
                if let Some(action) = session.queue_sync(
                    SyncPayload {
                        source_id,
                        suppress_layer: disabled,
                    },
                    now_ms,
                ) {
                    actions.push(action);
                }
            }
        }
        actions
    }

    /// Update `suppress_layer` for one specific keyboard session without affecting others.
    pub fn set_session_chord_layer_disabled(
        &mut self,
        id: DeviceId,
        disabled: bool,
        now_ms: u64,
    ) -> Vec<Action> {
        let source_id = self.current_source_id();
        let Some(session) = self.sessions.get_mut(&id) else {
            return Vec::new();
        };
        if session.suppress_layer == disabled {
            return Vec::new();
        }
        session.suppress_layer = disabled;
        if self.paused {
            return Vec::new();
        }
        session
            .queue_sync(
                SyncPayload {
                    source_id,
                    suppress_layer: disabled,
                },
                now_ms,
            )
            .into_iter()
            .collect()
    }

    /// Dynamically switch one specific keyboard session's profile (`0..=254`, or `PROFILE_ID_NONE` to reset).
    pub fn set_session_profile(
        &mut self,
        id: DeviceId,
        profile_id: u8,
        now_ms: u64,
    ) -> Vec<Action> {
        if self.paused {
            return Vec::new();
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return Vec::new();
        };
        session
            .queue_set_profile(profile_id, now_ms)
            .into_iter()
            .collect()
    }

    /// Update the optional preferred profile from `config.toml` and apply it to any
    /// already-ready sessions whose cached profile list contains a match.
    pub fn set_preferred_profile(
        &mut self,
        selector: Option<ProfileSelector>,
        now_ms: u64,
    ) -> Vec<Action> {
        self.preferred_profile = selector;
        if self.paused {
            return Vec::new();
        }
        let Some(sel) = self.preferred_profile.as_ref() else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            if session.phase != SessionPhase::Ready {
                continue;
            }
            if let Some(matched) = session.profiles.iter().find(|p| p.matches_selector(sel)) {
                if session.last_ack.map(|a| a.profile_id) != Some(matched.profile_id) {
                    if let Some(action) = session.queue_set_profile(matched.profile_id, now_ms) {
                        actions.push(action);
                    }
                }
            } else if let Some(fetch) = session.profile_fetch.as_mut() {
                fetch.auto_apply_preferred = true;
            }
        }
        actions
    }

    pub fn status(&self) -> BridgeStatus {
        BridgeStatus {
            paused: self.paused,
            chord_layer_disabled: self.is_chord_layer_disabled(),
            trace_active: self.trace_request.is_some(),
            current_ime: self.current_ime.clone(),
            sessions: self.sessions.values().map(Session::status).collect(),
        }
    }

    /// Register a newly attached vendor HID interface. Immediately sends `QUERY`
    /// unless the bridge is currently paused.
    pub fn on_device_attached(&mut self, info: DeviceInfo, now_ms: u64) -> Vec<Action> {
        let id = info.id;
        let mut session = Session::new(info, self.paused, self.default_chord_layer_disabled);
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
            SessionPhase::VersionMismatch { .. }
                | SessionPhase::ReportSizeMismatch { .. }
                | SessionPhase::Paused
        ) {
            session.in_flight = None;
            return;
        }
        session.schedule_probe_retry(now_ms);
    }

    /// Record a truncated v4 report from `id` (e.g. macOS BLE HID Report Map cached at
    /// 8 bytes from older firmware). Halts retries so the bridge does not loop `QUERY`
    /// forever. Returns `true` only on the first transition into `ReportSizeMismatch`.
    pub fn on_truncated_report(
        &mut self,
        id: DeviceId,
        received: usize,
        expected: usize,
    ) -> bool {
        let Some(session) = self.sessions.get_mut(&id) else {
            return false;
        };
        if matches!(
            session.phase,
            SessionPhase::VersionMismatch { .. }
                | SessionPhase::ReportSizeMismatch { .. }
                | SessionPhase::Paused
        ) {
            return false;
        }
        session.phase = SessionPhase::ReportSizeMismatch {
            received: Some(received),
            expected,
        };
        session.in_flight = None;
        session.pending_sync = None;
        session.pending_profile = None;
        session.pending_trace = None;
        session.trace_enabled = false;
        session.trace_renew_at_ms = None;
        session.profile_fetch = None;
        session.retry_at_ms = None;
        true
    }

    /// Process a decoded Input Report (`ACK`, `EVT`, `PROFILE`, or `ERR`) from one keyboard interface.
    pub fn on_response(
        &mut self,
        id: DeviceId,
        response: Response,
        now_ms: u64,
    ) -> Vec<Action> {
        let current_source = self.current_ime.as_ref().map(|i| i.source_id);
        let fallback_source = current_source.unwrap_or(SOURCE_ID_UNMAPPED);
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
                    session.pending_profile = None;
                    session.profile_fetch = None;
                    return actions;
                }

                match session.phase {
                    SessionPhase::Probing => {
                        if matches!(completed.map(|f| f.command), Some(Command::Query)) {
                            session.phase = SessionPhase::Ready;
                            session.probe_attempts = 0;
                            // Queue background profile discovery (runs after initial SOURCE completes).
                            if ack.profile_count > 0 {
                                session.profile_fetch =
                                    Some(ProfileFetchState::new(ack.profile_count, true));
                            } else {
                                session.profiles.clear();
                                session.profile_fetch = None;
                            }
                            // Prioritize immediate SOURCE sync so connect-time IME latency is unaffected.
                            if let Some(sid) = current_source {
                                session.pending_sync = Some(SyncPayload {
                                    source_id: sid,
                                    suppress_layer: session.suppress_layer,
                                });
                            }
                            if let Some(req) = self.trace_request.as_ref() {
                                if ack.flags2.cap_trace && req.matches_device(&session.info) {
                                    session.pending_trace = Some(TraceCtlPayload {
                                        enable: true,
                                        anonymize: req.anonymize,
                                        categories: req.categories,
                                    });
                                }
                            }
                            if let Some(action) = session.flush_next(now_ms) {
                                actions.push(action);
                            }
                        }
                    }
                    SessionPhase::Ready => {
                        if let Some(action) = session.flush_next(now_ms) {
                            actions.push(action);
                        }
                    }
                    SessionPhase::VersionMismatch { .. }
                    | SessionPhase::ReportSizeMismatch { .. }
                    | SessionPhase::Paused => {}
                }
            }
            Response::Profile(chunk) => {
                let preferred = self.preferred_profile.clone();
                let Some(session) = self.sessions.get_mut(&id) else {
                    return Vec::new();
                };
                let _ = session.in_flight.take();
                session.retry_at_ms = None;
                if self.paused || session.phase != SessionPhase::Ready {
                    return actions;
                }
                session.handle_profile_chunk(chunk, preferred.as_ref());
                if let Some(action) = session.flush_next(now_ms) {
                    actions.push(action);
                }
            }
            Response::Evt(evt) => {
                if self.paused {
                    return actions;
                }
                let Some(session) = self.sessions.get_mut(&id) else {
                    return Vec::new();
                };
                if matches!(
                    session.phase,
                    SessionPhase::VersionMismatch { .. }
                        | SessionPhase::ReportSizeMismatch { .. }
                        | SessionPhase::Paused
                ) {
                    return actions;
                }
                // Record latest diagnostic snapshot without touching `in_flight`
                // because EVT is unsolicited and does not complete a pending command.
                session.last_ack = Some(evt);

                match session.phase {
                    SessionPhase::Ready => {
                        if evt.flags.layer_mode_changed {
                            session.suppress_layer = evt.flags.layer_suppressed;
                        }
                        if evt.flags.layer_mode_changed
                            || evt.flags2.profile_changed
                            || evt.flags.sync_req
                        {
                            let sync_payload = SyncPayload {
                                source_id: fallback_source,
                                suppress_layer: session.suppress_layer,
                            };
                            if let Some(action) = session.queue_sync(sync_payload, now_ms) {
                                actions.push(action);
                            }
                        }
                    }
                    SessionPhase::Probing => {
                        if session.in_flight.is_none() {
                            session.retry_at_ms = None;
                            actions.push(session.send(Command::Query, now_ms));
                        }
                    }
                    SessionPhase::VersionMismatch { .. }
                    | SessionPhase::ReportSizeMismatch { .. }
                    | SessionPhase::Paused => {}
                }
            }
            Response::Trace(_) => {
                // Unsolicited timing telemetry report: does not complete `in_flight`.
                return actions;
            }
            Response::Err(err) => {
                let Some(session) = self.sessions.get_mut(&id) else {
                    return Vec::new();
                };
                let failed_cmd = session.in_flight.take().map(|f| f.command);
                match err.code {
                    ErrCode::BadHeaderOrVersion => {
                        if err.version == VERSION {
                            session.phase = SessionPhase::ReportSizeMismatch {
                                received: None,
                                expected: REPORT_SIZE,
                            };
                        } else {
                            session.phase = SessionPhase::VersionMismatch {
                                firmware_version: err.version,
                            };
                        }
                        session.pending_sync = None;
                        session.pending_profile = None;
                        session.pending_trace = None;
                        session.trace_enabled = false;
                        session.trace_renew_at_ms = None;
                        session.profile_fetch = None;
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
                                match failed_cmd {
                                    Some(Command::SetProfile { profile_id }) => {
                                        if session.pending_profile.is_none() {
                                            session.pending_profile = Some(profile_id);
                                        }
                                    }
                                    Some(Command::GetProfile { .. }) => {
                                        // Keep profile_fetch cursor intact to retry after backoff.
                                    }
                                    Some(Command::TraceCtl {
                                        enable,
                                        anonymize,
                                        categories,
                                        ..
                                    }) => {
                                        if session.pending_trace.is_none() {
                                            session.pending_trace = Some(TraceCtlPayload {
                                                enable,
                                                anonymize,
                                                categories,
                                            });
                                        }
                                    }
                                    _ => {
                                        if let Some(sid) = current_source {
                                            session.pending_sync = Some(SyncPayload {
                                                source_id: sid,
                                                suppress_layer: session.suppress_layer,
                                            });
                                        }
                                    }
                                }
                                session.retry_at_ms = Some(now_ms.saturating_add(BUSY_RETRY_MS));
                            }
                            SessionPhase::VersionMismatch { .. }
                    | SessionPhase::ReportSizeMismatch { .. }
                    | SessionPhase::Paused => {}
                        }
                    }
                    ErrCode::BadArg | ErrCode::BadCommand | ErrCode::Other(_) => {
                        if matches!(failed_cmd, Some(Command::GetProfile { .. })) {
                            // Abort profile fetch if firmware rejected index/chunk.
                            session.profile_fetch = None;
                        }
                        if matches!(failed_cmd, Some(Command::TraceCtl { .. })) {
                            session.trace_enabled = false;
                            session.trace_renew_at_ms = None;
                        }
                        if session.phase == SessionPhase::Ready {
                            if let Some(action) = session.flush_next(now_ms) {
                                actions.push(action);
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

        self.broadcast_source(source_id, now_ms)
    }

    /// Unconditionally broadcast `(source_id, session.suppress_layer)` to all `Ready` sessions
    /// (even if unchanged). Used on app switch, wake, screen unlock, config reload, and manual Sync Now.
    /// Also nudges any `Probing` session waiting on retry backoff to probe immediately.
    pub fn on_force_resync(&mut self, snapshot: ImeSnapshot, now_ms: u64) -> Vec<Action> {
        let source_id = snapshot.source_id;
        self.current_ime = Some(snapshot);

        if self.paused {
            return Vec::new();
        }

        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            match session.phase {
                SessionPhase::Ready => {
                    let payload = SyncPayload {
                        source_id,
                        suppress_layer: session.suppress_layer,
                    };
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
                            if let Some(action) = session.flush_next(now_ms) {
                                actions.push(action);
                            }
                        }
                        SessionPhase::VersionMismatch { .. }
                    | SessionPhase::ReportSizeMismatch { .. }
                    | SessionPhase::Paused => {}
                    }
                }
            }

            // Refresh active timing trace leases before the 60s firmware deadline expires.
            if session.phase == SessionPhase::Ready && session.in_flight.is_none() {
                if let (Some(renew_at), Some(req)) =
                    (session.trace_renew_at_ms, self.trace_request.as_ref())
                {
                    if now_ms >= renew_at
                        && session.supports_trace()
                        && req.matches_device(&session.info)
                    {
                        let payload = TraceCtlPayload {
                            enable: true,
                            anonymize: req.anonymize,
                            categories: req.categories,
                        };
                        if let Some(action) = session.queue_trace_ctl(payload, now_ms) {
                            actions.push(action);
                        }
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
            session.pending_profile = None;
            session.pending_trace = None;
            session.trace_enabled = false;
            session.trace_renew_at_ms = None;
            session.profile_fetch = None;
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
                SessionPhase::VersionMismatch { .. }
                | SessionPhase::ReportSizeMismatch { .. }
                | SessionPhase::Paused => {}
            }
        }
        actions
    }

    /// Resume synchronization from paused state: re-runs `QUERY -> SOURCE -> GET_PROFILE`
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
                session.pending_profile = None;
                session.profile_fetch = None;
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
                session.pending_profile = None;
                session.profile_fetch = None;
            }
        }
        actions
    }

    fn broadcast_source(&mut self, source_id: u8, now_ms: u64) -> Vec<Action> {
        let mut actions = Vec::new();
        for session in self.sessions.values_mut() {
            let payload = SyncPayload {
                source_id,
                suppress_layer: session.suppress_layer,
            };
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
    use chordis_bridge_protocol::{
        AckFlags, AckFlags2, ErrResponse, ProfileFlags, Sender, PROFILE_CHUNK_SIZE, VERSION,
    };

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

    fn ack_with_profiles(
        source_id: u8,
        sender: Sender,
        profile_id: u8,
        profile_count: u8,
        profile_is_override: bool,
    ) -> Response {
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
            profile_id,
            profile_count,
            flags2: AckFlags2 {
                profile_changed: false,
                profile_is_override,
                cap_trace: false,
                trace_active: false,
                raw: if profile_is_override { 0x02 } else { 0x00 },
            },
        })
    }

    fn ack(source_id: u8, sender: Sender) -> Response {
        ack_with_profiles(source_id, sender, PROFILE_ID_NONE, 0, false)
    }

    fn profile_chunk(
        index: u8,
        profile_id: u8,
        chunk: u8,
        has_more: bool,
        is_endpoint_default: bool,
        text: &[u8],
    ) -> Response {
        let mut label_chunk = [0u8; PROFILE_CHUNK_SIZE];
        let len = text.len().min(PROFILE_CHUNK_SIZE);
        label_chunk[..len].copy_from_slice(&text[..len]);
        Response::Profile(ProfileChunk {
            version: VERSION,
            index,
            profile_id,
            flags: ProfileFlags {
                is_default: false,
                suppress_layer_default: false,
                has_any_layer: true,
                is_endpoint_default,
                is_active: is_endpoint_default,
                has_more,
                chunk,
                raw: 0,
            },
            chunk_len: len as u8,
            label_chunk,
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
            profile_id: 0,
            profile_count: 1,
            flags2: AckFlags2::default(),
        })
    }

    #[test]
    fn handshake_sends_source_before_background_profile_fetch_and_auto_applies_preferred() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.set_preferred_profile(Some(ProfileSelector::Label("Win NICOLA (Desktop)".into())), 0);

        let a0 = coord.on_device_attached(dev(1, "LiNEA40", "USB"), 100);
        assert_eq!(a0, vec![Action::send(DeviceId(1), Command::Query)]);

        // QUERY ACK reports 2 profiles, currently on profile 0 -> SOURCE goes FIRST (0ms added latency)!
        let a1 = coord.on_response(DeviceId(1), ack_with_profiles(0, Sender::Usb, 0, 2, false), 110);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(1, false))]);
        assert!(coord.status().sessions[0].fetching_profiles);

        // Once SOURCE ACK returns, background GET_PROFILE(0, 0) begins.
        let a2 = coord.on_response(DeviceId(1), ack_with_profiles(1, Sender::Usb, 0, 2, false), 120);
        assert_eq!(
            a2,
            vec![Action::send(DeviceId(1), Command::GetProfile { index: 0, chunk: 0 })]
        );

        // Profile 0 ("Mac Naginata", 12B, 1 chunk) completes -> advances to index 1, chunk 0.
        let a3 = coord.on_response(
            DeviceId(1),
            profile_chunk(0, 0, 0, false, true, b"Mac Naginata"),
            130,
        );
        assert_eq!(
            a3,
            vec![Action::send(DeviceId(1), Command::GetProfile { index: 1, chunk: 0 })]
        );

        // If user switches OS input source mid-fetch, SOURCE preempts the remaining GET_PROFILE!
        assert!(coord.on_ime_changed(snap(0), 135).is_empty());
        let a4 = coord.on_response(
            DeviceId(1),
            profile_chunk(1, 4, 0, true, false, b"Win NICOLA ("),
            140,
        );
        assert_eq!(a4, vec![Action::send(DeviceId(1), cmd_source(0, false))]);

        // After SOURCE ACK, fetch resumes at index 1, chunk 1.
        let a5 = coord.on_response(DeviceId(1), ack_with_profiles(0, Sender::Usb, 0, 2, false), 150);
        assert_eq!(
            a5,
            vec![Action::send(DeviceId(1), Command::GetProfile { index: 1, chunk: 1 })]
        );

        // Final chunk completes -> preferred label matches profile 4 -> sends SET_PROFILE(4)!
        let a6 = coord.on_response(
            DeviceId(1),
            profile_chunk(1, 4, 1, false, false, b"Desktop)"),
            160,
        );
        assert_eq!(a6, vec![Action::send(DeviceId(1), Command::SetProfile { profile_id: 4 })]);

        let status = &coord.status().sessions[0];
        assert!(!status.fetching_profiles);
        assert_eq!(status.profiles.len(), 2);
        assert_eq!(status.profiles[0].display_name(), "Mac Naginata");
        assert_eq!(status.profiles[1].display_name(), "Win NICOLA (Desktop)");

        // SET_PROFILE ACK confirms active profile 4.
        let a7 = coord.on_response(DeviceId(1), ack_with_profiles(0, Sender::Usb, 4, 2, true), 170);
        assert!(a7.is_empty());
        assert_eq!(
            coord.status().sessions[0].active_profile_name().as_deref(),
            Some("Win NICOLA (Desktop)")
        );
    }

    #[test]
    fn per_session_profile_and_chord_layer_controls_stay_independent() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "KB-USB", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 20);

        let _ = coord.on_device_attached(dev(2, "KB-BLE", "BLE"), 30);
        let _ = coord.on_response(DeviceId(2), ack(0, Sender::Ble(0)), 40);
        let _ = coord.on_response(DeviceId(2), ack(1, Sender::Ble(0)), 50);

        // Disable chord layer on KB-USB only -> KB-BLE stays enabled.
        let a1 = coord.set_session_chord_layer_disabled(DeviceId(1), true, 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(1, true))]);
        let _ = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 110);

        // Next IME change respects each session's own suppress_layer flag.
        let a2 = coord.on_ime_changed(snap(2), 120);
        assert_eq!(
            a2,
            vec![
                Action::send(DeviceId(1), cmd_source(2, true)),
                Action::send(DeviceId(2), cmd_source(2, false)),
            ]
        );
        let _ = coord.on_response(DeviceId(1), ack(2, Sender::Usb), 125);
        let _ = coord.on_response(DeviceId(2), ack(2, Sender::Ble(0)), 126);

        // Set profile on KB-BLE only.
        let a3 = coord.set_session_profile(DeviceId(2), 3, 130);
        assert_eq!(a3, vec![Action::send(DeviceId(2), Command::SetProfile { profile_id: 3 })]);
        let _ = coord.on_response(DeviceId(2), ack_with_profiles(2, Sender::Ble(0), 3, 4, true), 140);

        // EVT(LAYER_MODE_CHANGED) on KB-BLE updates only KB-BLE.
        let a4 = coord.on_response(DeviceId(2), evt(2, Sender::Ble(0), true, true, true), 150);
        assert_eq!(a4, vec![Action::send(DeviceId(2), cmd_source(2, true))]);

        // EVT(PROFILE_CHANGED) on KB-USB replies with SOURCE using KB-USB's suppress_layer=true.
        let prof_evt = Ack {
            version: VERSION,
            source_id: 2,
            flags: AckFlags {
                me: true,
                layer_suppressed: true,
                source_registered: true,
                sync_req: true,
                ..Default::default()
            },
            sender: Sender::Usb,
            active_layer: 0,
            profile_id: 1,
            profile_count: 2,
            flags2: AckFlags2 {
                profile_changed: true,
                profile_is_override: true,
                cap_trace: false,
                trace_active: false,
                raw: 0x03,
            },
        };
        let a5 = coord.on_response(DeviceId(1), Response::Evt(prof_evt), 160);
        assert_eq!(a5, vec![Action::send(DeviceId(1), cmd_source(2, true))]);
        assert_eq!(coord.status().sessions[0].last_ack.unwrap().profile_id, 1);
    }

    #[test]
    fn coalesces_rapid_source_and_suppress_changes_while_waiting_for_ack() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KobitoKey", "BLE"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Ble(0)), 10);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Ble(0)), 20);

        let a1 = coord.on_ime_changed(snap(1), 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(1, false))]);

        assert!(coord.on_ime_changed(snap(2), 105).is_empty());
        assert!(coord.set_chord_layer_disabled(true, 108).is_empty());
        assert!(coord.on_ime_changed(snap(3), 110).is_empty());

        let a2 = coord.on_response(DeviceId(1), ack(1, Sender::Ble(0)), 130);
        assert_eq!(a2, vec![Action::send(DeviceId(1), cmd_source(3, true))]);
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
    fn legacy_firmware_version_mismatch_halts_without_infinite_retry() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "LegacyV3KB", "USB"), 0);

        let err = Response::Err(ErrResponse {
            version: 3,
            source_id: 0,
            code: ErrCode::BadHeaderOrVersion,
            sender: Sender::Usb,
        });
        assert!(coord.on_response(DeviceId(1), err, 10).is_empty());
        assert_eq!(
            coord.status().sessions[0].phase,
            SessionPhase::VersionMismatch {
                firmware_version: 3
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
    fn evt_while_in_flight_coalesces_and_probing_nudges() {
        let mut coord = Coordinator::new(Some(snap(0)));
        let _ = coord.on_device_attached(dev(1, "KB", "USB"), 0);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 10);
        let _ = coord.on_response(DeviceId(1), ack(0, Sender::Usb), 20);

        let a1 = coord.on_ime_changed(snap(1), 100);
        assert_eq!(a1, vec![Action::send(DeviceId(1), cmd_source(1, false))]);

        let a2 = coord.on_response(DeviceId(1), evt(1, Sender::Usb, false, true, false), 105);
        assert!(a2.is_empty());

        let a3 = coord.on_response(DeviceId(1), ack(1, Sender::Usb), 110);
        assert_eq!(a3, vec![Action::send(DeviceId(1), cmd_source(1, false))]);

        let _ = coord.pause(200);
        let a4 = coord.on_response(DeviceId(1), evt(1, Sender::Usb, true, true, true), 210);
        assert!(a4.is_empty());

        let _ = coord.resume(300);
        let _ = coord.on_device_attached(dev(2, "BLE-KB", "BLE"), 300);
        coord.on_send_failed(DeviceId(2), 310);
        let a5 = coord.on_response(DeviceId(2), evt(0, Sender::Ble(0), false, true, false), 320);
        assert_eq!(a5, vec![Action::send(DeviceId(2), Command::Query)]);
    }

    #[test]
    fn trace_request_enables_renews_and_stops_cleanly() {
        use chordis_bridge_protocol::{
            AckFlags2, TraceEvent, FLAG2_CAP_TRACE, FLAG2_TRACE_ACTIVE, TRACE_CAT_COMBO,
            TRACE_KIND_COMBO_COMMIT, TRACE_MS_NA,
        };

        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "LiNEA40", "BLE"), 0);
        let mut cap_ack = match ack(1, Sender::Ble(0)) {
            Response::Ack(a) => a,
            _ => unreachable!(),
        };
        cap_ack.flags2 = AckFlags2::from_byte(FLAG2_CAP_TRACE);
        let _ = coord.on_response(DeviceId(1), Response::Ack(cap_ack), 10);
        let _ = coord.on_response(DeviceId(1), Response::Ack(cap_ack), 20);

        // Enable trace
        let enable_actions = coord.set_trace_request(
            Some(TraceRequest {
                categories: TRACE_CAT_COMBO,
                anonymize: false,
                device_filter: Some("linea".to_string()),
            }),
            100,
        );
        assert_eq!(
            enable_actions,
            vec![Action::send(
                DeviceId(1),
                Command::TraceCtl {
                    enable: true,
                    anonymize: false,
                    categories: TRACE_CAT_COMBO,
                    lease_sec: TRACE_DEFAULT_LEASE_SEC,
                }
            )]
        );

        // Unsolicited RSP_TRACE arriving while TraceCtl is in-flight must not disturb in_flight
        let trace_ev = TraceEvent {
            version: VERSION,
            seq: 0,
            kind: TRACE_KIND_COMBO_COMMIT,
            outcome_raw: 1,
            layer: 2,
            val1_ms: 25,
            val2_ms: TRACE_MS_NA,
            limit_ms: 80,
            pos1: 10,
            pos2: 11,
            kana1: 27,
            kana2: 37,
            result_kana: 144,
            aux: 0,
        };
        assert!(coord
            .on_response(DeviceId(1), Response::Trace(trace_ev), 105)
            .is_empty());

        // ACK completes TraceCtl
        cap_ack.flags2 = AckFlags2::from_byte(FLAG2_CAP_TRACE | FLAG2_TRACE_ACTIVE);
        assert!(coord
            .on_response(DeviceId(1), Response::Ack(cap_ack), 110)
            .is_empty());

        // Lease refreshes after TRACE_LEASE_RENEW_MS
        assert!(coord.tick(100 + TRACE_LEASE_RENEW_MS - 1).is_empty());
        let renew = coord.tick(100 + TRACE_LEASE_RENEW_MS);
        assert_eq!(renew.len(), 1);
        assert!(matches!(
            renew[0].command,
            Command::TraceCtl { enable: true, .. }
        ));
        let _ = coord.on_response(DeviceId(1), Response::Ack(cap_ack), 100 + TRACE_LEASE_RENEW_MS + 5);

        // Disable sends TraceCtl(enable=false)
        let stop = coord.set_trace_request(None, 30_000);
        assert_eq!(
            stop,
            vec![Action::send(
                DeviceId(1),
                Command::TraceCtl {
                    enable: false,
                    anonymize: false,
                    categories: 0,
                    lease_sec: 0,
                }
            )]
        );
    }

    #[test]
    fn truncated_v4_report_halts_retries_and_transitions_only_once() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "LiNEA40", "BLE"), 0);

        // First truncated 8B v4 report transitions to ReportSizeMismatch and returns true.
        assert!(coord.on_truncated_report(DeviceId(1), 8, REPORT_SIZE));
        assert_eq!(
            coord.status().sessions[0].phase,
            SessionPhase::ReportSizeMismatch {
                received: Some(8),
                expected: REPORT_SIZE,
            }
        );

        // Repeated truncated reports do not re-trigger the transition (prevents log spam).
        assert!(!coord.on_truncated_report(DeviceId(1), 8, REPORT_SIZE));

        // Halted: ticks, resyncs, pause/resume do not emit retries.
        assert!(coord.tick(60_000).is_empty());
        assert!(coord.on_ime_changed(snap(0), 60_100).is_empty());
        assert!(coord.on_force_resync(snap(1), 60_200).is_empty());
        assert!(coord.pause(60_300).is_empty());
        assert!(coord.resume(60_400).is_empty());

        // Detach + re-attach (after BLE re-pair) starts a fresh Probing session.
        coord.on_device_detached(DeviceId(1));
        let reattach = coord.on_device_attached(dev(2, "LiNEA40", "BLE"), 70_000);
        assert_eq!(reattach, vec![Action::send(DeviceId(2), Command::Query)]);
        let sync = coord.on_response(DeviceId(2), ack(0, Sender::Ble(0)), 70_020);
        assert_eq!(sync, vec![Action::send(DeviceId(2), cmd_source(1, false))]);
        assert_eq!(coord.status().sessions[0].phase, SessionPhase::Ready);
    }

    #[test]
    fn v4_bad_header_err_maps_to_report_size_mismatch_not_version_mismatch() {
        let mut coord = Coordinator::new(Some(snap(1)));
        let _ = coord.on_device_attached(dev(1, "LiNEA40", "BLE"), 0);

        let err = Response::Err(ErrResponse {
            version: VERSION,
            source_id: 0,
            code: ErrCode::BadHeaderOrVersion,
            sender: Sender::Ble(0),
        });
        assert!(coord.on_response(DeviceId(1), err, 10).is_empty());
        assert_eq!(
            coord.status().sessions[0].phase,
            SessionPhase::ReportSizeMismatch {
                received: None,
                expected: REPORT_SIZE,
            }
        );
        assert!(coord.tick(60_000).is_empty());
    }
}
