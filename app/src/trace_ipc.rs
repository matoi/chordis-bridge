//! Local Unix domain socket IPC for `chordis-bridge --trace-timing`
//! (with automatic standalone HID fallback when the daemon is not running).

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

use chordis_bridge_core::{
    format_event_jsonl, format_event_line, DeviceId, DeviceInfo, SessionPhase, TimingStats,
    TraceRequest,
};
use chordis_bridge_protocol::{
    decode_response, Command, DecodeError, Response, TraceEvent, REPORT_SIZE, TRACE_CAT_ALL,
    TRACE_DEFAULT_LEASE_SEC,
};

use crate::instance_lock::InstanceLock;
use crate::log;
use crate::runtime::BridgeRuntime;
use crate::transport::HidTransport;

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;
const SIGPIPE: i32 = 13;
const SIG_IGN: usize = 1;

static CLIENT_STOP: AtomicBool = AtomicBool::new(false);

extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
}

extern "C" fn handle_client_signal(_sig: i32) {
    CLIENT_STOP.store(true, Ordering::SeqCst);
}

pub fn ignore_sigpipe() {
    #[cfg(unix)]
    unsafe {
        signal(SIGPIPE, SIG_IGN);
    }
}

fn install_client_signal_handlers() {
    CLIENT_STOP.store(false, Ordering::SeqCst);
    unsafe {
        signal(SIGINT, handle_client_signal as *const () as usize);
        signal(SIGTERM, handle_client_signal as *const () as usize);
        signal(SIGPIPE, SIG_IGN);
    }
}

/// Default Unix domain socket path sitting next to `chordis-bridge.lock`.
pub fn default_socket_path() -> PathBuf {
    InstanceLock::default_path().with_file_name("control.sock")
}

/// CLI options for `chordis-bridge --trace-timing`.
#[derive(Debug, Clone)]
pub struct TraceCliConfig {
    pub categories: u8,
    pub anonymize: bool,
    pub device_filter: Option<String>,
    pub quiet: bool,
    pub jsonl_path: Option<PathBuf>,
}

