//! Interactive AirBridge Phase 3 L2CAP PSM 0x1001 & Smart Routing CLI probe.
//!
//! Preserves interactive testing commands (`claim [MAC]`, `release [MAC]`,
//! `owns0`, `owns1`, `status`, `quit`) and raw `0x2E`/`0x11`/`0x0E` wire logging
//! against the shared `airbridge::aap` and `airbridge::transport` modules.

use chrono::Local;

fn ts() -> String {
    Local::now().format("%H:%M:%S%.3f").to_string()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("[{}] airbridge-probe must be run on Windows 11.", ts());
}

#[cfg(windows)]
fn main() -> windows_core::Result<()> {
    use airbridge::aap::{self, AapEvent, BatteryInfo, ConnectedDevice};
    use airbridge::transport::{self, L2capConnection, TransportEvent};
    use std::io::{self, BufRead};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Instant;

    println!("=== AirBridge Phase 3 L2CAP PSM 0x1001 & Smart Routing Probe ===");
    let local_mac = transport::get_local_bt_mac();
    let self_mac_ascii = local_mac
        .as_ref()
        .map(aap::format_mac)
        .unwrap_or_else(|| "00:00:00:00:00:00".to_string());
    println!(
        "[{}] Local Bluetooth radio MAC: {} (detected={})",
        ts(),
        self_mac_ascii,
        local_mac.is_some()
    );

    let dev_path = transport::find_interface_path()?;
    println!("[{}] Found AirBridgeL2cap device interface: {}", ts(), dev_path);

    let (tx, rx) = mpsc::channel::<TransportEvent>();
    let peers: Arc<Mutex<Vec<ConnectedDevice>>> = Arc::new(Mutex::new(Vec::new()));
    let owns_state: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let battery_state: Arc<Mutex<Option<BatteryInfo>>> = Arc::new(Mutex::new(None));
    let connected_at = Instant::now();

    let peers_rx = peers.clone();
    let owns_rx = owns_state.clone();
    let battery_rx = battery_state.clone();
    let printer_handle = std::thread::Builder::new()
        .name("airbridge-probe-rx".to_string())
        .spawn(move || {
            for ev in rx {
                match ev {
                    TransportEvent::Connected => {
                        println!(
                            "[{}] [TRANSPORT] L2CAP PSM 0x1001 OPEN! Running AACP handshake...",
                            ts()
                        );
                    }
                    TransportEvent::Disconnected(reason) => {
                        let elapsed = connected_at.elapsed().as_secs_f32();
                        println!(
                            "[{}] [RX-CLOSED] L2CAP channel closed after {:.1}s ({})",
                            ts(),
                            elapsed,
                            reason
                        );
                    }
                    TransportEvent::Packet { raw, event } => {
                        if raw.len() >= 6
                            && raw[0..4] == aap::AAP_HEADER
                            && matches!(
                                raw[4],
                                aap::OPCODE_CONNECTED_DEVICES
                                    | aap::OPCODE_SMART_ROUTING_RESP
                                    | aap::OPCODE_AUDIO_SOURCE
                            )
                        {
                            let op = raw[4];
                            let payload = &raw[6..];
                            println!(
                                "[{}] [RX-DBG] OPCODE=0x{:02X} ({}B raw): {}",
                                ts(),
                                op,
                                payload.len(),
                                aap::to_hex(payload)
                            );
                            if op == aap::OPCODE_SMART_ROUTING_RESP {
                                let ascii: String = payload
                                    .iter()
                                    .map(|&b| {
                                        if b.is_ascii_graphic() || b == b' ' {
                                            b as char
                                        } else {
                                            '.'
                                        }
                                    })
                                    .collect();
                                println!("[{}] [RX-DBG] 0x11 ASCII: {}", ts(), ascii);
                            }
                        }

                        match event {
                            Some(AapEvent::HandshakeAck) => {
                                println!("[{}] [RX] HANDSHAKE_ACK", ts());
                            }
                            Some(AapEvent::Battery(info)) => {
                                let summary = info.format_summary();
                                if let Ok(mut guard) = battery_rx.lock() {
                                    *guard = Some(info);
                                }
                                println!("[{}] [RX] BATTERY -> {}", ts(), summary);
                            }
                            Some(AapEvent::OwnershipChanged { owns }) => {
                                if let Ok(mut guard) = owns_rx.lock() {
                                    *guard = Some(owns);
                                }
                                println!("[{}] [RX] OWNS_CONNECTION -> {}", ts(), owns);
                            }
                            Some(AapEvent::AudioSourceChanged { mac, source_type }) => {
                                println!(
                                    "[{}] [RX] AUDIO_SOURCE -> mac={} type={:?}",
                                    ts(),
                                    aap::format_mac(&mac),
                                    source_type
                                );
                            }
                            Some(AapEvent::ConnectedDevices(devs)) => {
                                let summary: Vec<String> = devs
                                    .iter()
                                    .map(|d| {
                                        let state = if d.is_connected() { "active" } else { "asleep" };
                                        format!(
                                            "{}({:02X},{:02X}:{})",
                                            aap::format_mac(&d.mac),
                                            d.info1,
                                            d.info2,
                                            state
                                        )
                                    })
                                    .collect();
                                if let Ok(mut guard) = peers_rx.lock() {
                                    *guard = devs;
                                }
                                println!(
                                    "[{}] [RX] CONNECTED_DEVICES -> [{}]",
                                    ts(),
                                    summary.join(", ")
                                );
                            }
                            Some(AapEvent::SmartRoutingMessage {
                                sender_mac,
                                playing_app,
                                host_streaming,
                                audio_category,
                                set_ownership_to_false,
                                reverse_banner_tapped,
                            }) => {
                                println!(
                                    "[{}] [RX] SMART_ROUTING from {} | app={:?} streaming={:?} cat={:?} setOwnFalse={} revBanner={}",
                                    ts(),
                                    aap::format_mac(&sender_mac),
                                    playing_app,
                                    host_streaming,
                                    audio_category,
                                    set_ownership_to_false,
                                    reverse_banner_tapped
                                );
                            }
                            Some(AapEvent::Unknown { opcode, payload }) => {
                                println!(
                                    "[{}] [RX] OPCODE=0x{:02X} ({}B): {}",
                                    ts(),
                                    opcode,
                                    payload.len(),
                                    aap::to_hex(&payload)
                                );
                            }
                            None => {
                                println!(
                                    "[{}] [RX-RAW] ({}B): {}",
                                    ts(),
                                    raw.len(),
                                    aap::to_hex(&raw)
                                );
                            }
                        }
                    }
                }
            }
        })
        .expect("failed to spawn probe printer thread");

    let conn = L2capConnection::connect(tx)?;
    println!(
        "[{}] Handshake complete (acked={}).\n",
        ts(),
        conn.handshake_acked()
    );
    println!(
        "Commands: 'claim [MAC]' | 'release [MAC]' | 'owns0' | 'owns1' | 'status' | 'quit'\n"
    );

    let send_pkt = |label: &str, bytes: &[u8]| match conn.send(bytes) {
        Ok(written) => {
            println!(
                "[{}] [TX] {} ({}B): {}",
                ts(),
                label,
                written,
                aap::to_hex(bytes)
            );
        }
        Err(e) => {
            eprintln!("[{}] [TX-ERR] {}: {:?}", ts(), label, e);
        }
    };

    let resolve_targets = |arg: Option<&str>| -> Option<Vec<[u8; 6]>> {
        if let Some(mac_str) = arg {
            match aap::parse_mac(mac_str) {
                Some(m) => Some(vec![m]),
                None => {
                    println!("Invalid MAC '{}'. Expected XX:XX:XX:XX:XX:XX", mac_str);
                    None
                }
            }
        } else {
            let list = peers.lock().unwrap_or_else(|e| e.into_inner());
            let active: Vec<[u8; 6]> = list
                .iter()
                .filter(|d| d.is_connected() && local_mac != Some(d.mac))
                .map(|d| d.mac)
                .collect();
            Some(active)
        }
    };

    let stdin = io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let mut parts = line.trim().split_whitespace();
        let Some(cmd) = parts.next() else {
            continue;
        };
        let arg = parts.next();

        match cmd {
            "claim" => {
                let Some(targets) = resolve_targets(arg) else {
                    continue;
                };
                send_pkt("OWNS_CONNECTION=1", &aap::build_owns_connection_packet(true));
                for mac in targets {
                    let info = aap::build_smart_routing_media_info(
                        mac,
                        &self_mac_ascii,
                        "Windows",
                        "com.airbridge.Windows",
                        true,
                        301,
                    );
                    send_pkt(
                        &format!("SMART_ROUTING MediaInfo(301) -> {}", aap::format_mac(&mac)),
                        &info,
                    );
                    let hijack = aap::build_smart_routing_hijack(mac);
                    send_pkt(
                        &format!("SMART_ROUTING Hijackv2 -> {}", aap::format_mac(&mac)),
                        &hijack,
                    );
                }
            }
            "release" => {
                let Some(targets) = resolve_targets(arg) else {
                    continue;
                };
                for mac in targets {
                    let idle = aap::build_smart_routing_media_info(
                        mac,
                        &self_mac_ascii,
                        "Windows",
                        "com.airbridge.Windows",
                        false,
                        100,
                    );
                    send_pkt(
                        &format!(
                            "SMART_ROUTING MediaInfo(idle=100) -> {}",
                            aap::format_mac(&mac)
                        ),
                        &idle,
                    );
                    let score = aap::build_smart_routing_nearby_score(
                        mac,
                        &self_mac_ascii,
                        "Windows",
                        10,
                        0,
                    );
                    send_pkt(
                        &format!("SMART_ROUTING NearbyScore(0) -> {}", aap::format_mac(&mac)),
                        &score,
                    );
                }
                send_pkt("OWNS_CONNECTION=0", &aap::build_owns_connection_packet(false));
            }
            "owns0" => {
                send_pkt("OWNS_CONNECTION=0", &aap::build_owns_connection_packet(false));
            }
            "owns1" => {
                send_pkt("OWNS_CONNECTION=1", &aap::build_owns_connection_packet(true));
            }
            "status" => {
                let list = peers.lock().unwrap_or_else(|e| e.into_inner());
                let macs: Vec<String> = list
                    .iter()
                    .map(|d| {
                        format!(
                            "{}({})",
                            aap::format_mac(&d.mac),
                            if d.is_connected() { "active" } else { "asleep" }
                        )
                    })
                    .collect();
                let bat = battery_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|b| b.format_summary())
                    .unwrap_or_else(|| "L -- | R -- | Case --".to_string());
                println!(
                    "[{}] [STATUS] connected={} acked={} uptime={:.1}s | owns={:?} | battery=[{}] | peers=[{}]",
                    ts(),
                    conn.is_connected(),
                    conn.handshake_acked(),
                    connected_at.elapsed().as_secs_f32(),
                    *owns_state.lock().unwrap_or_else(|e| e.into_inner()),
                    bat,
                    macs.join(", ")
                );
            }
            "quit" | "exit" => break,
            other => println!(
                "Unknown command '{}'. Use: claim [MAC] | release [MAC] | owns0 | owns1 | status | quit",
                other
            ),
        }
    }

    conn.shutdown();
    drop(conn);
    let _ = printer_handle.join();
    Ok(())
}
