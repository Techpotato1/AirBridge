//! Pure, deterministic Smart Routing state machine for AirBridge Phase 3.

use crate::aap::{
    self, AapEvent, AudioSourceType, BatteryInfo, ConnectedDevice,
};
use std::time::{Duration, Instant};

pub const DEFAULT_WINDOWS_START_DEBOUNCE: Duration = Duration::from_millis(400);
pub const DEFAULT_WINDOWS_STOP_DEBOUNCE: Duration = Duration::from_millis(2000);
pub const DEFAULT_PEER_STOP_GRACE: Duration = Duration::from_millis(1800);

const AUDIO_CATEGORY_IDLE: u16 = 100;
const AUDIO_CATEGORY_ACTIVE_MEDIA: u16 = 301;
const RELEASE_IDLE_TIME: u8 = 10;
const RELEASE_NEARBY_SCORE: u8 = 0;
const RECONNECT_CLAIM_TIMEOUT: Duration = Duration::from_secs(6);
const CONNECTED_DEVICES_WAIT_FALLBACK: Duration = Duration::from_millis(800);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingConfig {
    pub self_mac: Option<[u8; 6]>,
    pub self_mac_ascii: String,
    pub host_name: String,
    pub playing_app: String,
    pub auto_switch: bool,
    pub auto_return_to_windows: bool,
    pub ignore_windows_notifications: bool,
    pub windows_audio_start_debounce: Duration,
    pub windows_audio_stop_debounce: Duration,
    pub peer_stop_grace: Duration,
}

impl Default for RoutingConfig {
    fn default() -> Self {
        Self {
            self_mac: None,
            self_mac_ascii: "00:00:00:00:00:00".to_string(),
            host_name: "Windows".to_string(),
            playing_app: "com.airbridge.Windows".to_string(),
            auto_switch: true,
            auto_return_to_windows: true,
            ignore_windows_notifications: true,
            windows_audio_start_debounce: DEFAULT_WINDOWS_START_DEBOUNCE,
            windows_audio_stop_debounce: DEFAULT_WINDOWS_STOP_DEBOUNCE,
            peer_stop_grace: DEFAULT_PEER_STOP_GRACE,
        }
    }
}

