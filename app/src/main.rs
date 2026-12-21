//! AirBridge Phase 3 Windows 11 system-tray Smart Routing application.
//!
//! Wires `ReconnectingTransport`, `AudioMonitor`, `RoutingEngine`,
//! `ensure_airpods_a2dp_default`, and the pure Win32 `TrayApp` with a 250ms tick
//! loop, `--console` stdout logging, and rotating file logging to
//! `%LOCALAPPDATA%\AirBridge\airbridge.log`.

use airbridge::aap::{self, AapEvent};
use airbridge::audio::{self, AudioActivity, AudioMonitor};
use airbridge::routing::{ActiveOwner, RoutingAction, RoutingConfig, RoutingEngine, RoutingInput};
use airbridge::transport::{self, TransportEvent};
use airbridge::tray::{self, TrayApp, TrayCommand, TrayIconState, TrayStatus};
use chrono::Local;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const TICK_INTERVAL: Duration = Duration::from_millis(250);
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

struct AppLogger {
    console: bool,
    log_path: Option<PathBuf>,
    file: Option<File>,
}

impl AppLogger {
    fn new(console: bool) -> Self {
        let log_path = resolve_log_path();
        let file = log_path.as_ref().and_then(|p| open_rotating_log(p));
        Self {
            console,
            log_path,
            file,
        }
    }

    fn log(&mut self, msg: &str) {
        let now = Local::now();
        if self.console {
            println!("[{}] {}", now.format("%H:%M:%S%.3f"), msg);
            let _ = io::stdout().flush();
        }
        if let Some(ref path) = self.log_path {
            if let Some(ref f) = self.file {
                if f.metadata().map(|m| m.len() >= MAX_LOG_BYTES).unwrap_or(false) {
                    self.file = None;
                    self.file = open_rotating_log(path);
                }
            }
            if let Some(ref mut f) = self.file {
                let _ = writeln!(f, "[{}] {}", now.format("%Y-%m-%d %H:%M:%S%.3f"), msg);
                let _ = f.flush();
            }
        }
    }
}

fn resolve_log_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("TEMP").map(PathBuf::from))?;
    let dir = base.join("AirBridge");
    fs::create_dir_all(&dir).ok()?;
    Some(dir.join("airbridge.log"))
}

fn open_rotating_log(path: &PathBuf) -> Option<File> {
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= MAX_LOG_BYTES {
            let mut backup = path.as_os_str().to_os_string();
            backup.push(".1");
            let backup_path = PathBuf::from(backup);
            let _ = fs::remove_file(&backup_path);
            let _ = fs::rename(path, &backup_path);
        }
    }
    OpenOptions::new().create(true).append(true).open(path).ok()
}

fn build_tray_status(
    engine: &RoutingEngine,
    run_at_logon: bool,
    notifications_enabled: bool,
) -> TrayStatus {
    let state = engine.state();
    let cfg = engine.config();

    let (owner_label, icon_state) = if !state.connected {
        ("Disconnected".to_string(), TrayIconState::Disconnected)
    } else {
        match state.owner {
            ActiveOwner::Windows => ("Windows".to_string(), TrayIconState::WindowsActive),
            ActiveOwner::Peer(mac) => (
                format!("iPhone / Peer ({})", aap::format_mac(&mac)),
                TrayIconState::PeerActive,
            ),
            ActiveOwner::Idle => ("Idle".to_string(), TrayIconState::Idle),
            ActiveOwner::Unknown => ("Ready".to_string(), TrayIconState::Idle),
        }
    };

    let battery_summary = state
        .battery
        .as_ref()
        .map(|b| b.format_summary())
        .unwrap_or_else(|| "L -- | R -- | Case --".to_string());

    TrayStatus {
        connected: state.connected,
        owner_label,
        battery_summary,
        auto_switch: cfg.auto_switch,
        auto_return: cfg.auto_return_to_windows,
        ignore_windows_notifications: cfg.ignore_windows_notifications,
        notifications_enabled,
        run_at_logon,
        icon_state,
    }
}

#[cfg(windows)]
fn install_ctrl_handler() {
    use windows::Win32::Foundation::BOOL;
    use windows::Win32::System::Console::SetConsoleCtrlHandler;

    unsafe extern "system" fn handler(_ctrl_type: u32) -> BOOL {
        SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
        BOOL(1)
    }

    unsafe {
        let _ = SetConsoleCtrlHandler(Some(handler), true);
    }
}

