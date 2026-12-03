use std::cell::RefCell;
use std::collections::BTreeMap;
use std::process::Command as ProcessCommand;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use chordis_bridge_core::{
    BridgeStatus, Config, DeviceId, InputSourceSlot, KeyboardProfile, SessionPhase, SessionStatus,
};
use chordis_bridge_protocol::{PROFILE_ID_NONE, SOURCE_ID_UNMAPPED};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSMenu, NSMenuItem, NSPasteboard,
    NSPasteboardTypeString, NSStatusBar, NSStatusItem, NSVariableStatusItemLength, NSWorkspace,
    NSWorkspaceDidActivateApplicationNotification, NSWorkspaceDidWakeNotification,
};
use objc2_foundation::{NSNotification, NSObject, NSString, NSTimer};

use crate::ime::macos::{
    collect_os_input_source_context, current_input_source, DistributedImeObserver,
};
use crate::ime::ImeTrigger;
use crate::launch_agent::macos as launch_agent;
use crate::log;
use crate::runtime::{format_source_id, BridgeRuntime};
use crate::trace_ipc::{ignore_sigpipe, TraceIpcServer};
use crate::transport::macos::MacosHidTransport;
use crate::transport::HidEvent;
use crate::CliOptions;

static SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

const SIGINT: i32 = 2;
const SIGTERM: i32 = 15;

extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
}

extern "C" fn handle_exit_signal(_sig: i32) {
    SIGNAL_STOP.store(true, Ordering::SeqCst);
}

