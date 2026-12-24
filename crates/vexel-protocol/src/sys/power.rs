use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{cmd_result_msg, run_cmd_timeout, run_privileged_msg};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerProfile {
    PowerSaver,
    Balanced,
    Performance,
}

impl PowerProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PowerSaver => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    /// Catalogue key of the profile's name.
    pub fn label_key(self) -> &'static str {
        match self {
            Self::PowerSaver => "settings.power.prof_saver",
            Self::Balanced => "settings.power.prof_balanced",
            Self::Performance => "settings.power.prof_perf",
        }
    }

    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "power-saver" | "powersaver" => Some(Self::PowerSaver),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatteryDetail {
    pub name: String,
    pub percent: u8,
    pub status: String,
    pub power_watts: Option<f32>,
    pub health_pct: Option<u8>,
    pub cycle_count: Option<u32>,
    pub charge_limit_pct: Option<u8>,
    pub supports_charge_limit: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PowerSnapshot {
    pub profiles_available: bool,
    pub active_profile: Option<PowerProfile>,
    pub available_profiles: Vec<PowerProfile>,
    pub batteries: Vec<BatteryDetail>,
    pub on_ac: bool,
}

pub fn parse_powerprofilesctl_list(output: &str) -> (Option<PowerProfile>, Vec<PowerProfile>) {
    let mut active = None;
    let mut available = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        let is_active = trimmed.starts_with('*');
        let rest = trimmed.trim_start_matches('*').trim();
        if let Some(slug) = rest.strip_suffix(':') {
            if let Some(p) = PowerProfile::from_str_opt(slug) {
                if !available.contains(&p) {
                    available.push(p);
                }
                if is_active {
                    active = Some(p);
                }
            }
        }
    }
    (active, available)
}

fn read_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

pub fn query_power_snapshot() -> PowerSnapshot {
    let mut snap = PowerSnapshot::default();
    let t = Duration::from_millis(1200);

    if let Some(out) = run_cmd_timeout("powerprofilesctl", &["list"], t) {
        if out.status.success() {
            let (active, avail) =
                parse_powerprofilesctl_list(&String::from_utf8_lossy(&out.stdout));
            if !avail.is_empty() {
                snap.profiles_available = true;
                snap.active_profile = active;
                snap.available_profiles = avail;
            }
        }
    }
    if snap.active_profile.is_none() {
        if let Some(out) = run_cmd_timeout("powerprofilesctl", &["get"], t) {
            if out.status.success() {
                if let Some(p) = PowerProfile::from_str_opt(&String::from_utf8_lossy(&out.stdout)) {
                    snap.profiles_available = true;
                    snap.active_profile = Some(p);
                    if snap.available_profiles.is_empty() {
                        snap.available_profiles = vec![
                            PowerProfile::PowerSaver,
                            PowerProfile::Balanced,
                            PowerProfile::Performance,
                        ];
                    }
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir("/sys/class/power_supply") {
        let mut names: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
        names.sort();
        for path in names {
            let kind = fs::read_to_string(path.join("type")).unwrap_or_default();
            let kind_t = kind.trim();
            if kind_t.eq_ignore_ascii_case("Mains") {
                if read_u64(&path.join("online")) == Some(1) {
                    snap.on_ac = true;
                }
                continue;
            }
            if !kind_t.eq_ignore_ascii_case("Battery") {
                continue;
            }
            if read_u64(&path.join("present")) == Some(0) {
                continue;
            }
            if fs::read_to_string(path.join("scope"))
                .map(|s| s.trim().eq_ignore_ascii_case("Device"))
                .unwrap_or(false)
            {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "BAT0".to_string());
            let percent = read_u64(&path.join("capacity")).unwrap_or(0).min(100) as u8;
            let status = fs::read_to_string(path.join("status"))
                .unwrap_or_else(|_| "Unknown".to_string())
                .trim()
                .to_string();
            let power_watts = read_u64(&path.join("power_now"))
                .map(|uw| uw as f32 / 1_000_000.0)
                .or_else(|| {
                    let cur = read_u64(&path.join("current_now"))?;
                    let volt = read_u64(&path.join("voltage_now"))?;
                    Some((cur as f64 * volt as f64 / 1e12) as f32)
                });
            let health_pct = read_u64(&path.join("energy_full"))
                .zip(read_u64(&path.join("energy_full_design")))
                .or_else(|| {
                    read_u64(&path.join("charge_full"))
                        .zip(read_u64(&path.join("charge_full_design")))
                })
                .and_then(|(full, design)| {
                    if design == 0 {
                        return None;
                    }
                    let pct = ((full as u128) * 100 + (design as u128) / 2) / (design as u128);
                    Some(pct.min(100) as u8)
                });
            let cycle_count = read_u64(&path.join("cycle_count"))
                .filter(|&c| c > 0)
                .map(|c| c as u32);
            let limit_path = path.join("charge_control_end_threshold");
            let supports_charge_limit = limit_path.exists();
            let charge_limit_pct = if supports_charge_limit {
                read_u64(&limit_path).map(|v| v.min(100) as u8)
            } else {
                None
            };
            snap.batteries.push(BatteryDetail {
                name,
                percent,
                status,
                power_watts,
                health_pct,
                cycle_count,
                charge_limit_pct,
                supports_charge_limit,
            });
        }
    }

    snap
}

/// A battery's `status` from sysfs (`Charging`, `Not charging`, …) in the user's language;
/// a value the kernel adds later is shown as it is.
pub fn battery_status_label(status: &str) -> String {
    let key = match status.trim().to_ascii_lowercase().as_str() {
        "charging" => "sys.power.bat_charging",
        "discharging" => "sys.power.bat_discharging",
        "full" => "sys.power.bat_full",
        "not charging" => "sys.power.bat_not_charging",
        "unknown" | "" => "common.unknown",
        _ => return status.trim().to_string(),
    };
    vexel_i18n::t(key)
}

pub fn set_power_profile(profile: PowerProfile) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "powerprofilesctl",
            &["set", profile.as_str()],
            Duration::from_millis(2000),
        ),
        &vexel_i18n::tf(
            "sys.power.profile_set",
            &[("profile", &vexel_i18n::t(profile.label_key()))],
        ),
    )
}

pub fn set_charge_limit(bat_name: &str, pct: u8) -> Result<String, String> {
    if !bat_name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(vexel_i18n::t("sys.power.bad_battery"));
    }
    let clamped = pct.clamp(50, 100);
    let path = format!("/sys/class/power_supply/{bat_name}/charge_control_end_threshold");
    let val = format!("{clamped}\n");
    let ok_msg = vexel_i18n::tf(
        "sys.power.charge_limit_set",
        &[("pct", &clamped.to_string())],
    );
    if fs::write(&path, &val).is_ok() {
        return Ok(ok_msg);
    }
    run_privileged_msg("tee", &[&path], Some(&val), &ok_msg)
}