#[cfg(windows)]
fn detach_console_if_needed(console_mode: bool) {
    if !console_mode {
        use windows::Win32::System::Console::FreeConsole;
        unsafe {
            let _ = FreeConsole();
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("AirBridge must be run on Windows 11.");
}

#[cfg(windows)]
fn main() {
    let mut console_mode = false;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--console" | "-c" => console_mode = true,
            "--help" | "-h" => {
                println!("Usage: airbridge [--console]");
                println!("  --console, -c   Keep console attached and print live logs to stdout");
                return;
            }
            _ => {}
        }
    }

    detach_console_if_needed(console_mode);
    install_ctrl_handler();

    let mut logger = AppLogger::new(console_mode);
    logger.log("=== AirBridge Phase 3 Windows 11 Smart Routing Tray App starting ===");
    if let Some(ref p) = logger.log_path {
        logger.log(&format!("Log file: {}", p.display()));
    }

    let local_mac = transport::get_local_bt_mac();
    let self_mac_ascii = local_mac
        .as_ref()
        .map(aap::format_mac)
        .unwrap_or_else(|| "00:00:00:00:00:00".to_string());
    logger.log(&format!(
        "Local Bluetooth radio MAC: {} (detected={})",
        self_mac_ascii,
        local_mac.is_some()
    ));

    let mut run_at_logon = tray::is_run_at_logon_enabled();
    let mut notifications_enabled = tray::is_notifications_enabled();
    let mut config = RoutingConfig::new(local_mac, "Windows");
    config.ignore_windows_notifications = tray::is_ignore_windows_notifications_enabled();
    let mut engine = RoutingEngine::new(config);

    let initial_status = build_tray_status(&engine, run_at_logon, notifications_enabled);
    let (tray_handle, tray_rx, tray_thread) = match TrayApp::spawn(initial_status) {
        Ok(parts) => parts,
        Err(e) => {
            logger.log(&format!("[ERROR] Failed to initialize system tray: {}", e));
            return;
        }
    };
    logger.log("System tray icon initialized.");

    let (audio_tx, audio_rx) = mpsc::channel::<AudioActivity>();
    let mut audio_monitor = AudioMonitor::start(audio_tx);
    logger.log("WASAPI A2DP AudioMonitor started (200ms poll, strict eRender output only).");

    let (l2cap, transport_rx) = transport::ReconnectingTransport::start();
    logger.log("On-demand L2CAP PSM 0x1001 transport supervisor started.");

    let mut last_endpoint_id: Option<String> = None;
    let mut last_endpoint_present: Option<bool> = None;
    let mut last_audio_active: Option<bool> = None;
    let mut last_airpods_default: Option<bool> = None;
    let mut last_notified_owner: ActiveOwner = ActiveOwner::Unknown;
    let mut next_tick = Instant::now() + TICK_INTERVAL;

    while !SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        let mut status_dirty = false;

        // 1. Drain transport events (L2CAP connect/disconnect/AAP packets)
        while let Ok(ev) = transport_rx.try_recv() {
            let now = Instant::now();
            match ev {
                TransportEvent::Connected => {
                    logger.log("[TRANSPORT] L2CAP PSM 0x1001 connected.");
                    let actions = engine.handle(RoutingInput::TransportConnected, now);
                    execute_actions(actions, &l2cap, &mut logger);
                    status_dirty = true;
                }
                TransportEvent::Disconnected(reason) => {
                    logger.log(&format!("[TRANSPORT] Disconnected: {}", reason));
                    let actions = engine.handle(RoutingInput::TransportDisconnected, now);
                    execute_actions(actions, &l2cap, &mut logger);
                    last_notified_owner = ActiveOwner::Unknown;
                    status_dirty = true;
                }
                TransportEvent::Packet { raw, event } => {
                    if let Some(aap_ev) = event {
                        log_aap_event(&aap_ev, &mut logger);
                        let actions = engine.handle(RoutingInput::AapEvent(aap_ev), now);
                        execute_actions(actions, &l2cap, &mut logger);
                        status_dirty = true;
                    } else {
                        logger.log(&format!(
                            "[RX-RAW] ({}B): {}",
                            raw.len(),
                            aap::to_hex(&raw)
                        ));
                    }
                }
            }
        }

        // 2. Drain WASAPI audio activity updates
        while let Ok(activity) = audio_rx.try_recv() {
            let now = Instant::now();
            let ep_present = activity.airpods_endpoint.is_some();
            let ep_id = activity.airpods_endpoint.as_ref().map(|e| e.id.clone());
            if ep_id != last_endpoint_id || Some(activity.airpods_is_default) != last_airpods_default
            {
                match &activity.airpods_endpoint {
                    Some(ep) => logger.log(&format!(
                        "[AUDIO] AirPods A2DP endpoint: '{}' (default={})",
                        ep.friendly_name, activity.airpods_is_default
                    )),
                    None => logger.log("[AUDIO] No active AirPods A2DP output endpoint found."),
                }
                last_endpoint_id = ep_id;
                last_airpods_default = Some(activity.airpods_is_default);
            }

            if last_endpoint_present != Some(ep_present) {
                last_endpoint_present = Some(ep_present);
                let actions = engine.handle(
                    RoutingInput::A2dpEndpointChanged {
                        present: ep_present,
                    },
                    now,
                );
                execute_actions(actions, &l2cap, &mut logger);
                status_dirty = true;
            }

            if last_audio_active != Some(activity.active) {
                let is_notification =
                    audio::is_notification_sound_app(activity.active_app.as_deref());
                logger.log(&format!(
                    "[AUDIO] Windows audio -> {} (peak={:.4}, app={:?}, notif={})",
                    if activity.active { "ACTIVE" } else { "IDLE" },
                    activity.peak,
                    activity.active_app,
                    is_notification
                ));
                last_audio_active = Some(activity.active);
                let actions = engine.handle(
                    RoutingInput::WindowsAudioActivity {
                        active: activity.active,
                        is_notification,
                    },
                    now,
                );
                execute_actions(actions, &l2cap, &mut logger);
                status_dirty = true;
            }
        }

        // 3. Drain tray context-menu commands
        while let Ok(cmd) = tray_rx.try_recv() {
            let now = Instant::now();
            match cmd {
                TrayCommand::ClaimNow => {
                    logger.log("[TRAY] User clicked 'Claim to Windows Now'.");
                    let actions = engine.handle(RoutingInput::ManualClaim, now);
                    execute_actions(actions, &l2cap, &mut logger);
                    status_dirty = true;
                }
                TrayCommand::ReleaseNow => {
                    logger.log("[TRAY] User clicked 'Release to iPhone'.");
                    let actions = engine.handle(RoutingInput::ManualRelease, now);
                    execute_actions(actions, &l2cap, &mut logger);
                    status_dirty = true;
                }
                TrayCommand::ToggleAutoSwitch => {
                    let next = !engine.config().auto_switch;
                    logger.log(&format!("[TRAY] Auto-Switch Enabled -> {}", next));
                    let actions = engine.handle(RoutingInput::SetAutoSwitch(next), now);
                    execute_actions(actions, &l2cap, &mut logger);
                    status_dirty = true;
                }
                TrayCommand::ToggleAutoReturn => {
                    let next = !engine.config().auto_return_to_windows;
                    logger.log(&format!(
                        "[TRAY] Auto-Return When iPhone Stops -> {}",
                        next
                    ));
                    let actions = engine.handle(RoutingInput::SetAutoReturn(next), now);
                    execute_actions(actions, &l2cap, &mut logger);
                    status_dirty = true;
                }
                TrayCommand::ToggleIgnoreWindowsNotifications => {
                    let next = !engine.config().ignore_windows_notifications;
                    match tray::set_ignore_windows_notifications(next) {
                        Ok(()) => {
                            logger.log(&format!(
                                "[TRAY] Ignore Windows Notification Sounds -> {}",
                                next
                            ));
                        }
                        Err(e) => {
                            logger.log(&format!(
                                "[TRAY-ERR] Failed to persist ignore notifications setting: {}",
                                e
                            ));
                        }
                    }
                    let actions = engine.handle(
                        RoutingInput::SetIgnoreWindowsNotifications(next),
                        now,
                    );
                    execute_actions(actions, &l2cap, &mut logger);
                    status_dirty = true;
                }
                TrayCommand::ToggleNotifications => {
                    let next = !notifications_enabled;
                    match tray::set_notifications_enabled(next) {
                        Ok(()) => {
                            notifications_enabled = next;
                            logger.log(&format!(
                                "[TRAY] Show Switch Notifications -> {}",
                                notifications_enabled
                            ));
                        }
                        Err(e) => {
                            logger.log(&format!(
                                "[TRAY-ERR] Failed to update notifications setting: {}",
                                e
                            ));
                        }
                    }
                    status_dirty = true;
                }
                TrayCommand::ToggleRunAtLogon => {
                    let desired = !run_at_logon;
                    match tray::set_run_at_logon(desired) {
                        Ok(()) => {
                            run_at_logon = desired;
                            logger.log(&format!(
                                "[TRAY] Start at Windows Logon -> {}",
                                run_at_logon
                            ));
                        }
                        Err(e) => {
                            logger.log(&format!(
                                "[TRAY-ERR] Failed to update Windows Logon registry key: {}",
                                e
                            ));
                        }
                    }
                    status_dirty = true;
                }
                TrayCommand::Quit => {
                    logger.log("[TRAY] User clicked 'Quit AirBridge'.");
                    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
                    break;
                }
            }
        }

        if SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
            break;
        }

        // 4. 250ms tick for routing debounce / peer-stop grace timers
        let now = Instant::now();
        if now >= next_tick {
            let actions = engine.handle(RoutingInput::Tick, now);
            if !actions.is_empty() {
                execute_actions(actions, &l2cap, &mut logger);
                status_dirty = true;
            }
            next_tick = now + TICK_INTERVAL;
        }

        if status_dirty {
            let new_status = build_tray_status(&engine, run_at_logon, notifications_enabled);
            let owner_label = new_status.owner_label.clone();
            tray_handle.update_status(new_status);

            let current_owner = engine.state().owner;
            if engine.state().connected
                && current_owner != last_notified_owner
                && matches!(current_owner, ActiveOwner::Windows | ActiveOwner::Peer(_))
            {
                if last_notified_owner != ActiveOwner::Unknown && notifications_enabled {
                    let (title, body) = tray::format_switch_notification(&owner_label);
                    tray_handle.show_notification(&title, &body);
                    logger.log(&format!("[NOTIFY] {}", body));
                }
                last_notified_owner = current_owner;
            }
        }

        // Sleep briefly to keep CPU near 0% while remaining responsive to commands/events.
        let sleep_dur = next_tick
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50));
        if !sleep_dur.is_zero() {
            std::thread::sleep(sleep_dur);
        }
    }

    logger.log("Shutting down AirBridge...");
    audio_monitor.stop();
    l2cap.shutdown();
    tray_handle.shutdown();
    let _ = tray_thread.join();
    logger.log("AirBridge exited cleanly.");
}

