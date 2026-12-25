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
        // The tunnel of a connected VPN: NetworkManager lists it, nobody saved it.
        if kind == "tun" && name == device {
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

/// A device state as nmcli names it ([`NetDeviceInfo::state`]) in the user's language; a
/// state not known here is shown as it is.
pub fn device_state_label(state: &str) -> String {
    let s = state.trim();
    let key = if s.starts_with("connected") {
        "sys.network.state_connected"
    } else if s.starts_with("connecting") {
        "sys.network.state_connecting"
    } else if s.starts_with("disconnected") {
        "sys.network.state_disconnected"
    } else if s.starts_with("deactivating") {
        "sys.network.state_deactivating"
    } else if s.starts_with("unavailable") {
        "sys.network.state_unavailable"
    } else if s.starts_with("unmanaged") {
        "sys.network.state_unmanaged"
    } else if s.starts_with("connection failed") {
        "sys.network.state_failed"
    } else {
        return s.to_string();
    };
    vexel_i18n::t(key)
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
                if c.active && c.name.eq_ignore_ascii_case(HOTSPOT_PROFILE) {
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

/// IPv4 settings of a connection profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionIp4 {
    /// `auto`, `manual`, ...
    pub method: String,
    pub addr: String,
    pub gateway: String,
    pub dns: String,
}

/// Reads the IPv4 settings of a connection (UUID or name). An error means they are not
/// known, which is not the same as DHCP: whoever writes them back would drop a fixed address.
pub fn read_connection_ip4(uuid_or_name: &str) -> Result<ConnectionIp4, String> {
    let out = run_cmd_timeout(
        "nmcli",
        &[
            "-t",
            "-f",
            "ipv4.method,ipv4.addresses,ipv4.gateway,ipv4.dns",
            "connection",
            "show",
            uuid_or_name,
        ],
        Duration::from_millis(5000),
    );
    let stdout = out
        .as_ref()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    cmd_result_msg(out, "")?;
    parse_connection_ip4(&stdout)
        .ok_or_else(|| vexel_i18n::tf("sys.failed", &[("status", "nmcli: ipv4.method?")]))
}

/// `None` without an `ipv4.method`, which every profile has.
fn parse_connection_ip4(out: &str) -> Option<ConnectionIp4> {
    let value = |name: &str| {
        out.lines().find_map(|line| {
            let cols = split_nmcli_terse(line);
            (cols.first()?.trim() == name).then(|| cols[1..].join(":").trim().to_string())
        })
    };
    let set = |name: &str| value(name).filter(|v| v != "--").unwrap_or_default();
    Some(ConnectionIp4 {
        method: value("ipv4.method").filter(|m| !m.is_empty() && m != "--")?,
        addr: set("ipv4.addresses"),
        gateway: set("ipv4.gateway"),
        dns: set("ipv4.dns"),
    })
}

/// [`read_connection_ip4`] as method, address, gateway and DNS; `auto` with empty values if
/// the settings cannot be read.
pub fn query_connection_ip4(uuid_or_name: &str) -> (String, String, String, String) {
    match read_connection_ip4(uuid_or_name) {
        Ok(ip4) => (ip4.method, ip4.addr, ip4.gateway, ip4.dns),
        Err(_) => ("auto".into(), String::new(), String::new(), String::new()),
    }
}

pub fn set_wifi_enabled(enabled: bool) -> Result<String, String> {
    let target = if enabled { "on" } else { "off" };
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["radio", "wifi", target],
            Duration::from_millis(2500),
        ),
        &vexel_i18n::t(if enabled {
            "sys.network.wifi_enabled"
        } else {
            "sys.network.wifi_disabled"
        }),
    )
}

/// How a Wi-Fi network takes its key, from the SECURITY column of `nmcli device wifi list`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiKeyKind {
    /// WPA/WPA2 personal, also WPA2/WPA3 transition mode.
    Psk,
    /// WPA3 personal only.
    Sae,
    Wep,
}

impl WifiKeyKind {
    /// `Ok(None)` for a network without a key (open, OWE); an error for enterprise networks,
    /// which need more than one password.
    pub fn from_security(security: &str) -> Result<Option<Self>, String> {
        let has = |name: &str| security.split_whitespace().any(|t| t == name);
        if has("802.1X") || has("WPA-EAP-SUITE-B-192") {
            return Err(vexel_i18n::t("sys.network.enterprise_unsupported"));
        }
        Ok(if has("WPA1") || has("WPA2") {
            Some(Self::Psk)
        } else if has("WPA3") {
            Some(Self::Sae)
        } else if has("WEP") {
            Some(Self::Wep)
        } else {
            None
        })
    }

