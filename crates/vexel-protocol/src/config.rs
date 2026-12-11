use std::collections::HashMap;
use std::fs;
use std::path::Path;

use kdl::KdlDocument;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ipc::SnapZone;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse KDL config: {0}")]
    Parse(#[from] kdl::KdlError),
    #[error("invalid config value: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Modifiers {
    pub super_key: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BindAction {
    Spawn(String),
    Snap(SnapZone),
    ToggleMaximize,
    CloseFocused,
    ToggleLauncher,
    ToggleStartMenu,
    SetTheme(String),
    SetScale(f32),
    Reload,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Keybind {
    pub mods: Modifiers,
    pub key: String,
    pub action: BindAction,
}

impl Keybind {
    pub fn combo_string(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.mods.super_key {
            parts.push("Super");
        }
        if self.mods.ctrl {
            parts.push("Ctrl");
        }
        if self.mods.alt {
            parts.push("Alt");
        }
        if self.mods.shift {
            parts.push("Shift");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VexelConfig {
    pub theme: String,
    pub ui_scale: Option<f32>,
    #[serde(default)]
    pub output_scales: HashMap<String, f32>,
    #[serde(default)]
    pub pinned_apps: Vec<String>,
    #[serde(default)]
    pub wallpaper: Option<String>,
    #[serde(default)]
    pub idle_lock_secs: Option<u64>,
    pub keybinds: Vec<Keybind>,
}

impl Default for VexelConfig {
    fn default() -> Self {
        Self {
            theme: "slate-carbon".to_string(),
            ui_scale: Some(1.15),
            output_scales: HashMap::new(),
            pinned_apps: vec![
                "vexel-term".to_string(),
                "vexel-files".to_string(),
                "vexel-settings".to_string(),
            ],
            wallpaper: None,
            idle_lock_secs: None,
            keybinds: vec![
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "Return".into(),
                    action: BindAction::Spawn("vexel-term".into()),
                },
                Keybind {
                    mods: Modifiers { alt: true, ..Default::default() },
                    key: "Return".into(),
                    action: BindAction::Spawn("vexel-term".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "e".into(),
                    action: BindAction::Spawn("vexel-files".into()),
                },
                Keybind {
                    mods: Modifiers { alt: true, ..Default::default() },
                    key: "e".into(),
                    action: BindAction::Spawn("vexel-files".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "i".into(),
                    action: BindAction::Spawn("vexel-settings".into()),
                },
                Keybind {
                    mods: Modifiers { alt: true, ..Default::default() },
                    key: "i".into(),
                    action: BindAction::Spawn("vexel-settings".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "l".into(),
                    action: BindAction::Spawn("vexel-lock".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "v".into(),
                    action: BindAction::Spawn("vexel-clip".into()),
                },
                Keybind {
                    mods: Modifiers { alt: true, ..Default::default() },
                    key: "v".into(),
                    action: BindAction::Spawn("vexel-clip".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, shift: true, ..Default::default() },
                    key: "s".into(),
                    action: BindAction::Spawn("vexel-shot".into()),
                },
                Keybind {
                    mods: Modifiers { alt: true, shift: true, ..Default::default() },
                    key: "s".into(),
                    action: BindAction::Spawn("vexel-shot".into()),
                },
                Keybind {
                    mods: Modifiers::default(),
                    key: "Print".into(),
                    action: BindAction::Spawn("vexel-shot".into()),
                },
                Keybind {
                    mods: Modifiers { ctrl: true, shift: true, ..Default::default() },
                    key: "Escape".into(),
                    action: BindAction::Spawn("vexel-taskmgr".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "Escape".into(),
                    action: BindAction::Spawn("vexel-taskmgr".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "Left".into(),
                    action: BindAction::Snap(SnapZone::Left),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "Right".into(),
                    action: BindAction::Snap(SnapZone::Right),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "Up".into(),
                    action: BindAction::ToggleMaximize,
                },
                Keybind {
                    mods: Modifiers { alt: true, ..Default::default() },
                    key: "Left".into(),
                    action: BindAction::Snap(SnapZone::Left),
                },
                Keybind {
                    mods: Modifiers { alt: true, ..Default::default() },
                    key: "Right".into(),
                    action: BindAction::Snap(SnapZone::Right),
                },
                Keybind {
                    mods: Modifiers { alt: true, ..Default::default() },
                    key: "Up".into(),
                    action: BindAction::ToggleMaximize,
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "q".into(),
                    action: BindAction::CloseFocused,
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "1".into(),
                    action: BindAction::SetTheme("slate-carbon".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "2".into(),
                    action: BindAction::SetTheme("frosted-fluent".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "3".into(),
                    action: BindAction::SetTheme("crisp-daylight".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "4".into(),
                    action: BindAction::SetTheme("catppuccin-mocha".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "5".into(),
                    action: BindAction::SetTheme("catppuccin-macchiato".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, ..Default::default() },
                    key: "6".into(),
                    action: BindAction::SetTheme("catppuccin-frappe".into()),
                },
                Keybind {
                    mods: Modifiers { super_key: true, shift: true, ..Default::default() },
                    key: "r".into(),
                    action: BindAction::Reload,
                },
            ],
        }
    }
}

impl VexelConfig {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let raw = fs::read_to_string(path)?;
        Self::from_kdl_str(&raw)
    }

    pub fn from_kdl_str(raw: &str) -> Result<Self, ConfigError> {
        let doc: KdlDocument = raw.parse()?;
        let mut cfg = Self::default();

        if let Some(theme_node) = doc.get("theme") {
            if let Some(val) = theme_node.entries().first().and_then(|e| e.value().as_string()) {
                cfg.theme = val.to_string();
            }
        }

        if let Some(wp_node) = doc.get("wallpaper") {
            if let Some(val) = wp_node.entries().first().and_then(|e| e.value().as_string()) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    cfg.wallpaper = Some(trimmed.to_string());
                }
            }
        }

        if let Some(pinned_node) = doc.get("pinned") {
            if let Some(children) = pinned_node.children() {
                let mut apps = Vec::new();
                for node in children.nodes() {
                    if node.name().value() == "app" {
                        if let Some(val) = node.entries().first().and_then(|e| e.value().as_string()) {
                            let trimmed = val.trim();
                            if !trimmed.is_empty() && !apps.iter().any(|x| x == trimmed) {
                                apps.push(trimmed.to_string());
                            }
                        }
                    }
                }
                cfg.pinned_apps = apps;
            }
        }

        if let Some(idle_node) = doc.get("idle") {
            if let Some(children) = idle_node.children() {
                if let Some(lock_node) = children.get("lock-seconds") {
                    if let Some(secs) = lock_node.entries().first().and_then(|e| e.value().as_i64()) {
                        cfg.idle_lock_secs = if secs > 0 { Some(secs as u64) } else { None };
                    }
                }
            }
        }

        if let Some(ui_node) = doc.get("ui") {
            if let Some(children) = ui_node.children() {
                if let Some(scale_node) = children.get("scale") {
                    if let Some(v) = scale_node.entries().first().map(|e| e.value()) {
                        let scale = v
                            .as_f64()
                            .map(|f| f as f32)
                            .or_else(|| v.as_i64().map(|i| i as f32))
                            .ok_or_else(|| ConfigError::Invalid("ui.scale must be a number".into()))?;
                        if !(0.5..=3.0).contains(&scale) {
                            return Err(ConfigError::Invalid(format!("ui.scale {scale} out of range 0.5..=3.0")));
                        }
                        cfg.ui_scale = Some(scale);
                    }
                }
            }
        }

        if let Some(outputs_node) = doc.get("outputs") {
            if let Some(children) = outputs_node.children() {
                for node in children.nodes() {
                    if node.name().value() != "output" {
                        continue;
                    }
                    let Some(name) = node
                        .entries()
                        .first()
                        .and_then(|e| e.value().as_string())
                    else {
                        continue;
                    };
                    if let Some(out_children) = node.children() {
                        if let Some(scale_node) = out_children.get("scale") {
                            if let Some(v) = scale_node.entries().first().map(|e| e.value()) {
                                let scale = v
                                    .as_f64()
                                    .map(|f| f as f32)
                                    .or_else(|| v.as_i64().map(|i| i as f32))
                                    .ok_or_else(|| {
                                        ConfigError::Invalid(format!(
                                            "output \"{name}\" scale must be a number"
                                        ))
                                    })?;
                                if !(0.5..=3.0).contains(&scale) {
                                    return Err(ConfigError::Invalid(format!(
                                        "output \"{name}\" scale {scale} out of range 0.5..=3.0"
                                    )));
                                }
                                cfg.output_scales.insert(name.to_string(), scale);
                            }
                        }
                    }
                }
            }
        }

        if let Some(kb_node) = doc.get("keybinds") {
            if let Some(children) = kb_node.children() {
                let mut parsed = Vec::new();
                for node in children.nodes() {
                    if node.name().value() != "bind" {
                        continue;
                    }
                    let combo = node
                        .entries()
                        .first()
                        .and_then(|e| e.value().as_string())
                        .ok_or_else(|| ConfigError::Invalid("bind requires key combo string".into()))?;
                    let (mods, key) = parse_combo(combo)?;
                    let action_node = node
                        .children()
                        .and_then(|c| c.nodes().first())
                        .ok_or_else(|| ConfigError::Invalid(format!("bind \"{combo}\" missing action block")))?;
                    let action = parse_action(action_node)?;
                    parsed.push(Keybind { mods, key, action });
                }
                if !parsed.is_empty() {
                    cfg.keybinds = parsed;
                }
            }
        }

        Ok(cfg)
    }

    pub fn to_kdl_string(&self) -> String {
        let mut out = String::new();
        out.push_str("// VEXEL DE — Benutzer-Konfiguration (~/.config/vexel/vexel.kdl)\n");
        out.push_str("// Generiert / bearbeitet via vexel-settings. Live-Reload mit Super+Shift+R.\n\n");
        out.push_str(&format!("theme \"{}\"\n", escape_kdl_str(&self.theme)));
        if let Some(ref wp) = self.wallpaper {
            if !wp.trim().is_empty() {
                out.push_str(&format!("wallpaper \"{}\"\n", escape_kdl_str(wp.trim())));
            }
        }
        out.push('\n');

        if let Some(scale) = self.ui_scale {
            out.push_str("ui {\n");
            out.push_str(&format!("    scale {:.2}\n", scale.clamp(0.5, 3.0)));
            out.push_str("}\n\n");
        }

        if !self.pinned_apps.is_empty() {
            out.push_str("pinned {\n");
            for app in &self.pinned_apps {
                out.push_str(&format!("    app \"{}\"\n", escape_kdl_str(app)));
            }
            out.push_str("}\n\n");
        }

        if let Some(secs) = self.idle_lock_secs.filter(|&s| s > 0) {
            out.push_str("idle {\n");
            out.push_str(&format!("    lock-seconds {secs}\n"));
            out.push_str("}\n\n");
        }

        if !self.output_scales.is_empty() {
            out.push_str("outputs {\n");
            let mut entries: Vec<(&String, &f32)> = self.output_scales.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (name, scale) in entries {
                out.push_str(&format!(
                    "    output \"{}\" {{ scale {:.2}; }}\n",
                    escape_kdl_str(name),
                    scale.clamp(0.5, 3.0)
                ));
            }
            out.push_str("}\n\n");
        }

        out.push_str("keybinds {\n");
        for bind in &self.keybinds {
            let combo = escape_kdl_str(&bind.combo_string());
            let act = format_action_kdl(&bind.action);
            out.push_str(&format!("    bind \"{combo}\" {{ {act}; }}\n"));
        }
        out.push_str("}\n");
        out
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = self.to_kdl_string();
        // Atomic write via temp file in same directory
        let tmp = path.with_extension("kdl.tmp");
        fs::write(&tmp, content)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }
}

fn escape_kdl_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn format_action_kdl(action: &BindAction) -> String {
    match action {
        BindAction::Spawn(cmd) => format!("spawn \"{}\"", escape_kdl_str(cmd)),
        BindAction::Snap(zone) => {
            let z = match zone {
                SnapZone::Left => "left",
                SnapZone::Right => "right",
                SnapZone::Maximize => "maximize",
                SnapZone::TopLeft => "top-left",
                SnapZone::TopRight => "top-right",
                SnapZone::BottomLeft => "bottom-left",
                SnapZone::BottomRight => "bottom-right",
            };
            format!("snap \"{z}\"")
        }
        BindAction::ToggleMaximize => "toggle-maximize".to_string(),
        BindAction::CloseFocused => "close-focused".to_string(),
        BindAction::ToggleLauncher => "toggle-launcher".to_string(),
        BindAction::ToggleStartMenu => "toggle-start-menu".to_string(),
        BindAction::SetTheme(t) => format!("theme \"{}\"", escape_kdl_str(t)),
        BindAction::SetScale(s) => format!("scale {:.2}", s.clamp(0.5, 3.0)),
        BindAction::Reload => "reload".to_string(),
    }
}

fn parse_combo(combo: &str) -> Result<(Modifiers, String), ConfigError> {
    let mut mods = Modifiers::default();
    let mut key: Option<String> = None;

    for part in combo.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "super" | "mod4" | "logo" | "meta" => mods.super_key = true,
            "alt" | "mod1" => mods.alt = true,
            "ctrl" | "control" => mods.ctrl = true,
            "shift" => mods.shift = true,
            _ => key = Some(part.to_string()),
        }
    }

    let key = key.ok_or_else(|| ConfigError::Invalid(format!("missing key in bind \"{combo}\"")))?;
    Ok((mods, key))
}

fn parse_action(node: &kdl::KdlNode) -> Result<BindAction, ConfigError> {
    let arg_str = || {
        node.entries()
            .first()
            .and_then(|e| e.value().as_string())
            .map(str::to_string)
    };

    match node.name().value() {
        "spawn" => {
            let cmd = arg_str().ok_or_else(|| ConfigError::Invalid("spawn requires command string".into()))?;
            Ok(BindAction::Spawn(cmd))
        }
        "snap" => {
            let zone_str = arg_str().ok_or_else(|| ConfigError::Invalid("snap requires zone".into()))?;
            let zone = match zone_str.to_ascii_lowercase().as_str() {
                "left" => SnapZone::Left,
                "right" => SnapZone::Right,
                "max" | "maximize" => SnapZone::Maximize,
                "top-left" | "tl" => SnapZone::TopLeft,
                "top-right" | "tr" => SnapZone::TopRight,
                "bottom-left" | "bl" => SnapZone::BottomLeft,
                "bottom-right" | "br" => SnapZone::BottomRight,
                other => return Err(ConfigError::Invalid(format!("unknown snap zone \"{other}\""))),
            };
            Ok(BindAction::Snap(zone))
        }
        "toggle-maximize" => Ok(BindAction::ToggleMaximize),
        "toggle-launcher" => Ok(BindAction::ToggleLauncher),
        "toggle-start-menu" => Ok(BindAction::ToggleStartMenu),
        "close-focused" | "close" => Ok(BindAction::CloseFocused),
        "theme" => {
            let name = arg_str().ok_or_else(|| ConfigError::Invalid("theme requires theme name".into()))?;
            Ok(BindAction::SetTheme(name))
        }
        "scale" => {
            let val = node
                .entries()
                .first()
                .map(|e| e.value())
                .and_then(|v| v.as_f64().map(|f| f as f32).or_else(|| v.as_i64().map(|i| i as f32)))
                .ok_or_else(|| ConfigError::Invalid("scale requires numeric factor".into()))?;
            Ok(BindAction::SetScale(val))
        }
        "reload" => Ok(BindAction::Reload),
        other => Err(ConfigError::Invalid(format!("unknown bind action \"{other}\""))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn load_default_vexel_kdl() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config/vexel.kdl");
        let cfg = VexelConfig::from_file(&path).expect("failed to parse config/vexel.kdl");
        assert_eq!(cfg.theme, "slate-carbon");
        assert_eq!(cfg.ui_scale, Some(1.25));
        assert!(cfg.keybinds.len() >= 8);
    }

    #[test]
    fn kdl_serialization_roundtrips_cleanly() {
        let mut cfg = VexelConfig::default();
        cfg.theme = "frosted-fluent".to_string();
        cfg.ui_scale = Some(1.5);
        cfg.output_scales.insert("HDMIA-1".to_string(), 1.75);
        cfg.output_scales.insert("DisplayPort-1".to_string(), 1.0);
        cfg.wallpaper = Some("/home/ml/Pictures/catppuccin.png".to_string());
        cfg.pinned_apps = vec!["vexel-term".into(), "firefox".into()];
        cfg.idle_lock_secs = Some(300);

        let kdl = cfg.to_kdl_string();
        let parsed = VexelConfig::from_kdl_str(&kdl).expect("serialized KDL must re-parse");
        assert_eq!(parsed.theme, "frosted-fluent");
        assert!((parsed.ui_scale.unwrap() - 1.5).abs() < 0.01);
        assert!((parsed.output_scales["HDMIA-1"] - 1.75).abs() < 0.01);
        assert!((parsed.output_scales["DisplayPort-1"] - 1.0).abs() < 0.01);
        assert_eq!(parsed.wallpaper.as_deref(), Some("/home/ml/Pictures/catppuccin.png"));
        assert_eq!(parsed.pinned_apps, vec!["vexel-term", "firefox"]);
        assert_eq!(parsed.idle_lock_secs, Some(300));
        assert_eq!(parsed.keybinds.len(), cfg.keybinds.len());
    }
}
