use vexel_protocol::{Appearance, Theme};
use vexel_ui::Color;

/// Full 16-color ANSI palette + default fg/bg/cursor/selection derived from the active VEXEL theme.
#[derive(Debug, Clone)]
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
    pub fn from_theme(theme: &Theme) -> Self {
        let is_light = theme.meta.appearance == Appearance::Light;
        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let fg = Color::from_hex_or(&theme.colors.text_primary, Color::rgba(232, 236, 244, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let tabbar_bg = Color::from_hex_or(&theme.colors.taskbar, Color::rgba(15, 18, 24, 255));
        let tab_active_bg = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let text_sec = Color::from_hex_or(&theme.colors.text_secondary, Color::rgba(154, 163, 181, 255));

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