    fn key_mgmt(self) -> &'static str {
        match self {
            Self::Psk => "wpa-psk",
            Self::Sae => "sae",
            Self::Wep => "none",
        }
    }

    /// Name NetworkManager asks its secret agent for.
    fn secret_property(self) -> &'static str {
        match self {
            Self::Psk | Self::Sae => "802-11-wireless-security.psk",
            Self::Wep => "802-11-wireless-security.wep-key0",
        }
    }
}

/// One line of an nmcli `passwd-file` (`<setting>.<property>:<secret>`). nmcli strips blanks
/// around the secret and resolves backslash escapes, so both are escaped here.
///
/// Secrets go to nmcli this way, on stdin, and never as an argument: arguments of a running
/// process are readable by every local user (`/proc/<pid>/cmdline`).
pub fn nmcli_passwd_line(property: &str, secret: &str) -> Result<String, String> {
    if secret.is_empty() || secret.chars().any(char::is_control) {
        return Err(vexel_i18n::t("sys.network.bad_password"));
    }
    let mut line = String::with_capacity(property.len() + secret.len() + 8);
    line.push_str(property);
    line.push(':');
    for c in secret.chars() {
        match c {
            '\\' => line.push_str("\\\\"),
            // Three octal digits, so a digit that follows is not read as part of the escape.
            ' ' => line.push_str("\\040"),
            c => line.push(c),
        }
    }
    line.push('\n');
    Ok(line)
}

