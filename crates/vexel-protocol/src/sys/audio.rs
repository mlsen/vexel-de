use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{cmd_result_msg, run_cmd_timeout};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevice {
    pub index: u32,
    pub name: String,
    pub description: String,
    pub volume_pct: u8,
    pub muted: bool,
    pub is_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStream {
    pub index: u32,
    pub app_name: String,
    pub media_name: String,
    pub volume_pct: u8,
    pub muted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSnapshot {
    pub available: bool,
    pub sinks: Vec<AudioDevice>,
    pub sources: Vec<AudioDevice>,
    pub streams: Vec<AudioStream>,
}

impl AudioSnapshot {
    pub fn default_sink(&self) -> Option<&AudioDevice> {
        self.sinks
            .iter()
            .find(|s| s.is_default)
            .or_else(|| self.sinks.first())
    }

    pub fn default_source(&self) -> Option<&AudioDevice> {
        self.sources
            .iter()
            .find(|s| s.is_default)
            .or_else(|| self.sources.first())
    }
}

fn extract_volume_pct(vol_val: &Value) -> u8 {
    let Some(obj) = vol_val.as_object() else {
        return 0;
    };
    let mut sum: u32 = 0;
    let mut cnt: u32 = 0;
    for ch in obj.values() {
        if let Some(pct_str) = ch.get("value_percent").and_then(|v| v.as_str()) {
            if let Some(n) = pct_str
                .trim()
                .strip_suffix('%')
                .and_then(|s| s.parse::<u32>().ok())
            {
                sum += n.min(150);
                cnt += 1;
            }
        }
    }
    (sum + cnt / 2).checked_div(cnt).unwrap_or(0).min(150) as u8
}

pub fn parse_pactl_devices_json(
    json_str: &str,
    default_name: &str,
    skip_monitors: bool,
) -> Vec<AudioDevice> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json_str) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if name.is_empty() {
            continue;
        }
        if skip_monitors {
            let is_mon = item
                .get("monitor_source_of")
                .and_then(|v| v.as_str())
                .is_some()
                || name.ends_with(".monitor");
            if is_mon {
                continue;
            }
        }
        let index = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let description = item
            .get("description")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&name)
            .to_string();
        let muted = item.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
        let volume_pct = item
            .get("volume")
            .map(extract_volume_pct)
            .unwrap_or(50)
            .min(100);
        let is_default = !default_name.is_empty() && name == default_name;
        out.push(AudioDevice {
            index,
            name,
            description,
            volume_pct,
            muted,
            is_default,
        });
    }
    out.sort_by(|a, b| {
        b.is_default.cmp(&a.is_default).then_with(|| {
            a.description
                .to_ascii_lowercase()
                .cmp(&b.description.to_ascii_lowercase())
        })
    });
    out
}

pub fn parse_pactl_streams_json(json_str: &str) -> Vec<AudioStream> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json_str) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let index = item.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let muted = item.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
        let volume_pct = item
            .get("volume")
            .map(extract_volume_pct)
            .unwrap_or(100)
            .min(100);
        let props = item.get("properties");
        let app_name = props
            .and_then(|p| p.get("application.name"))
            .and_then(|v| v.as_str())
            .or_else(|| {
                props
                    .and_then(|p| p.get("application.process.binary"))
                    .and_then(|v| v.as_str())
            })
            .map(str::to_string)
            .unwrap_or_else(|| vexel_i18n::t("sys.audio.app_fallback"));
        let media_name = props
            .and_then(|p| p.get("media.name"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out.push(AudioStream {
            index,
            app_name,
            media_name,
            volume_pct,
            muted,
        });
    }
    out
}

pub fn query_audio_snapshot() -> AudioSnapshot {
    let mut snap = AudioSnapshot::default();
    let t = Duration::from_millis(1200);

    let default_sink = run_cmd_timeout("pactl", &["get-default-sink"], t)
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    let default_source = run_cmd_timeout("pactl", &["get-default-source"], t)
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    if let Some(out) = run_cmd_timeout("pactl", &["--format=json", "list", "sinks"], t) {
        if out.status.success() {
            snap.available = true;
            snap.sinks = parse_pactl_devices_json(
                &String::from_utf8_lossy(&out.stdout),
                &default_sink,
                false,
            );
        }
    }
    if let Some(out) = run_cmd_timeout("pactl", &["--format=json", "list", "sources"], t) {
        if out.status.success() {
            snap.available = true;
            snap.sources = parse_pactl_devices_json(
                &String::from_utf8_lossy(&out.stdout),
                &default_source,
                true,
            );
        }
    }
    if let Some(out) = run_cmd_timeout("pactl", &["--format=json", "list", "sink-inputs"], t) {
        if out.status.success() {
            snap.streams = parse_pactl_streams_json(&String::from_utf8_lossy(&out.stdout));
        }
    }
    snap
}

pub fn set_default_sink(name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "pactl",
            &["set-default-sink", name],
            Duration::from_millis(1500),
        ),
        &vexel_i18n::t("sys.audio.output_updated"),
    )
}