fn install_signal_handlers() {
    unsafe {
        signal(SIGINT, handle_exit_signal as *const () as usize);
        signal(SIGTERM, handle_exit_signal as *const () as usize);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuCommand {
    SetSessionProfile {
        device_id: DeviceId,
        profile_id: u8,
    },
    ToggleSessionChordLayer {
        device_id: DeviceId,
    },
}

struct AppState {
    runtime: BridgeRuntime,
    transport: Option<MacosHidTransport>,
    trace_ipc: Option<TraceIpcServer>,
    status_item: Option<Retained<NSStatusItem>>,
    menu_actions: Vec<MenuCommand>,
    mtm: MainThreadMarker,
}

impl AppState {
    fn refresh_ui(&mut self, target: &BridgeTarget) {
        let Some(status_item) = &self.status_item else {
            return;
        };
        let status = self.runtime.status();
        let slots = self.runtime.effective_slots().to_vec();
        let using_auto = self.runtime.using_auto_slots();
        let names = self.runtime.os_localized_names();
        self.menu_actions.clear();
        update_status_item(
            self.mtm,
            status_item,
            target,
            &status,
            &slots,
            using_auto,
            &names,
            &mut self.menu_actions,
        );
    }
}

struct BridgeTargetIvars {
    state: Rc<RefCell<AppState>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = BridgeTargetIvars]
    struct BridgeTarget;

    impl BridgeTarget {
        #[unsafe(method(onAppActivated:))]
        fn on_app_activated(&self, _notification: &NSNotification) {
            self.handle_ime_trigger(ImeTrigger::ForceResync("app-activated"));
        }

        #[unsafe(method(onSystemWake:))]
        fn on_system_wake(&self, _notification: &NSNotification) {
            self.handle_ime_trigger(ImeTrigger::ForceResync("system-wake"));
        }

        #[unsafe(method(onTick:))]
        fn on_tick(&self, _timer: &NSTimer) {
            if SIGNAL_STOP.load(Ordering::SeqCst) {
                self.perform_quit();
                return;
            }
            {
                let mut state = self.ivars().state.borrow_mut();
                let AppState {
                    runtime,
                    transport,
                    trace_ipc,
                    ..
                } = &mut *state;
                if let Some(transport) = transport.as_ref() {
                    if let Some(ipc) = trace_ipc.as_mut() {
                        let _ = ipc.poll(runtime, transport);
                    }
                    runtime.tick(transport);
                }
            }
            self.ivars().state.borrow_mut().refresh_ui(self);
        }

        #[unsafe(method(onSyncNow:))]
        fn on_sync_now(&self, _sender: Option<&AnyObject>) {
            self.handle_ime_trigger(ImeTrigger::ForceResync("manual"));
        }

        #[unsafe(method(onDynamicMenuAction:))]
        fn on_dynamic_menu_action(&self, sender: Option<&AnyObject>) {
            let Some(sender) = sender else {
                return;
            };
            let tag: isize = unsafe { msg_send![sender, tag] };
            if tag < 0 {
                return;
            }
            let cmd = {
                let state = self.ivars().state.borrow();
                state.menu_actions.get(tag as usize).copied()
            };
            let Some(cmd) = cmd else {
                return;
            };
            {
                let mut state = self.ivars().state.borrow_mut();
                let AppState {
                    runtime, transport, ..
                } = &mut *state;
                if let Some(transport) = transport.as_ref() {
                    match cmd {
                        MenuCommand::SetSessionProfile {
                            device_id,
                            profile_id,
                        } => runtime.set_session_profile(device_id, profile_id, transport),
                        MenuCommand::ToggleSessionChordLayer { device_id } => {
                            runtime.toggle_session_chord_layer_disabled(device_id, transport)
                        }
                    }
                }
            }
            self.ivars().state.borrow_mut().refresh_ui(self);
        }

        #[unsafe(method(onTogglePause:))]
        fn on_toggle_pause(&self, _sender: Option<&AnyObject>) {
            {
                let mut state = self.ivars().state.borrow_mut();
                let AppState {
                    runtime, transport, ..
                } = &mut *state;
                if let Some(transport) = transport.as_ref() {
                    runtime.toggle_pause(transport);
                }
            }
            self.ivars().state.borrow_mut().refresh_ui(self);
        }

        #[unsafe(method(onCopyInputSourceId:))]
        fn on_copy_input_source_id(&self, _sender: Option<&AnyObject>) {
            let id = {
                let state = self.ivars().state.borrow();
                current_input_source(state.runtime.effective_slots())
                    .map(|s| s.os_source_id)
                    .or_else(|| state.runtime.status().current_ime.map(|s| s.os_source_id))
            };
            if let Some(id) = id {
                let pasteboard = NSPasteboard::generalPasteboard();
                pasteboard.clearContents();
                let ns_str = NSString::from_str(&id);
                unsafe {
                    pasteboard.setString_forType(&ns_str, NSPasteboardTypeString);
                }
                log::info(&format!("copied Input Source ID to clipboard: {id}"));
            }
        }

        #[unsafe(method(onToggleLaunchAtLogin:))]
        fn on_toggle_launch_at_login(&self, _sender: Option<&AnyObject>) {
            if launch_agent::is_managed_by_homebrew() {
                log::info(
                    "Launch at Login is managed by a legacy Homebrew service (run `brew services stop chordis-bridge` and remove ~/Library/LaunchAgents/sh.brew.chordis-bridge.plist to switch to Login Items)",
                );
                self.ivars().state.borrow_mut().refresh_ui(self);
                return;
            }
            match launch_agent::login_item_state() {
                launch_agent::LoginItemState::Enabled => {
                    match launch_agent::disable_launch_at_login() {
                        Ok(()) => log::info("disabled Launch at Login"),
                        Err(err) => log::info(&err),
                    }
                }
                launch_agent::LoginItemState::Disabled
                | launch_agent::LoginItemState::RequiresApproval => {
                    match launch_agent::enable_launch_at_login() {
                        Ok(target) => {
                            log::info(&format!("enabled Launch at Login ({target})"))
                        }
                        Err(err) => log::info(&err),
                    }
                }
            }
            self.ivars().state.borrow_mut().refresh_ui(self);
        }

        #[unsafe(method(onGenerateConfig:))]
        fn on_generate_config(&self, _sender: Option<&AnyObject>) {
            let os_ctx = collect_os_input_source_context();
            let generated_path = {
                let mut state = self.ivars().state.borrow_mut();
                match state.runtime.generate_and_save_config(os_ctx) {
                    Ok(path) => Some(path),
                    Err(err) => {
                        log::info(&err);
                        None
                    }
                }
            };
            if let Some(path) = generated_path {
                self.handle_ime_trigger(ImeTrigger::ForceResync("config-generated"));
                let _ = ProcessCommand::new("/usr/bin/open").arg(&path).spawn();
            }
        }

        #[unsafe(method(onOpenConfig:))]
        fn on_open_config(&self, _sender: Option<&AnyObject>) {
            let (path, initial_slots, names) = {
                let mut state = self.ivars().state.borrow_mut();
                let os_ctx = collect_os_input_source_context();
                state.runtime.refresh_os_context(os_ctx);
                (
                    state.runtime.config_path().cloned(),
                    state.runtime.effective_slots().to_vec(),
                    state.runtime.os_localized_names(),
                )
            };
            if let Some(path) = path {
                if let Err(err) = Config::ensure_exists_with_slots(&path, &initial_slots, &names) {
                    log::info(&format!("failed to create config file: {err}"));
                    return;
                }
                let _ = ProcessCommand::new("/usr/bin/open").arg(&path).spawn();
            }
        }

        #[unsafe(method(onReloadConfig:))]
        fn on_reload_config(&self, _sender: Option<&AnyObject>) {
            {
                let mut state = self.ivars().state.borrow_mut();
                let os_ctx = collect_os_input_source_context();
                state.runtime.refresh_os_context(os_ctx);
                let AppState {
                    runtime, transport, ..
                } = &mut *state;
                if let Some(transport) = transport.as_ref() {
                    runtime.reload_config(transport);
                }
            }
            self.handle_ime_trigger(ImeTrigger::ForceResync("config-reload"));
        }

        #[unsafe(method(onQuit:))]
        fn on_quit(&self, _sender: Option<&AnyObject>) {
            self.perform_quit();
        }
    }
);

impl BridgeTarget {
    fn new(mtm: MainThreadMarker, state: Rc<RefCell<AppState>>) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(BridgeTargetIvars { state });
        unsafe { msg_send![super(this), init] }
    }

    fn handle_ime_trigger(&self, trigger: ImeTrigger) {
        {
            let mut state = self.ivars().state.borrow_mut();
            if matches!(trigger, ImeTrigger::EnabledSourcesChanged) {
                let os_ctx = collect_os_input_source_context();
                state.runtime.refresh_os_context(os_ctx);
            }
            let AppState {
                runtime, transport, ..
            } = &mut *state;
            if let Some(snapshot) = current_input_source(runtime.effective_slots()) {
                if let Some(transport) = transport.as_ref() {
                    runtime.handle_ime(trigger, snapshot, transport);
                }
            }
        }
        self.ivars().state.borrow_mut().refresh_ui(self);
    }

    fn handle_hid_event(&self, event: HidEvent) {
        let should_refresh = {
            let mut state = self.ivars().state.borrow_mut();
            let AppState {
                runtime,
                transport,
                trace_ipc,
                ..
            } = &mut *state;
            if let Some(transport) = transport.as_ref() {
                if let Some((info, raw)) = runtime.handle_hid(event, transport) {
                    if let Some(ipc) = trace_ipc.as_mut() {
                        ipc.broadcast_trace(&info, &raw, runtime, transport)
                    } else {
                        false
                    }
                } else {
                    true
                }
            } else {
                false
            }
        };
        if should_refresh {
            self.ivars().state.borrow_mut().refresh_ui(self);
        }
    }

    fn perform_quit(&self) {
        let mtm = {
            let mut state = self.ivars().state.borrow_mut();
            let AppState {
                runtime,
                transport,
                trace_ipc,
                mtm,
                ..
            } = &mut *state;
            *trace_ipc = None;
            if let Some(transport) = transport.as_ref() {
                runtime.shutdown(transport);
            }
            // Drop transport cleanly before terminating.
            *transport = None;
            *mtm
        };
        let app = NSApplication::sharedApplication(mtm);
        app.terminate(None);
    }
}