/// Arguments for `nmcli` that create the profile of a Wi-Fi network without its key.
pub fn wifi_profile_add_args(ssid: &str, kind: WifiKeyKind) -> Vec<String> {
    let mut args: Vec<String> = [
        "connection",
        "add",
        "type",
        "wifi",
        "con-name",
        ssid,
        "ssid",
        ssid,
        "802-11-wireless-security.key-mgmt",
        kind.key_mgmt(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if kind == WifiKeyKind::Wep {
        args.extend(["802-11-wireless-security.wep-key-type", "key"].map(String::from));
    }
    args
}

/// Arguments for `nmcli` that create the access point profile [`HOTSPOT_PROFILE`] without its
/// key: what `nmcli device wifi hotspot` sets up, which takes the key only as an argument.
pub fn hotspot_profile_add_args(ssid: &str) -> Vec<String> {
    [
        "connection",
        "add",
        "type",
        "wifi",
        "con-name",
        HOTSPOT_PROFILE,
        "autoconnect",
        "no",
        "ssid",
        ssid,
        "802-11-wireless.mode",
        "ap",
        "ipv4.method",
        "shared",
        "ipv6.method",
        "ignore",
        "802-11-wireless-security.key-mgmt",
        "wpa-psk",
        "802-11-wireless-security.proto",
        "rsn",
        "802-11-wireless-security.pairwise",
        "ccmp",
        "802-11-wireless-security.group",
        "ccmp",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Arguments for `nmcli` that activate a profile and answer NetworkManager's request for
/// its key from stdin (see [`nmcli_passwd_line`]).
pub fn activate_with_secret_args(selector: &str, value: &str) -> Vec<String> {
    [
        "connection",
        "up",
        selector,
        value,
        "passwd-file",
        "/dev/stdin",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// UUID from nmcli's `Connection 'name' (uuid) successfully added.`
pub fn parse_added_connection_uuid(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let (_, rest) = line.rsplit_once('(')?;
        let (uuid, _) = rest.split_once(')')?;
        let groups: Vec<&str> = uuid.split('-').collect();
        let shaped = groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
            && groups
                .iter()
                .all(|g| g.bytes().all(|b| b.is_ascii_hexdigit()));
        shaped.then(|| uuid.to_string())
    })
}

/// SECURITY of the strongest access point with this SSID, from the last scan.
fn wifi_security_of(ssid: &str) -> Option<String> {
    let out = run_cmd_timeout(
        "nmcli",
        &[
            "-t",
            "-f",
            "IN-USE,SSID,BSSID,SIGNAL,SECURITY,FREQ",
            "device",
            "wifi",
            "list",
            "--rescan",
            "no",
        ],
        Duration::from_millis(2000),
    )
    .filter(|o| o.status.success())?;
    parse_wifi_list(&String::from_utf8_lossy(&out.stdout), &HashSet::new())
        .into_iter()
        .find(|n| n.ssid == ssid)
        .map(|n| n.security)
}

/// Creates a profile from `add_args`, activates it with the key in `secret_line` on stdin and
/// removes the profile again when the activation fails.
fn add_and_activate_with_secret(
    add_args: &[String],
    fallback_id: &str,
    secret_line: String,
    timeout: Duration,
    ok_msg: &str,
) -> Result<String, String> {
    add_and_activate_with_secret_using("nmcli", add_args, fallback_id, secret_line, timeout, ok_msg)
}

fn add_and_activate_with_secret_using(
    nmcli: &str,
    add_args: &[String],
    fallback_id: &str,
    mut secret_line: String,
    timeout: Duration,
    ok_msg: &str,
) -> Result<String, String> {
    let add_refs: Vec<&str> = add_args.iter().map(String::as_str).collect();
    let added = run_cmd_timeout(nmcli, &add_refs, Duration::from_secs(6));
    let uuid = added
        .as_ref()
        .filter(|o| o.status.success())
        .and_then(|o| parse_added_connection_uuid(&String::from_utf8_lossy(&o.stdout)));
    if let Err(err) = cmd_result_msg(added, "") {
        super::scrub(&mut secret_line);
        return Err(err);
    }
    let (selector, value) = match uuid.as_deref() {
        Some(uuid) => ("uuid", uuid),
        None => ("id", fallback_id),
    };
    let up_args = activate_with_secret_args(selector, value);
    let refs: Vec<&str> = up_args.iter().map(String::as_str).collect();
    let up = super::run_cmd_with_stdin_timeout(nmcli, &refs, &secret_line, timeout);
    super::scrub(&mut secret_line);
    // Timed out: NetworkManager may still be bringing the connection up, so the profile
    // stays. A definite failure leaves nothing behind that would count as a saved network.
    if up.as_ref().is_some_and(|o| !o.status.success()) {
        let _ = run_cmd_timeout(
            nmcli,
            &["connection", "delete", selector, value],
            Duration::from_secs(6),
        );
    }
    cmd_result_msg(up, ok_msg)
}

/// Whether a saved Wi-Fi profile is called `name`.
fn wifi_profile_exists(name: &str) -> bool {
    run_cmd_timeout(
        "nmcli",
        &["-g", "connection.type", "connection", "show", "id", name],
        Duration::from_millis(2000),
    )
    .filter(|o| o.status.success())
    .is_some_and(|o| {
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .any(|l| l.trim() == "802-11-wireless")
    })
}

pub fn connect_wifi(ssid: &str, password: Option<&str>) -> Result<String, String> {
    let timeout = Duration::from_secs(18);
    let ok_msg = vexel_i18n::tf("sys.network.connected", &[("name", ssid)]);
    if let Some(pw) = password.filter(|pw| !pw.is_empty()) {
        // An access point that is not in the scan list (any more) is taken for WPA personal.
        let kind = match wifi_security_of(ssid) {
            Some(security) => WifiKeyKind::from_security(&security)?,
            None => Some(WifiKeyKind::Psk),
        };
        if let Some(kind) = kind {
            let secret_line = nmcli_passwd_line(kind.secret_property(), pw)?;
            // A password is asked for when there is no usable profile: one left over under
            // this name is replaced instead of getting a twin.
            if wifi_profile_exists(ssid) {
                let _ = run_cmd_timeout(
                    "nmcli",
                    &["connection", "delete", "id", ssid],
                    Duration::from_secs(6),
                );
            }
            return add_and_activate_with_secret(
                &wifi_profile_add_args(ssid, kind),
                ssid,
                secret_line,
                timeout,
                &ok_msg,
            );
        }
        // An open network: there is no key to hand over.
    } else if let Some(out) = run_cmd_timeout("nmcli", &["connection", "up", "id", ssid], timeout) {
        // Activating the saved profile first avoids a duplicate.
        if out.status.success() {
            return Ok(ok_msg);
        }
    }
    cmd_result_msg(
        run_cmd_timeout("nmcli", &["device", "wifi", "connect", ssid], timeout),
        &ok_msg,
    )
}

/// Like [`connect_wifi`] with a password, for a network whose saved password no longer fits:
/// a saved profile keeps everything but its key (fixed address, DNS, autoconnect), also when
/// the new password turns out to be wrong.
pub fn connect_wifi_with_new_key(ssid: &str, password: &str) -> Result<String, String> {
    let kind = match wifi_security_of(ssid) {
        Some(security) => WifiKeyKind::from_security(&security)?,
        None => Some(WifiKeyKind::Psk),
    };
    match kind.filter(|_| wifi_profile_exists(ssid)) {
        Some(kind) => replace_wifi_key_using(
            "nmcli",
            ssid,
            kind,
            password,
            &vexel_i18n::tf("sys.network.connected", &[("name", ssid)]),
        ),
        None => connect_wifi(ssid, Some(password)),
    }
}

fn replace_wifi_key_using(
    nmcli: &str,
    ssid: &str,
    kind: WifiKeyKind,
    password: &str,
    ok_msg: &str,
) -> Result<String, String> {
    let mut secret_line = nmcli_passwd_line(kind.secret_property(), password)?;
    // NetworkManager keeps a saved key over a new one from the agent: forget the old one.
    let cleared = run_cmd_timeout(
        nmcli,
        &[
            "connection",
            "modify",
            "id",
            ssid,
            "802-11-wireless-security.key-mgmt",
            kind.key_mgmt(),
            kind.secret_property(),
            "",
        ],
        Duration::from_secs(6),
    );
    if let Err(err) = cmd_result_msg(cleared, "") {
        super::scrub(&mut secret_line);
        return Err(err);
    }
    let up_args = activate_with_secret_args("id", ssid);
    let refs: Vec<&str> = up_args.iter().map(String::as_str).collect();
    let up = super::run_cmd_with_stdin_timeout(nmcli, &refs, &secret_line, Duration::from_secs(18));
    super::scrub(&mut secret_line);
    cmd_result_msg(up, ok_msg)
}

pub fn disconnect_device(device: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["device", "disconnect", device],
            Duration::from_secs(6),
        ),
        &vexel_i18n::tf("sys.network.disconnected", &[("name", device)]),
    )
}

pub fn activate_connection(uuid_or_name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["connection", "up", uuid_or_name],
            Duration::from_secs(15),
        ),
        &vexel_i18n::t("sys.network.activated"),
    )
}

