use vexel_protocol::{Appearance, Theme};
use vexel_ui::Color;

/// Full 16-color ANSI palette + default fg/bg/cursor/selection derived from the active VEXEL theme.
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalPalette {
    pub bg: Color,
    pub fg: Color,
    pub cursor: Color,
    pub selection_bg: Color,
    pub tabbar_bg: Color,
    pub tab_active_bg: Color,
    pub tab_hover_bg: Color,
    pub border: Color,
    pub accent: Color,
    pub text_sec: Color,
    pub ansi: [Color; 16],
}

impl TerminalPalette {
    pub fn from_preset_or_theme(preset: Option<&str>, theme: &Theme, opacity: f32) -> Self {
        let mut pal =
            preset
                .and_then(Self::preset)
                .unwrap_or_else(|| match theme.meta.id.as_str() {
                    "catppuccin-mocha" => Self::catppuccin_mocha(),
                    "catppuccin-macchiato" => Self::catppuccin_macchiato(),
                    "catppuccin-frappe" => Self::catppuccin_frappe(),
                    "catppuccin-latte" => Self::catppuccin_latte(),
                    _ => Self::derive_from_theme(theme),
                });
        let alpha = (opacity.clamp(0.50, 1.00) * 255.0).round() as u8;
        pal.bg = pal.bg.with_alpha(alpha);
        pal
    }

    /// The colour scheme `name` of the terminal's own settings; `None` for anything else
    /// ("system", unknown names), which follows the desktop theme.
    pub fn preset(name: &str) -> Option<Self> {
        Some(match name.trim().to_ascii_lowercase().as_str() {
            "catppuccin-mocha" => Self::catppuccin_mocha(),
            "catppuccin-macchiato" => Self::catppuccin_macchiato(),
            "catppuccin-frappe" => Self::catppuccin_frappe(),
            "catppuccin-latte" => Self::catppuccin_latte(),
            "tokyo-night" => Self::tokyo_night(),
            "gruvbox-dark" => Self::gruvbox_dark(),
            "nord" => Self::nord(),
            "dracula" => Self::dracula(),
            "one-dark" => Self::one_dark(),
            "slate-carbon" => Self::slate_carbon(),
            "crisp-daylight" => Self::crisp_daylight(),
            _ => return None,
        })
    }

