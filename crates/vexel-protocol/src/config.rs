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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VexelConfig {
    pub theme: String,
    pub ui_scale: Option<f32>,
    #[serde(default)]
    pub output_scales: HashMap<String, f32>,
    pub keybinds: Vec<Keybind>,
}

impl Default for VexelConfig {
    fn default() -> Self {
        Self {
            theme: "slate-carbon".to_string(),
            ui_scale: Some(1.15),
            output_scales: HashMap::new(),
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
}