/// Whether connecting this VPN takes a login NetworkManager does not have. nmcli cannot ask
/// for one here; VEXEL Settings can (`vexel-settings --page vpn:<uuid>`).
pub fn vpn_needs_login(uuid: &str) -> bool {
    run_cmd_timeout(
        "nmcli",
        &["-g", "vpn.data", "connection", "show", "uuid", uuid],
        Duration::from_secs(4),
    )
    .filter(|o| o.status.success())
    .is_some_and(|o| asks_for_secrets(&String::from_utf8_lossy(&o.stdout)))
}

/// `vpn.data` lists for each secret where it is kept. Everything but 0 (NetworkManager has
/// it) and 4 (not needed) means that somebody has to be asked. The reply to a question of
/// the server is never kept, that says nothing about the login.
fn asks_for_secrets(vpn_data: &str) -> bool {
    vpn_data.split(',').any(|item| {
        let Some((key, flags)) = item.split_once('=') else {
            return false;
        };
        let key = key.trim();
        key.ends_with("-flags")
            && key != "challenge-response-flags"
            && !matches!(flags.trim(), "0" | "4")
    })
}

pub fn deactivate_connection(uuid_or_name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["connection", "down", uuid_or_name],
            Duration::from_secs(8),
        ),
        &vexel_i18n::t("sys.network.deactivated"),
    )
}

pub fn delete_connection(uuid_or_name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "nmcli",
            &["connection", "delete", uuid_or_name],
            Duration::from_secs(6),
        ),
        &vexel_i18n::t("sys.network.deleted"),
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
        &vexel_i18n::t(if enabled {
            "sys.network.autoconnect_on"
        } else {
            "sys.network.autoconnect_off"
        }),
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
            &vexel_i18n::t("sys.network.ip4_auto"),
        );
    }
    if addr_cidr.trim().is_empty() {
        return Err(vexel_i18n::t("sys.network.ip4_addr_required"));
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
    cmd_result_msg(
        run_cmd_timeout("nmcli", &args, t),
        &vexel_i18n::t("sys.network.ip4_static_saved"),
    )
}