    fn derive_from_theme(theme: &Theme) -> Self {
        let is_light = theme.meta.appearance == Appearance::Light;
        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let fg = Color::from_hex_or(&theme.colors.text_primary, Color::rgba(232, 236, 244, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let tabbar_bg = Color::from_hex_or(&theme.colors.taskbar, Color::rgba(15, 18, 24, 255));
        let tab_active_bg = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );

        let tab_hover_bg = if is_light {
            Color::rgba(15, 23, 42, 16)
        } else {
            Color::rgba(255, 255, 255, 18)
        };
        let selection_bg = accent.with_alpha(if is_light { 72 } else { 96 });

        let ansi = if is_light {
            [
                Color::rgba(30, 34, 46, 255),    // 0 Black
                Color::rgba(204, 49, 64, 255),   // 1 Red
                Color::rgba(22, 138, 86, 255),   // 2 Green
                Color::rgba(181, 114, 18, 255),  // 3 Yellow
                Color::rgba(37, 99, 235, 255),   // 4 Blue
                Color::rgba(147, 51, 234, 255),  // 5 Magenta
                Color::rgba(14, 116, 144, 255),  // 6 Cyan
                Color::rgba(100, 116, 139, 255), // 7 White
                Color::rgba(71, 85, 105, 255),   // 8 Bright Black
                Color::rgba(225, 29, 72, 255),   // 9 Bright Red
                Color::rgba(21, 128, 61, 255),   // 10 Bright Green
                Color::rgba(202, 138, 4, 255),   // 11 Bright Yellow
                Color::rgba(59, 130, 246, 255),  // 12 Bright Blue
                Color::rgba(168, 85, 247, 255),  // 13 Bright Magenta
                Color::rgba(8, 145, 178, 255),   // 14 Bright Cyan
                Color::rgba(15, 23, 42, 255),    // 15 Bright White
            ]
        } else {
            [
                Color::rgba(28, 32, 44, 255),    // 0 Black
                Color::rgba(240, 101, 116, 255), // 1 Red
                Color::rgba(63, 207, 142, 255),  // 2 Green
                Color::rgba(235, 176, 82, 255),  // 3 Yellow
                Color::rgba(92, 156, 248, 255),  // 4 Blue
                Color::rgba(196, 132, 252, 255), // 5 Magenta
                Color::rgba(76, 209, 224, 255),  // 6 Cyan
                Color::rgba(203, 213, 225, 255), // 7 White
                Color::rgba(96, 105, 125, 255),  // 8 Bright Black
                Color::rgba(251, 131, 145, 255), // 9 Bright Red
                Color::rgba(102, 227, 169, 255), // 10 Bright Green
                Color::rgba(247, 201, 118, 255), // 11 Bright Yellow
                Color::rgba(130, 180, 255, 255), // 12 Bright Blue
                Color::rgba(216, 168, 255, 255), // 13 Bright Magenta
                Color::rgba(118, 228, 240, 255), // 14 Bright Cyan
                Color::rgba(248, 250, 252, 255), // 15 Bright White
            ]
        };

        Self {
            bg,
            fg,
            cursor: accent,
            selection_bg,
            tabbar_bg,
            tab_active_bg,
            tab_hover_bg,
            border,
            accent,
            text_sec,
            ansi,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_preset(
        bg: &str,
        fg: &str,
        cursor: &str,
        tabbar_bg: &str,
        tab_active_bg: &str,
        border: &str,
        accent: &str,
        text_sec: &str,
        is_light: bool,
        ansi_hex: [&str; 16],
    ) -> Self {
        let hex = |s: &str| Color::from_hex_or(s, Color::WHITE);
        let acc = hex(accent);
        let mut ansi = [Color::WHITE; 16];
        for (i, h) in ansi_hex.iter().enumerate() {
            ansi[i] = hex(h);
        }
        Self {
            bg: hex(bg),
            fg: hex(fg),
            cursor: hex(cursor),
            selection_bg: acc.with_alpha(if is_light { 72 } else { 92 }),
            tabbar_bg: hex(tabbar_bg),
            tab_active_bg: hex(tab_active_bg),
            tab_hover_bg: if is_light {
                Color::rgba(15, 23, 42, 16)
            } else {
                Color::rgba(255, 255, 255, 18)
            },
            border: hex(border),
            accent: acc,
            text_sec: hex(text_sec),
            ansi,
        }
    }

    fn slate_carbon() -> Self {
        Self::build_preset(
            "#14171f",
            "#e8ecf4",
            "#4c8bf5",
            "#111319",
            "#1a1e28",
            "#282d3b",
            "#4c8bf5",
            "#9aa3b5",
            false,
            [
                "#1c202c", "#f06574", "#3fcf8e", "#ebb052", "#5c9cf8", "#c484fc", "#4cd1e0",
                "#cbd5e1", "#60697d", "#fb8391", "#66e3a9", "#f7c976", "#82b4ff", "#d8a8ff",
                "#76e4f0", "#f8fafc",
            ],
        )
    }

    fn crisp_daylight() -> Self {
        Self::build_preset(
            "#f8fafc",
            "#1e293b",
            "#2563eb",
            "#e2e8f0",
            "#ffffff",
            "#cbd5e1",
            "#2563eb",
            "#64748b",
            true,
            [
                "#1e222e", "#cc3140", "#168a56", "#b57212", "#2563eb", "#9333ea", "#0e7490",
                "#64748b", "#475569", "#e11d48", "#15803d", "#ca8a04", "#3b82f6", "#a855f7",
                "#0891b2", "#0f172a",
            ],
        )
    }

    fn catppuccin_mocha() -> Self {
        Self::build_preset(
            "#1e1e2e",
            "#cdd6f4",
            "#f5e0dc",
            "#11111b",
            "#181825",
            "#313244",
            "#cba6f7",
            "#a6adc8",
            false,
            [
                "#45475a", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7", "#94e2d5",
                "#bac2de", "#585b70", "#f38ba8", "#a6e3a1", "#f9e2af", "#89b4fa", "#f5c2e7",
                "#94e2d5", "#a6adc8",
            ],
        )
    }

    fn catppuccin_macchiato() -> Self {
        Self::build_preset(
            "#24273a",
            "#cad3f5",
            "#f4dbd6",
            "#181926",
            "#1e2030",
            "#363a4f",
            "#c6a0f6",
            "#a5adcb",
            false,
            [
                "#494d64", "#ed8796", "#a6da95", "#eed49f", "#8aadf4", "#f5bde6", "#8bd5ca",
                "#b8c0e0", "#5b6078", "#ed8796", "#a6da95", "#eed49f", "#8aadf4", "#f5bde6",
                "#8bd5ca", "#a5adcb",
            ],
        )
    }

    fn catppuccin_frappe() -> Self {
        Self::build_preset(
            "#303446",
            "#c6d0f5",
            "#f2d5cf",
            "#232634",
            "#292c3c",
            "#414559",
            "#ca9ee6",
            "#a5adce",
            false,
            [
                "#51576d", "#e78284", "#a6d189", "#e5c890", "#8caaee", "#f4b8e4", "#81c8be",
                "#b5bfe2", "#626880", "#e78284", "#a6d189", "#e5c890", "#8caaee", "#f4b8e4",
                "#81c8be", "#a5adce",
            ],
        )
    }

    fn catppuccin_latte() -> Self {
        Self::build_preset(
            "#eff1f5",
            "#4c4f69",
            "#dc8a78",
            "#dce0e8",
            "#e6e9ef",
            "#bcc0cc",
            "#8839ef",
            "#6c6f85",
            true,
            [
                "#5c5f77", "#d20f39", "#40a02b", "#df8e1d", "#1e66f5", "#ea76cb", "#179299",
                "#acb0be", "#6c6f85", "#d20f39", "#40a02b", "#df8e1d", "#1e66f5", "#ea76cb",
                "#179299", "#bcc0cc",
            ],
        )
    }

    fn tokyo_night() -> Self {
        Self::build_preset(
            "#1a1b26",
            "#c0caf5",
            "#7aa2f7",
            "#16161e",
            "#1f2335",
            "#292e42",
            "#7aa2f7",
            "#9aa5ce",
            false,
            [
                "#15161e", "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7", "#7dcfff",
                "#a9b1d6", "#414868", "#f7768e", "#9ece6a", "#e0af68", "#7aa2f7", "#bb9af7",
                "#7dcfff", "#c0caf5",
            ],
        )
    }

    fn gruvbox_dark() -> Self {
        Self::build_preset(
            "#282828",
            "#ebdbb2",
            "#fabd2f",
            "#1d2021",
            "#32302f",
            "#504945",
            "#fe8019",
            "#bdae93",
            false,
            [
                "#282828", "#cc241d", "#98971a", "#d79921", "#458588", "#b16286", "#689d6a",
                "#a89984", "#928374", "#fb4934", "#b8bb26", "#fabd2f", "#83a598", "#d3869b",
                "#8ec07c", "#ebdbb2",
            ],
        )
    }

    fn nord() -> Self {
        Self::build_preset(
            "#2e3440",
            "#eceff4",
            "#88c0d0",
            "#242933",
            "#3b4252",
            "#434c5e",
            "#88c0d0",
            "#d8dee9",
            false,
            [
                "#3b4252", "#bf616a", "#a3be8c", "#ebcb8b", "#81a1c1", "#b48ead", "#88c0d0",
                "#e5e9f0", "#4c566a", "#bf616a", "#a3be8c", "#ebcb8b", "#81a1c1", "#b48ead",
                "#8fbcbb", "#eceff4",
            ],
        )
    }

    fn dracula() -> Self {
        Self::build_preset(
            "#282a36",
            "#f8f8f2",
            "#bd93f9",
            "#1e1f29",
            "#343746",
            "#44475a",
            "#bd93f9",
            "#bfc7d5",
            false,
            [
                "#21222c", "#ff5555", "#50fa7b", "#f1fa8c", "#bd93f9", "#ff79c6", "#8be9fd",
                "#f8f8f2", "#6272a4", "#ff6e6e", "#69ff94", "#ffffa5", "#d6acff", "#ff92df",
                "#a4ffff", "#ffffff",
            ],
        )
    }

    fn one_dark() -> Self {
        Self::build_preset(
            "#282c34",
            "#abb2bf",
            "#528bff",
            "#21252b",
            "#2c313c",
            "#3e4451",
            "#61afef",
            "#848b98",
            false,
            [
                "#282c34", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd", "#56b6c2",
                "#abb2bf", "#5c6370", "#e06c75", "#98c379", "#e5c07b", "#61afef", "#c678dd",
                "#56b6c2", "#ffffff",
            ],
        )
    }

    pub fn resolve_indexed(&self, idx: u8) -> Color {
        if idx < 16 {
            return self.ansi[idx as usize];
        }
        if idx < 232 {
            let n = idx - 16;
            let r = n / 36;
            let g = (n % 36) / 6;
            let b = n % 6;
            let to_u8 = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            return Color::rgba(to_u8(r), to_u8(g), to_u8(b), 255);
        }
        let gray = 8 + (idx - 232) * 10;
        Color::rgba(gray, gray, gray, 255)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color, b: Color) -> f32 {
        let lum = |c: Color| {
            let ch = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
        };
        let (a, b) = (lum(a), lum(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `render_fish_theme` uses these colours in a terminal with a scheme of its own.
    #[test]
    fn shell_colours_are_legible_in_every_preset() {
        for name in [
            "catppuccin-mocha",
            "catppuccin-macchiato",
            "catppuccin-frappe",
            "catppuccin-latte",
            "tokyo-night",
            "gruvbox-dark",
            "nord",
            "dracula",
            "one-dark",
            "slate-carbon",
            "crisp-daylight",
        ] {
            let p = TerminalPalette::preset(name).unwrap();
            assert!(contrast(p.fg, p.bg) >= 6.0, "{name}: text");
            for (idx, what) in [(1, "red"), (2, "green"), (4, "blue"), (6, "cyan")] {
                let c = contrast(p.ansi[idx], p.bg);
                assert!(c >= 2.5, "{name}: {what} {c:.2}");
            }
        }
        assert!(TerminalPalette::preset("system").is_none());
    }
}