pub fn run(opts: CliOptions) -> Result<(), String> {
    install_signal_handlers();
    ignore_sigpipe();

    let mtm = MainThreadMarker::new()
        .ok_or_else(|| "chordis-bridge must run on the main thread".to_string())?;

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(if opts.headless {
        NSApplicationActivationPolicy::Prohibited
    } else {
        NSApplicationActivationPolicy::Accessory
    });

    let os_ctx = collect_os_input_source_context();
    let mut runtime = BridgeRuntime::new(opts.config_path, opts.disable_chord_layer, os_ctx);
    if let Some(initial) = current_input_source(runtime.effective_slots()) {
        runtime.set_initial_ime(initial);
    }

    let trace_ipc = match TraceIpcServer::bind_default() {
        Ok(server) => Some(server),
        Err(err) => {
            log::info(&format!("timing trace IPC disabled: {err}"));
            None
        }
    };

    let status_item = if opts.headless {
        None
    } else {
        let bar = NSStatusBar::systemStatusBar();
        Some(bar.statusItemWithLength(NSVariableStatusItemLength))
    };

    let state = Rc::new(RefCell::new(AppState {
        runtime,
        transport: None,
        trace_ipc,
        status_item,
        menu_actions: Vec::new(),
        mtm,
    }));

    let target = BridgeTarget::new(mtm, Rc::clone(&state));

    // Start IOKit.hid manager on main CFRunLoop.
    let target_for_hid = target.clone();
    let transport = MacosHidTransport::start(move |event| {
        target_for_hid.handle_hid_event(event);
    })?;

    {
        let mut st = state.borrow_mut();
        st.transport = Some(transport);
        st.refresh_ui(&target);
    }

    // Start TIS + screen-unlock distributed notification observer on main CFRunLoop.
    let target_for_ime = target.clone();
    let _distributed_observer = DistributedImeObserver::start(move |trigger| {
        target_for_ime.handle_ime_trigger(trigger);
    });

    // Observe NSWorkspace app activation & wake notifications on main thread.
    let workspace = NSWorkspace::sharedWorkspace();
    let ws_center = workspace.notificationCenter();
    unsafe {
        ws_center.addObserver_selector_name_object(
            &target,
            sel!(onAppActivated:),
            Some(NSWorkspaceDidActivateApplicationNotification),
            None,
        );
        ws_center.addObserver_selector_name_object(
            &target,
            sel!(onSystemWake:),
            Some(NSWorkspaceDidWakeNotification),
            None,
        );
    }

    // 250ms periodic timer driving ACK timeouts, BLE initial retries, and signal exit checks.
    let _timer = unsafe {
        NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
            0.25,
            &target,
            sel!(onTick:),
            None,
            true,
        )
    };

    if opts.headless {
        log::info("running in headless mode (press Ctrl-C to stop)");
    }

    app.run();
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_status_item(
    mtm: MainThreadMarker,
    status_item: &NSStatusItem,
    target: &BridgeTarget,
    status: &BridgeStatus,
    slots: &[InputSourceSlot],
    using_auto: bool,
    localized_names: &BTreeMap<String, String>,
    menu_actions: &mut Vec<MenuCommand>,
) {
    let any_error = status.sessions.iter().any(|s| {
        matches!(
            s.phase,
            SessionPhase::VersionMismatch { .. } | SessionPhase::ReportSizeMismatch { .. }
        )
    });
    let any_unregistered = status
        .sessions
        .iter()
        .any(session_has_unregistered_source);
    let ready_count = status
        .sessions
        .iter()
        .filter(|s| s.phase == SessionPhase::Ready)
        .count();

    let badge = status
        .current_ime
        .as_ref()
        .map(|i| i.badge.as_str())
        .unwrap_or("?");
    let title = if status.paused {
        "C⏸".to_string()
    } else if any_error {
        "C!".to_string()
    } else if ready_count == 0 {
        "C·".to_string()
    } else if status.chord_layer_disabled {
        format!("R{badge}")
    } else if any_unregistered {
        format!("C{badge}!")
    } else {
        format!("C{badge}")
    };

    if let Some(button) = status_item.button(mtm) {
        button.setTitle(&NSString::from_str(&title));
    }

    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);

    // 1. Current OS input source summary (compact top line + warning only when needed)
    let source_label = match &status.current_ime {
        Some(ime) => {
            let id_text = format_source_id(ime.source_id);
            match &ime.localized_name {
                Some(loc) if !loc.is_empty() => {
                    format!("Source: {id_text} [{}] — {loc}", ime.badge)
                }
                _ => format!("Source: {id_text} [{}]", ime.badge),
            }
        }
        None => "Source: (unknown)".to_string(),
    };
    menu.addItem(&disabled_item(mtm, &source_label));

    if let Some(ime) = &status.current_ime {
        if any_unregistered {
            let warn = if ime.source_id == SOURCE_ID_UNMAPPED {
                "⚠ Current OS input source is unmapped in chordis-bridge".to_string()
            } else {
                let name = ime
                    .localized_name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(ime.os_source_id.as_str());
                format!(
                    "⚠ Source #{} ({name}) is not configured on keyboard",
                    ime.source_id
                )
            };
            menu.addItem(&disabled_item(mtm, &warn));
        }
    }

    if status.trace_active {
        menu.addItem(&disabled_item(mtm, "Timing trace: active"));
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // 2. Connected keyboards (each Ready keyboard has an interactive submenu for Profile & Chord Layer)
    menu.addItem(&disabled_item(
        mtm,
        &format!("Keyboards ({ready_count}/{})", status.sessions.len()),
    ));
    if status.sessions.is_empty() {
        menu.addItem(&disabled_item(mtm, "  (No Chordis keyboards detected)"));
    } else {
        for session in &status.sessions {
            let line = format_session_line(session);
            if session.phase == SessionPhase::Ready {
                let sub = build_keyboard_submenu(mtm, target, session, menu_actions);
                menu.addItem(&submenu_item(mtm, &line, &sub));
            } else {
                menu.addItem(&disabled_item(mtm, &line));
            }
        }
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // 3. Daily sync controls
    menu.addItem(&action_item(mtm, "Sync Now", sel!(onSyncNow:), target));
    let pause_title = if status.paused {
        "Resume Sync"
    } else {
        "Pause Sync"
    };
    menu.addItem(&action_item(
        mtm,
        pause_title,
        sel!(onTogglePause:),
        target,
    ));

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    // 4. Input Sources submenu (slot list + current OS source ID + copy action)
    let mode_tag = if using_auto { "auto" } else { "config" };
    let sources_sub = build_input_sources_submenu(mtm, target, status, slots, localized_names);
    menu.addItem(&submenu_item(
        mtm,
        &format!("Input Sources ({}, {mode_tag})", slots.len()),
        &sources_sub,
    ));

    // 5. Settings & Config submenu (Launch at Login + config file actions)
    let settings_sub = build_settings_submenu(mtm, target);
    menu.addItem(&submenu_item(mtm, "Settings & Config", &settings_sub));

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    menu.addItem(&action_item(
        mtm,
        "Quit chordis-bridge",
        sel!(onQuit:),
        target,
    ));

    status_item.setMenu(Some(&menu));
}

fn build_keyboard_submenu(
    mtm: MainThreadMarker,
    target: &BridgeTarget,
    session: &SessionStatus,
    menu_actions: &mut Vec<MenuCommand>,
) -> Retained<NSMenu> {
    let sub = NSMenu::new(mtm);
    sub.setAutoenablesItems(false);

    // Status detail line
    if let Some(ack) = session.last_ack {
        let mut details = vec![
            format!("{}", ack.sender),
            format_source_id(ack.source_id),
            format!("Layer {}", ack.active_layer),
        ];
        if !ack.flags.me {
            details.push("inactive".to_string());
        }
        if ack.flags.pt_word {
            details.push("pt_word".to_string());
        }
        if ack.flags.pending_off {
            details.push("pending_off".to_string());
        }
        sub.addItem(&disabled_item(
            mtm,
            &format!("Status: {}", details.join(" · ")),
        ));
    }

    // Profile selection section
    let profile_count = session.last_ack.map_or(0, |a| a.profile_count);
    if profile_count > 0 || !session.profiles.is_empty() || session.fetching_profiles {
        sub.addItem(&NSMenuItem::separatorItem(mtm));
        sub.addItem(&disabled_item(mtm, "Profile"));

        let active_pid = session.last_ack.map(|a| a.profile_id);
        let is_override = session
            .last_ack
            .is_some_and(|a| a.flags2.profile_is_override);

        if session.fetching_profiles && session.profiles.is_empty() {
            sub.addItem(&disabled_item(mtm, "  Loading profiles..."));
        } else {
            for prof in &session.profiles {
                let title = format_profile_menu_title(prof);
                let item = dynamic_action_item(
                    mtm,
                    &title,
                    target,
                    menu_actions,
                    MenuCommand::SetSessionProfile {
                        device_id: session.info.id,
                        profile_id: prof.profile_id,
                    },
                );
                item.setState(if active_pid == Some(prof.profile_id) {
                    1
                } else {
                    0
                });
                sub.addItem(&item);
            }
            if is_override {
                sub.addItem(&dynamic_action_item(
                    mtm,
                    "Reset to Keyboard Default",
                    target,
                    menu_actions,
                    MenuCommand::SetSessionProfile {
                        device_id: session.info.id,
                        profile_id: PROFILE_ID_NONE,
                    },
                ));
            }
        }
    }

    // Per-keyboard Chord Input Layer toggle
    sub.addItem(&NSMenuItem::separatorItem(mtm));
    let no_layers = session.last_ack.is_some_and(|a| a.flags.no_source_layers);
    let chord_title = if no_layers {
        "Enable Chord Input Layer (no layers in profile)"
    } else {
        "Enable Chord Input Layer"
    };
    let chord_item = dynamic_action_item(
        mtm,
        chord_title,
        target,
        menu_actions,
        MenuCommand::ToggleSessionChordLayer {
            device_id: session.info.id,
        },
    );
    chord_item.setState(if !session.suppress_layer { 1 } else { 0 });
    sub.addItem(&chord_item);

    sub
}

fn build_input_sources_submenu(
    mtm: MainThreadMarker,
    target: &BridgeTarget,
    status: &BridgeStatus,
    slots: &[InputSourceSlot],
    localized_names: &BTreeMap<String, String>,
) -> Retained<NSMenu> {
    let sub = NSMenu::new(mtm);
    sub.setAutoenablesItems(false);

    if let Some(ime) = &status.current_ime {
        sub.addItem(&disabled_item(mtm, &format!("ID: {}", ime.os_source_id)));
        sub.addItem(&NSMenuItem::separatorItem(mtm));
    }

    let active_slot_id = status.current_ime.as_ref().map(|i| i.source_id);
    if slots.is_empty() {
        sub.addItem(&disabled_item(mtm, "(No enabled input sources)"));
    } else {
        for slot in slots {
            let marker = if active_slot_id == Some(slot.id) {
                "●"
            } else {
                " "
            };
            let slot_badge = slot.badge.as_deref().unwrap_or("?");
            let display_name = localized_names
                .get(&slot.source_id)
                .map(String::as_str)
                .unwrap_or(slot.source_id.as_str());
            sub.addItem(&disabled_item(
                mtm,
                &format!("{marker} #{} [{slot_badge}] {display_name}", slot.id),
            ));
        }
    }

    sub.addItem(&NSMenuItem::separatorItem(mtm));
    sub.addItem(&action_item(
        mtm,
        "Copy Current Input Source ID",
        sel!(onCopyInputSourceId:),
        target,
    ));

    sub
}

fn build_settings_submenu(mtm: MainThreadMarker, target: &BridgeTarget) -> Retained<NSMenu> {
    let sub = NSMenu::new(mtm);
    sub.setAutoenablesItems(false);

    if launch_agent::is_managed_by_homebrew() {
        let launch_item = disabled_item(mtm, "Launch at Login (legacy brew services)");
        launch_item.setState(1);
        sub.addItem(&launch_item);
    } else {
        let login_state = launch_agent::login_item_state();
        let title = match login_state {
            launch_agent::LoginItemState::RequiresApproval => {
                "Launch at Login (Approve in System Settings)"
            }
            _ => "Launch at Login",
        };
        let launch_item = action_item(mtm, title, sel!(onToggleLaunchAtLogin:), target);
        launch_item.setState(if login_state == launch_agent::LoginItemState::Enabled {
            1
        } else {
            0
        });
        sub.addItem(&launch_item);
    }

    sub.addItem(&NSMenuItem::separatorItem(mtm));
    sub.addItem(&action_item(
        mtm,
        "Generate Config from Input Sources",
        sel!(onGenerateConfig:),
        target,
    ));
    sub.addItem(&action_item(
        mtm,
        "Open Config File...",
        sel!(onOpenConfig:),
        target,
    ));
    sub.addItem(&action_item(
        mtm,
        "Reload Config",
        sel!(onReloadConfig:),
        target,
    ));

    sub
}

fn format_profile_menu_title(prof: &KeyboardProfile) -> String {
    let trimmed = prof.label.trim();
    let suffix = if prof.is_endpoint_default {
        ", default"
    } else {
        ""
    };
    if trimmed.is_empty() {
        if prof.is_endpoint_default {
            format!("Profile #{} (default)", prof.profile_id)
        } else {
            format!("Profile #{}", prof.profile_id)
        }
    } else {
        format!("{trimmed} (#{}{suffix})", prof.profile_id)
    }
}

fn session_has_unregistered_source(session: &SessionStatus) -> bool {
    if session.phase != SessionPhase::Ready {
        return false;
    }
    let Some(ack) = session.last_ack else {
        return false;
    };
    ack.flags.me
        && !ack.flags.no_source_layers
        && !ack.flags.layer_suppressed
        && ack.source_id != 0
        && !ack.flags.source_registered
}

fn format_session_line(session: &SessionStatus) -> String {
    let base = format!("{} [{}]", session.info.name, session.info.transport);
    match session.phase {
        SessionPhase::Ready => {
            if let Some(ack) = session.last_ack {
                let id_str = format_source_id(ack.source_id);
                let state = if ack.flags.no_source_layers {
                    "no layers".to_string()
                } else if ack.flags.layer_suppressed {
                    "Default".to_string()
                } else if ack.source_id != 0 && !ack.flags.source_registered {
                    format!("⚠ {id_str} not on keyboard · L0")
                } else {
                    format!("L{}", ack.active_layer)
                };
                let mut extras = Vec::new();
                if !ack.flags.me {
                    extras.push("inactive");
                }
                if ack.flags.pt_word {
                    extras.push("pt_word");
                }
                if ack.flags.pending_off {
                    extras.push("pending_off");
                }
                let bullet = if session_has_unregistered_source(session) {
                    "⚠"
                } else {
                    "●"
                };
                let summary = match session.active_profile_name() {
                    Some(prof_name) => format!("{prof_name} · {state}"),
                    None => format!("{} · {id_str} · {state}", ack.sender),
                };
                if extras.is_empty() {
                    format!("  {bullet} {base} — {summary}")
                } else {
                    format!("  {bullet} {base} — {summary} ({})", extras.join(", "))
                }
            } else {
                format!("  ● {base} — ready")
            }
        }
        SessionPhase::Probing => format!("  ◌ {base} — connecting..."),
        SessionPhase::Paused => format!("  ⏸ {base} — paused"),
        SessionPhase::VersionMismatch { firmware_version } => {
            format!("  ⚠ {base} — protocol version mismatch (fw v{firmware_version})")
        }
        SessionPhase::ReportSizeMismatch { received, expected } => {
            let size_info = match received {
                Some(n) => format!("{n}B/{expected}B"),
                None => format!("expected {expected}B"),
            };
            if session.info.transport.eq_ignore_ascii_case("BLE") {
                format!("  ⚠ {base} — stale BLE HID cache ({size_info}; re-pair Bluetooth)")
            } else {
                format!("  ⚠ {base} — HID report size mismatch ({size_info}; reconnect)")
            }
        }
    }
}

fn disabled_item(mtm: MainThreadMarker, title: &str) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            None,
            &NSString::from_str(""),
        )
    };
    item.setEnabled(false);
    item
}