/// Name of the profile the hotspot runs from.
pub const HOTSPOT_PROFILE: &str = "Hotspot";

pub fn toggle_hotspot(enable: bool, ssid: &str, password: &str) -> Result<String, String> {
    let t = Duration::from_secs(12);
    if !enable {
        return cmd_result_msg(
            run_cmd_timeout("nmcli", &["connection", "down", HOTSPOT_PROFILE], t),
            &vexel_i18n::t("sys.network.hotspot_stopped"),
        );
    }
    let ssid = if ssid.trim().is_empty() {
        "VEXEL-Hotspot"
    } else {
        ssid.trim()
    };
    if ssid.starts_with('-') || ssid.contains(['\n', '\r']) || ssid.len() > 32 {
        return Err(vexel_i18n::t("sys.network.hotspot_bad_ssid"));
    }
    if !(8..=63).contains(&password.len()) {
        return Err(vexel_i18n::t("sys.network.hotspot_bad_password_len"));
    }
    let secret_line = nmcli_passwd_line(WifiKeyKind::Psk.secret_property(), password)
        .map_err(|_| vexel_i18n::t("sys.network.hotspot_bad_password"))?;
    // NetworkManager keeps a saved key over a new one from the agent, so the profile is made
    // afresh for every start.
    let _ = run_cmd_timeout(
        "nmcli",
        &["connection", "delete", "id", HOTSPOT_PROFILE],
        Duration::from_secs(6),
    );
    add_and_activate_with_secret(
        &hotspot_profile_add_args(ssid),
        HOTSPOT_PROFILE,
        secret_line,
        t,
        &vexel_i18n::tf("sys.network.hotspot_started", &[("ssid", ssid)]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tunnel_of_a_vpn_is_no_saved_connection() {
        let list = "Firma:u1:vpn:eth0:no\ntun0:u2:tun:tun0:no\nMein Tunnel:u3:tun::yes\n";
        let names: Vec<String> = parse_saved_connections(list)
            .into_iter()
            .map(|c| c.name)
            .collect();
        assert_eq!(names, ["Firma", "Mein Tunnel"]);
    }

    #[test]
    fn a_vpn_without_a_stored_password_needs_a_login() {
        let data = "ca = /a/ca.pem, challenge-response-flags = 2, connection-type = password";
        assert!(!asks_for_secrets(data));
        assert!(!asks_for_secrets(&format!("{data}, password-flags = 0")));
        assert!(!asks_for_secrets(&format!("{data}, password-flags = 4")));
        assert!(asks_for_secrets(&format!("{data}, password-flags = 1")));
        assert!(asks_for_secrets(&format!("cert-pass-flags = 2, {data}")));
        assert!(!asks_for_secrets(""));
    }

    #[test]
    fn ip4_settings_are_unknown_without_a_method() {
        let out = "ipv4.method:manual\nipv4.addresses:192.168.1.50/24\n\
                   ipv4.gateway:192.168.1.1\nipv4.dns:1.1.1.1,9.9.9.9\n";
        let ip4 = parse_connection_ip4(out).unwrap();
        assert_eq!((&*ip4.method, &*ip4.addr), ("manual", "192.168.1.50/24"));
        assert_eq!(
            (&*ip4.gateway, &*ip4.dns),
            ("192.168.1.1", "1.1.1.1,9.9.9.9")
        );
        let auto = parse_connection_ip4("ipv4.method:auto\nipv4.gateway:--\n").unwrap();
        assert_eq!((&*auto.method, &*auto.gateway), ("auto", ""));
        assert_eq!(parse_connection_ip4(""), None);
        assert_eq!(parse_connection_ip4("ipv4.method:\n"), None);
    }

    #[test]
    fn wifi_key_kind_follows_the_security_column() {
        use WifiKeyKind::*;
        assert_eq!(WifiKeyKind::from_security("WPA2"), Ok(Some(Psk)));
        assert_eq!(WifiKeyKind::from_security("WPA1 WPA2"), Ok(Some(Psk)));
        // Transition mode: NetworkManager negotiates SAE from a wpa-psk profile.
        assert_eq!(WifiKeyKind::from_security("WPA2 WPA3"), Ok(Some(Psk)));
        assert_eq!(WifiKeyKind::from_security("WPA3"), Ok(Some(Sae)));
        assert_eq!(WifiKeyKind::from_security("WEP"), Ok(Some(Wep)));
        for open in ["", "--", "OWE", "OWE-TM"] {
            assert_eq!(WifiKeyKind::from_security(open), Ok(None), "{open}");
        }
        assert!(WifiKeyKind::from_security("WPA2 802.1X").is_err());
        assert!(WifiKeyKind::from_security("WPA-EAP-SUITE-B-192").is_err());
    }

    #[test]
    fn passwd_line_escapes_what_nmcli_would_strip_or_unescape() {
        assert_eq!(
            nmcli_passwd_line("802-11-wireless-security.psk", "correct horse").unwrap(),
            "802-11-wireless-security.psk:correct\\040horse\n"
        );
        // Leading/trailing blanks, a backslash before a digit, colons and non-ASCII.
        assert_eq!(
            nmcli_passwd_line("p.s", " a\\1:=ä ").unwrap(),
            "p.s:\\040a\\\\1:=ä\\040\n"
        );
        for bad in ["", "two\nlines", "cr\r", "tab\tbed", "nul\0"] {
            assert!(nmcli_passwd_line("p.s", bad).is_err(), "{bad:?}");
        }
    }

    /// nmcli's own reading of a passwd-file value (`nm_utils_buf_utf8safe_unescape` with
    /// `STRIP_SPACES`), to check that [`nmcli_passwd_line`] survives it unchanged.
    fn nmcli_unescape(value: &str) -> String {
        let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
        let mut out = String::new();
        let mut chars = value.chars().peekable();
        let mut tail_start = 0;
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                None => break,
                Some(d @ '0'..='9') => {
                    let mut v = d as u32 - '0' as u32;
                    for _ in 0..2 {
                        match chars.peek() {
                            Some(&o @ '0'..='7') => {
                                v = v * 8 + (o as u32 - '0' as u32);
                                chars.next();
                            }
                            _ => break,
                        }
                    }
                    out.push((v & 0xff) as u8 as char);
                }
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
            }
            tail_start = out.len();
        }
        // Only what follows the last escape is stripped.
        let tail = out[tail_start..]
            .trim_end_matches(|c: char| c.is_ascii_whitespace())
            .len();
        out.truncate(tail_start + tail);
        out
    }

    #[test]
    fn passwd_line_survives_nmclis_unescaping() {
        for secret in [
            "hunter2hunter2",
            " leading and trailing ",
            "back\\slash\\040\\n\\\\",
            "ends with backslash\\",
            "7 8",
            "päss wörd: = #",
            "   ",
        ] {
            let line = nmcli_passwd_line("wifi-sec.psk", secret).unwrap();
            let value = line
                .strip_prefix("wifi-sec.psk:")
                .and_then(|v| v.strip_suffix('\n'))
                .unwrap();
            assert!(!value.contains(['\n', '\r']));
            assert_eq!(nmcli_unescape(value), secret, "{line:?}");
        }
    }

    #[test]
    fn secrets_never_reach_an_nmcli_argument() {
        let wifi = wifi_profile_add_args("Home Net", WifiKeyKind::Psk);
        assert_eq!(
            wifi,
            [
                "connection",
                "add",
                "type",
                "wifi",
                "con-name",
                "Home Net",
                "ssid",
                "Home Net",
                "802-11-wireless-security.key-mgmt",
                "wpa-psk"
            ]
        );
        assert!(wifi_profile_add_args("x", WifiKeyKind::Sae).ends_with(&["sae".to_string()]));
        let wep = wifi_profile_add_args("x", WifiKeyKind::Wep);
        assert!(wep.ends_with(&["802-11-wireless-security.wep-key-type".into(), "key".into()]));

        let ap = hotspot_profile_add_args("thinkpad-Hotspot");
        for pair in [
            ["con-name", "Hotspot"],
            ["autoconnect", "no"],
            ["ssid", "thinkpad-Hotspot"],
            ["802-11-wireless.mode", "ap"],
            ["ipv4.method", "shared"],
            ["802-11-wireless-security.key-mgmt", "wpa-psk"],
        ] {
            assert!(ap.windows(2).any(|w| w == pair), "{pair:?} in {ap:?}");
        }
        let up = activate_with_secret_args("uuid", "cb3cb169-2309-4c99-8246-176747b297df");
        assert_eq!(
            up,
            [
                "connection",
                "up",
                "uuid",
                "cb3cb169-2309-4c99-8246-176747b297df",
                "passwd-file",
                "/dev/stdin"
            ]
        );
        for args in [&wifi, &ap, &up] {
            assert!(!args.iter().any(|a| a.contains("psk") && a.contains(':')));
            assert!(!args.iter().any(|a| a == "password"));
        }
    }

    #[test]
    fn reads_the_uuid_of_an_added_connection() {
        assert_eq!(
            parse_added_connection_uuid(
                "Connection 'Café (5 GHz)' (cb3cb169-2309-4c99-8246-176747b297df) successfully added.\n"
            )
            .as_deref(),
            Some("cb3cb169-2309-4c99-8246-176747b297df")
        );
        assert_eq!(
            parse_added_connection_uuid("Connection 'x (y)' added"),
            None
        );
        assert_eq!(parse_added_connection_uuid(""), None);
    }

    /// The key is on stdin of the activating nmcli and in no argument of any call.
    #[test]
    fn activation_hands_the_key_over_on_stdin() {
        let dir = std::env::temp_dir().join(format!("vexel-nmcli-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let fake = dir.join("nmcli");
        crate::test_util::write_script(
            &fake,
            &format!(
                "#!/bin/sh\nlog={log:?}\nprintf 'ARGS %s\\n' \"$*\" >> \"$log\"\n\
                 case \"$2\" in\n\
                 add) echo \"Connection 'x' (cb3cb169-2309-4c99-8246-176747b297df) successfully added.\";;\n\
                 up) printf 'STDIN %s\\n' \"$(cat /dev/stdin)\" >> \"$log\";;\n\
                 esac\n"
            ),
        );

        let add = wifi_profile_add_args("Home Net", WifiKeyKind::Psk);
        let line = nmcli_passwd_line(WifiKeyKind::Psk.secret_property(), "s3cret pass").unwrap();
        let res = add_and_activate_with_secret_using(
            fake.to_str().unwrap(),
            &add,
            "Home Net",
            line,
            Duration::from_secs(5),
            "ok",
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(res.as_deref(), Ok("ok"), "{logged}");
        let args: Vec<&str> = logged.lines().filter(|l| l.starts_with("ARGS")).collect();
        assert_eq!(args.len(), 2, "{logged}");
        assert!(args[1]
            .ends_with("up uuid cb3cb169-2309-4c99-8246-176747b297df passwd-file /dev/stdin"));
        assert!(args.iter().all(|l| !l.contains("s3cret")), "{logged}");
        assert!(
            logged.contains("STDIN 802-11-wireless-security.psk:s3cret\\040pass"),
            "{logged}"
        );
    }

    /// A new password for a saved network: the profile stays even if it does not fit.
    #[test]
    fn a_new_key_never_deletes_the_saved_profile() {
        let dir = std::env::temp_dir().join(format!("vexel-nmcli-rekey-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("log");
        let fake = dir.join("nmcli");
        crate::test_util::write_script(
            &fake,
            &format!(
                "#!/bin/sh\nlog={log:?}\nprintf 'ARGS %s\\n' \"$*\" >> \"$log\"\n\
                 case \"$2\" in\n\
                 up) printf 'STDIN %s\\n' \"$(cat /dev/stdin)\" >> \"$log\"; echo no >&2; exit 4;;\n\
                 esac\n"
            ),
        );
        let res = replace_wifi_key_using(
            fake.to_str().unwrap(),
            "Home Net",
            WifiKeyKind::Psk,
            "n3w pass",
            "ok",
        );
        let logged = std::fs::read_to_string(&log).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(res.is_err(), "{logged}");
        let args: Vec<&str> = logged.lines().filter(|l| l.starts_with("ARGS")).collect();
        assert_eq!(args.len(), 2, "{logged}");
        assert!(args[0].starts_with("ARGS connection modify id Home Net "));
        assert!(args[1].ends_with("up id Home Net passwd-file /dev/stdin"));
        assert!(args
            .iter()
            .all(|l| !l.contains("n3w") && !l.contains("delete")));
        assert!(logged.contains("STDIN 802-11-wireless-security.psk:n3w\\040pass"));
    }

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
