use std::fs;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{cmd_result_msg, run_cmd_timeout};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DateTimeSnapshot {
    pub timezone: String,
    pub ntp_enabled: bool,
    pub ntp_synced: bool,
    pub local_rtc: bool,
    pub local_time_str: String,
    pub timedatectl_available: bool,
    pub timezones: Vec<String>,
    /// Currently active NTP server reported by systemd-timesyncd (e.g. `ptbtime1.ptb.de`).
    #[serde(default)]
    pub ntp_server: String,
    /// Configured custom NTP server list (space-separated, from drop-in or timesyncd).
    #[serde(default)]
    pub custom_ntp_servers: String,
    /// Whether an NTP service exists that timedated can switch on (`CanNTP`).
    #[serde(default)]
    pub can_ntp: bool,
}

pub const POPULAR_TIMEZONES: &[&str] = &[
    "Europe/Berlin",
    "Europe/Vienna",
    "Europe/Zurich",
    "Europe/London",
    "Europe/Paris",
    "UTC",
    "America/New_York",
    "America/Los_Angeles",
    "Asia/Tokyo",
];

/// The fields of `timedatectl show` Settings uses.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TimedateShow {
    pub timezone: String,
    pub ntp: bool,
    pub synced: bool,
    pub local_rtc: bool,
    pub can_ntp: bool,
}

pub fn parse_timedatectl_show(output: &str) -> TimedateShow {
    let mut out = TimedateShow::default();
    let yes = |v: &str| v.eq_ignore_ascii_case("yes") || v == "1";
    for line in output.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "Timezone" => out.timezone = v.to_string(),
            "NTP" => out.ntp = yes(v),
            "NTPSynchronized" => out.synced = yes(v),
            "LocalRTC" => out.local_rtc = yes(v),
            "CanNTP" => out.can_ntp = yes(v),
            _ => {}
        }
    }
    out
}

