use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ThemeError {
    #[error("failed to read theme file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse theme TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid ui_scale {0} (must be between 0.5 and 3.0)")]
    InvalidScale(f32),
    #[error("invalid theme field: {0}")]
    InvalidField(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Density {
    Compact,
    Comfortable,
    Spacious,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Theme {
    pub meta: ThemeMeta,
    pub typography: ThemeTypography,
    pub geometry: ThemeGeometry,
    pub effects: ThemeEffects,
    pub colors: ThemeColors,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeMeta {
    pub id: String,
    pub name: String,
    pub appearance: Appearance,
    /// Optional Freedesktop icon theme name (e.g. `"Colloid-Purple-Catppuccin-Dark"`).
    #[serde(default)]
    pub icon_theme: Option<String>,
    /// Optional XCursor theme name (e.g. `"Bibata-Modern-Classic"`, `"catppuccin-mocha-mauve-cursors"`).
    #[serde(default)]
    pub cursor_theme: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeTypography {
    pub ui_font: String,
    pub mono_font: String,
    pub base_size: f32,
    pub mono_size: f32,
    pub ui_scale: f32,
    pub density: Density,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeGeometry {
    pub taskbar_height: u32,
    pub titlebar_height: u32,
    pub window_radius: u32,
    pub popover_radius: u32,
    pub border_width: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeEffects {
    pub blur_radius: u32,
    pub shadow_strength: f32,
    pub animation_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeColors {
    pub bg: String,
    pub surface: String,
    pub titlebar: String,
    pub titlebar_inactive: String,
    pub taskbar: String,
    pub border: String,
    pub border_active: String,
    pub accent: String,
    pub accent_text: String,
    pub text_primary: String,
    pub text_secondary: String,
    pub text_muted: String,
    pub ok: String,
    pub warn: String,
    pub err: String,
    pub info: String,
    /// Folder icon colour. Optional: falls back to `warn`, which light themes
    /// darken for text contrast (too brown for a folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

impl ThemeColors {
    /// The folder icon colour: `folder` if set, else `warn`.
    pub fn folder_color(&self) -> &str {
        self.folder.as_deref().unwrap_or(&self.warn)
    }
}

impl Theme {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, ThemeError> {
        let raw = fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    pub fn from_toml_str(raw: &str) -> Result<Self, ThemeError> {
        let theme: Self = toml::from_str(raw)?;
        theme.validate()?;
        Ok(theme)
    }

    pub fn validate(&self) -> Result<(), ThemeError> {
        let s = self.typography.ui_scale;
        if !s.is_finite() || !(0.5..=3.0).contains(&s) {
            return Err(ThemeError::InvalidScale(s));
        }
        if !self.typography.base_size.is_finite() || self.typography.base_size <= 0.0 {
            return Err(ThemeError::InvalidField("typography.base_size".into()));
        }
        if !self.typography.mono_size.is_finite() || self.typography.mono_size <= 0.0 {
            return Err(ThemeError::InvalidField("typography.mono_size".into()));
        }
        if self.geometry.taskbar_height == 0 || self.geometry.titlebar_height == 0 {
            return Err(ThemeError::InvalidField(
                "geometry heights must be > 0".into(),
            ));
        }
        Ok(())
    }

    pub fn scaled_taskbar_height(&self) -> u32 {
        (self.geometry.taskbar_height as f32 * self.typography.ui_scale).round() as u32
    }

    pub fn scaled_titlebar_height(&self) -> u32 {
        (self.geometry.titlebar_height as f32 * self.typography.ui_scale).round() as u32
    }

    /// Returns the preferred Freedesktop icon theme name for this VEXEL theme, adapting
    /// `-Dark`/`-Light` suffixes when an explicit Light/Dark color-scheme override is active.
    pub fn effective_icon_theme(&self, effective_appearance: Appearance) -> String {
        let base = match self
            .meta
            .icon_theme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(name) => name,
            None => {
                return match effective_appearance {
                    Appearance::Dark => "Colloid-Dark".to_string(),
                    Appearance::Light => "Colloid-Light".to_string(),
                };
            }
        };
        if effective_appearance == self.meta.appearance {
            return base.to_string();
        }
        match effective_appearance {
            Appearance::Dark => {
                if let Some(stem) = base.strip_suffix("-Light") {
                    format!("{stem}-Dark")
                } else if let Some(stem) = base.strip_suffix("-light") {
                    format!("{stem}-dark")
                } else {
                    base.to_string()
                }
            }
            Appearance::Light => {
                if let Some(stem) = base.strip_suffix("-Dark") {
                    format!("{stem}-Light")
                } else if let Some(stem) = base.strip_suffix("-dark") {
                    format!("{stem}-light")
                } else {
                    base.to_string()
                }
            }
        }
    }

    /// Returns the preferred XCursor theme name, honoring an explicit user override if set.
    pub fn effective_cursor_theme(&self, override_theme: Option<&str>) -> String {
        if let Some(ov) = override_theme
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
        {
            return ov.to_string();
        }
        if let Some(th) = self
            .meta
            .cursor_theme
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return th.to_string();
        }
        "Bibata-Modern-Classic".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn load_bundled_themes() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../themes");
        for name in [
            "catppuccin-latte.toml",
            "catppuccin-frappe.toml",
            "catppuccin-macchiato.toml",
            "catppuccin-mocha.toml",
        ] {
            let theme = Theme::from_file(root.join(name))
                .unwrap_or_else(|e| panic!("failed to load {name}: {e}"));
            assert!(theme.scaled_taskbar_height() >= 36);
            assert!(theme.scaled_titlebar_height() >= 29);
        }
    }
}