pub fn set_default_source(name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "pactl",
            &["set-default-source", name],
            Duration::from_millis(1500),
        ),
        &vexel_i18n::t("sys.audio.input_updated"),
    )
}

pub fn set_sink_volume(target: &str, pct: u8) -> Result<String, String> {
    let pct_arg = format!("{}%", pct.min(100));
    let t = Duration::from_millis(1200);
    let _ = run_cmd_timeout("pactl", &["set-sink-mute", target, "0"], t);
    cmd_result_msg(
        run_cmd_timeout("pactl", &["set-sink-volume", target, &pct_arg], t),
        &vexel_i18n::t("sys.audio.volume_updated"),
    )
}

pub fn set_sink_mute(target: &str, mute: bool) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "pactl",
            &["set-sink-mute", target, if mute { "1" } else { "0" }],
            Duration::from_millis(1200),
        ),
        &vexel_i18n::t(if mute {
            "sys.audio.muted"
        } else {
            "sys.audio.unmuted"
        }),
    )
}

pub fn set_source_volume(target: &str, pct: u8) -> Result<String, String> {
    let pct_arg = format!("{}%", pct.min(100));
    let t = Duration::from_millis(1200);
    let _ = run_cmd_timeout("pactl", &["set-source-mute", target, "0"], t);
    cmd_result_msg(
        run_cmd_timeout("pactl", &["set-source-volume", target, &pct_arg], t),
        &vexel_i18n::t("sys.audio.mic_volume_updated"),
    )
}

pub fn set_source_mute(target: &str, mute: bool) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "pactl",
            &["set-source-mute", target, if mute { "1" } else { "0" }],
            Duration::from_millis(1200),
        ),
        &vexel_i18n::t(if mute {
            "sys.audio.mic_muted"
        } else {
            "sys.audio.mic_unmuted"
        }),
    )
}

/// Toggles the source mute state in one `pactl` call (no snapshot query needed first).
pub fn toggle_source_mute(target: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "pactl",
            &["set-source-mute", target, "toggle"],
            Duration::from_millis(1200),
        ),
        &vexel_i18n::t("sys.audio.mic_mute_toggled"),
    )
}

pub fn set_stream_volume(index: u32, pct: u8) -> Result<String, String> {
    let idx = index.to_string();
    let pct_arg = format!("{}%", pct.min(100));
    let t = Duration::from_millis(1200);
    let _ = run_cmd_timeout("pactl", &["set-sink-input-mute", &idx, "0"], t);
    cmd_result_msg(
        run_cmd_timeout("pactl", &["set-sink-input-volume", &idx, &pct_arg], t),
        &vexel_i18n::t("sys.audio.app_volume_updated"),
    )
}

pub fn set_stream_mute(index: u32, mute: bool) -> Result<String, String> {
    let idx = index.to_string();
    cmd_result_msg(
        run_cmd_timeout(
            "pactl",
            &["set-sink-input-mute", &idx, if mute { "1" } else { "0" }],
            Duration::from_millis(1200),
        ),
        &vexel_i18n::t(if mute {
            "sys.audio.app_muted"
        } else {
            "sys.audio.app_unmuted"
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pactl_json_sinks_sources_and_streams() {
        let sinks_json = r#"[
          {
            "index": 42,
            "name": "alsa_output.pci-0000_00_1f.3.analog-stereo",
            "description": "Built-in Audio Analog Stereo",
            "mute": false,
            "volume": {
              "front-left": { "value_percent": "70%" },
              "front-right": { "value_percent": "70%" }
            }
          },
          {
            "index": 58,
            "name": "bluez_output.11_22_33.a2dp-sink",
            "description": "Sony WH-1000XM5",
            "mute": true,
            "volume": { "front-left": { "value_percent": "55%" } }
          }
        ]"#;
        let sinks = parse_pactl_devices_json(sinks_json, "bluez_output.11_22_33.a2dp-sink", false);
        assert_eq!(sinks.len(), 2);
        assert_eq!(sinks[0].description, "Sony WH-1000XM5");
        assert!(sinks[0].is_default);
        assert!(sinks[0].muted);
        assert_eq!(sinks[0].volume_pct, 55);

        let sources_json = r#"[
          { "index": 1, "name": "alsa_output.analog.monitor", "description": "Monitor of Built-in", "mute": false, "volume": {} },
          { "index": 2, "name": "alsa_input.analog-stereo", "description": "ThinkPad Internal Mic", "mute": false, "volume": { "mono": { "value_percent": "80%" } } }
        ]"#;
        let sources = parse_pactl_devices_json(sources_json, "alsa_input.analog-stereo", true);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].description, "ThinkPad Internal Mic");
        assert_eq!(sources[0].volume_pct, 80);

        let streams_json = r#"[
          {
            "index": 103,
            "mute": false,
            "volume": { "front-left": { "value_percent": "60%" } },
            "properties": { "application.name": "Firefox", "media.name": "YouTube" }
          }
        ]"#;
        let streams = parse_pactl_streams_json(streams_json);
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].app_name, "Firefox");
        assert_eq!(streams[0].media_name, "YouTube");
        assert_eq!(streams[0].volume_pct, 60);
    }
}