impl Default for TraceCliConfig {
    fn default() -> Self {
        Self {
            categories: TRACE_CAT_ALL,
            anonymize: false,
            device_filter: None,
            quiet: false,
            jsonl_path: None,
        }
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    let bytes = hex.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn sanitize_field(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

#[cfg(unix)]
struct TraceClient {
    stream: UnixStream,
    read_buf: Vec<u8>,
    sub: Option<TraceRequest>,
    started_at: Instant,
}

/// Non-blocking Unix socket server owned by the running `chordis-bridge` daemon.
#[cfg(unix)]
pub struct TraceIpcServer {
    listener: UnixListener,
    path: PathBuf,
    clients: Vec<TraceClient>,
    active_req: Option<TraceRequest>,
}

#[cfg(unix)]
impl TraceIpcServer {
    pub fn bind_default() -> Result<Self, String> {
        Self::bind_at(default_socket_path())
    }

    pub fn bind_at(path: PathBuf) -> Result<Self, String> {
        ignore_sigpipe();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }
        if path.exists() {
            let _ = fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)
            .map_err(|err| format!("failed to bind IPC socket {}: {err}", path.display()))?;
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        listener
            .set_nonblocking(true)
            .map_err(|err| format!("failed to set IPC socket nonblocking: {err}"))?;
        Ok(Self {
            listener,
            path,
            clients: Vec::new(),
            active_req: None,
        })
    }

    /// Accept incoming CLI clients, read control commands, detect disconnects, and sync
    /// `BridgeRuntime`'s trace subscription. Returns `true` if active trace state changed.
    pub fn poll(&mut self, runtime: &mut BridgeRuntime, transport: &dyn HidTransport) -> bool {
        // 1. Accept any waiting clients.
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if stream.set_nonblocking(true).is_ok() {
                        self.clients.push(TraceClient {
                            stream,
                            read_buf: Vec::new(),
                            sub: None,
                            started_at: Instant::now(),
                        });
                    }
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }

        // 2. Read commands / detect EOF on existing clients.
        let mut i = 0;
        while i < self.clients.len() {
            let mut disconnected = false;
            let mut completed_lines = Vec::new();
            let mut tmp = [0u8; 512];
            loop {
                match self.clients[i].stream.read(&mut tmp) {
                    Ok(0) => {
                        disconnected = true;
                        break;
                    }
                    Ok(n) => {
                        self.clients[i].read_buf.extend_from_slice(&tmp[..n]);
                        if self.clients[i].read_buf.len() > 4096 {
                            disconnected = true;
                            break;
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        disconnected = true;
                        break;
                    }
                }
            }

            while let Some(pos) = self.clients[i].read_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = self.clients[i].read_buf.drain(..=pos).collect();
                if let Ok(line) = String::from_utf8(line_bytes) {
                    completed_lines.push(line.trim().to_string());
                }
            }

            for line in completed_lines {
                if let Some(req) = parse_trace_start_line(&line) {
                    self.clients[i].sub = Some(req.clone());
                    self.clients[i].started_at = Instant::now();
                    let info_line = build_info_line(runtime, &req);
                    if self.clients[i].stream.write_all(info_line.as_bytes()).is_err() {
                        disconnected = true;
                    }
                } else if line == "TRACE_STOP" {
                    self.clients[i].sub = None;
                    disconnected = true;
                }
            }

            if disconnected {
                self.clients.remove(i);
            } else {
                i += 1;
            }
        }

        self.sync_merged_request(runtime, transport)
    }

    /// Immediately forward a decoded `RSP_TRACE` report to subscribed CLI clients.
    /// Returns `true` if all clients disconnected and trace was stopped.
    pub fn broadcast_trace(
        &mut self,
        info: &DeviceInfo,
        raw: &[u8; REPORT_SIZE],
        runtime: &mut BridgeRuntime,
        transport: &dyn HidTransport,
    ) -> bool {
        if self.clients.is_empty() {
            return false;
        }
        let hex = encode_hex(raw);
        let label = sanitize_field(&format!("{} ({})", info.name, info.transport));
        let mut any_dropped = false;
        let mut i = 0;
        while i < self.clients.len() {
            let matches = self.clients[i]
                .sub
                .as_ref()
                .is_some_and(|sub| sub.matches_device(info));
            if matches {
                let elapsed = self.clients[i].started_at.elapsed().as_millis() as u64;
                let line = format!("EVT {elapsed} {} {hex} {label}\n", info.id.0);
                match self.clients[i].stream.write_all(line.as_bytes()) {
                    Ok(()) => {}
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        // Drop on backpressure rather than blocking the main event loop.
                    }
                    Err(_) => {
                        self.clients.remove(i);
                        any_dropped = true;
                        continue;
                    }
                }
            }
            i += 1;
        }
        if any_dropped {
            self.sync_merged_request(runtime, transport)
        } else {
            false
        }
    }

    fn sync_merged_request(
        &mut self,
        runtime: &mut BridgeRuntime,
        transport: &dyn HidTransport,
    ) -> bool {
        let merged = merge_requests(&self.clients);
        if merged == self.active_req {
            return false;
        }
        self.active_req = merged.clone();
        if merged.is_some() {
            log::info("timing trace enabled via CLI client");
        } else {
            log::info("timing trace stopped");
        }
        runtime.set_trace_request(merged, transport);
        true
    }

    #[cfg(test)]
    fn attach_stream_for_test(&mut self, stream: UnixStream) {
        stream.set_nonblocking(true).unwrap();
        self.clients.push(TraceClient {
            stream,
            read_buf: Vec::new(),
            sub: None,
            started_at: Instant::now(),
        });
    }
}

