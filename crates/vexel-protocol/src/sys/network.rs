use std::collections::{HashMap, HashSet};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{cmd_result_msg, run_cmd_timeout};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub bssid: String,
    pub signal: u8,
    pub security: String,
    pub in_use: bool,
    pub saved: bool,
    pub freq_mhz: u32,
}

impl WifiNetwork {
    pub fn is_secured(&self) -> bool {
        let s = self.security.trim();
        !s.is_empty() && s != "--" && !s.eq_ignore_ascii_case("none")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetDeviceInfo {
    pub device: String,
    pub kind: String,
    pub state: String,
    pub connection: String,
    pub ip4: String,
    pub gateway: String,
    pub dns: Vec<String>,
    pub mac: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedConnection {
    pub name: String,
    pub uuid: String,
    pub kind: String,
    pub device: String,
    pub active: bool,
    pub autoconnect: bool,
    pub is_vpn: bool,
    pub ip4_method: String,
    pub ip4_addr: String,
    pub ip4_gateway: String,
    pub ip4_dns: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSnapshot {
    pub available: bool,
    pub wifi_enabled: bool,
    pub wifi_device: Option<String>,
    pub hotspot_active: bool,
    pub devices: Vec<NetDeviceInfo>,
    pub wifi_networks: Vec<WifiNetwork>,
    pub saved_connections: Vec<SavedConnection>,
    pub vpn_connections: Vec<SavedConnection>,
}

/// Splits a single `nmcli -t` (terse) line on unescaped `:` separators,
/// unescaping `\:` -> `:` and `\\` -> `\`.
pub fn split_nmcli_terse(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if next == ':' || next == '\\' {
                    cur.push(chars.next().unwrap());
                    continue;
                }
            }
            cur.push(c);
        } else if c == ':' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    fields.push(cur);
    fields
}

/// Parses `nmcli -t -f IN-USE,SSID,BSSID,SIGNAL,SECURITY,FREQ device wifi list`.
/// Deduplicates by SSID, keeping the active AP or highest-signal BSSID.
pub fn parse_wifi_list(output: &str, saved_ssids: &HashSet<String>) -> Vec<WifiNetwork> {
    let mut best: HashMap<String, WifiNetwork> = HashMap::new();
    for line in output.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let cols = split_nmcli_terse(line);
        if cols.len() < 5 {
            continue;
        }
        let in_use = cols[0].trim() == "*";
        let ssid = cols[1].trim().to_string();
        if ssid.is_empty() {
            continue;
        }
        let bssid = cols[2].trim().to_string();
        let signal = cols[3].trim().parse::<u8>().unwrap_or(0).min(100);
        let security = cols[4].trim().to_string();
        let freq_mhz = cols
            .get(5)
            .and_then(|f| f.split_whitespace().next())
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0);
        let saved = in_use || saved_ssids.contains(&ssid);

        let entry = WifiNetwork {
            ssid: ssid.clone(),
            bssid,
            signal,
            security,
            in_use,
            saved,
            freq_mhz,
        };
        match best.get(&ssid) {
            None => {
                best.insert(ssid, entry);
            }
            Some(prev) => {
                if (entry.in_use && !prev.in_use)
                    || (entry.in_use == prev.in_use && entry.signal > prev.signal)
                {
                    best.insert(ssid, entry);
                }
            }
        }
    }

    let mut list: Vec<WifiNetwork> = best.into_values().collect();
    list.sort_by(|a, b| {
        b.in_use
            .cmp(&a.in_use)
            .then_with(|| b.saved.cmp(&a.saved))
            .then_with(|| b.signal.cmp(&a.signal))
            .then_with(|| {
                a.ssid
                    .to_ascii_lowercase()
                    .cmp(&b.ssid.to_ascii_lowercase())
            })
    });
    list
}

