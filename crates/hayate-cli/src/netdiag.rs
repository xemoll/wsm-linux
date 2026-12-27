//! Local network & Hayate service port diagnostics (`wsm-linux netdiag`).
//!
//! Pure local inspection of `/proc/net/dev`, `/proc/net/tcp`, and `ip route`
//! to verify whether Hayate's SSH (`:2222`), VNC (`:5900`), WebDAV (`:8080`),
//! and Transfer (`:8088`) ports are listening and whether traffic passes through
//! a VPN/tunnel interface.

use std::collections::BTreeSet;
use std::fs;
use std::process::Command;

use anyhow::Result;
use hayate_proto::config::Config;
use serde_json::{json, Value};

use super::diagnostics::{is_tunnel_interface, parse_route_device};
use super::{util, Ctx};

/// Counters parsed from one row of `/proc/net/dev`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetIfaceStats {
    pub name: String,
    pub rx_bytes: u64,
    pub rx_errors: u64,
    pub rx_dropped: u64,
    pub tx_bytes: u64,
    pub tx_errors: u64,
    pub tx_dropped: u64,
    pub is_tunnel: bool,
}

/// One expected local TCP service port check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortCheck {
    pub label: &'static str,
    pub port: u16,
    pub listening: bool,
}

/// Parse `/proc/net/dev` into structured interface counters.
pub fn parse_proc_net_dev(text: &str) -> Vec<NetIfaceStats> {
    let mut out = Vec::new();
    for line in text.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        let name = iface.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let cols: Vec<u64> = rest
            .split_whitespace()
            .filter_map(|t| t.parse::<u64>().ok())
            .collect();
        if cols.len() < 12 {
            continue;
        }
        let is_tunnel = is_tunnel_interface(&name);
        out.push(NetIfaceStats {
            name,
            rx_bytes: cols[0],
            rx_errors: cols[2],
            rx_dropped: cols[3],
            tx_bytes: cols[8],
            tx_errors: cols[10],
            tx_dropped: cols[11],
            is_tunnel,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Parse all listening TCP port numbers (state `0A`) from `/proc/net/tcp` or `/proc/net/tcp6`.
pub fn parse_listening_tcp_ports(text: &str) -> BTreeSet<u16> {
    let mut ports = BTreeSet::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        // State 0A == TCP_LISTEN
        if cols[3] != "0A" {
            continue;
        }
        if let Some((_addr, port_hex)) = cols[1].rsplit_once(':') {
            if let Ok(port) = u16::from_str_radix(port_hex, 16) {
                ports.insert(port);
            }
        }
    }
    ports
}

/// Collect listening TCP ports from both IPv4 and IPv6 `/proc/net` tables.
pub fn scan_listening_ports() -> BTreeSet<u16> {
    let mut ports = BTreeSet::new();
    if let Ok(v4) = fs::read_to_string("/proc/net/tcp") {
        ports.extend(parse_listening_tcp_ports(&v4));
    }
    if let Ok(v6) = fs::read_to_string("/proc/net/tcp6") {
        ports.extend(parse_listening_tcp_ports(&v6));
    }
    ports
}

/// Check Hayate's four standard service ports against `listening`.
pub fn check_hayate_ports(cfg: &Config, listening: &BTreeSet<u16>) -> Vec<PortCheck> {
    let vnc_port = cfg
        .vnc
        .rsplit_once(':')
        .and_then(|(_, d)| d.parse::<u16>().ok())
        .and_then(|d| 5900u16.checked_add(d))
        .unwrap_or(5900);
    vec![
        PortCheck {
            label: "SSH hostfwd",
            port: cfg.ssh_port,
            listening: listening.contains(&cfg.ssh_port),
        },
        PortCheck {
            label: "VNC display",
            port: vnc_port,
            listening: listening.contains(&vnc_port),
        },
        PortCheck {
            label: "WebDAV share",
            port: cfg.share.port,
            listening: listening.contains(&cfg.share.port),
        },
        PortCheck {
            label: "Transfer port",
            port: cfg.share.transfer_port,
            listening: listening.contains(&cfg.share.transfer_port),
        },
    ]
}

fn default_route_dev() -> Option<String> {
    let out = Command::new("ip")
        .args(["route", "get", "1.1.1.1"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_route_device(&text)
}

/// CLI handler for `wsm-linux netdiag`.
pub fn cmd_netdiag(ctx: &Ctx, cfg: &Config) -> Result<i32> {
    let ifaces = fs::read_to_string("/proc/net/dev")
        .map(|t| parse_proc_net_dev(&t))
        .unwrap_or_default();
    let listening = scan_listening_ports();
    let ports = check_hayate_ports(cfg, &listening);
    let route_dev = default_route_dev();
    let route_is_vpn = route_dev
        .as_deref()
        .map(is_tunnel_interface)
        .unwrap_or(false);

    if ctx.json {
        let iface_json: Vec<Value> = ifaces
            .iter()
            .map(|i| {
                json!({
                    "name": i.name,
                    "rx_bytes": i.rx_bytes,
                    "tx_bytes": i.tx_bytes,
                    "rx_errors": i.rx_errors,
                    "tx_errors": i.tx_errors,
                    "rx_dropped": i.rx_dropped,
                    "tx_dropped": i.tx_dropped,
                    "is_tunnel": i.is_tunnel,
                })
            })
            .collect();
        let port_json: Vec<Value> = ports
            .iter()
            .map(|p| {
                json!({
                    "label": p.label,
                    "port": p.port,
                    "listening": p.listening,
                })
            })
            .collect();
        util::print_json(&json!({
            "default_route_dev": route_dev,
            "route_is_vpn": route_is_vpn,
            "ports": port_json,
            "interfaces": iface_json,
        }))?;
        return Ok(0);
    }

    println!("wsm-linux netdiag — local ports & network diagnostics");
    match &route_dev {
        Some(dev) if route_is_vpn => println!(
            "  [WARN] default route: {dev} (VPN/tunnel — bypass *.apple.com & swcdn.apple.com for faster macOS install)"
        ),
        Some(dev) => println!("  [ OK ] default route: {dev} (direct)"),
        None => println!("  [INFO] default route: unknown"),
    }

    println!("\nservice ports:");
    for p in &ports {
        let badge = if p.listening { "[ UP ]" } else { "[DOWN]" };
        println!("  {badge} {:<15} 127.0.0.1:{}", p.label, p.port);
    }

    println!("\ninterfaces:");
    for i in &ifaces {
        if i.rx_bytes == 0 && i.tx_bytes == 0 && i.name != "lo" {
            continue;
        }
        let kind = if i.is_tunnel { " (tunnel)" } else { "" };
        println!(
            "  {:<12} rx={} tx={} err={}/{} drop={}/{}{kind}",
            i.name,
            util::human_bytes(i.rx_bytes),
            util::human_bytes(i.tx_bytes),
            i.rx_errors,
            i.tx_errors,
            i.rx_dropped,
            i.tx_dropped
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_net_dev_counters() {
        let sample = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 10 0 1 0 0 0 0 2000 20 0 2 0 0 0 0
happ-xray: 50000 100 3 4 0 0 0 0 60000 120 5 6 0 0 0 0
";
        let ifaces = parse_proc_net_dev(sample);
        assert_eq!(ifaces.len(), 2);
        assert_eq!(ifaces[0].name, "happ-xray");
        assert!(ifaces[0].is_tunnel);
        assert_eq!(ifaces[0].rx_bytes, 50000);
        assert_eq!(ifaces[0].tx_bytes, 60000);
        assert_eq!(ifaces[0].rx_errors, 3);
        assert_eq!(ifaces[0].tx_dropped, 6);
        assert_eq!(ifaces[1].name, "lo");
        assert!(!ifaces[1].is_tunnel);
    }

    #[test]
    fn parses_listening_tcp_ports_from_proc() {
        let sample = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:1F98 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1234
   1: 0100007F:08AE 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1235
   2: 0100007F:170C 0100007F:ABCD 01 00000000:00000000 00:00000000 00000000  1000        0 1236
";
        let ports = parse_listening_tcp_ports(sample);
        assert!(ports.contains(&8088)); // 0x1F98
        assert!(ports.contains(&2222)); // 0x08AE
        assert!(!ports.contains(&5900)); // state 01 != 0A
    }

    #[test]
    fn checks_hayate_service_ports() {
        let mut listening = BTreeSet::new();
        listening.insert(2222);
        listening.insert(5900);
        listening.insert(8088);
        let checks = check_hayate_ports(&Config::default(), &listening);
        assert_eq!(checks.len(), 4);
        assert!(checks[0].listening);
        assert!(checks[1].listening);
        assert!(!checks[2].listening);
        assert!(checks[3].listening);
    }
}