#[cfg(unix)]
impl Drop for TraceIpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn merge_requests(clients: &[TraceClient]) -> Option<TraceRequest> {
    let subs: Vec<&TraceRequest> = clients.iter().filter_map(|c| c.sub.as_ref()).collect();
    if subs.is_empty() {
        return None;
    }
    let mut categories = 0u8;
    let mut all_anon = true;
    let mut shared_filter: Option<Option<&str>> = None;
    for sub in &subs {
        categories |= sub.categories;
        if !sub.anonymize {
            all_anon = false;
        }
        match shared_filter {
            None => shared_filter = Some(sub.device_filter.as_deref()),
            Some(prev) if prev != sub.device_filter.as_deref() => shared_filter = Some(None),
            _ => {}
        }
    }
    Some(TraceRequest {
        categories: if categories == 0 {
            TRACE_CAT_ALL
        } else {
            categories
        },
        anonymize: all_anon,
        device_filter: shared_filter.flatten().map(str::to_string),
    })
}

fn build_info_line(runtime: &BridgeRuntime, req: &TraceRequest) -> String {
    let status = runtime.status();
    let mut ready_count = 0usize;
    let mut cap_count = 0usize;
    let mut names = Vec::new();
    for s in &status.sessions {
        if !req.matches_device(&s.info) {
            continue;
        }
        if s.phase == SessionPhase::Ready {
            ready_count += 1;
            let cap = s.last_ack.is_some_and(|a| a.flags2.cap_trace);
            if cap {
                cap_count += 1;
                names.push(format!("{} [{}]", s.info.name, s.info.transport));
            } else {
                names.push(format!(
                    "{} [{} - firmware lacks CAP_TRACE]",
                    s.info.name, s.info.transport
                ));
            }
        }
    }
    let summary = if names.is_empty() {
        "(waiting for Chordis keyboard)".to_string()
    } else {
        sanitize_field(&names.join(", "))
    };
    format!("INFO {ready_count} {cap_count} {summary}\n")
}

fn parse_trace_start_line(line: &str) -> Option<TraceRequest> {
    let rest = line.strip_prefix("TRACE_START")?;
    let mut categories = TRACE_CAT_ALL;
    let mut anonymize = false;
    let mut device_filter = None;

    for token in rest.split_whitespace() {
        if let Some(val) = token.strip_prefix("cat=") {
            if let Ok(v) = val.parse::<u8>() {
                categories = v & TRACE_CAT_ALL;
            }
        } else if let Some(val) = token.strip_prefix("anon=") {
            anonymize = val == "1" || val == "true";
        } else if let Some(val) = token.strip_prefix("dev=") {
            if !val.is_empty() && val != "-" {
                device_filter = Some(val.replace("%20", " "));
            }
        }
    }
    if categories == 0 {
        categories = TRACE_CAT_ALL;
    }
    Some(TraceRequest {
        categories,
        anonymize,
        device_filter,
    })
}

fn format_trace_start_line(cfg: &TraceCliConfig) -> String {
    let dev = cfg
        .device_filter
        .as_deref()
        .map(|s| s.trim().replace(' ', "%20"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "-".to_string());
    format!(
        "TRACE_START cat={} anon={} dev={dev}\n",
        cfg.categories,
        if cfg.anonymize { 1 } else { 0 }
    )
}

/// Entry point for `chordis-bridge --trace-timing`: connects to a running daemon over
/// `control.sock` if available, or falls back to standalone macOS HID mode.
pub fn run_trace_cli(cfg: &TraceCliConfig) -> Result<(), String> {
    install_client_signal_handlers();

    let mut jsonl_file = match &cfg.jsonl_path {
        Some(path) => {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)
                        .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
                }
            }
            let f = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)
                .map_err(|err| format!("failed to open {}: {err}", path.display()))?;
            Some(f)
        }
        None => None,
    };

    #[cfg(unix)]
    {
        let sock_path = default_socket_path();
        match UnixStream::connect(&sock_path) {
            Ok(stream) => {
                return run_trace_over_daemon(stream, cfg, &mut jsonl_file);
            }
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused
                ) =>
            {
                // Daemon not running: fall through to standalone HID mode.
            }
            Err(err) => {
                return Err(format!(
                    "failed to connect to daemon socket {}: {err}",
                    sock_path.display()
                ));
            }
        }
    }

    #[cfg(target_os = "macos")]
    {
        run_trace_standalone_macos(cfg, &mut jsonl_file)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (&cfg, &mut jsonl_file);
        Err("chordis-bridge daemon is not running and standalone trace is currently macOS-only"
            .to_string())
    }
}