/// Parses `nmcli -t -f NAME,UUID,TYPE,DEVICE,AUTOCONNECT connection show`.
pub fn parse_saved_connections(output: &str) -> Vec<SavedConnection> {
    let mut out = Vec::new();
    for line in output.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let cols = split_nmcli_terse(line);
        if cols.len() < 4 {
            continue;
        }
        let name = cols[0].trim().to_string();
        let uuid = cols[1].trim().to_string();
        let kind = cols[2].trim().to_string();
        let device = cols[3].trim().to_string();
        let autoconnect = cols
            .get(4)
            .map(|s| s.trim().eq_ignore_ascii_case("yes"))
            .unwrap_or(true);

        if kind == "loopback" || kind == "bridge" || name == "lo" {
            continue;
        }
        let is_vpn = kind == "vpn" || kind == "wireguard";
        let active = !device.is_empty() && device != "--";
        out.push(SavedConnection {
            name,
            uuid,
            kind,
            device: if active { device } else { String::new() },
            active,
            autoconnect,
            is_vpn,
            ip4_method: "auto".to_string(),
            ip4_addr: String::new(),
            ip4_gateway: String::new(),
            ip4_dns: String::new(),
        });
    }
    out.sort_by(|a, b| {
        b.active.cmp(&a.active).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    out
}

/// Parses `nmcli -t -f GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.CONNECTION,GENERAL.HWADDR,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS device show`
pub fn parse_device_details(output: &str) -> Vec<NetDeviceInfo> {
    let mut devices = Vec::new();
    let mut cur: Option<NetDeviceInfo> = None;

    let flush = |cur: &mut Option<NetDeviceInfo>, devices: &mut Vec<NetDeviceInfo>| {
        if let Some(d) = cur.take() {
            if !d.device.is_empty()
                && d.kind != "loopback"
                && d.kind != "wifi-p2p"
                && !d.device.starts_with("p2p-")
            {
                devices.push(d);
            }
        }
    };

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(&mut cur, &mut devices);
            continue;
        }
        let cols = split_nmcli_terse(trimmed);
        if cols.len() < 2 {
            continue;
        }
        let key = cols[0].trim();
        let val = cols[1..].join(":").trim().to_string();
        if key == "GENERAL.DEVICE" {
            flush(&mut cur, &mut devices);
            cur = Some(NetDeviceInfo {
                device: val,
                kind: String::new(),
                state: String::new(),
                connection: String::new(),
                ip4: String::new(),
                gateway: String::new(),
                dns: Vec::new(),
                mac: String::new(),
            });
            continue;
        }
        let Some(ref mut d) = cur else {
            continue;
        };
        if val.is_empty() || val == "--" {
            continue;
        }
        match key {
            "GENERAL.TYPE" => d.kind = val,
            "GENERAL.STATE" => {
                // Format: "100 (connected)" -> "connected"
                if let Some(start) = val.find('(') {
                    if let Some(end) = val[start + 1..].find(')') {
                        d.state = val[start + 1..start + 1 + end].to_string();
                        continue;
                    }
                }
                d.state = val;
            }
            "GENERAL.CONNECTION" => d.connection = val,
            "GENERAL.HWADDR" => d.mac = val,
            k if k.starts_with("IP4.ADDRESS") && d.ip4.is_empty() => d.ip4 = val,
            "IP4.GATEWAY" => d.gateway = val,
            k if k.starts_with("IP4.DNS") && !d.dns.contains(&val) => {
                d.dns.push(val);
            }
            _ => {}
        }
    }
    flush(&mut cur, &mut devices);

    devices.sort_by(|a, b| {
        let a_conn = a.state.starts_with("connected");
        let b_conn = b.state.starts_with("connected");
        b_conn
            .cmp(&a_conn)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.device.cmp(&b.device))
    });
    devices
}