#[cfg(windows)]
fn execute_actions(
    actions: Vec<RoutingAction>,
    l2cap: &transport::ReconnectingTransport,
    logger: &mut AppLogger,
) {
    for action in actions {
        match action {
            RoutingAction::SendPacket { label, bytes } => match l2cap.send_bytes(&bytes) {
                Ok(()) => {
                    logger.log(&format!(
                        "[TX] {} ({}B): {}",
                        label,
                        bytes.len(),
                        aap::to_hex(&bytes)
                    ));
                }
                Err(e) => {
                    logger.log(&format!("[TX-ERR] {}: {}", label, e));
                }
            },
            RoutingAction::EnsureA2dpOutput => {
                let ok = audio::ensure_airpods_a2dp_default();
                logger.log(&format!("[AUDIO] ensure_airpods_a2dp_default() -> {}", ok));
            }
            RoutingAction::RequestReconnect => {
                logger.log("[TRANSPORT] On-demand L2CAP reconnect requested.");
                l2cap.request_connect();
            }
            RoutingAction::Log(msg) => {
                logger.log(&format!("[ROUTING] {}", msg));
            }
        }
    }
}

#[cfg(windows)]
fn log_aap_event(event: &AapEvent, logger: &mut AppLogger) {
    match event {
        AapEvent::HandshakeAck => {
            logger.log("[RX] HANDSHAKE_ACK");
        }
        AapEvent::Battery(info) => {
            logger.log(&format!("[RX] BATTERY -> {}", info.format_summary()));
        }
        AapEvent::OwnershipChanged { owns } => {
            logger.log(&format!("[RX] OWNS_CONNECTION -> {}", owns));
        }
        AapEvent::AudioSourceChanged { mac, source_type } => {
            logger.log(&format!(
                "[RX] AUDIO_SOURCE -> mac={} type={:?}",
                aap::format_mac(mac),
                source_type
            ));
        }
        AapEvent::ConnectedDevices(devs) => {
            let summary: Vec<String> = devs
                .iter()
                .map(|d| {
                    format!(
                        "{}({:02X},{:02X}:{})",
                        aap::format_mac(&d.mac),
                        d.info1,
                        d.info2,
                        if d.is_connected() { "active" } else { "asleep" }
                    )
                })
                .collect();
            logger.log(&format!(
                "[RX] CONNECTED_DEVICES -> [{}]",
                summary.join(", ")
            ));
        }
        AapEvent::SmartRoutingMessage {
            sender_mac,
            playing_app,
            host_streaming,
            audio_category,
            set_ownership_to_false,
            reverse_banner_tapped,
        } => {
            logger.log(&format!(
                "[RX] SMART_ROUTING from {} | app={:?} streaming={:?} cat={:?} setOwnFalse={} revBanner={}",
                aap::format_mac(sender_mac),
                playing_app,
                host_streaming,
                audio_category,
                set_ownership_to_false,
                reverse_banner_tapped
            ));
        }
        AapEvent::Unknown { opcode, payload } => {
            logger.log(&format!(
                "[RX] OPCODE=0x{:02X} ({}B)",
                opcode,
                payload.len()
            ));
        }
    }
}
