//! Auto-learned monitor layouts (docked / undocked), kept apart from `vexel.kdl`.
//!
//! The compositor remembers the last arrangement the user picked for a set of
//! connected monitors in `$XDG_STATE_HOME/vexel/output-profiles.json` and restores
//! it on hotplug. `vexel.kdl` stays user-owned: its `outputs {}` entries always win
//! over learned values, field by field.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::OutputConfig;
use crate::ipc::OutputTransform;

/// Profile key (see [`crate::output_profile_key`]) → output name → settings.
pub type OutputProfileMap = HashMap<String, HashMap<String, OutputConfig>>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LearnedOutputProfiles {
    #[serde(default)]
    pub profiles: OutputProfileMap,
}

impl LearnedOutputProfiles {
    /// `$XDG_STATE_HOME/vexel/output-profiles.json` (fallback `~/.local/state`).
    pub fn default_path() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
        Some(base.join("vexel").join("output-profiles.json"))
    }

    /// Missing or unreadable files yield an empty set; a broken file is never fatal.
    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Write via a temp file in the same directory + rename, so a crash never
    /// leaves a truncated file behind.
    pub fn save_atomic(&self, path: &Path) -> std::io::Result<()> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir)?;
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let tmp = dir.join(format!(
            ".{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("output-profiles"),
            std::process::id()
        ));
        {
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&json)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)
    }

    pub fn lookup(
        &self,
        full_key: &str,
        connector_key: &str,
    ) -> Option<&HashMap<String, OutputConfig>> {
        self.profiles
            .get(full_key)
            .or_else(|| self.profiles.get(connector_key))
    }
}

/// Per-field merge: everything the user set explicitly in `vexel.kdl` wins, learned
/// values only fill the gaps. `primary` is decided by the caller across all outputs.
pub fn merge_output_config(
    explicit: Option<&OutputConfig>,
    learned: Option<&OutputConfig>,
) -> OutputConfig {
    let explicit = explicit.cloned().unwrap_or_default();
    let Some(learned) = learned else {
        return explicit;
    };
    OutputConfig {
        scale: explicit.scale.or(learned.scale),
        x: explicit.x.or(learned.x),
        y: explicit.y.or(learned.y),
        transform: if explicit.transform != OutputTransform::Normal {
            explicit.transform
        } else {
            learned.transform
        },
        primary: explicit.primary,
        mode: explicit.mode.or_else(|| learned.mode.clone()),
    }
}

/// Parse `"WIDTHxHEIGHT"` or `"WIDTHxHEIGHT@HZ"` (Hz may be fractional) into
/// `(width, height, refresh_mhz)`.
pub fn parse_output_mode(mode: &str) -> Option<(i32, i32, Option<i32>)> {
    let mode = mode.trim();
    let (size, refresh) = match mode.split_once('@') {
        Some((s, r)) => (s, Some(r)),
        None => (mode, None),
    };
    let (w, h) = size.split_once(['x', 'X'])?;
    let w: i32 = w.trim().parse().ok()?;
    let h: i32 = h.trim().parse().ok()?;
    if !(320..=16384).contains(&w) || !(200..=16384).contains(&h) {
        return None;
    }
    let refresh_mhz = match refresh {
        Some(r) => {
            let hz: f64 = r.trim().trim_end_matches("Hz").trim().parse().ok()?;
            if !(1.0..=1000.0).contains(&hz) {
                return None;
            }
            Some((hz * 1000.0).round() as i32)
        }
        None => None,
    };
    Some((w, h, refresh_mhz))
}

/// Canonical mode string written into profiles, e.g. `"2560x1440@143.97"`.
pub fn format_output_mode(width: i32, height: i32, refresh_mhz: i32) -> String {
    let hz = refresh_mhz as f64 / 1000.0;
    if (hz - hz.round()).abs() < 0.005 {
        format!("{width}x{height}@{}", hz.round() as i64)
    } else {
        format!("{width}x{height}@{hz:.2}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_fields_win_learned_fill_gaps() {
        let explicit = OutputConfig {
            scale: Some(1.25),
            ..Default::default()
        };
        let learned = OutputConfig {
            scale: Some(2.0),
            x: Some(2560),
            y: Some(0),
            transform: OutputTransform::Rotate90,
            primary: true,
            mode: Some("1920x1080@60".into()),
        };
        let m = merge_output_config(Some(&explicit), Some(&learned));
        assert_eq!(m.scale, Some(1.25));
        assert_eq!(m.x, Some(2560));
        assert_eq!(m.transform, OutputTransform::Rotate90);
        assert_eq!(m.mode.as_deref(), Some("1920x1080@60"));
        assert!(
            !m.primary,
            "primary is decided across outputs by the caller"
        );
        assert_eq!(merge_output_config(Some(&explicit), None), explicit);
    }

    #[test]
    fn parses_and_formats_modes() {
        assert_eq!(parse_output_mode("1920x1080"), Some((1920, 1080, None)));
        assert_eq!(
            parse_output_mode("2560x1440@143.97"),
            Some((2560, 1440, Some(143_970)))
        );
        assert_eq!(
            parse_output_mode(" 3840X2160@60Hz "),
            Some((3840, 2160, Some(60_000)))
        );
        assert_eq!(parse_output_mode("abc"), None);
        assert_eq!(parse_output_mode("10x10@60"), None);
        assert_eq!(format_output_mode(1920, 1080, 60_000), "1920x1080@60");
        assert_eq!(format_output_mode(2560, 1440, 143_970), "2560x1440@143.97");
        let s = format_output_mode(2560, 1440, 59_951);
        assert_eq!(parse_output_mode(&s), Some((2560, 1440, Some(59_950))));
    }

    #[test]
    fn saves_atomically_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("vexel-profiles-test-{}", std::process::id()));
        let path = dir.join("output-profiles.json");
        let mut learned = LearnedOutputProfiles::default();
        let mut set = HashMap::new();
        set.insert(
            "eDP-1".to_string(),
            OutputConfig {
                scale: Some(1.5),
                x: Some(0),
                y: Some(0),
                ..Default::default()
            },
        );
        learned.profiles.insert("eDP-1@BOE".into(), set);
        learned.save_atomic(&path).unwrap();
        assert_eq!(LearnedOutputProfiles::load(&path), learned);
        assert!(learned.lookup("eDP-1@BOE", "eDP-1").is_some());
        assert!(learned.lookup("other", "eDP-1").is_none());
        // Garbage is ignored, never fatal.
        fs::write(&path, b"{not json").unwrap();
        assert_eq!(
            LearnedOutputProfiles::load(&path),
            LearnedOutputProfiles::default()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