fn fallback_timezone() -> String {
    if let Ok(tz) = fs::read_to_string("/etc/timezone") {
        let t = tz.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    if let Ok(link) = fs::read_link("/etc/localtime") {
        let s = link.to_string_lossy();
        if let Some((_, rest)) = s.split_once("zoneinfo/") {
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    "UTC".to_string()
}

fn current_local_time_str() -> String {
    run_cmd_timeout(
        "date",
        &["+%Y-%m-%d %H:%M:%S (%Z)"],
        Duration::from_millis(500),
    )
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    .unwrap_or_default()
}

const TIMESYNCD_DROPIN_DIR: &str = "/etc/systemd/timesyncd.conf.d";
const TIMESYNCD_DROPIN_PATH: &str = "/etc/systemd/timesyncd.conf.d/90-vexel-ntp.conf";

pub fn parse_timesync_show(output: &str) -> (String, String) {
    let mut server = String::new();
    let mut sys_servers = String::new();
    for line in output.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "ServerName" => server = v.to_string(),
            "SystemNTPServers" => sys_servers = v.to_string(),
            _ => {}
        }
    }
    (server, sys_servers)
}

fn read_custom_ntp_dropin() -> Option<String> {
    let content = fs::read_to_string(TIMESYNCD_DROPIN_PATH).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("NTP=") {
            let val = rest.trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

pub fn query_datetime_snapshot(include_zones: bool) -> DateTimeSnapshot {
    let mut snap = DateTimeSnapshot {
        local_time_str: current_local_time_str(),
        ..Default::default()
    };
    let t = Duration::from_millis(1500);
    if let Some(out) = run_cmd_timeout("timedatectl", &["show"], t) {
        if out.status.success() {
            snap.timedatectl_available = true;
            let show = parse_timedatectl_show(&String::from_utf8_lossy(&out.stdout));
            snap.timezone = if show.timezone.is_empty() {
                fallback_timezone()
            } else {
                show.timezone
            };
            snap.ntp_enabled = show.ntp;
            snap.ntp_synced = show.synced;
            snap.local_rtc = show.local_rtc;
            snap.can_ntp = show.can_ntp;
        }
    }
    if let Some(custom) = read_custom_ntp_dropin() {
        snap.custom_ntp_servers = custom;
    }
    if let Some(out) = run_cmd_timeout(
        "timedatectl",
        &["show-timesync"],
        Duration::from_millis(800),
    ) {
        if out.status.success() {
            let (srv, sys_srvs) = parse_timesync_show(&String::from_utf8_lossy(&out.stdout));
            snap.ntp_server = srv;
            if snap.custom_ntp_servers.is_empty() && !sys_srvs.is_empty() {
                snap.custom_ntp_servers = sys_srvs;
            }
        }
    }
    if snap.timezone.is_empty() {
        snap.timezone = fallback_timezone();
    }
    if include_zones {
        if let Some(out) =
            run_cmd_timeout("timedatectl", &["list-timezones"], Duration::from_secs(2))
        {
            if out.status.success() {
                snap.timezones = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
            }
        }
        if snap.timezones.is_empty() {
            snap.timezones = POPULAR_TIMEZONES.iter().map(|s| s.to_string()).collect();
        }
    }
    snap
}

/// timedated answers with this when the caller is not authorized and no polkit agent could
/// ask the user (e.g. Settings started outside a session that runs vexel-polkit).
fn needs_agentless_auth(stderr: &str) -> bool {
    stderr.contains("Interactive authentication required")
}

fn run_timedatectl_priv(args: &[&str], ok_msg: &str) -> Result<String, String> {
    // timedatectl asks timedated over D-Bus, and polkit lets the session's agent prompt for the
    // password itself, so the direct call needs time for that dialog. Only when no agent can
    // prompt is the same command retried as root; any other failure (wrong password, dialog
    // cancelled, NTP unsupported) would just fail again behind a second dialog.
    let direct = run_cmd_timeout("timedatectl", args, super::PRIV_TIMEOUT);
    match direct {
        Some(ref out) if out.status.success() => Ok(ok_msg.to_string()),
        Some(ref out) if needs_agentless_auth(&String::from_utf8_lossy(&out.stderr)) => {
            super::run_privileged_msg("timedatectl", args, None, ok_msg)
        }
        _ => cmd_result_msg(direct, ok_msg),
    }
}

/// Whether timedated knows an NTP service it can switch (systemd-timesyncd or another unit
/// listed in ntp-units.d). NixOS VMs and containers turn timesyncd off, for example.
pub fn can_ntp() -> bool {
    run_cmd_timeout(
        "timedatectl",
        &["show", "-p", "CanNTP", "--value"],
        Duration::from_millis(1500),
    )
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
    .unwrap_or(false)
}

pub fn set_ntp(enabled: bool) -> Result<String, String> {
    if enabled && !can_ntp() {
        return Err(vexel_i18n::t("sys.time.ntp_unavailable"));
    }
    run_timedatectl_priv(
        &["set-ntp", if enabled { "true" } else { "false" }],
        &vexel_i18n::t(if enabled {
            "sys.time.ntp_enabled"
        } else {
            "sys.time.ntp_disabled"
        }),
    )
}

/// English text of the error for switching on NTP when no NTP service is installed
/// (`sys.time.ntp_unavailable` in the catalogue, which is what [`set_ntp`] returns).
pub const NTP_UNAVAILABLE: &str =
    "No time sync service is available (systemd-timesyncd is disabled on this system)";

pub fn set_timezone(tz: &str) -> Result<String, String> {
    let trimmed = tz.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
    {
        return Err(vexel_i18n::t("sys.time.bad_timezone"));
    }
    run_timedatectl_priv(
        &["set-timezone", trimmed],
        &vexel_i18n::tf("sys.time.timezone_set", &[("tz", trimmed)]),
    )
}

/// Sets system clock manually (`YYYY-MM-DD HH:MM` or `YYYY-MM-DD HH:MM:SS`).
pub fn set_manual_time(datetime_str: &str) -> Result<String, String> {
    let trimmed = datetime_str.trim();
    let normalized = if trimmed.len() == 16 && trimmed.chars().nth(10) == Some(' ') {
        format!("{trimmed}:00")
    } else {
        trimmed.to_string()
    };
    if normalized.len() != 19
        || normalized.as_bytes()[4] != b'-'
        || normalized.as_bytes()[7] != b'-'
        || normalized.as_bytes()[10] != b' '
        || normalized.as_bytes()[13] != b':'
        || normalized.as_bytes()[16] != b':'
    {
        return Err(vexel_i18n::t("sys.time.bad_time_format"));
    }
    let _ = set_ntp(false);
    run_timedatectl_priv(
        &["set-time", &normalized],
        &vexel_i18n::tf("sys.time.time_set", &[("time", &normalized)]),
    )
}

/// Validates and normalizes a whitespace- or comma-separated list of NTP server hostnames/IPs.
pub fn normalize_ntp_servers(raw: &str) -> Result<String, String> {
    let tokens: Vec<&str> = raw
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for tok in &tokens {
        if tok.len() > 253
            || !tok
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '_'))
        {
            return Err(vexel_i18n::tf(
                "sys.time.bad_ntp_server",
                &[("server", tok)],
            ));
        }
    }
    Ok(tokens.join(" "))
}

/// Configures custom NTP server(s) via `/etc/systemd/timesyncd.conf.d/90-vexel-ntp.conf`
/// and restarts `systemd-timesyncd`. Passing an empty string resets to system defaults.
pub fn set_ntp_servers(raw: &str) -> Result<String, String> {
    let normalized = normalize_ntp_servers(raw)?;
    let (script, ok_msg) = if normalized.is_empty() {
        (
            format!("rm -f {TIMESYNCD_DROPIN_PATH} && systemctl restart systemd-timesyncd.service"),
            vexel_i18n::t("sys.time.ntp_server_reset"),
        )
    } else {
        (
            format!(
                "mkdir -p {TIMESYNCD_DROPIN_DIR} && printf '[Time]\\nNTP=%s\\n' '{normalized}' > {TIMESYNCD_DROPIN_PATH} && systemctl restart systemd-timesyncd.service"
            ),
            vexel_i18n::tf("sys.time.ntp_server_set", &[("servers", &normalized)]),
        )
    };
    let direct = run_cmd_timeout("sh", &["-c", &script], Duration::from_secs(6));
    if let Some(ref out) = direct {
        if out.status.success() {
            return Ok(ok_msg);
        }
    }
    super::run_privileged_msg("sh", &["-c", &script], None, &ok_msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timedatectl_show_output() {
        let raw = "\
Timezone=Europe/Berlin
LocalRTC=no
CanNTP=yes
NTP=yes
NTPSynchronized=yes
TimeUSec=Sun 2026-12-13 11:20:00 CET
";
        let show = parse_timedatectl_show(raw);
        assert_eq!(show.timezone, "Europe/Berlin");
        assert!(show.ntp);
        assert!(show.synced);
        assert!(!show.local_rtc);
        assert!(show.can_ntp);
        assert!(!parse_timedatectl_show("CanNTP=no\n").can_ntp);
    }

    #[test]
    fn only_agentless_auth_failures_retry_as_root() {
        assert!(needs_agentless_auth(
            "Failed to set ntp: Interactive authentication required."
        ));
        assert!(!needs_agentless_auth(
            "Failed to set ntp: NTP not supported"
        ));
        assert!(!needs_agentless_auth("Failed to set ntp: Access denied"));
    }

    #[test]
    fn validates_manual_time_format() {
        assert!(set_manual_time("bad").is_err());
        assert!(set_manual_time("2026/12/13 10:00").is_err());
    }

    #[test]
    fn parses_and_validates_ntp_servers() {
        let (srv, sys) = parse_timesync_show(
            "ServerName=ptbtime1.ptb.de\nSystemNTPServers=0.de.pool.ntp.org 1.de.pool.ntp.org\n",
        );
        assert_eq!(srv, "ptbtime1.ptb.de");
        assert_eq!(sys, "0.de.pool.ntp.org 1.de.pool.ntp.org");
        assert_eq!(
            normalize_ntp_servers("ptbtime1.ptb.de, 1.pool.ntp.org").unwrap(),
            "ptbtime1.ptb.de 1.pool.ntp.org"
        );
        assert_eq!(normalize_ntp_servers("   ").unwrap(), "");
        assert!(normalize_ntp_servers("pool.ntp.org; rm -rf /").is_err());
    }
}