/// Queries NetworkManager via `nmcli` for a full snapshot of Wi-Fi, devices, saved profiles, and VPNs.
pub fn query_network_snapshot(rescan_wifi: bool) -> NetworkSnapshot {
    let mut snap = NetworkSnapshot::default();
    let t = Duration::from_millis(2000);

    let Some(wifi_out) = run_cmd_timeout("nmcli", &["radio", "wifi"], t) else {
        return snap;
    };
    if !wifi_out.status.success() {
        return snap;
    }
    snap.available = true;
    snap.wifi_enabled = String::from_utf8_lossy(&wifi_out.stdout)
        .trim()
        .eq_ignore_ascii_case("enabled");

    if let Some(dev_out) = run_cmd_timeout(
        "nmcli",
        &[
            "-t",
            "-f",
            "GENERAL.DEVICE,GENERAL.TYPE,GENERAL.STATE,GENERAL.CONNECTION,GENERAL.HWADDR,IP4.ADDRESS,IP4.GATEWAY,IP4.DNS",
            "device",
            "show",
        ],
        t,
    ) {
        if dev_out.status.success() {
            snap.devices = parse_device_details(&String::from_utf8_lossy(&dev_out.stdout));
            snap.wifi_device = snap
                .devices
                .iter()
                .find(|d| d.kind == "wifi")
                .map(|d| d.device.clone());
        }
    }

    let mut saved_ssids = HashSet::new();
    if let Some(conn_out) = run_cmd_timeout(
        "nmcli",
        &[
            "-t",
            "-f",
            "NAME,UUID,TYPE,DEVICE,AUTOCONNECT",
            "connection",
            "show",
        ],
        t,
    ) {
        if conn_out.status.success() {
            let all = parse_saved_connections(&String::from_utf8_lossy(&conn_out.stdout));
            for c in all {
                if c.active && c.name.eq_ignore_ascii_case("Hotspot") {
                    snap.hotspot_active = true;
                }
                if c.kind == "802-11-wireless" {
                    saved_ssids.insert(c.name.clone());
                }
                if c.is_vpn {
                    snap.vpn_connections.push(c);
                } else {
                    snap.saved_connections.push(c);
                }
            }
        }
    }

    if snap.wifi_enabled {
        let rescan_arg = if rescan_wifi { "yes" } else { "no" };
        let scan_timeout = if rescan_wifi {
            Duration::from_millis(6000)
        } else {
            Duration::from_millis(2000)
        };
        if let Some(list_out) = run_cmd_timeout(
            "nmcli",
            &[
                "-t",
                "-f",
                "IN-USE,SSID,BSSID,SIGNAL,SECURITY,FREQ",
                "device",
                "wifi",
                "list",
                "--rescan",
                rescan_arg,
            ],
            scan_timeout,
        ) {
            if list_out.status.success() {
                snap.wifi_networks =
                    parse_wifi_list(&String::from_utf8_lossy(&list_out.stdout), &saved_ssids);
            }
        }
    }

    snap
}

/// Fetches detailed IPv4 settings for a single connection UUID/name (for settings editor).
pub fn query_connection_ip4(uuid_or_name: &str) -> (String, String, String, String) {
    let mut method = "auto".to_string();
    let mut addr = String::new();
    let mut gw = String::new();
    let mut dns = String::new();
    if let Some(out) = run_cmd_timeout(
        "nmcli",
        &[
            "-t",
            "-f",
            "ipv4.method,ipv4.addresses,ipv4.gateway,ipv4.dns",
            "connection",
            "show",
            uuid_or_name,
        ],
        Duration::from_millis(1500),
    ) {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let cols = split_nmcli_terse(line);
                if cols.len() < 2 {
                    continue;
                }
                let val = cols[1..].join(":").trim().to_string();
                if val.is_empty() || val == "--" {
                    continue;
                }
                match cols[0].trim() {
                    "ipv4.method" => method = val,
                    "ipv4.addresses" => addr = val,
                    "ipv4.gateway" => gw = val,
                    "ipv4.dns" => dns = val,
                    _ => {}
                }
            }
        }
    }
    (method, addr, gw, dns)
}

pub fn set_wifi_enabled(enabled: bool) -> Result<String, String> {
    let target = if enabled { "on" } else { "off" };
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["radio", "wifi", target],
            Duration::from_millis(2500),
        ),
        if enabled {
            "Wi-Fi enabled"
        } else {
            "Wi-Fi disabled"
        },
    )
}