impl RoutingConfig {
    pub fn new(self_mac: Option<[u8; 6]>, host_name: impl Into<String>) -> Self {
        let self_mac_ascii = self_mac
            .as_ref()
            .map(aap::format_mac)
            .unwrap_or_else(|| "00:00:00:00:00:00".to_string());
        Self {
            self_mac,
            self_mac_ascii,
            host_name: host_name.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveOwner {
    Unknown,
    Windows,
    Peer([u8; 6]),
    Idle,
}

impl ActiveOwner {
    pub fn label(&self) -> String {
        match self {
            Self::Unknown => "Unknown".to_string(),
            Self::Windows => "Windows".to_string(),
            Self::Peer(mac) => format!("Peer ({})", aap::format_mac(mac)),
            Self::Idle => "Idle".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingState {
    pub connected: bool,
    pub airpods_a2dp_present: bool,
    pub owner: ActiveOwner,
    pub owns_connection: Option<bool>,
    pub windows_audio_active: bool,
    pub peers: Vec<ConnectedDevice>,
    pub battery: Option<BatteryInfo>,
    pub pending_windows_claim_at: Option<Instant>,
    pub pending_windows_release_at: Option<Instant>,
    pub pending_auto_return_at: Option<Instant>,
    pub pending_claim_on_connect: Option<Instant>,
}

impl Default for RoutingState {
    fn default() -> Self {
        Self {
            connected: false,
            airpods_a2dp_present: false,
            owner: ActiveOwner::Unknown,
            owns_connection: None,
            windows_audio_active: false,
            peers: Vec::new(),
            battery: None,
            pending_windows_claim_at: None,
            pending_windows_release_at: None,
            pending_auto_return_at: None,
            pending_claim_on_connect: None,
        }
    }
}

impl RoutingState {
    /// Returns deduplicated MACs of actively connected non-self peers (`info1 != 0x00`).
    /// Sleeping/disconnected peers (e.g. sleeping MacBook with `info1 == 0x00`) are excluded.
    pub fn connected_peers(&self, self_mac: Option<[u8; 6]>) -> Vec<[u8; 6]> {
        let mut out = Vec::new();
        for dev in &self.peers {
            if dev.is_connected() && self_mac != Some(dev.mac) && !out.contains(&dev.mac) {
                out.push(dev.mac);
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub enum RoutingInput {
    TransportConnected,
    TransportDisconnected,
    A2dpEndpointChanged { present: bool },
    AapEvent(AapEvent),
    WindowsAudioChanged { active: bool },
    WindowsAudioActivity { active: bool, is_notification: bool },
    ManualClaim,
    ManualRelease,
    SetAutoSwitch(bool),
    SetAutoReturn(bool),
    SetIgnoreWindowsNotifications(bool),
    Tick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutingAction {
    SendPacket { label: String, bytes: Vec<u8> },
    EnsureA2dpOutput,
    RequestReconnect,
    Log(String),
}

#[derive(Debug, Clone)]
pub struct RoutingEngine {
    config: RoutingConfig,
    state: RoutingState,
}

impl RoutingEngine {
    pub fn new(config: RoutingConfig) -> Self {
        Self {
            config,
            state: RoutingState::default(),
        }
    }

    pub fn config(&self) -> &RoutingConfig {
        &self.config
    }

    pub fn state(&self) -> &RoutingState {
        &self.state
    }

    /// Processes a single event at timestamp `now` and returns the ordered actions to execute.
    pub fn handle(&mut self, input: RoutingInput, now: Instant) -> Vec<RoutingAction> {
        let mut actions = Vec::new();
        match input {
            RoutingInput::TransportConnected => {
                self.state.connected = true;
                self.state.owner = ActiveOwner::Unknown;
                self.state.owns_connection = None;
                self.state.peers.clear();
                self.state.battery = None;
                self.clear_timers();
                if let Some(deadline) = self.state.pending_claim_on_connect {
                    if now < deadline {
                        let fallback = now + CONNECTED_DEVICES_WAIT_FALLBACK;
                        self.state.pending_claim_on_connect = Some(deadline.min(fallback));
                    } else {
                        self.state.pending_claim_on_connect = None;
                    }
                }
                actions.push(RoutingAction::Log(
                    "Transport connected; waiting for AACP state.".to_string(),
                ));
            }
            RoutingInput::TransportDisconnected => {
                self.state.connected = false;
                self.state.owner = ActiveOwner::Unknown;
                self.state.owns_connection = None;
                self.state.peers.clear();
                self.clear_timers();
                self.state.pending_claim_on_connect = None;
                actions.push(RoutingAction::Log(
                    "Transport disconnected; routing state reset.".to_string(),
                ));
            }
            RoutingInput::A2dpEndpointChanged { present } => {
                let was_present = self.state.airpods_a2dp_present;
                self.state.airpods_a2dp_present = present;
                if !present {
                    if self.state.pending_auto_return_at.take().is_some() {
                        actions.push(RoutingAction::Log(
                            "AirPods A2DP endpoint disappeared; cancelling pending auto-return."
                                .to_string(),
                        ));
                    }
                } else if !was_present && !self.state.connected {
                    actions.push(RoutingAction::Log(
                        "AirPods A2DP endpoint appeared while disconnected; requesting passive reconnect."
                            .to_string(),
                    ));
                    actions.push(RoutingAction::RequestReconnect);
                }
            }
            RoutingInput::AapEvent(event) => {
                self.handle_aap_event(event, now, &mut actions);
            }
            RoutingInput::WindowsAudioChanged { active } => {
                self.handle_windows_audio_changed(active, false, now, &mut actions);
            }
            RoutingInput::WindowsAudioActivity {
                active,
                is_notification,
            } => {
                self.handle_windows_audio_changed(active, is_notification, now, &mut actions);
            }
            RoutingInput::ManualClaim => {
                self.clear_timers();
                if self.state.connected {
                    self.emit_claim("Manual claim to Windows", now, &mut actions);
                } else {
                    self.state.pending_claim_on_connect = Some(now + RECONNECT_CLAIM_TIMEOUT);
                    actions.push(RoutingAction::Log(
                        "Manual claim while disconnected; requesting on-demand reconnect + claim."
                            .to_string(),
                    ));
                    actions.push(RoutingAction::RequestReconnect);
                }
            }
            RoutingInput::ManualRelease => {
                self.clear_timers();
                self.state.pending_claim_on_connect = None;
                if self.state.connected {
                    self.emit_release("Manual release to peer", &mut actions);
                } else {
                    actions.push(RoutingAction::Log(
                        "Manual release ignored: AirPods L2CAP transport is disconnected."
                            .to_string(),
                    ));
                }
            }
            RoutingInput::SetAutoSwitch(enabled) => {
                self.config.auto_switch = enabled;
                if !enabled {
                    self.state.pending_windows_claim_at = None;
                    self.state.pending_windows_release_at = None;
                }
            }
            RoutingInput::SetAutoReturn(enabled) => {
                self.config.auto_return_to_windows = enabled;
                if !enabled {
                    self.state.pending_auto_return_at = None;
                }
            }
            RoutingInput::SetIgnoreWindowsNotifications(enabled) => {
                self.config.ignore_windows_notifications = enabled;
            }
            RoutingInput::Tick => {
                self.handle_tick(now, &mut actions);
            }
        }
        actions
    }

    fn clear_timers(&mut self) {
        self.state.pending_windows_claim_at = None;
        self.state.pending_windows_release_at = None;
        self.state.pending_auto_return_at = None;
    }

    fn handle_windows_audio_changed(
        &mut self,
        active: bool,
        is_notification: bool,
        now: Instant,
        actions: &mut Vec<RoutingAction>,
    ) {
        if self.state.windows_audio_active == active {
            return;
        }
        self.state.windows_audio_active = active;

        if active {
            // Audio resumed -> cancel any pending idle release.
            self.state.pending_windows_release_at = None;
            if is_notification
                && self.config.ignore_windows_notifications
                && (!self.state.connected || self.state.owner != ActiveOwner::Windows)
            {
                actions.push(RoutingAction::Log(
                    "Ignoring Windows notification sound; not switching back to Windows."
                        .to_string(),
                ));
                return;
            }
            if self.config.auto_switch
                && (!self.state.connected || self.state.owner != ActiveOwner::Windows)
            {
                self.state.pending_windows_claim_at =
                    Some(now + self.config.windows_audio_start_debounce);
                actions.push(RoutingAction::Log(format!(
                    "Windows audio started; scheduling claim in {}ms.",
                    self.config.windows_audio_start_debounce.as_millis()
                )));
            }
        } else {
            // Audio stopped -> cancel any pending start claim.
            self.state.pending_windows_claim_at = None;
            if self.state.connected
                && self.config.auto_switch
                && self.state.owner == ActiveOwner::Windows
            {
                self.state.pending_windows_release_at =
                    Some(now + self.config.windows_audio_stop_debounce);
                actions.push(RoutingAction::Log(format!(
                    "Windows audio stopped; scheduling idle release in {}ms.",
                    self.config.windows_audio_stop_debounce.as_millis()
                )));
            }
        }
    }

    fn handle_aap_event(
        &mut self,
        event: AapEvent,
        now: Instant,
        actions: &mut Vec<RoutingAction>,
    ) {
        match event {
            AapEvent::HandshakeAck => {}
            AapEvent::Battery(info) => {
                self.state.battery = Some(info);
            }
            AapEvent::ConnectedDevices(devs) => {
                let prev_active = self.state.connected_peers(self.config.self_mac);
                self.state.peers = devs;
                let curr_active = self.state.connected_peers(self.config.self_mac);

                let new_peer_connected = curr_active
                    .iter()
                    .any(|mac| !prev_active.contains(mac));
                if new_peer_connected && self.state.pending_auto_return_at.take().is_some() {
                    actions.push(RoutingAction::Log(
                        "New peer connected in 0x2E; cancelling Windows auto-return to avoid fighting peer."
                            .to_string(),
                    ));
                }

                if self.state.connected && self.state.pending_claim_on_connect.take().is_some() {
                    self.emit_claim("On-demand reconnect claim to Windows", now, actions);
                }
            }
            AapEvent::OwnershipChanged { owns } => {
                self.state.owns_connection = Some(owns);
                if owns {
                    self.state.owner = ActiveOwner::Windows;
                    self.state.pending_windows_claim_at = None;
                    self.state.pending_auto_return_at = None;
                } else if self.state.owner == ActiveOwner::Windows {
                    self.state.owner = ActiveOwner::Idle;
                    self.state.pending_windows_release_at = None;
                }
            }
            AapEvent::AudioSourceChanged { mac, source_type } => {
                let is_self = self.config.self_mac == Some(mac);
                match source_type {
                    AudioSourceType::Media | AudioSourceType::Call => {
                        if is_self {
                            self.state.owner = ActiveOwner::Windows;
                            self.state.pending_windows_claim_at = None;
                            self.state.pending_auto_return_at = None;
                        } else if mac != [0u8; 6] {
                            self.handle_peer_takeover(
                                mac,
                                format!("AUDIO_SOURCE {:?} from {}", source_type, aap::format_mac(&mac)),
                                actions,
                            );
                        }
                    }
                    AudioSourceType::None => {
                        if !is_self && matches!(self.state.owner, ActiveOwner::Peer(_)) {
                            self.schedule_peer_auto_return(
                                now,
                                format!("AUDIO_SOURCE None ({})", aap::format_mac(&mac)),
                                actions,
                            );
                        }
                    }
                    AudioSourceType::Unknown => {}
                }
            }
            AapEvent::SmartRoutingMessage {
                sender_mac,
                playing_app,
                host_streaming,
                audio_category,
                set_ownership_to_false,
                reverse_banner_tapped,
            } => {
                if self.config.self_mac == Some(sender_mac) {
                    return;
                }
                let active_peer_streaming =
                    host_streaming == Some(true) && audio_category != Some(AUDIO_CATEGORY_IDLE);
                if set_ownership_to_false || active_peer_streaming {
                    let reason = if set_ownership_to_false {
                        format!(
                            "0x11 SetOwnershipToFalse from {} (reverseBanner={})",
                            aap::format_mac(&sender_mac),
                            reverse_banner_tapped
                        )
                    } else {
                        format!(
                            "0x11 hostStreamingState=YES from {} (app={:?}, cat={:?})",
                            aap::format_mac(&sender_mac),
                            playing_app,
                            audio_category
                        )
                    };
                    self.handle_peer_takeover(sender_mac, reason, actions);
                } else if host_streaming == Some(false)
                    || audio_category == Some(AUDIO_CATEGORY_IDLE)
                {
                    if matches!(self.state.owner, ActiveOwner::Peer(_)) {
                        self.schedule_peer_auto_return(
                            now,
                            format!(
                                "0x11 peer idle from {} (streaming={:?}, cat={:?})",
                                aap::format_mac(&sender_mac),
                                host_streaming,
                                audio_category
                            ),
                            actions,
                        );
                    }
                }
            }
            AapEvent::Unknown { .. } => {}
        }
    }

    fn handle_peer_takeover(
        &mut self,
        peer_mac: [u8; 6],
        reason: String,
        actions: &mut Vec<RoutingAction>,
    ) {
        let should_release_owns =
            self.state.owns_connection == Some(true) || self.state.owner == ActiveOwner::Windows;

        self.state.owner = ActiveOwner::Peer(peer_mac);
        self.state.pending_auto_return_at = None;
        self.state.pending_windows_claim_at = None;
        self.state.pending_windows_release_at = None;

        actions.push(RoutingAction::Log(format!("Peer takeover: {}", reason)));

        if self.state.connected && should_release_owns && self.state.owns_connection != Some(false)
        {
            self.state.owns_connection = Some(false);
            actions.push(RoutingAction::SendPacket {
                label: "OWNS_CONNECTION=0 (yield to peer)".to_string(),
                bytes: aap::build_owns_connection_packet(false).to_vec(),
            });
        }
    }

    fn schedule_peer_auto_return(
        &mut self,
        now: Instant,
        reason: String,
        actions: &mut Vec<RoutingAction>,
    ) {
        if !self.state.connected
            || !self.state.airpods_a2dp_present
            || !self.config.auto_return_to_windows
        {
            return;
        }
        if self.state.pending_auto_return_at.is_none() {
            self.state.pending_auto_return_at = Some(now + self.config.peer_stop_grace);
            actions.push(RoutingAction::Log(format!(
                "Peer stopped ({}); scheduling auto-return to Windows in {}ms.",
                reason,
                self.config.peer_stop_grace.as_millis()
            )));
        }
    }

    fn handle_tick(&mut self, now: Instant, actions: &mut Vec<RoutingAction>) {
        if !self.state.connected {
            self.state.pending_windows_release_at = None;
            self.state.pending_auto_return_at = None;

            if let Some(deadline) = self.state.pending_windows_claim_at {
                if now >= deadline {
                    self.state.pending_windows_claim_at = None;
                    if self.config.auto_switch && self.state.windows_audio_active {
                        self.state.pending_claim_on_connect = Some(now + RECONNECT_CLAIM_TIMEOUT);
                        actions.push(RoutingAction::Log(
                            "Windows audio active while disconnected; requesting on-demand reconnect + claim"
                                .to_string(),
                        ));
                        actions.push(RoutingAction::RequestReconnect);
                    }
                }
            }

            if let Some(deadline) = self.state.pending_claim_on_connect {
                if now >= deadline {
                    self.state.pending_claim_on_connect = None;
                    actions.push(RoutingAction::Log(
                        "On-demand reconnect claim timed out waiting for L2CAP connection."
                            .to_string(),
                    ));
                }
            }
            return;
        }

        if let Some(deadline) = self.state.pending_claim_on_connect {
            if now >= deadline {
                self.state.pending_claim_on_connect = None;
                self.emit_claim("On-demand reconnect claim to Windows", now, actions);
            }
        }

        if let Some(deadline) = self.state.pending_windows_claim_at {
            if now >= deadline {
                self.state.pending_windows_claim_at = None;
                if self.config.auto_switch
                    && self.state.windows_audio_active
                    && self.state.owner != ActiveOwner::Windows
                {
                    self.emit_claim("Auto-switch: Windows audio active", now, actions);
                }
            }
        }

        if let Some(deadline) = self.state.pending_windows_release_at {
            if now >= deadline {
                self.state.pending_windows_release_at = None;
                if self.config.auto_switch
                    && !self.state.windows_audio_active
                    && self.state.owner == ActiveOwner::Windows
                {
                    self.emit_release("Auto-release: Windows audio idle", actions);
                }
            }
        }

        if let Some(deadline) = self.state.pending_auto_return_at {
            if now >= deadline {
                self.state.pending_auto_return_at = None;
                if self.state.connected
                    && self.state.airpods_a2dp_present
                    && self.config.auto_return_to_windows
                    && matches!(self.state.owner, ActiveOwner::Peer(_))
                {
                    self.emit_claim(
                        "Auto-return: peer stopped past grace window",
                        now,
                        actions,
                    );
                }
            }
        }
    }

    fn emit_claim(&mut self, reason: &str, now: Instant, actions: &mut Vec<RoutingAction>) {
        let targets = self.state.connected_peers(self.config.self_mac);
        self.state.owner = ActiveOwner::Windows;
        self.state.owns_connection = Some(true);
        self.clear_timers();
        self.state.pending_claim_on_connect = None;

        actions.push(RoutingAction::Log(format!(
            "{} (targeting {} connected peer(s))",
            reason,
            targets.len()
        )));
        actions.push(RoutingAction::SendPacket {
            label: "OWNS_CONNECTION=1".to_string(),
            bytes: aap::build_owns_connection_packet(true).to_vec(),
        });

        for mac in targets {
            let mac_str = aap::format_mac(&mac);
            let media_info = aap::build_smart_routing_media_info(
                mac,
                &self.config.self_mac_ascii,
                &self.config.host_name,
                &self.config.playing_app,
                true,
                AUDIO_CATEGORY_ACTIVE_MEDIA,
            );
            actions.push(RoutingAction::SendPacket {
                label: format!("SMART_ROUTING MediaInfo(YES, 301) -> {}", mac_str),
                bytes: media_info,
            });

            let hijack = aap::build_smart_routing_hijack(mac);
            actions.push(RoutingAction::SendPacket {
                label: format!("SMART_ROUTING Hijackv2 -> {}", mac_str),
                bytes: hijack,
            });
        }

        actions.push(RoutingAction::EnsureA2dpOutput);

        if !self.state.windows_audio_active && self.config.auto_switch {
            self.state.pending_windows_release_at =
                Some(now + self.config.windows_audio_stop_debounce);
            actions.push(RoutingAction::Log(format!(
                "Windows audio silent after claim; scheduling idle release in {}ms.",
                self.config.windows_audio_stop_debounce.as_millis()
            )));
        }
    }

    fn emit_release(&mut self, reason: &str, actions: &mut Vec<RoutingAction>) {
        let targets = self.state.connected_peers(self.config.self_mac);
        self.state.owner = ActiveOwner::Idle;
        self.state.owns_connection = Some(false);
        self.clear_timers();
        self.state.pending_claim_on_connect = None;

        actions.push(RoutingAction::Log(format!(
            "{} (notifying {} connected peer(s))",
            reason,
            targets.len()
        )));

        for mac in targets {
            let mac_str = aap::format_mac(&mac);
            let media_idle = aap::build_smart_routing_media_info(
                mac,
                &self.config.self_mac_ascii,
                &self.config.host_name,
                "Unknown",
                false,
                AUDIO_CATEGORY_IDLE,
            );
            actions.push(RoutingAction::SendPacket {
                label: format!("SMART_ROUTING MediaInfo(NO, 100) -> {}", mac_str),
                bytes: media_idle,
            });

            let nearby = aap::build_smart_routing_nearby_score(
                mac,
                &self.config.self_mac_ascii,
                &self.config.host_name,
                RELEASE_IDLE_TIME,
                RELEASE_NEARBY_SCORE,
            );
            actions.push(RoutingAction::SendPacket {
                label: format!("SMART_ROUTING NearbyScore -> {}", mac_str),
                bytes: nearby,
            });
        }

        actions.push(RoutingAction::SendPacket {
            label: "OWNS_CONNECTION=0".to_string(),
            bytes: aap::build_owns_connection_packet(false).to_vec(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLEEPING_MAC: [u8; 6] = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01];
    const IPHONE_MAC: [u8; 6] = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];
    const WINDOWS_MAC: [u8; 6] = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x03];

    fn make_engine() -> (RoutingEngine, Instant) {
        let cfg = RoutingConfig::new(Some(WINDOWS_MAC), "Windows");
        let mut engine = RoutingEngine::new(cfg);
        let t0 = Instant::now();
        engine.handle(RoutingInput::A2dpEndpointChanged { present: true }, t0);
        engine.handle(RoutingInput::TransportConnected, t0);
        engine.handle(
            RoutingInput::AapEvent(AapEvent::ConnectedDevices(vec![
                ConnectedDevice {
                    mac: SLEEPING_MAC,
                    info1: 0x00,
                    info2: 0x01,
                },
                ConnectedDevice {
                    mac: IPHONE_MAC,
                    info1: 0x01,
                    info2: 0x01,
                },
                ConnectedDevice {
                    mac: WINDOWS_MAC,
                    info1: 0x02,
                    info2: 0x06,
                },
            ])),
            t0,
        );
        (engine, t0)
    }

    fn packet_labels(actions: &[RoutingAction]) -> Vec<String> {
        actions
            .iter()
            .filter_map(|a| match a {
                RoutingAction::SendPacket { label, .. } => Some(label.clone()),
                _ => None,
            })
            .collect()
    }

    fn has_ensure_a2dp(actions: &[RoutingAction]) -> bool {
        actions
            .iter()
            .any(|a| matches!(a, RoutingAction::EnsureA2dpOutput))
    }

    fn has_request_reconnect(actions: &[RoutingAction]) -> bool {
        actions
            .iter()
            .any(|a| matches!(a, RoutingAction::RequestReconnect))
    }

    #[test]
    fn test_sleeping_mac_ignored_in_peers_and_packets() {
        let (mut engine, t0) = make_engine();
        assert_eq!(
            engine.state().connected_peers(Some(WINDOWS_MAC)),
            vec![IPHONE_MAC]
        );

        let actions = engine.handle(RoutingInput::ManualClaim, t0);
        let labels = packet_labels(&actions);
        assert_eq!(labels.len(), 3);
        assert!(labels[0].contains("OWNS_CONNECTION=1"));
        assert!(labels[1].contains("AA:BB:CC:DD:EE:02"));
        assert!(labels[2].contains("AA:BB:CC:DD:EE:02"));
        assert!(!labels.iter().any(|l| l.contains("AA:BB:CC:DD:EE:01")));
        assert!(!labels.iter().any(|l| l.contains("AA:BB:CC:DD:EE:03")));
        assert!(has_ensure_a2dp(&actions));

        let release_actions = engine.handle(RoutingInput::ManualRelease, t0);
        let release_labels = packet_labels(&release_actions);
        assert_eq!(release_labels.len(), 3);
        assert!(release_labels[0].contains("MediaInfo(NO, 100)"));
        assert!(release_labels[0].contains("AA:BB:CC:DD:EE:02"));
        assert!(release_labels[1].contains("NearbyScore"));
        assert!(release_labels[1].contains("AA:BB:CC:DD:EE:02"));
        assert!(release_labels[2].contains("OWNS_CONNECTION=0"));
        assert!(!release_labels.iter().any(|l| l.contains("AA:BB:CC:DD:EE:01")));
    }

    #[test]
    fn test_windows_audio_start_claims_from_iphone_after_400ms() {
        let (mut engine, t0) = make_engine();
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::Media,
            }),
            t0,
        );
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));

        engine.handle(RoutingInput::WindowsAudioChanged { active: true }, t0);
        let before = engine.handle(RoutingInput::Tick, t0 + Duration::from_millis(399));
        assert!(packet_labels(&before).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));

        let at_deadline = engine.handle(RoutingInput::Tick, t0 + Duration::from_millis(400));
        let labels = packet_labels(&at_deadline);
        assert_eq!(labels.len(), 3);
        assert!(labels[0].contains("OWNS_CONNECTION=1"));
        assert!(labels[1].contains("MediaInfo(YES, 301)"));
        assert!(labels[2].contains("Hijackv2"));
        assert!(has_ensure_a2dp(&at_deadline));
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
    }

    #[test]
    fn test_windows_audio_blip_under_400ms_does_not_claim() {
        let (mut engine, t0) = make_engine();
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::Media,
            }),
            t0,
        );

        engine.handle(RoutingInput::WindowsAudioChanged { active: true }, t0);
        engine.handle(
            RoutingInput::WindowsAudioChanged { active: false },
            t0 + Duration::from_millis(250),
        );
        let later = engine.handle(RoutingInput::Tick, t0 + Duration::from_secs(2));
        assert!(packet_labels(&later).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));
    }

    #[test]
    fn test_windows_to_iphone_idle_release_after_2000ms() {
        let (mut engine, t0) = make_engine();
        engine.handle(RoutingInput::ManualClaim, t0);
        engine.handle(RoutingInput::WindowsAudioChanged { active: true }, t0);
        assert_eq!(engine.state().owner, ActiveOwner::Windows);

        let stop_t = t0 + Duration::from_secs(5);
        engine.handle(RoutingInput::WindowsAudioChanged { active: false }, stop_t);

        let before = engine.handle(RoutingInput::Tick, stop_t + Duration::from_millis(1999));
        assert!(packet_labels(&before).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Windows);

        let at_deadline = engine.handle(RoutingInput::Tick, stop_t + Duration::from_millis(2000));
        let labels = packet_labels(&at_deadline);
        assert_eq!(labels.len(), 3);
        assert!(labels[0].contains("MediaInfo(NO, 100)"));
        assert!(labels[1].contains("NearbyScore"));
        assert!(labels[2].contains("OWNS_CONNECTION=0"));
        assert_eq!(engine.state().owner, ActiveOwner::Idle);
        assert_eq!(engine.state().owns_connection, Some(false));
    }

    #[test]
    fn test_windows_audio_resume_cancels_pending_release() {
        let (mut engine, t0) = make_engine();
        engine.handle(RoutingInput::ManualClaim, t0);
        engine.handle(RoutingInput::WindowsAudioChanged { active: true }, t0);
        engine.handle(
            RoutingInput::WindowsAudioChanged { active: false },
            t0 + Duration::from_secs(1),
        );
        engine.handle(
            RoutingInput::WindowsAudioChanged { active: true },
            t0 + Duration::from_millis(2500),
        );
        let after = engine.handle(RoutingInput::Tick, t0 + Duration::from_secs(5));
        assert!(packet_labels(&after).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
    }

    #[test]
    fn test_peer_takeover_emits_owns_0_when_windows_owned() {
        let (mut engine, t0) = make_engine();
        engine.handle(RoutingInput::ManualClaim, t0);
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
        assert_eq!(engine.state().owns_connection, Some(true));

        let actions = engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: None,
                host_streaming: None,
                audio_category: None,
                set_ownership_to_false: true,
                reverse_banner_tapped: false,
            }),
            t0 + Duration::from_secs(1),
        );
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));
        assert_eq!(engine.state().owns_connection, Some(false));
        let labels = packet_labels(&actions);
        assert_eq!(labels.len(), 1);
        assert!(labels[0].contains("OWNS_CONNECTION=0"));
    }

    #[test]
    fn test_iphone_reel_stop_auto_returns_to_windows_after_1800ms() {
        let (mut engine, t0) = make_engine();
        // iPhone starts playing an Instagram reel.
        engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: Some("com.burbn.instagram".to_string()),
                host_streaming: Some(true),
                audio_category: Some(0x01C9),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            }),
            t0,
        );
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));

        // iPhone stops reel (0x11 hostStreamingState=NO, category=100).
        let stop_t = t0 + Duration::from_secs(10);
        engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: Some("Unknown".to_string()),
                host_streaming: Some(false),
                audio_category: Some(100),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            }),
            stop_t,
        );

        let before = engine.handle(RoutingInput::Tick, stop_t + Duration::from_millis(1799));
        assert!(packet_labels(&before).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));

        let at_deadline = engine.handle(RoutingInput::Tick, stop_t + Duration::from_millis(1800));
        let labels = packet_labels(&at_deadline);
        assert_eq!(labels.len(), 3);
        assert!(labels[0].contains("OWNS_CONNECTION=1"));
        assert!(labels[1].contains("MediaInfo(YES, 301)"));
        assert!(labels[2].contains("Hijackv2"));
        assert!(has_ensure_a2dp(&at_deadline));
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
    }

    #[test]
    fn test_reel_to_reel_scroll_under_1800ms_does_not_bounce() {
        let (mut engine, t0) = make_engine();
        engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: Some("com.burbn.instagram".to_string()),
                host_streaming: Some(true),
                audio_category: Some(0x01C9),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            }),
            t0,
        );

        // Reel 1 ends at t0 + 5s (both 0x0E None and 0x11 NO).
        let stop_t = t0 + Duration::from_secs(5);
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::None,
            }),
            stop_t,
        );
        engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: Some("Unknown".to_string()),
                host_streaming: Some(false),
                audio_category: Some(100),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            }),
            stop_t + Duration::from_millis(50),
        );

        // User scrolls to Reel 2 after 900ms (< 1800ms grace).
        engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: Some("com.burbn.instagram".to_string()),
                host_streaming: Some(true),
                audio_category: Some(0x01C9),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            }),
            stop_t + Duration::from_millis(900),
        );

        // Well past the original 1800ms deadline: must NOT bounce to Windows!
        let later = engine.handle(RoutingInput::Tick, stop_t + Duration::from_secs(3));
        assert!(packet_labels(&later).is_empty());
        assert!(!has_ensure_a2dp(&later));
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));
    }

    #[test]
    fn test_auto_toggles_disabled_vs_manual_override() {
        let (mut engine, t0) = make_engine();
        engine.handle(RoutingInput::SetAutoSwitch(false), t0);
        engine.handle(RoutingInput::SetAutoReturn(false), t0);

        // Peer plays and stops -> auto-return disabled, should not claim.
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::Media,
            }),
            t0,
        );
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::None,
            }),
            t0 + Duration::from_secs(1),
        );
        engine.handle(
            RoutingInput::WindowsAudioChanged { active: true },
            t0 + Duration::from_secs(2),
        );
        let after = engine.handle(RoutingInput::Tick, t0 + Duration::from_secs(10));
        assert!(packet_labels(&after).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));

        // ManualClaim still works regardless of auto toggles.
        let claim = engine.handle(RoutingInput::ManualClaim, t0 + Duration::from_secs(11));
        assert_eq!(packet_labels(&claim).len(), 3);
        assert!(has_ensure_a2dp(&claim));
        assert_eq!(engine.state().owner, ActiveOwner::Windows);

        // ManualRelease still works regardless of auto toggles.
        let release = engine.handle(RoutingInput::ManualRelease, t0 + Duration::from_secs(12));
        assert_eq!(packet_labels(&release).len(), 3);
        assert_eq!(engine.state().owner, ActiveOwner::Idle);
    }

    #[test]
    fn test_periodic_idle_heartbeat_from_peer_does_not_bounce_when_idle_or_windows() {
        let (mut engine, t0) = make_engine();
        engine.handle(RoutingInput::ManualRelease, t0);
        assert_eq!(engine.state().owner, ActiveOwner::Idle);

        engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: Some("Unknown".to_string()),
                host_streaming: Some(false),
                audio_category: Some(100),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            }),
            t0 + Duration::from_secs(1),
        );
        let later = engine.handle(RoutingInput::Tick, t0 + Duration::from_secs(5));
        assert!(packet_labels(&later).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Idle);
    }

    #[test]
    fn test_ios_teardown_streaming_true_cat_100_does_not_trigger_takeover() {
        let (mut engine, t0) = make_engine();
        engine.handle(RoutingInput::WindowsAudioChanged { active: true }, t0);
        engine.handle(RoutingInput::ManualClaim, t0);
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
        assert_eq!(engine.state().owns_connection, Some(true));

        let actions = engine.handle(
            RoutingInput::AapEvent(AapEvent::SmartRoutingMessage {
                sender_mac: IPHONE_MAC,
                playing_app: Some("Unknown".to_string()),
                host_streaming: Some(true),
                audio_category: Some(100),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            }),
            t0 + Duration::from_secs(1),
        );
        assert!(packet_labels(&actions).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
        assert_eq!(engine.state().owns_connection, Some(true));
    }

    #[test]
    fn test_disconnected_windows_audio_reconnects_and_hijacks_macbook() {
        let cfg = RoutingConfig::new(Some(WINDOWS_MAC), "Windows");
        let mut engine = RoutingEngine::new(cfg);
        let t0 = Instant::now();
        assert!(!engine.state().connected);

        // Windows audio starts while disconnected (MacBook owns the AirPods).
        let start = engine.handle(RoutingInput::WindowsAudioChanged { active: true }, t0);
        assert!(!has_request_reconnect(&start));

        // Before 400ms debounce: nothing yet.
        let before = engine.handle(RoutingInput::Tick, t0 + Duration::from_millis(399));
        assert!(!has_request_reconnect(&before));
        assert!(engine.state().pending_claim_on_connect.is_none());

        // At 400ms: emits RequestReconnect and arms pending_claim_on_connect.
        let at_debounce = engine.handle(RoutingInput::Tick, t0 + Duration::from_millis(400));
        assert!(has_request_reconnect(&at_debounce));
        assert!(engine.state().pending_claim_on_connect.is_some());

        // L2CAP connects -> waits briefly for 0x2E ConnectedDevices.
        let conn_t = t0 + Duration::from_millis(900);
        let on_conn = engine.handle(RoutingInput::TransportConnected, conn_t);
        assert!(packet_labels(&on_conn).is_empty());
        assert!(engine.state().pending_claim_on_connect.is_some());

        // 0x2E arrives reporting MacBook active -> immediately claims & hijacks MacBook!
        let claim = engine.handle(
            RoutingInput::AapEvent(AapEvent::ConnectedDevices(vec![
                ConnectedDevice {
                    mac: SLEEPING_MAC,
                    info1: 0x01,
                    info2: 0x01,
                },
                ConnectedDevice {
                    mac: WINDOWS_MAC,
                    info1: 0x02,
                    info2: 0x06,
                },
            ])),
            conn_t + Duration::from_millis(100),
        );
        let labels = packet_labels(&claim);
        assert_eq!(labels.len(), 3);
        assert!(labels[0].contains("OWNS_CONNECTION=1"));
        assert!(labels[1].contains("MediaInfo(YES, 301)"));
        assert!(labels[1].contains("AA:BB:CC:DD:EE:01"));
        assert!(labels[2].contains("Hijackv2"));
        assert!(labels[2].contains("AA:BB:CC:DD:EE:01"));
        assert!(has_ensure_a2dp(&claim));
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
        assert!(engine.state().pending_claim_on_connect.is_none());
    }

    #[test]
    fn test_disconnected_manual_claim_requests_reconnect_and_claims_on_connect() {
        let cfg = RoutingConfig::new(Some(WINDOWS_MAC), "Windows");
        let mut engine = RoutingEngine::new(cfg);
        let t0 = Instant::now();

        let actions = engine.handle(RoutingInput::ManualClaim, t0);
        assert!(has_request_reconnect(&actions));
        assert!(engine.state().pending_claim_on_connect.is_some());

        // Connect without receiving 0x2E -> 800ms fallback tick triggers claim.
        let conn_t = t0 + Duration::from_secs(1);
        let on_conn = engine.handle(RoutingInput::TransportConnected, conn_t);
        assert!(packet_labels(&on_conn).is_empty());

        let before = engine.handle(RoutingInput::Tick, conn_t + Duration::from_millis(799));
        assert!(packet_labels(&before).is_empty());

        let fallback = engine.handle(RoutingInput::Tick, conn_t + Duration::from_millis(800));
        let labels = packet_labels(&fallback);
        assert_eq!(labels.len(), 1);
        assert!(labels[0].contains("OWNS_CONNECTION=1"));
        assert!(has_ensure_a2dp(&fallback));
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
        assert!(engine.state().pending_claim_on_connect.is_none());
    }

    #[test]
    fn test_a2dp_endpoint_appears_while_disconnected_requests_passive_reconnect() {
        let cfg = RoutingConfig::new(Some(WINDOWS_MAC), "Windows");
        let mut engine = RoutingEngine::new(cfg);
        let t0 = Instant::now();

        let appear = engine.handle(RoutingInput::A2dpEndpointChanged { present: true }, t0);
        assert!(has_request_reconnect(&appear));
        assert!(engine.state().airpods_a2dp_present);
        assert!(engine.state().pending_claim_on_connect.is_none());

        // Duplicate present=true does not re-emit RequestReconnect.
        let dup = engine.handle(
            RoutingInput::A2dpEndpointChanged { present: true },
            t0 + Duration::from_millis(200),
        );
        assert!(!has_request_reconnect(&dup));

        // When transport connects + 0x2E arrives, it must NOT claim (passive only).
        let on_conn = engine.handle(
            RoutingInput::TransportConnected,
            t0 + Duration::from_millis(500),
        );
        assert!(packet_labels(&on_conn).is_empty());
        let on_devs = engine.handle(
            RoutingInput::AapEvent(AapEvent::ConnectedDevices(vec![ConnectedDevice {
                mac: IPHONE_MAC,
                info1: 0x01,
                info2: 0x01,
            }])),
            t0 + Duration::from_millis(600),
        );
        assert!(packet_labels(&on_devs).is_empty());
        assert!(!has_ensure_a2dp(&on_devs));
        assert_eq!(engine.state().owner, ActiveOwner::Unknown);
    }

    #[test]
    fn test_a2dp_endpoint_disappears_cancels_pending_auto_return() {
        let (mut engine, t0) = make_engine();
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::Media,
            }),
            t0,
        );
        let stop_t = t0 + Duration::from_secs(2);
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::None,
            }),
            stop_t,
        );
        assert!(engine.state().pending_auto_return_at.is_some());

        // MacBook takes over -> Windows A2DP endpoint disappears.
        engine.handle(
            RoutingInput::A2dpEndpointChanged { present: false },
            stop_t + Duration::from_millis(500),
        );
        assert!(!engine.state().airpods_a2dp_present);
        assert!(engine.state().pending_auto_return_at.is_none());

        let later = engine.handle(RoutingInput::Tick, stop_t + Duration::from_secs(5));
        assert!(packet_labels(&later).is_empty());
        assert!(!has_ensure_a2dp(&later));
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));
    }

    #[test]
    fn test_new_peer_active_in_2e_cancels_pending_auto_return() {
        let (mut engine, t0) = make_engine();
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::Media,
            }),
            t0,
        );
        let stop_t = t0 + Duration::from_secs(2);
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::None,
            }),
            stop_t,
        );
        assert!(engine.state().pending_auto_return_at.is_some());

        // MacBook transitions from sleeping (info1=0x00) to active (info1=0x01) in 0x2E.
        engine.handle(
            RoutingInput::AapEvent(AapEvent::ConnectedDevices(vec![
                ConnectedDevice {
                    mac: SLEEPING_MAC,
                    info1: 0x01,
                    info2: 0x01,
                },
                ConnectedDevice {
                    mac: IPHONE_MAC,
                    info1: 0x01,
                    info2: 0x01,
                },
                ConnectedDevice {
                    mac: WINDOWS_MAC,
                    info1: 0x02,
                    info2: 0x06,
                },
            ])),
            stop_t + Duration::from_millis(500),
        );
        assert!(engine.state().pending_auto_return_at.is_none());

        let later = engine.handle(RoutingInput::Tick, stop_t + Duration::from_secs(5));
        assert!(packet_labels(&later).is_empty());
        assert!(!has_ensure_a2dp(&later));
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));
    }

    #[test]
    fn test_auto_return_while_windows_silent_schedules_idle_release() {
        let (mut engine, t0) = make_engine();
        assert!(!engine.state().windows_audio_active);

        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::Media,
            }),
            t0,
        );
        let stop_t = t0 + Duration::from_secs(3);
        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::None,
            }),
            stop_t,
        );

        // At +1800ms: auto-return claims to Windows and schedules idle release at +2000ms.
        let claim_t = stop_t + DEFAULT_PEER_STOP_GRACE;
        let claim = engine.handle(RoutingInput::Tick, claim_t);
        assert_eq!(packet_labels(&claim).len(), 3);
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
        assert!(engine.state().pending_windows_release_at.is_some());

        // Just before 2000ms: still Windows.
        let before = engine.handle(
            RoutingInput::Tick,
            claim_t + DEFAULT_WINDOWS_STOP_DEBOUNCE - Duration::from_millis(1),
        );
        assert!(packet_labels(&before).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Windows);

        // At 2000ms: emits MediaInfo(NO, 100) + NearbyScore + OWNS_CONNECTION=0 so peers can auto-switch!
        let release = engine.handle(
            RoutingInput::Tick,
            claim_t + DEFAULT_WINDOWS_STOP_DEBOUNCE,
        );
        let labels = packet_labels(&release);
        assert_eq!(labels.len(), 3);
        assert!(labels[0].contains("MediaInfo(NO, 100)"));
        assert!(labels[1].contains("NearbyScore"));
        assert!(labels[2].contains("OWNS_CONNECTION=0"));
        assert_eq!(engine.state().owner, ActiveOwner::Idle);
        assert_eq!(engine.state().owns_connection, Some(false));
    }

    #[test]
    fn test_ignore_windows_notifications_blocks_switch_when_enabled() {
        let (mut engine, t0) = make_engine();
        assert!(engine.config().ignore_windows_notifications);

        engine.handle(
            RoutingInput::AapEvent(AapEvent::AudioSourceChanged {
                mac: IPHONE_MAC,
                source_type: AudioSourceType::Media,
            }),
            t0,
        );
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));

        // Windows gets a notification sound -> ignored.
        engine.handle(
            RoutingInput::WindowsAudioActivity {
                active: true,
                is_notification: true,
            },
            t0 + Duration::from_secs(1),
        );
        let after_ignored = engine.handle(RoutingInput::Tick, t0 + Duration::from_secs(2));
        assert!(packet_labels(&after_ignored).is_empty());
        assert_eq!(engine.state().owner, ActiveOwner::Peer(IPHONE_MAC));

        // Reset audio idle, disable ignoring notifications -> notification DOES claim.
        engine.handle(
            RoutingInput::WindowsAudioActivity {
                active: false,
                is_notification: false,
            },
            t0 + Duration::from_secs(3),
        );
        engine.handle(
            RoutingInput::SetIgnoreWindowsNotifications(false),
            t0 + Duration::from_secs(3),
        );
        engine.handle(
            RoutingInput::WindowsAudioActivity {
                active: true,
                is_notification: true,
            },
            t0 + Duration::from_secs(4),
        );
        let after_allowed = engine.handle(
            RoutingInput::Tick,
            t0 + Duration::from_secs(4) + Duration::from_millis(400),
        );
        assert_eq!(packet_labels(&after_allowed).len(), 3);
        assert_eq!(engine.state().owner, ActiveOwner::Windows);
    }

    #[test]
    fn test_ignore_windows_notifications_blocks_reconnect_but_allows_real_media() {
        let cfg = RoutingConfig::new(Some(WINDOWS_MAC), "Windows");
        let mut engine = RoutingEngine::new(cfg);
        let t0 = Instant::now();

        engine.handle(
            RoutingInput::WindowsAudioActivity {
                active: true,
                is_notification: true,
            },
            t0,
        );
        let after_notif = engine.handle(RoutingInput::Tick, t0 + Duration::from_secs(2));
        assert!(!has_request_reconnect(&after_notif));

        engine.handle(
            RoutingInput::WindowsAudioActivity {
                active: false,
                is_notification: false,
            },
            t0 + Duration::from_secs(3),
        );
        engine.handle(
            RoutingInput::WindowsAudioActivity {
                active: true,
                is_notification: false,
            },
            t0 + Duration::from_secs(4),
        );
        let after_media = engine.handle(
            RoutingInput::Tick,
            t0 + Duration::from_secs(4) + Duration::from_millis(400),
        );
        assert!(has_request_reconnect(&after_media));
    }
}