#[cfg(unix)]
fn run_trace_over_daemon(
    mut stream: UnixStream,
    cfg: &TraceCliConfig,
    jsonl_file: &mut Option<File>,
) -> Result<(), String> {
    stream
        .set_read_timeout(Some(Duration::from_millis(100)))
        .map_err(|err| format!("failed to configure IPC read timeout: {err}"))?;

    let start_line = format_trace_start_line(cfg);
    stream
        .write_all(start_line.as_bytes())
        .map_err(|err| format!("failed to send TRACE_START to daemon: {err}"))?;

    eprintln!("Connected to running chordis-bridge daemon (IME sync stays active). Press Ctrl-C to stop.");

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let mut stats = TimingStats::new();

    while !CLIENT_STOP.load(Ordering::SeqCst) {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => {
                eprintln!("Daemon closed IPC connection.");
                break;
            }
            Ok(_) => {
                let trimmed = line.trim();
                if let Some(rest) = trimmed.strip_prefix("INFO ") {
                    let mut parts = rest.splitn(3, ' ');
                    let ready = parts.next().unwrap_or("0");
                    let cap = parts.next().unwrap_or("0");
                    let desc = parts.next().unwrap_or("");
                    eprintln!("Keyboards: ready={ready}, trace-capable={cap} — {desc}");
                    if ready != "0" && cap == "0" {
                        eprintln!(
                            "Warning: connected keyboard firmware does not advertise CAP_TRACE (reflash once with CONFIG_ZMK_CHORDIS_TIMING_TRACE=y)."
                        );
                    }
                } else if let Some(rest) = trimmed.strip_prefix("EVT ") {
                    if let Some((elapsed_ms, dev_key, dev_label, ev)) = parse_ipc_evt(rest) {
                        handle_received_trace(
                            elapsed_ms,
                            &dev_key,
                            &dev_label,
                            &ev,
                            cfg,
                            jsonl_file,
                            &mut stats,
                        );
                    }
                }
            }
            Err(err)
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                eprintln!("IPC read error: {err}");
                break;
            }
        }
    }

    drop(reader);
    print!("{}", stats.render_summary());
    Ok(())
}

fn parse_ipc_evt(rest: &str) -> Option<(u64, String, String, TraceEvent)> {
    let mut parts = rest.splitn(4, ' ');
    let elapsed_ms = parts.next()?.parse::<u64>().ok()?;
    let dev_id = parts.next()?;
    let hex = parts.next()?;
    let dev_label = parts.next().unwrap_or("").to_string();
    let raw = decode_hex(hex)?;
    match decode_response(&raw).ok()? {
        Response::Trace(ev) => Some((elapsed_ms, format!("dev#{dev_id}"), dev_label, ev)),
        _ => None,
    }
}

fn handle_received_trace(
    elapsed_ms: u64,
    dev_key: &str,
    dev_label: &str,
    ev: &TraceEvent,
    cfg: &TraceCliConfig,
    jsonl_file: &mut Option<File>,
    stats: &mut TimingStats,
) {
    stats.record(dev_key, ev);
    if !cfg.quiet {
        println!("{}", format_event_line(elapsed_ms, dev_label, ev));
    }
    if let Some(file) = jsonl_file.as_mut() {
        let _ = writeln!(file, "{}", format_event_jsonl(elapsed_ms, dev_label, ev));
    }
}