pub fn connect_wifi(ssid: &str, password: Option<&str>) -> Result<String, String> {
    let timeout = Duration::from_secs(18);
    if let Some(pw) = password {
        if !pw.is_empty() {
            return cmd_result_msg(
                run_cmd_timeout(
                    "nmcli",
                    &["device", "wifi", "connect", ssid, "password", pw],
                    timeout,
                ),
                &format!("Connected to {ssid}"),
            );
        }
    }
    // Try activating an existing saved profile first so we don't duplicate profiles
    if let Some(out) = run_cmd_timeout("nmcli", &["connection", "up", "id", ssid], timeout) {
        if out.status.success() {
            return Ok(format!("Connected to {ssid}"));
        }
    }
    cmd_result_msg(
        run_cmd_timeout("nmcli", &["device", "wifi", "connect", ssid], timeout),
        &format!("Connected to {ssid}"),
    )
}

pub fn disconnect_device(device: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["device", "disconnect", device],
            Duration::from_secs(6),
        ),
        &format!("Disconnected {device}"),
    )
}

pub fn activate_connection(uuid_or_name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["connection", "up", uuid_or_name],
            Duration::from_secs(15),
        ),
        "Connection activated",
    )
}

pub fn deactivate_connection(uuid_or_name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["connection", "down", uuid_or_name],
            Duration::from_secs(8),
        ),
        "Connection deactivated",
    )
}

pub fn delete_connection(uuid_or_name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["connection", "delete", uuid_or_name],
            Duration::from_secs(6),
        ),
        "Connection deleted",
    )
}

pub fn set_connection_autoconnect(uuid_or_name: &str, enabled: bool) -> Result<String, String> {
    let val = if enabled { "yes" } else { "no" };
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &[
                "connection",
                "modify",
                uuid_or_name,
                "connection.autoconnect",
                val,
            ],
            Duration::from_secs(4),
        ),
        if enabled {
            "Auto-connect enabled"
        } else {
            "Auto-connect disabled"
        },
    )
}

pub fn set_connection_ip4(
    uuid_or_name: &str,
    manual: bool,
    addr_cidr: &str,
    gateway: &str,
    dns: &str,
) -> Result<String, String> {
    let t = Duration::from_secs(5);
    if !manual {
        let mut args = vec![
            "connection",
            "modify",
            uuid_or_name,
            "ipv4.method",
            "auto",
            "ipv4.addresses",
            "",
            "ipv4.gateway",
            "",
            "ipv4.dns",
            dns.trim(),
            "ipv4.ignore-auto-dns",
            if dns.trim().is_empty() { "no" } else { "yes" },
        ];
        // Clean empty optional fields
        if dns.trim().is_empty() {
            args[10] = "";
        }
        return cmd_result_msg(
            run_cmd_timeout("nmcli", &args, t),
            "IPv4 set to DHCP (Auto)",
        );
    }
    if addr_cidr.trim().is_empty() {
        return Err("IPv4 address (e.g. 192.168.1.50/24) required for static IP".to_string());
    }
    let args = vec![
        "connection",
        "modify",
        uuid_or_name,
        "ipv4.method",
        "manual",
        "ipv4.addresses",
        addr_cidr.trim(),
        "ipv4.gateway",
        gateway.trim(),
        "ipv4.dns",
        dns.trim(),
    ];
    cmd_result_msg(run_cmd_timeout("nmcli", &args, t), "Static IPv4 saved")
}