fn submenu_item(
    mtm: MainThreadMarker,
    title: &str,
    submenu: &NSMenu,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            None,
            &NSString::from_str(""),
        )
    };
    item.setSubmenu(Some(submenu));
    item.setEnabled(true);
    item
}

fn action_item(
    mtm: MainThreadMarker,
    title: &str,
    action: objc2::runtime::Sel,
    target: &BridgeTarget,
) -> Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(""),
        )
    };
    unsafe {
        item.setTarget(Some(target));
    }
    item.setEnabled(true);
    item
}

fn dynamic_action_item(
    mtm: MainThreadMarker,
    title: &str,
    target: &BridgeTarget,
    menu_actions: &mut Vec<MenuCommand>,
    cmd: MenuCommand,
) -> Retained<NSMenuItem> {
    let idx = menu_actions.len() as isize;
    menu_actions.push(cmd);
    let item = action_item(mtm, title, sel!(onDynamicMenuAction:), target);
    item.setTag(idx);
    item
}

#[cfg(test)]
mod tests {
    use super::*;
    use chordis_bridge_core::{DeviceId, DeviceInfo};
    use chordis_bridge_protocol::{Ack, AckFlags, AckFlags2, Sender, VERSION};

    fn mk_session(ack: Ack, profiles: Vec<KeyboardProfile>) -> SessionStatus {
        SessionStatus {
            info: DeviceInfo {
                id: DeviceId(1),
                name: "TestKB".to_string(),
                transport: "USB".to_string(),
                vendor_id: 0x1234,
                product_id: 0x5678,
            },
            phase: SessionPhase::Ready,
            last_ack: Some(ack),
            suppress_layer: ack.flags.layer_suppressed,
            profiles,
            fetching_profiles: false,
        }
    }