#[cfg(target_os = "macos")]
fn run_trace_standalone_macos(
    cfg: &TraceCliConfig,
    jsonl_file: &mut Option<File>,
) -> Result<(), String> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::rc::Rc;

    use chordis_bridge_core::coordinator::TRACE_LEASE_RENEW_MS;

    use crate::transport::macos::MacosHidTransport;
    use crate::transport::HidEvent;

    type CFStringRef = *const c_void;
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: CFStringRef;
        fn CFRunLoopRunInMode(mode: CFStringRef, seconds: f64, return_after_source_handled: u8) -> i32;
    }

    struct StandaloneDevice {
        info: DeviceInfo,
        probed: bool,
        cap_trace: bool,
        traced: bool,
        warned_truncated: bool,
        next_renew_ms: u64,
    }

    struct StandaloneState {
        start: Instant,
        devices: HashMap<DeviceId, StandaloneDevice>,
        pending_sends: Vec<(DeviceId, Command)>,
        stats: TimingStats,
        jsonl: Option<File>,
        cfg: TraceCliConfig,
    }

    let req = TraceRequest {
        categories: cfg.categories,
        anonymize: cfg.anonymize,
        device_filter: cfg.device_filter.clone(),
    };

    let state = Rc::new(RefCell::new(StandaloneState {
        start: Instant::now(),
        devices: HashMap::new(),
        pending_sends: Vec::new(),
        stats: TimingStats::new(),
        jsonl: jsonl_file.take(),
        cfg: cfg.clone(),
    }));

    let state_cb = Rc::clone(&state);
    let req_cb = req.clone();
    let transport = MacosHidTransport::start(move |event| {
        let mut st = state_cb.borrow_mut();
        let now_ms = st.start.elapsed().as_millis() as u64;
        match event {
            HidEvent::Attached(info) => {
                if !req_cb.matches_device(&info) {
                    return;
                }
                let id = info.id;
                st.devices.insert(
                    id,
                    StandaloneDevice {
                        info,
                        probed: false,
                        cap_trace: false,
                        traced: false,
                        warned_truncated: false,
                        next_renew_ms: 0,
                    },
                );
                st.pending_sends.push((id, Command::Query));
            }
            HidEvent::Detached(id) => {
                st.devices.remove(&id);
            }
            HidEvent::Report { device_id, data } => {
                let rsp = match decode_response(&data) {
                    Ok(rsp) => rsp,
                    Err(DecodeError::TruncatedReport { received, expected }) => {
                        if let Some(dev) = st.devices.get_mut(&device_id) {
                            if !dev.warned_truncated {
                                dev.warned_truncated = true;
                                eprintln!(
                                    "Warning: {} [{}] returned a truncated {received}B v4 report (expected {expected}B). Forget and re-pair Bluetooth to refresh macOS's HID Report Map cache.",
                                    dev.info.name, dev.info.transport
                                );
                            }
                        }
                        return;
                    }
                    Err(_) => return,
                };
                match rsp {
                    Response::Ack(ack) => {
                        if let Some(dev) = st.devices.get_mut(&device_id) {
                            if !dev.probed {
                                dev.probed = true;
                                dev.cap_trace = ack.flags2.cap_trace;
                                if dev.cap_trace {
                                    eprintln!(
                                        "Tracing {} [{}] (standalone mode, IME sync untouched)...",
                                        dev.info.name, dev.info.transport
                                    );
                                    dev.traced = true;
                                    dev.next_renew_ms = now_ms.saturating_add(TRACE_LEASE_RENEW_MS);
                                    let anon = st.cfg.anonymize;
                                    let cats = st.cfg.categories;
                                    st.pending_sends.push((
                                        device_id,
                                        Command::TraceCtl {
                                            enable: true,
                                            anonymize: anon,
                                            categories: cats,
                                            lease_sec: TRACE_DEFAULT_LEASE_SEC,
                                        },
                                    ));
                                } else {
                                    eprintln!(
                                        "Warning: {} [{}] firmware does not advertise CAP_TRACE.",
                                        dev.info.name, dev.info.transport
                                    );
                                }
                            }
                        }
                    }
                    Response::Trace(ev) => {
                        let dev_label = st
                            .devices
                            .get(&device_id)
                            .map(|d| format!("{} ({})", d.info.name, d.info.transport))
                            .unwrap_or_else(|| format!("dev#{}", device_id.0));
                        let dev_key = format!("dev#{}", device_id.0);
                        let StandaloneState {
                            cfg,
                            jsonl,
                            stats,
                            ..
                        } = &mut *st;
                        handle_received_trace(now_ms, &dev_key, &dev_label, &ev, cfg, jsonl, stats);
                    }
                    _ => {}
                }
            }
        }
    })?;

    eprintln!("Running standalone timing trace (no chordis-bridge daemon detected). Press Ctrl-C to stop.");

    while !CLIENT_STOP.load(Ordering::SeqCst) {
        unsafe {
            CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.1, 0);
        }

        let to_send: Vec<(DeviceId, Command)> = {
            let mut st = state.borrow_mut();
            let now_ms = st.start.elapsed().as_millis() as u64;
            let cfg_anon = st.cfg.anonymize;
            let cfg_cat = st.cfg.categories;
            let mut renew = Vec::new();
            for (id, dev) in st.devices.iter_mut() {
                if dev.traced && now_ms >= dev.next_renew_ms {
                    dev.next_renew_ms = now_ms.saturating_add(TRACE_LEASE_RENEW_MS);
                    renew.push((
                        *id,
                        Command::TraceCtl {
                            enable: true,
                            anonymize: cfg_anon,
                            categories: cfg_cat,
                            lease_sec: TRACE_DEFAULT_LEASE_SEC,
                        },
                    ));
                }
            }
            st.pending_sends.extend(renew);
            std::mem::take(&mut st.pending_sends)
        };

        for (id, cmd) in to_send {
            let _ = transport.send_report(id, &cmd.encode());
        }
    }

    // Best-effort disable on exit
    let disable_ids: Vec<DeviceId> = state
        .borrow()
        .devices
        .iter()
        .filter(|(_, d)| d.traced)
        .map(|(id, _)| *id)
        .collect();
    let disable_pkt = Command::TraceCtl {
        enable: false,
        anonymize: false,
        categories: 0,
        lease_sec: 0,
    }
    .encode();
    for id in disable_ids {
        let _ = transport.send_report(id, &disable_pkt);
    }

    drop(transport);
    let summary = state.borrow().stats.render_summary();
    print!("{summary}");
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use chordis_bridge_core::{MacosInputSourceProps, OsInputSourceContext};
    use chordis_bridge_protocol::{
        Ack, AckFlags, AckFlags2, Sender, FLAG2_CAP_TRACE, TRACE_KIND_COMBO_COMMIT, TRACE_MS_NA,
        VERSION,
    };

    struct CapturingTransport {
        sent: std::cell::RefCell<Vec<(DeviceId, [u8; REPORT_SIZE])>>,
    }

    impl HidTransport for CapturingTransport {
        fn send_report(
            &self,
            device_id: DeviceId,
            report: &[u8; REPORT_SIZE],
        ) -> Result<(), String> {
            self.sent.borrow_mut().push((device_id, *report));
            Ok(())
        }
    }

    #[test]
    fn ipc_round_trip_and_auto_stop_on_client_drop() {
        let sock_path = std::env::temp_dir().join(format!(
            "chordis-bridge-ipc-test-{}.sock",
            std::process::id()
        ));
        let _ = fs::remove_file(&sock_path);

        let mut server = TraceIpcServer::bind_at(sock_path.clone()).expect("bind ipc");
        let transport = CapturingTransport {
            sent: std::cell::RefCell::new(Vec::new()),
        };

        let os_ctx = OsInputSourceContext {
            enabled_sources: vec![MacosInputSourceProps {
                id: "com.apple.keylayout.ABC".to_string(),
                localized_name: Some("ABC".to_string()),
                is_ascii_capable: true,
                languages: vec!["en".to_string()],
            }],
            default_ascii_source_id: Some("com.apple.keylayout.ABC".to_string()),
            preferred_language_source_ids: vec!["com.apple.keylayout.ABC".to_string()],
        };
        let mut runtime = BridgeRuntime::new(None, None, os_ctx);

        let dev_info = DeviceInfo {
            id: DeviceId(1),
            name: "LiNEA40".to_string(),
            transport: "BLE".to_string(),
            vendor_id: 0x1D50,
            product_id: 0x615E,
        };
        runtime.handle_hid(
            crate::transport::HidEvent::Attached(dev_info.clone()),
            &transport,
        );
        // Simulate QUERY ACK with CAP_TRACE
        let mut ack_raw = [0u8; REPORT_SIZE];
        ack_raw[0..11].copy_from_slice(&[
            0x43,
            0x53,
            VERSION,
            0x01,
            0,
            0x01,
            0x10,
            0,
            0,
            0,
            FLAG2_CAP_TRACE,
        ]);
        runtime.handle_hid(
            crate::transport::HidEvent::Report {
                device_id: DeviceId(1),
                data: ack_raw.to_vec(),
            },
            &transport,
        );
        transport.sent.borrow_mut().clear();

        // Client connects (uses socketpair when OS sandbox blocks unix connect) and subscribes
        let mut client = match UnixStream::connect(&sock_path) {
            Ok(s) => s,
            Err(err) if err.kind() == ErrorKind::PermissionDenied => {
                let (c, s) = UnixStream::pair().expect("unix socketpair");
                server.attach_stream_for_test(s);
                c
            }
            Err(err) => panic!("connect ipc: {err}"),
        };
        client
            .set_read_timeout(Some(Duration::from_millis(500)))
            .unwrap();
        client
            .write_all(b"TRACE_START cat=1 anon=0 dev=-\n")
            .unwrap();

        assert!(server.poll(&mut runtime, &transport));
        assert!(runtime.is_trace_active());
        assert_eq!(transport.sent.borrow().len(), 1);
        assert_eq!(transport.sent.borrow()[0].1[3], chordis_bridge_protocol::CMD_TRACE_CTL);
        assert_eq!(transport.sent.borrow()[0].1[4], 0x01); // ENABLE

        // Broadcast a trace event
        let ev = TraceEvent {
            version: VERSION,
            seq: 5,
            kind: TRACE_KIND_COMBO_COMMIT,
            outcome_raw: 1,
            layer: 2,
            val1_ms: 33,
            val2_ms: TRACE_MS_NA,
            limit_ms: 80,
            pos1: 10,
            pos2: 11,
            kana1: 27,
            kana2: 37,
            result_kana: 144,
            aux: 0,
        };
        let _ = server.broadcast_trace(&dev_info, &ev.encode(), &mut runtime, &transport);

        let mut reader = BufReader::new(client);
        let mut info_line = String::new();
        reader.read_line(&mut info_line).unwrap();
        assert!(info_line.starts_with("INFO 1 1 LiNEA40"));

        let mut evt_line = String::new();
        reader.read_line(&mut evt_line).unwrap();
        let rest = evt_line.trim().strip_prefix("EVT ").expect("EVT line");
        let (_, _, _, decoded) = parse_ipc_evt(rest).expect("valid EVT");
        assert_eq!(decoded, ev);

        // Dropping client triggers automatic TRACE_CTL(enable=0) on next poll
        // First clear in-flight ACK so disable goes straight to wire
        let _ = Ack {
            version: VERSION,
            source_id: 0,
            flags: AckFlags::from_byte(1),
            sender: Sender::Ble(0),
            active_layer: 0,
            profile_id: 0,
            profile_count: 0,
            flags2: AckFlags2::from_byte(FLAG2_CAP_TRACE),
        };
        runtime.handle_hid(
            crate::transport::HidEvent::Report {
                device_id: DeviceId(1),
                data: ack_raw.to_vec(),
            },
            &transport,
        );
        transport.sent.borrow_mut().clear();

        drop(reader);
        assert!(server.poll(&mut runtime, &transport));
        assert!(!runtime.is_trace_active());
        assert_eq!(transport.sent.borrow().len(), 1);
        assert_eq!(transport.sent.borrow()[0].1[3], chordis_bridge_protocol::CMD_TRACE_CTL);
        assert_eq!(transport.sent.borrow()[0].1[4], 0x00); // DISABLE

        drop(server);
        assert!(!std::path::Path::new(&sock_path).exists());
    }
}