pub fn toggle_hotspot(enable: bool, ssid: &str, password: &str) -> Result<String, String> {
    let t = Duration::from_secs(12);
    if !enable {
        return cmd_result_msg(
            run_cmd_timeout("nmcli", &["connection", "down", "Hotspot"], t),
            "Hotspot stopped",
        );
    }
    let ssid = if ssid.trim().is_empty() {
        "VEXEL-Hotspot"
    } else {
        ssid.trim()
    };
    if ssid.starts_with('-') || ssid.contains(['\n', '\r']) {
        return Err("Invalid hotspot SSID".to_string());
    }
    if password.len() < 8 {
        return Err("Hotspot password must be at least 8 characters".to_string());
    }
    if password.contains(['\n', '\r']) {
        return Err("Invalid hotspot password".to_string());
    }
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &[
                "device", "wifi", "hotspot", "ssid", ssid, "password", password,
            ],
            t,
        ),
        &format!("Hotspot '{ssid}' started"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_nmcli_terse_with_escaped_colons() {
        let cols = split_nmcli_terse(r"*:My\:Home\:WiFi:AA\:BB\:CC\:DD\:EE\:FF:84:WPA2:5180 MHz");
        assert_eq!(cols.len(), 6);
        assert_eq!(cols[0], "*");
        assert_eq!(cols[1], "My:Home:WiFi");
        assert_eq!(cols[2], "AA:BB:CC:DD:EE:FF");
        assert_eq!(cols[3], "84");
        assert_eq!(cols[4], "WPA2");
        assert_eq!(cols[5], "5180 MHz");
    }

    #[test]
    fn parses_and_deduplicates_wifi_list() {
        let raw = "\
 :OfficeWiFi:11\\:22\\:33\\:44\\:55\\:66:45:WPA2:2437 MHz
*:HomeNet:AA\\:BB\\:CC\\:DD\\:EE\\:FF:78:WPA2 WPA3:5180 MHz
 :OfficeWiFi:11\\:22\\:33\\:44\\:55\\:77:88:WPA2:5200 MHz
 :CafeFree:22\\:33\\:44\\:55\\:66\\:77:60::2412 MHz
 : :33\\:44\\:55\\:66\\:77\\:88:99:WPA2:2412 MHz
";
        let mut saved = HashSet::new();
        saved.insert("OfficeWiFi".to_string());
        let nets = parse_wifi_list(raw, &saved);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[0].ssid, "HomeNet");
        assert!(nets[0].in_use);
        assert!(nets[0].is_secured());
        assert_eq!(nets[1].ssid, "OfficeWiFi");
        assert_eq!(nets[1].signal, 88);
        assert!(nets[1].saved);
        assert_eq!(nets[2].ssid, "CafeFree");
        assert!(!nets[2].is_secured());
    }

    #[test]
    fn parses_device_details_and_saved_connections() {
        let devs_raw = "\
GENERAL.DEVICE:wlp0s20f3
GENERAL.TYPE:wifi
GENERAL.STATE:100 (connected)
GENERAL.CONNECTION:HomeNet
GENERAL.HWADDR:AA\\:BB\\:CC\\:DD\\:EE\\:FF
IP4.ADDRESS[1]:192.168.1.42/24
IP4.GATEWAY:192.168.1.1
IP4.DNS[1]:1.1.1.1
IP4.DNS[2]:9.9.9.9

GENERAL.DEVICE:lo
GENERAL.TYPE:loopback
GENERAL.STATE:10 (unmanaged)
";
        let devs = parse_device_details(devs_raw);
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].device, "wlp0s20f3");
        assert_eq!(devs[0].state, "connected");
        assert_eq!(devs[0].ip4, "192.168.1.42/24");
        assert_eq!(devs[0].dns, vec!["1.1.1.1", "9.9.9.9"]);

        let conns_raw = "\
HomeNet:1111-2222:802-11-wireless:wlp0s20f3:yes
WorkVPN:3333-4444:wireguard::no
Wired 1:5555-6666:802-3-ethernet::yes
";
        let conns = parse_saved_connections(conns_raw);
        assert_eq!(conns.len(), 3);
        assert!(conns[0].active);
        assert_eq!(conns[0].name, "HomeNet");
        assert!(conns
            .iter()
            .any(|c| c.name == "WorkVPN" && c.is_vpn && !c.autoconnect));
    }
}
