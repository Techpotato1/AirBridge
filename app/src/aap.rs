//! Clean-room Apple Accessory Protocol (AACP) & OPACK framing core for AirBridge Phase 3.

pub const AAP_HEADER: [u8; 4] = [0x04, 0x00, 0x04, 0x00];

pub const OPCODE_BATTERY: u8 = 0x04;
pub const OPCODE_CONTROL_COMMAND: u8 = 0x09;
pub const OPCODE_AUDIO_SOURCE: u8 = 0x0E;
pub const OPCODE_REQUEST_NOTIFICATIONS: u8 = 0x0F;
pub const OPCODE_SMART_ROUTING: u8 = 0x10;
pub const OPCODE_SMART_ROUTING_RESP: u8 = 0x11;
pub const OPCODE_INIT_29: u8 = 0x29;
pub const OPCODE_CONNECTED_DEVICES: u8 = 0x2E;
pub const OPCODE_SET_FEATURE_FLAGS: u8 = 0x4D;

pub const CTRL_OWNS_CONNECTION: u8 = 0x06;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSourceType {
    None = 0x00,
    Call = 0x01,
    Media = 0x02,
    Unknown = 0xFF,
}

impl From<u8> for AudioSourceType {
    fn from(v: u8) -> Self {
        match v {
            0x00 => Self::None,
            0x01 => Self::Call,
            0x02 => Self::Media,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryComponentKind {
    Single,
    Right,
    Left,
    Case,
    Unknown(u8),
}

impl From<u8> for BatteryComponentKind {
    fn from(v: u8) -> Self {
        match v {
            0x01 => Self::Single,
            0x02 => Self::Right,
            0x04 => Self::Left,
            0x08 => Self::Case,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatteryStatus {
    Charging,
    Discharging,
    Disconnected,
    Unknown(u8),
}

impl From<u8> for BatteryStatus {
    fn from(v: u8) -> Self {
        match v {
            0x01 => Self::Charging,
            0x02 => Self::Discharging,
            0x04 => Self::Disconnected,
            other => Self::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatteryComponent {
    pub kind: BatteryComponentKind,
    /// Battery percentage (0..=100) when available; `None` if disconnected or invalid (e.g. 0xFF).
    pub level: Option<u8>,
    pub status: BatteryStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BatteryInfo {
    pub left: Option<BatteryComponent>,
    pub right: Option<BatteryComponent>,
    pub case: Option<BatteryComponent>,
    pub components: Vec<BatteryComponent>,
}

impl BatteryInfo {
    /// Formats a compact human-readable battery summary, e.g. `L 63% | R 63% | Case --`.
    pub fn format_summary(&self) -> String {
        fn fmt_comp(c: Option<BatteryComponent>) -> String {
            match c {
                Some(comp) => match comp.level {
                    Some(pct) if comp.status == BatteryStatus::Charging => format!("{}%+", pct),
                    Some(pct) => format!("{}%", pct),
                    None => "--".to_string(),
                },
                None => "--".to_string(),
            }
        }
        format!(
            "L {} | R {} | Case {}",
            fmt_comp(self.left),
            fmt_comp(self.right),
            fmt_comp(self.case)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedDevice {
    pub mac: [u8; 6],
    pub info1: u8,
    pub info2: u8,
}

impl ConnectedDevice {
    /// Returns `true` when this device is actively connected (non-zero `info1`).
    /// Sleeping/disconnected peers report `info1 == 0x00`.
    pub fn is_connected(&self) -> bool {
        self.info1 != 0x00
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AapEvent {
    HandshakeAck,
    Battery(BatteryInfo),
    OwnershipChanged {
        owns: bool,
    },
    AudioSourceChanged {
        mac: [u8; 6],
        source_type: AudioSourceType,
    },
    ConnectedDevices(Vec<ConnectedDevice>),
    SmartRoutingMessage {
        sender_mac: [u8; 6],
        playing_app: Option<String>,
        host_streaming: Option<bool>,
        audio_category: Option<u16>,
        set_ownership_to_false: bool,
        reverse_banner_tapped: bool,
    },
    Unknown {
        opcode: u8,
        payload: Vec<u8>,
    },
}

/// 16-byte AACP handshake (sent raw without `04 00 04 00` header).
pub fn build_handshake_packet() -> [u8; 16] {
    [
        0x00, 0x00, 0x04, 0x00, 0x01, 0x00, 0x02, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]
}

/// Feature flags packet (0x4D).
pub fn build_feature_flags_packet() -> [u8; 14] {
    [
        0x04, 0x00, 0x04, 0x00, OPCODE_SET_FEATURE_FLAGS, 0x00,
        0xD7, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    ]
}

/// Request all notifications (0x0F).
pub fn build_request_notifications_packet() -> [u8; 10] {
    [
        0x04, 0x00, 0x04, 0x00, OPCODE_REQUEST_NOTIFICATIONS, 0x00,
        0xFF, 0xFF, 0xFF, 0xFF,
    ]
}

/// Extended capability / EQ enable packet (0x29).
pub fn build_init_29_packet() -> [u8; 14] {
    [
        0x04, 0x00, 0x04, 0x00, OPCODE_INIT_29, 0x00,
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]
}

/// Set OWNS_CONNECTION (0x09 / 0x06): `true` = claim, `false` = release.
pub fn build_owns_connection_packet(owns: bool) -> [u8; 11] {
    [
        0x04,
        0x00,
        0x04,
        0x00,
        OPCODE_CONTROL_COMMAND,
        0x00,
        CTRL_OWNS_CONNECTION,
        if owns { 0x01 } else { 0x00 },
        0x00,
        0x00,
        0x00,
    ]
}

fn push_opack_str(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    if bytes.len() <= 32 {
        buf.push(0x40 + (bytes.len() as u8));
        buf.extend_from_slice(bytes);
    } else if bytes.len() <= u8::MAX as usize {
        buf.push(0x61);
        buf.push(bytes.len() as u8);
        buf.extend_from_slice(bytes);
    } else {
        let len = bytes.len().min(u16::MAX as usize);
        buf.push(0x62);
        buf.extend_from_slice(&(len as u16).to_le_bytes());
        buf.extend_from_slice(&bytes[..len]);
    }
}

/// Encodes an unsigned integer using canonical OPACK representation:
/// - `0..=39` -> small inline integer `0x08 + v` (`0x08..=0x2F`)
/// - `40..=255` -> `0x30 <u8>`
/// - `256..=65535` -> `0x31 <u16 LE>`
fn push_opack_uint(buf: &mut Vec<u8>, v: u16) {
    if v <= 39 {
        buf.push(0x08 + (v as u8));
    } else if v <= 0xFF {
        buf.push(0x30);
        buf.push(v as u8);
    } else {
        buf.push(0x31);
        buf.extend_from_slice(&v.to_le_bytes());
    }
}

/// Valid OPACK Smart Routing (0x10) media-state relay packet matching iOS camelCase keys.
/// Audio category 100 = idle (allows Apple hosts to reclaim); 301 = active media.
pub fn build_smart_routing_media_info(
    target_mac: [u8; 6],
    self_mac_ascii: &str,
    host_name: &str,
    playing_app: &str,
    streaming: bool,
    audio_category: u16,
) -> Vec<u8> {
    let mut opack = Vec::with_capacity(128);
    opack.push(0xE5);

    push_opack_str(&mut opack, "playingApp");
    push_opack_str(&mut opack, playing_app);

    push_opack_str(&mut opack, "hostStreamingState");
    push_opack_str(&mut opack, if streaming { "YES" } else { "NO" });

    push_opack_str(&mut opack, "btAddress");
    push_opack_str(&mut opack, self_mac_ascii);

    push_opack_str(&mut opack, "btName");
    push_opack_str(&mut opack, host_name);

    push_opack_str(&mut opack, "otherDeviceAudioCategory");
    push_opack_uint(&mut opack, audio_category);

    wrap_smart_routing_relay(target_mac, &opack)
}

/// Valid OPACK Smart Routing (0x10) nearby audio score / idle-time packet matching iOS's 5-key dict.
pub fn build_smart_routing_nearby_score(
    target_mac: [u8; 6],
    self_mac_ascii: &str,
    host_name: &str,
    idle_time: u8,
    nearby_score: u8,
) -> Vec<u8> {
    let mut opack = Vec::with_capacity(96);
    opack.push(0xE5);

    push_opack_str(&mut opack, "idleTime");
    push_opack_uint(&mut opack, idle_time as u16);

    push_opack_str(&mut opack, "newTipi");
    opack.push(0x01);

    push_opack_str(&mut opack, "btAddress");
    push_opack_str(&mut opack, self_mac_ascii);

    push_opack_str(&mut opack, "btName");
    push_opack_str(&mut opack, host_name);

    push_opack_str(&mut opack, "nearbyAudioScore");
    push_opack_uint(&mut opack, nearby_score as u16);

    wrap_smart_routing_relay(target_mac, &opack)
}

/// Valid OPACK Smart Routing (0x10) Hijackv2 request packet.
pub fn build_smart_routing_hijack(target_mac: [u8; 6]) -> Vec<u8> {
    let mut opack = Vec::with_capacity(96);
    opack.push(0xE5);

    push_opack_str(&mut opack, "localscore");
    push_opack_uint(&mut opack, 100);

    push_opack_str(&mut opack, "reason");
    push_opack_str(&mut opack, "Hijackv2");

    push_opack_str(&mut opack, "audioRoutingScore");
    push_opack_uint(&mut opack, 301);

    push_opack_str(&mut opack, "audioRoutingSetOwnershipToFalse");
    opack.push(0x01);

    push_opack_str(&mut opack, "remotescore");
    push_opack_uint(&mut opack, 0);

    wrap_smart_routing_relay(target_mac, &opack)
}

fn wrap_smart_routing_relay(target_mac: [u8; 6], opack_payload: &[u8]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(15 + opack_payload.len());
    pkt.extend_from_slice(&AAP_HEADER);
    pkt.push(OPCODE_SMART_ROUTING);
    pkt.push(0x00);
    let mut rev = target_mac;
    rev.reverse();
    pkt.extend_from_slice(&rev);
    let len = (opack_payload.len() + 1) as u16;
    pkt.extend_from_slice(&len.to_le_bytes());
    pkt.push(0x01);
    pkt.extend_from_slice(opack_payload);
    pkt
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OpackValue {
    Bool(bool),
    Uint(u64),
    Str(String),
    Other,
}

fn read_opack_value(data: &[u8], pos: &mut usize, depth: usize) -> Option<OpackValue> {
    if depth > 8 || *pos >= data.len() {
        return None;
    }
    let tag = data[*pos];
    *pos += 1;

    match tag {
        0x01 => Some(OpackValue::Bool(true)),
        0x02 => Some(OpackValue::Bool(false)),
        0x04 => Some(OpackValue::Other),
        0x08..=0x2F => Some(OpackValue::Uint((tag - 0x08) as u64)),
        0x30 => {
            if *pos + 1 > data.len() {
                return None;
            }
            let v = data[*pos] as u64;
            *pos += 1;
            Some(OpackValue::Uint(v))
        }
        0x31 => {
            if *pos + 2 > data.len() {
                return None;
            }
            let v = u16::from_le_bytes([data[*pos], data[*pos + 1]]) as u64;
            *pos += 2;
            Some(OpackValue::Uint(v))
        }
        0x32 => {
            if *pos + 4 > data.len() {
                return None;
            }
            let v = u32::from_le_bytes([
                data[*pos],
                data[*pos + 1],
                data[*pos + 2],
                data[*pos + 3],
            ]) as u64;
            *pos += 4;
            Some(OpackValue::Uint(v))
        }
        0x33 => {
            if *pos + 8 > data.len() {
                return None;
            }
            let mut b = [0u8; 8];
            b.copy_from_slice(&data[*pos..*pos + 8]);
            *pos += 8;
            Some(OpackValue::Uint(u64::from_le_bytes(b)))
        }
        0x35 => {
            if *pos + 4 > data.len() {
                return None;
            }
            *pos += 4;
            Some(OpackValue::Other)
        }
        0x36 => {
            if *pos + 8 > data.len() {
                return None;
            }
            *pos += 8;
            Some(OpackValue::Other)
        }
        0x40..=0x60 => {
            let len = (tag - 0x40) as usize;
            if *pos + len > data.len() {
                return None;
            }
            let s = String::from_utf8_lossy(&data[*pos..*pos + len]).into_owned();
            *pos += len;
            Some(OpackValue::Str(s))
        }
        0x61 => {
            if *pos + 1 > data.len() {
                return None;
            }
            let len = data[*pos] as usize;
            *pos += 1;
            if *pos + len > data.len() {
                return None;
            }
            let s = String::from_utf8_lossy(&data[*pos..*pos + len]).into_owned();
            *pos += len;
            Some(OpackValue::Str(s))
        }
        0x62 => {
            if *pos + 2 > data.len() {
                return None;
            }
            let len = u16::from_le_bytes([data[*pos], data[*pos + 1]]) as usize;
            *pos += 2;
            if *pos + len > data.len() {
                return None;
            }
            let s = String::from_utf8_lossy(&data[*pos..*pos + len]).into_owned();
            *pos += len;
            Some(OpackValue::Str(s))
        }
        0x63 => {
            if *pos + 4 > data.len() {
                return None;
            }
            let len = u32::from_le_bytes([
                data[*pos],
                data[*pos + 1],
                data[*pos + 2],
                data[*pos + 3],
            ]) as usize;
            *pos += 4;
            if *pos + len > data.len() {
                return None;
            }
            let s = String::from_utf8_lossy(&data[*pos..*pos + len]).into_owned();
            *pos += len;
            Some(OpackValue::Str(s))
        }
        0x70..=0x90 => {
            let len = (tag - 0x70) as usize;
            if *pos + len > data.len() {
                return None;
            }
            *pos += len;
            Some(OpackValue::Other)
        }
        0x91 => {
            if *pos + 1 > data.len() {
                return None;
            }
            let len = data[*pos] as usize;
            *pos += 1;
            if *pos + len > data.len() {
                return None;
            }
            *pos += len;
            Some(OpackValue::Other)
        }
        0x92 => {
            if *pos + 2 > data.len() {
                return None;
            }
            let len = u16::from_le_bytes([data[*pos], data[*pos + 1]]) as usize;
            *pos += 2;
            if *pos + len > data.len() {
                return None;
            }
            *pos += len;
            Some(OpackValue::Other)
        }
        0xD0..=0xDE => {
            let count = (tag - 0xD0) as usize;
            for _ in 0..count {
                read_opack_value(data, pos, depth + 1)?;
            }
            Some(OpackValue::Other)
        }
        0xDF => {
            while *pos < data.len() && data[*pos] != 0x03 {
                read_opack_value(data, pos, depth + 1)?;
            }
            if *pos < data.len() && data[*pos] == 0x03 {
                *pos += 1;
            }
            Some(OpackValue::Other)
        }
        0xE0..=0xEE => {
            let count = (tag - 0xE0) as usize;
            for _ in 0..count {
                read_opack_value(data, pos, depth + 1)?;
                read_opack_value(data, pos, depth + 1)?;
            }
            Some(OpackValue::Other)
        }
        0xEF => {
            while *pos < data.len() && data[*pos] != 0x03 {
                read_opack_value(data, pos, depth + 1)?;
                read_opack_value(data, pos, depth + 1)?;
            }
            if *pos < data.len() && data[*pos] == 0x03 {
                *pos += 1;
            }
            Some(OpackValue::Other)
        }
        0xA0..=0xBF => Some(OpackValue::Other),
        0xC1 => {
            if *pos + 1 > data.len() {
                return None;
            }
            *pos += 1;
            Some(OpackValue::Other)
        }
        0xC2 => {
            if *pos + 2 > data.len() {
                return None;
            }
            *pos += 2;
            Some(OpackValue::Other)
        }
        _ => None,
    }
}

fn parse_opack_dict(data: &[u8]) -> Option<Vec<(String, OpackValue)>> {
    if data.is_empty() {
        return None;
    }
    let tag = data[0];
    let mut pos = 1usize;
    let mut entries = Vec::new();

    match tag {
        0xE0..=0xEE => {
            let count = (tag - 0xE0) as usize;
            for _ in 0..count {
                let k = match read_opack_value(data, &mut pos, 1)? {
                    OpackValue::Str(s) => s,
                    _ => String::new(),
                };
                let v = read_opack_value(data, &mut pos, 1)?;
                if !k.is_empty() {
                    entries.push((k, v));
                }
            }
            Some(entries)
        }
        0xEF => {
            while pos < data.len() && data[pos] != 0x03 {
                let k = match read_opack_value(data, &mut pos, 1)? {
                    OpackValue::Str(s) => s,
                    _ => String::new(),
                };
                let v = read_opack_value(data, &mut pos, 1)?;
                if !k.is_empty() {
                    entries.push((k, v));
                }
            }
            Some(entries)
        }
        _ => None,
    }
}

fn parse_battery_packet(data: &[u8]) -> Option<BatteryInfo> {
    if data.len() < 7 {
        return None;
    }
    let count = data[6] as usize;
    let mut info = BatteryInfo::default();
    let mut off = 7;
    for _ in 0..count {
        if off + 5 > data.len() {
            break;
        }
        let kind = BatteryComponentKind::from(data[off]);
        // data[off + 1] is constant 0x01
        let raw_level = data[off + 2];
        let status = BatteryStatus::from(data[off + 3]);
        // data[off + 4] is constant 0x01
        let level = if status == BatteryStatus::Disconnected || raw_level > 100 {
            None
        } else {
            Some(raw_level)
        };
        let comp = BatteryComponent {
            kind,
            level,
            status,
        };
        match kind {
            BatteryComponentKind::Left => info.left = Some(comp),
            BatteryComponentKind::Right => info.right = Some(comp),
            BatteryComponentKind::Case => info.case = Some(comp),
            _ => {}
        }
        info.components.push(comp);
        off += 5;
    }
    Some(info)
}

fn parse_smart_routing_resp(data: &[u8]) -> AapEvent {
    let mut sender_mac = [0u8; 6];
    sender_mac.copy_from_slice(&data[6..12]);
    sender_mac.reverse();

    let mut playing_app: Option<String> = None;
    let mut host_streaming: Option<bool> = None;
    let mut audio_category: Option<u16> = None;
    let mut set_ownership_to_false = false;
    let mut set_ownership_seen = false;
    let mut reverse_banner_tapped = false;

    // Wire framing after 6B header + 6B reversed sender MAC:
    // data[12..14] = u16 LE length, data[14] = 0x01, data[15..] = OPACK dict.
    let opack_slice: Option<&[u8]> = if data.len() >= 16 {
        let declared_len = u16::from_le_bytes([data[12], data[13]]) as usize;
        let end = (14 + declared_len).min(data.len());
        if data[14] == 0x01 && end > 15 && (0xE0..=0xEF).contains(&data[15]) {
            Some(&data[15..end])
        } else {
            data[12..]
                .iter()
                .position(|&b| (0xE0..=0xEF).contains(&b))
                .map(|idx| &data[12 + idx..])
        }
    } else {
        None
    };

    if let Some(slice) = opack_slice {
        if let Some(entries) = parse_opack_dict(slice) {
            for (k, v) in entries {
                if k.eq_ignore_ascii_case("playingApp") {
                    if let OpackValue::Str(s) = v {
                        playing_app = Some(s);
                    }
                } else if k.eq_ignore_ascii_case("hostStreamingState") {
                    match v {
                        OpackValue::Str(s) => {
                            if s.eq_ignore_ascii_case("YES") || s.eq_ignore_ascii_case("true") {
                                host_streaming = Some(true);
                            } else if s.eq_ignore_ascii_case("NO")
                                || s.eq_ignore_ascii_case("false")
                            {
                                host_streaming = Some(false);
                            }
                        }
                        OpackValue::Bool(b) => host_streaming = Some(b),
                        _ => {}
                    }
                } else if k.eq_ignore_ascii_case("otherDeviceAudioCategory") {
                    if let OpackValue::Uint(n) = v {
                        audio_category = u16::try_from(n).ok();
                    }
                } else if k.eq_ignore_ascii_case("audioRoutingSetOwnershipToFalse")
                    || k.to_ascii_lowercase().contains("setownershiptofalse")
                {
                    set_ownership_seen = true;
                    match v {
                        OpackValue::Bool(b) => set_ownership_to_false = b,
                        OpackValue::Uint(n) => set_ownership_to_false = n != 0,
                        _ => {}
                    }
                } else if k.eq_ignore_ascii_case("reason") {
                    if let OpackValue::Str(s) = v {
                        if s.contains("ReverseBannerTapped") {
                            reverse_banner_tapped = true;
                        }
                    }
                }
            }
        }
    }

    // Defensive ASCII fallback for payloads whose OPACK structure failed or omitted standard keys.
    let text = String::from_utf8_lossy(&data[12..]);
    if !set_ownership_seen && text.contains("SetOwnershipToFalse") {
        set_ownership_to_false = true;
    }
    if !reverse_banner_tapped && text.contains("ReverseBannerTapped") {
        reverse_banner_tapped = true;
    }

    AapEvent::SmartRoutingMessage {
        sender_mac,
        playing_app,
        host_streaming,
        audio_category,
        set_ownership_to_false,
        reverse_banner_tapped,
    }
}

pub fn parse_aap_packet(data: &[u8]) -> Option<AapEvent> {
    if data.len() >= 4 && data[0..4] == [0x01, 0x00, 0x04, 0x00] {
        return Some(AapEvent::HandshakeAck);
    }
    if data.len() < 6 || data[0..4] != AAP_HEADER {
        return None;
    }
    let opcode = data[4];
    match opcode {
        OPCODE_BATTERY => parse_battery_packet(data).map(AapEvent::Battery),
        OPCODE_CONTROL_COMMAND if data.len() >= 8 && data[6] == CTRL_OWNS_CONNECTION => {
            Some(AapEvent::OwnershipChanged {
                owns: data[7] == 0x01,
            })
        }
        OPCODE_AUDIO_SOURCE if data.len() >= 13 => {
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&data[6..12]);
            mac.reverse();
            Some(AapEvent::AudioSourceChanged {
                mac,
                source_type: AudioSourceType::from(data[12]),
            })
        }
        OPCODE_CONNECTED_DEVICES if data.len() >= 9 => {
            // Format: header(4) + 2E 00 + flags(2) + count(1) + N * (6B big-endian MAC + info1 + info2)
            let count = data[8] as usize;
            let mut devs = Vec::with_capacity(count);
            let mut off = 9;
            for _ in 0..count {
                if off + 8 <= data.len() {
                    let mut mac = [0u8; 6];
                    mac.copy_from_slice(&data[off..off + 6]);
                    let info1 = data[off + 6];
                    let info2 = data[off + 7];
                    devs.push(ConnectedDevice { mac, info1, info2 });
                    off += 8;
                }
            }
            Some(AapEvent::ConnectedDevices(devs))
        }
        OPCODE_SMART_ROUTING_RESP if data.len() >= 12 => Some(parse_smart_routing_resp(data)),
        _ => Some(AapEvent::Unknown {
            opcode,
            payload: data[6..].to_vec(),
        }),
    }
}

pub fn format_mac(mac: &[u8; 6]) -> String {
    format!(
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let trimmed = s.trim();
    let sep = if trimmed.contains(':') { ':' } else { '-' };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() != 6 {
        return None;
    }
    let mut mac = [0u8; 6];
    for (i, p) in parts.iter().enumerate() {
        if p.len() != 2 {
            return None;
        }
        mac[i] = u8::from_str_radix(p, 16).ok()?;
    }
    Some(mac)
}

pub fn to_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{:02X}", b))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_handshake_ack_and_ownership() {
        assert_eq!(
            parse_aap_packet(&[0x01, 0x00, 0x04, 0x00, 0x00]),
            Some(AapEvent::HandshakeAck)
        );
        let claim = build_owns_connection_packet(true);
        assert_eq!(
            parse_aap_packet(&claim),
            Some(AapEvent::OwnershipChanged { owns: true })
        );
        let release = build_owns_connection_packet(false);
        assert_eq!(
            parse_aap_packet(&release),
            Some(AapEvent::OwnershipChanged { owns: false })
        );
    }

    #[test]
    fn test_format_and_parse_mac() {
        let mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];
        assert_eq!(format_mac(&mac), "AA:BB:CC:DD:EE:02");
        assert_eq!(parse_mac("AA:BB:CC:DD:EE:02"), Some(mac));
        assert_eq!(parse_mac("aa-bb-cc-dd-ee-02"), Some(mac));
        assert_eq!(parse_mac("invalid"), None);
        assert_eq!(parse_mac("AA:BB:CC:DD:EE"), None);
    }

    #[test]
    fn test_connected_devices_real_capture() {
        let pkt: [u8; 33] = [
            0x04, 0x00, 0x04, 0x00, 0x2E, 0x00, 0x01, 0x00, 0x03,
            0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01, 0x00, 0x01,
            0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02, 0x01, 0x01,
            0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x03, 0x02, 0x06,
        ];
        let parsed = parse_aap_packet(&pkt);
        let devs = vec![
            ConnectedDevice {
                mac: [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01],
                info1: 0x00,
                info2: 0x01,
            },
            ConnectedDevice {
                mac: [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02],
                info1: 0x01,
                info2: 0x01,
            },
            ConnectedDevice {
                mac: [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x03],
                info1: 0x02,
                info2: 0x06,
            },
        ];
        assert!(!devs[0].is_connected()); // Sleeping MacBook Pro
        assert!(devs[1].is_connected());  // Active iPhone peer
        assert!(devs[2].is_connected());  // Local Windows host
        assert_eq!(parsed, Some(AapEvent::ConnectedDevices(devs)));
    }

    #[test]
    fn test_battery_real_capture() {
        let pkt: [u8; 22] = [
            0x04, 0x00, 0x04, 0x00, 0x04, 0x00, 0x03,
            0x02, 0x01, 0x3F, 0x02, 0x01,
            0x04, 0x01, 0x3F, 0x02, 0x01,
            0x08, 0x01, 0x00, 0x04, 0x01,
        ];
        match parse_aap_packet(&pkt) {
            Some(AapEvent::Battery(info)) => {
                assert_eq!(info.components.len(), 3);
                assert_eq!(
                    info.right,
                    Some(BatteryComponent {
                        kind: BatteryComponentKind::Right,
                        level: Some(63),
                        status: BatteryStatus::Discharging,
                    })
                );
                assert_eq!(
                    info.left,
                    Some(BatteryComponent {
                        kind: BatteryComponentKind::Left,
                        level: Some(63),
                        status: BatteryStatus::Discharging,
                    })
                );
                assert_eq!(
                    info.case,
                    Some(BatteryComponent {
                        kind: BatteryComponentKind::Case,
                        level: None,
                        status: BatteryStatus::Disconnected,
                    })
                );
                assert_eq!(info.format_summary(), "L 63% | R 63% | Case --");
            }
            other => panic!("Expected Battery event, got {:?}", other),
        }
    }

    #[test]
    fn test_smart_routing_media_info_camel_case_and_iphone_capture() {
        let iphone_mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];
        let mut pkt = build_smart_routing_media_info(
            iphone_mac,
            "AA:BB:CC:DD:EE:02",
            "iPhone",
            "com.burbn.instagram",
            true,
            0x01C9,
        );
        // Verify exact iPhone length prefix (0x007E = 126) and camelCase keys.
        assert_eq!(&pkt[6..12], &[0x02, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA]);
        assert_eq!(&pkt[12..14], &[0x7E, 0x00]);
        assert_eq!(pkt[14], 0x01);
        assert_eq!(pkt[15], 0xE5);
        assert!(pkt.windows(11).any(|w| w == b"\x4AplayingApp"));
        assert!(pkt.windows(19).any(|w| w == b"\x52hostStreamingState"));

        // Flip opcode 0x10 -> 0x11 to verify round-trip parsing of the exact iOS wire payload.
        pkt[4] = OPCODE_SMART_ROUTING_RESP;
        assert_eq!(
            parse_aap_packet(&pkt),
            Some(AapEvent::SmartRoutingMessage {
                sender_mac: iphone_mac,
                playing_app: Some("com.burbn.instagram".to_string()),
                host_streaming: Some(true),
                audio_category: Some(0x01C9),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            })
        );
    }

    #[test]
    fn test_smart_routing_idle_capture_parsing() {
        let iphone_mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];
        let mut pkt = build_smart_routing_media_info(
            iphone_mac,
            "AA:BB:CC:DD:EE:02",
            "iPhone",
            "Unknown",
            false,
            100,
        );
        pkt[4] = OPCODE_SMART_ROUTING_RESP;
        assert_eq!(
            parse_aap_packet(&pkt),
            Some(AapEvent::SmartRoutingMessage {
                sender_mac: iphone_mac,
                playing_app: Some("Unknown".to_string()),
                host_streaming: Some(false),
                audio_category: Some(100),
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            })
        );
    }

    #[test]
    fn test_smart_routing_nearby_score_exact_iphone_capture() {
        let iphone_mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];
        let mut pkt = build_smart_routing_nearby_score(
            iphone_mac,
            "AA:BB:CC:DD:EE:02",
            "iPhone",
            8,
            14,
        );
        // Verify exact iPhone length prefix (0x0051 = 81) and small-int encodings:
        // idleTime = 8 -> 0x08 + 8 = 0x10, nearbyAudioScore = 14 -> 0x08 + 14 = 0x16.
        assert_eq!(&pkt[6..12], &[0x02, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA]);
        assert_eq!(&pkt[12..14], &[0x51, 0x00]);
        assert_eq!(pkt[14], 0x01);
        assert_eq!(pkt[15], 0xE5);
        assert!(pkt.windows(10).any(|w| w == [0x48, b'i', b'd', b'l', b'e', b'T', b'i', b'm', b'e', 0x10]));
        assert!(pkt.windows(9).any(|w| w == [0x47, b'n', b'e', b'w', b'T', b'i', b'p', b'i', 0x01]));
        assert!(pkt.windows(18).any(|w| {
            w == [
                0x50, b'n', b'e', b'a', b'r', b'b', b'y', b'A', b'u', b'd', b'i', b'o', b'S',
                b'c', b'o', b'r', b'e', 0x16,
            ]
        }));

        // Flip opcode 0x10 -> 0x11 and verify clean parsing without false takeover flags.
        pkt[4] = OPCODE_SMART_ROUTING_RESP;
        assert_eq!(
            parse_aap_packet(&pkt),
            Some(AapEvent::SmartRoutingMessage {
                sender_mac: iphone_mac,
                playing_app: None,
                host_streaming: None,
                audio_category: None,
                set_ownership_to_false: false,
                reverse_banner_tapped: false,
            })
        );
    }

    #[test]
    fn test_smart_routing_hijack_round_trip() {
        let iphone_mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];
        let mut pkt = build_smart_routing_hijack(iphone_mac);
        pkt[4] = OPCODE_SMART_ROUTING_RESP;
        assert_eq!(
            parse_aap_packet(&pkt),
            Some(AapEvent::SmartRoutingMessage {
                sender_mac: iphone_mac,
                playing_app: None,
                host_streaming: None,
                audio_category: None,
                set_ownership_to_false: true,
                reverse_banner_tapped: false,
            })
        );
    }

    #[test]
    fn test_smart_routing_reverse_banner_tapped() {
        let iphone_mac = [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02];
        let mut opack = Vec::new();
        opack.push(0xE2);
        push_opack_str(&mut opack, "reason");
        push_opack_str(&mut opack, "ReverseBannerTapped");
        push_opack_str(&mut opack, "audioRoutingSetOwnershipToFalse");
        opack.push(0x01);

        let mut pkt = wrap_smart_routing_relay(iphone_mac, &opack);
        pkt[4] = OPCODE_SMART_ROUTING_RESP;
        assert_eq!(
            parse_aap_packet(&pkt),
            Some(AapEvent::SmartRoutingMessage {
                sender_mac: iphone_mac,
                playing_app: None,
                host_streaming: None,
                audio_category: None,
                set_ownership_to_false: true,
                reverse_banner_tapped: true,
            })
        );
    }
}