    #[test]
    fn detects_unregistered_source_and_formats_session_lines_with_profiles() {
        let profiles = vec![KeyboardProfile {
            index: 0,
            profile_id: 0,
            label: "Mac Naginata".to_string(),
            is_default: false,
            suppress_layer_default: false,
            has_any_layer: true,
            is_endpoint_default: true,
        }];
        let registered = mk_session(
            Ack {
                version: VERSION,
                source_id: 1,
                flags: AckFlags {
                    me: true,
                    source_registered: true,
                    ..Default::default()
                },
                sender: Sender::Usb,
                active_layer: 1,
                profile_id: 0,
                profile_count: 1,
                flags2: AckFlags2::default(),
            },
            profiles.clone(),
        );
        assert!(!session_has_unregistered_source(&registered));
        assert!(format_session_line(&registered).contains("Mac Naginata · L1"));
        assert_eq!(
            format_profile_menu_title(&profiles[0]),
            "Mac Naginata (#0, default)"
        );

        let unreg = mk_session(
            Ack {
                version: VERSION,
                source_id: 2,
                flags: AckFlags {
                    me: true,
                    source_registered: false,
                    ..Default::default()
                },
                sender: Sender::Usb,
                active_layer: 0,
                profile_id: PROFILE_ID_NONE,
                profile_count: 0,
                flags2: AckFlags2::default(),
            },
            Vec::new(),
        );
        assert!(session_has_unregistered_source(&unreg));
        assert!(format_session_line(&unreg).contains("⚠ #2 not on keyboard · L0"));

        let no_layers = mk_session(
            Ack {
                version: VERSION,
                source_id: 2,
                flags: AckFlags {
                    me: true,
                    layer_suppressed: true,
                    source_registered: false,
                    no_source_layers: true,
                    ..Default::default()
                },
                sender: Sender::Usb,
                active_layer: 0,
                profile_id: PROFILE_ID_NONE,
                profile_count: 0,
                flags2: AckFlags2::default(),
            },
            Vec::new(),
        );
        assert!(!session_has_unregistered_source(&no_layers));
        assert!(format_session_line(&no_layers).contains("no layers"));

        let stale_ble = SessionStatus {
            info: DeviceInfo {
                id: DeviceId(6),
                name: "LiNEA40".to_string(),
                transport: "BLE".to_string(),
                vendor_id: 0x1D50,
                product_id: 0x615E,
            },
            phase: SessionPhase::ReportSizeMismatch {
                received: Some(8),
                expected: 20,
            },
            last_ack: None,
            suppress_layer: false,
            profiles: Vec::new(),
            fetching_profiles: false,
        };
        assert_eq!(
            format_session_line(&stale_ble),
            "  ⚠ LiNEA40 [BLE] — stale BLE HID cache (8B/20B; re-pair Bluetooth)"
        );

        let mismatch_usb = SessionStatus {
            info: DeviceInfo {
                id: DeviceId(7),
                name: "LiNEA40".to_string(),
                transport: "USB".to_string(),
                vendor_id: 0x1D50,
                product_id: 0x615E,
            },
            phase: SessionPhase::ReportSizeMismatch {
                received: None,
                expected: 20,
            },
            last_ack: None,
            suppress_layer: false,
            profiles: Vec::new(),
            fetching_profiles: false,
        };
        assert_eq!(
            format_session_line(&mismatch_usb),
            "  ⚠ LiNEA40 [USB] — HID report size mismatch (expected 20B; reconnect)"
        );
    }
}