pub fn suspend_system() -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout("systemctl", &["suspend"], Duration::from_secs(5)),
        &vexel_i18n::t("sys.power.suspending"),
    )
}

/// What keeps the machine from going to sleep by itself: the kinds a program (a download, a
/// backup, a running update) blocks at logind, if `idle` or `sleep` is among them.
pub fn idle_suspend_blocker() -> Option<String> {
    let out = run_cmd_timeout(
        "busctl",
        &[
            "get-property",
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "BlockInhibited",
        ],
        Duration::from_secs(5),
    )?;
    parse_idle_blocker(&String::from_utf8_lossy(&out.stdout))
}

/// Parses `busctl get-property … BlockInhibited`: `s "handle-lid-switch:sleep"`.
fn parse_idle_blocker(out: &str) -> Option<String> {
    let kinds = out.trim().strip_prefix("s \"")?.strip_suffix('"')?;
    kinds
        .split(':')
        .any(|k| matches!(k, "idle" | "sleep"))
        .then(|| kinds.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_can_keep_the_machine_awake() {
        let blocked = |out| parse_idle_blocker(out);
        assert_eq!(blocked("s \"\"\n"), None);
        assert_eq!(blocked("s \"handle-lid-switch:handle-power-key\"\n"), None);
        assert_eq!(blocked("s \"idle\"\n").as_deref(), Some("idle"));
        assert_eq!(
            blocked("s \"shutdown:sleep\"\n").as_deref(),
            Some("shutdown:sleep")
        );
        assert_eq!(blocked(""), None);
    }

    #[test]
    fn parses_powerprofilesctl_list_output() {
        let raw = "\
  performance:
    CpuDriver:\tintel_pstate
* balanced:
    CpuDriver:\tintel_pstate
  power-saver:
    CpuDriver:\tintel_pstate
";
        let (active, avail) = parse_powerprofilesctl_list(raw);
        assert_eq!(active, Some(PowerProfile::Balanced));
        assert_eq!(
            avail,
            vec![
                PowerProfile::Performance,
                PowerProfile::Balanced,
                PowerProfile::PowerSaver
            ]
        );
    }
}
