use std::time::{Duration, Instant};

use vexel_protocol::{Appearance, Theme, WindowInfo};
use vexel_ui::{
    Canvas, Color, IconLoader, ScrollbarMetrics, TextAlign, TextEngine, TextInput, TextStyle,
};

use crate::apps::{find_app_for_id, fuzzy_score, score_desktop_app, substring_score, DesktopApp};
use crate::calc::evaluate_math;
use crate::emoji::{search_emojis, EmojiEntry};
use crate::ipc_client;
use crate::taskbar::HitRect;

/// How long the question before switching off, restarting or logging out stands.
const POWER_CONFIRM: Duration = Duration::from_secs(5);

/// What the launcher can search: catalogue key of the name and the prefix that selects it.
const MODES: [(&str, &str); 5] = [
    ("shell.overlay.mode_all", ""),
    ("shell.overlay.mode_cmd", "> "),
    ("shell.overlay.mode_win", "@ "),
    ("shell.overlay.mode_emoji", ": "),
    ("shell.overlay.mode_calc", "= "),
];
const MODE_EMOJI: usize = 3;
const MODE_CALC: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Launcher,
    Emoji,
    StartMenu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlaySection {
    Calc,
    App,
    Window,
    Command,
    Emoji,
}

impl OverlaySection {
    fn sort_rank(self) -> u8 {
        match self {
            Self::Calc => 0,
            Self::App => 1,
            Self::Window => 2,
            Self::Command => 3,
            Self::Emoji => 4,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Calc => vexel_i18n::t("shell.overlay.section_calc"),
            Self::App => vexel_i18n::t("shell.overlay.section_apps"),
            Self::Window => vexel_i18n::t("shell.overlay.section_windows"),
            Self::Command => vexel_i18n::t("shell.overlay.section_commands"),
            Self::Emoji => vexel_i18n::t("shell.overlay.section_emojis"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherIconKind {
    App,
    Scale,
    Desktop,
    Reload,
    Lock,
    Logout,
    Suspend,
    Reboot,
    PowerOff,
    Window,
    Calc,
    Emoji,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OverlayAction {
    Spawn(String),
    FocusWindow(u64),
    SetScale(f32),
    ShowDesktop,
    Reload,
    OpenLauncher,
    CalcResult(String),
    CopyEmoji(String),
    PowerAction(&'static str),
}

/// Vertical layout of the launcher result list (physical px of the last render), used to
/// work out how many rows really fit below the section headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListMetrics {
    pub top: i32,
    pub bottom: i32,
    pub row_h: i32,
    pub row_gap: i32,
    pub sec_h: i32,
    pub sec_gap: i32,
}

impl ListMetrics {
    /// Launcher list geometry for a given layout scale and canvas height.
    fn launcher(s: f32, canvas_h: i32) -> Self {
        let px = |v: f32| (v * s).round() as i32;
        let head_h = px(54.0);
        let foot_y = canvas_h - px(36.0);
        Self {
            top: head_h + px(6.0),
            bottom: foot_y - px(2.0),
            row_h: px(44.0),
            row_gap: px(2.0),
            sec_h: px(21.0),
            sec_gap: px(3.0),
        }
    }
}

/// Number of rows (at least 1) that fit when drawing `sections` from the top, inserting a
/// header whenever the section changes. Mirrors the launcher render loop exactly.
fn rows_that_fit(m: &ListMetrics, sections: impl Iterator<Item = OverlaySection>) -> usize {
    let mut cy = m.top;
    let mut last: Option<OverlaySection> = None;
    let mut n = 0;
    for sec in sections {
        if last != Some(sec) {
            if last.is_some() {
                cy += m.sec_gap;
            }
            if cy + m.sec_h + m.row_h > m.bottom {
                break;
            }
            cy += m.sec_h;
            last = Some(sec);
        }
        if cy + m.row_h > m.bottom {
            break;
        }
        n += 1;
        cy += m.row_h + m.row_gap;
    }
    n.max(1)
}

/// One emoji result row: glyph, its name in the UI language, and the short copy hint
/// (the search keywords are only matched, never shown).
fn emoji_item(e: &EmojiEntry, locale: &str, copy_hint: &str) -> OverlayItem {
    OverlayItem {
        badge: e.glyph.to_string(),
        icon_name: String::new(),
        icon_kind: LauncherIconKind::Emoji,
        section: OverlaySection::Emoji,
        title: e.display_name(locale).to_string(),
        subtitle: copy_hint.to_string(),
        tag: "EMOJI",
        is_calc: false,
        action: OverlayAction::CopyEmoji(e.glyph.to_string()),
    }
}

/// Orders scored results by relevance while keeping each section contiguous: sections are
/// ordered by their best score (ties: fixed section order), items within a section by score.
fn rank_results(mut results: Vec<(i32, OverlayItem)>) -> Vec<OverlayItem> {
    let best = |sec: OverlaySection, results: &[(i32, OverlayItem)]| {
        results
            .iter()
            .filter(|(_, i)| i.section == sec)
            .map(|(sc, _)| *sc)
            .max()
            .unwrap_or(i32::MIN)
    };
    let sections = [
        OverlaySection::Calc,
        OverlaySection::App,
        OverlaySection::Window,
        OverlaySection::Command,
        OverlaySection::Emoji,
    ];
    let best_scores: Vec<(OverlaySection, i32)> = sections
        .iter()
        .map(|&sec| (sec, best(sec, &results)))
        .collect();
    let sec_best = |sec: OverlaySection| {
        best_scores
            .iter()
            .find(|(s, _)| *s == sec)
            .map_or(i32::MIN, |(_, b)| *b)
    };
    results.sort_by_key(|(score, item)| {
        (
            std::cmp::Reverse(sec_best(item.section)),
            item.section.sort_rank(),
            std::cmp::Reverse(*score),
        )
    });
    results.into_iter().map(|(_, i)| i).collect()
}

#[derive(Debug, Clone)]
pub struct OverlayItem {
    pub badge: String,
    pub icon_name: String,
    pub icon_kind: LauncherIconKind,
    pub section: OverlaySection,
    pub title: String,
    pub subtitle: String,
    pub tag: &'static str,
    pub is_calc: bool,
    pub action: OverlayAction,
}

pub struct OverlayState {
    pub kind: OverlayKind,
    pub input: TextInput,
    pub selected: usize,
    pub scroll_offset: usize,
    pub items: Vec<OverlayItem>,
    pub right_items: Vec<(String, String, OverlayAction)>,
    pub power_items: Vec<(String, &'static str, bool)>,
    pub confirm_power: Option<(&'static str, Instant)>,
    pub hit_items: Vec<(HitRect, usize)>,
    pub hit_right: Vec<(HitRect, usize)>,
    pub hit_power: Vec<(HitRect, usize)>,
    pub hit_modes: Vec<(HitRect, &'static str)>,
    pub hit_clear: Option<HitRect>,
    pub hovered_right: Option<usize>,
    pub hovered_power: Option<usize>,
    pub hovered_mode: Option<usize>,
    pub dragging_item: Option<usize>,
    pub render_scale: f32,
    /// Launcher list geometry from the last render (initially the 1x default).
    pub list_metrics: ListMetrics,
}

impl OverlayState {
    pub fn new(kind: OverlayKind, apps: &[DesktopApp], windows: &[WindowInfo]) -> Self {
        let mut st = Self {
            kind,
            input: TextInput::new(),
            selected: 0,
            scroll_offset: 0,
            items: Vec::new(),
            right_items: Vec::new(),
            power_items: Vec::new(),
            confirm_power: None,
            hit_items: Vec::new(),
            hit_right: Vec::new(),
            hit_power: Vec::new(),
            hit_modes: Vec::new(),
            hit_clear: None,
            hovered_right: None,
            hovered_power: None,
            hovered_mode: None,
            dragging_item: None,
            render_scale: 2.0,
            list_metrics: ListMetrics::launcher(1.0, 424),
        };
        st.refresh_labels();
        st.rebuild_items(apps, windows);
        st
    }

    fn refresh_labels(&mut self) {
        self.right_items = vec![
            (
                vexel_i18n::t("shell.overlay.settings"),
                "Super+I".into(),
                OverlayAction::Spawn("vexel-settings".into()),
            ),
            (
                vexel_i18n::t("shell.overlay.quick_launcher"),
                "Super+Space".into(),
                OverlayAction::OpenLauncher,
            ),
            (
                vexel_i18n::t("shell.overlay.show_desktop"),
                String::new(),
                OverlayAction::ShowDesktop,
            ),
            (
                vexel_i18n::t("shell.overlay.reload_config"),
                "Super+Shift+R".into(),
                OverlayAction::Reload,
            ),
        ];

        self.power_items = vec![
            (vexel_i18n::t("shell.overlay.power_lock"), "lock", false),
            (vexel_i18n::t("shell.overlay.power_logout"), "logout", false),
            (
                vexel_i18n::t("shell.overlay.power_suspend"),
                "suspend",
                false,
            ),
            (vexel_i18n::t("shell.overlay.power_reboot"), "reboot", false),
            (vexel_i18n::t("shell.overlay.power_off"), "poweroff", true),
        ];
    }

    /// The catalog or locale may change while a search is open. Keep the
    /// chosen command rather than launching its successor at the old index.
    pub fn refresh_apps(&mut self, apps: &[DesktopApp], windows: &[WindowInfo]) {
        let action = self
            .items
            .get(self.selected)
            .map(|item| item.action.clone());
        self.refresh_labels();
        self.rebuild_items(apps, windows);
        if let Some(selected) =
            action.and_then(|selected| self.items.iter().position(|item| item.action == selected))
        {
            self.selected = selected;
            self.ensure_selected_visible();
        }
    }

    /// Rows drawn when the list starts at `offset` (launcher: depends on section headers).
    fn rows_fitting_from(&self, offset: usize) -> usize {
        match self.kind {
            OverlayKind::Launcher | OverlayKind::Emoji => rows_that_fit(
                &self.list_metrics,
                self.items.iter().skip(offset).map(|i| i.section),
            ),
            OverlayKind::StartMenu => 8,
        }
    }

    pub fn visible_rows(&self) -> usize {
        self.rows_fitting_from(self.scroll_offset)
    }

    /// Smallest scroll offset from which the last item is still drawn.
    fn max_scroll_offset(&self) -> usize {
        let len = self.items.len();
        (0..len)
            .find(|&off| off + self.rows_fitting_from(off) >= len)
            .unwrap_or(0)
    }

    pub fn ensure_selected_visible(&mut self) {
        if self.items.is_empty() {
            self.scroll_offset = 0;
            return;
        }
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        }
        while self.scroll_offset < self.selected
            && self.selected >= self.scroll_offset + self.rows_fitting_from(self.scroll_offset)
        {
            self.scroll_offset += 1;
        }
        self.scroll_offset = self.scroll_offset.min(self.max_scroll_offset());
    }

    pub fn scroll_by(&mut self, delta: isize) {
        let max_off = self.max_scroll_offset();
        if max_off == 0 {
            self.scroll_offset = 0;
            return;
        }
        self.scroll_offset =
            (self.scroll_offset as isize + delta).clamp(0, max_off as isize) as usize;
    }

    /// Two-click safety check for destructive power actions (`poweroff`, `reboot`, `logout`).
    /// Returns `true` if confirmed (or non-destructive), `false` if armed for confirmation.
    pub fn check_or_arm_power_confirm(&mut self, cmd: &'static str) -> bool {
        let destructive = matches!(cmd, "poweroff" | "reboot" | "logout");
        if !destructive {
            self.confirm_power = None;
            return true;
        }
        if let Some((armed, at)) = self.confirm_power {
            if armed == cmd && at.elapsed() <= POWER_CONFIRM {
                self.confirm_power = None;
                return true;
            }
        }
        self.confirm_power = Some((cmd, Instant::now()));
        false
    }

    /// Whether `cmd` waits for its confirmation: doing it once more runs it.
    fn power_armed(&self, cmd: &str) -> bool {
        self.confirm_power
            .is_some_and(|(armed, at)| armed == cmd && at.elapsed() <= POWER_CONFIRM)
    }

    /// Time until the question about a power action goes away.
    pub fn power_confirm_left(&self) -> Option<Duration> {
        self.confirm_power
            .map(|(_, at)| POWER_CONFIRM.saturating_sub(at.elapsed()))
    }

    /// Takes the question back once its time is up. Returns `true` if it has to be redrawn.
    pub fn expire_power_confirm(&mut self) -> bool {
        self.power_confirm_left() == Some(Duration::ZERO) && self.confirm_power.take().is_some()
    }

    pub fn logical_size(&self) -> (u32, u32) {
        let (w, h) = match self.kind {
            OverlayKind::Launcher | OverlayKind::Emoji => (620, 424),
            OverlayKind::StartMenu => (468, 412),
        };
        (
            vexel_ui::scale_logical_u32(w),
            vexel_ui::scale_logical_u32(h),
        )
    }

    /// Index in [`MODES`] of what is searched right now.
    fn active_mode(&self) -> usize {
        if self.kind == OverlayKind::Emoji {
            return MODE_EMOJI;
        }
        let q = self.input.text().trim();
        MODES
            .iter()
            .position(|(_, prefix)| !prefix.is_empty() && q.starts_with(prefix.trim_end()))
            .unwrap_or(if evaluate_math(q).is_some() {
                MODE_CALC
            } else {
                0
            })
    }

    /// The search text changed: rebuilds the results and selects the best match, so Enter
    /// always starts what is listed first.
    pub fn query_changed(&mut self, apps: &[DesktopApp], windows: &[WindowInfo]) {
        self.selected = 0;
        self.rebuild_items(apps, windows);
    }

    pub fn rebuild_items(&mut self, apps: &[DesktopApp], windows: &[WindowInfo]) {
        let q = self.input.text().trim();
        let mut results: Vec<(i32, OverlayItem)> = Vec::new();

        let cmd_item = |badge: &str,
                        icon_kind: LauncherIconKind,
                        title: &str,
                        subtitle: &str,
                        tag: &'static str,
                        action: OverlayAction,
                        aliases: String| {
            (
                OverlayItem {
                    badge: badge.into(),
                    icon_name: String::new(),
                    icon_kind,
                    section: OverlaySection::Command,
                    title: title.into(),
                    subtitle: subtitle.into(),
                    tag,
                    is_calc: false,
                    action,
                },
                aliases,
            )
        };

        let cmds = || -> Vec<(OverlayItem, String)> {
            vec![
                cmd_item(
                    "SC",
                    LauncherIconKind::Scale,
                    "Scale: 100% (1.0)",
                    "vexel-ctl ui scale 1.0",
                    "CMD",
                    OverlayAction::SetScale(1.0),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "SC",
                    LauncherIconKind::Scale,
                    "Scale: 125% (1.25)",
                    "vexel-ctl ui scale 1.25",
                    "CMD",
                    OverlayAction::SetScale(1.25),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "SC",
                    LauncherIconKind::Scale,
                    "Scale: 140% (1.4)",
                    "vexel-ctl ui scale 1.4",
                    "CMD",
                    OverlayAction::SetScale(1.4),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "SC",
                    LauncherIconKind::Scale,
                    "Scale: 160% (1.6)",
                    "vexel-ctl ui scale 1.6",
                    "CMD",
                    OverlayAction::SetScale(1.6),
                    "skalierung zoom".into(),
                ),
                cmd_item(
                    "LK",
                    LauncherIconKind::Lock,
                    &vexel_i18n::t("shell.overlay.cmd_lock"),
                    &vexel_i18n::t("shell.overlay.cmd_lock_sub"),
                    "PWR",
                    OverlayAction::PowerAction("lock"),
                    format!(
                        "{} {} lock screen",
                        vexel_i18n::t_en("shell.overlay.cmd_lock"),
                        vexel_i18n::t_en("shell.overlay.cmd_lock_sub")
                    ),
                ),
                cmd_item(
                    "LO",
                    LauncherIconKind::Logout,
                    &vexel_i18n::t("shell.overlay.cmd_logout"),
                    &vexel_i18n::t("shell.overlay.cmd_logout_sub"),
                    "PWR",
                    OverlayAction::PowerAction("logout"),
                    format!(
                        "{} {} logout sign out",
                        vexel_i18n::t_en("shell.overlay.cmd_logout"),
                        vexel_i18n::t_en("shell.overlay.cmd_logout_sub")
                    ),
                ),
                cmd_item(
                    "ZZ",
                    LauncherIconKind::Suspend,
                    &vexel_i18n::t("shell.overlay.cmd_suspend"),
                    &vexel_i18n::t("shell.overlay.cmd_suspend_sub"),
                    "PWR",
                    OverlayAction::PowerAction("suspend"),
                    format!(
                        "{} {} sleep standby",
                        vexel_i18n::t_en("shell.overlay.cmd_suspend"),
                        vexel_i18n::t_en("shell.overlay.cmd_suspend_sub")
                    ),
                ),
                cmd_item(
                    "RB",
                    LauncherIconKind::Reboot,
                    &vexel_i18n::t("shell.overlay.cmd_reboot"),
                    &vexel_i18n::t("shell.overlay.cmd_reboot_sub"),
                    "PWR",
                    OverlayAction::PowerAction("reboot"),
                    format!(
                        "{} {} restart reboot",
                        vexel_i18n::t_en("shell.overlay.cmd_reboot"),
                        vexel_i18n::t_en("shell.overlay.cmd_reboot_sub")
                    ),
                ),
                cmd_item(
                    "PW",
                    LauncherIconKind::PowerOff,
                    &vexel_i18n::t("shell.overlay.cmd_poweroff"),
                    &vexel_i18n::t("shell.overlay.cmd_poweroff_sub"),
                    "PWR",
                    OverlayAction::PowerAction("poweroff"),
                    format!(
                        "{} {} shutdown poweroff turn off",
                        vexel_i18n::t_en("shell.overlay.cmd_poweroff"),
                        vexel_i18n::t_en("shell.overlay.cmd_poweroff_sub")
                    ),
                ),
                cmd_item(
                    "WM",
                    LauncherIconKind::Desktop,
                    &vexel_i18n::t("shell.overlay.cmd_show_desktop"),
                    &vexel_i18n::t("shell.overlay.cmd_show_desktop_sub"),
                    "CMD",
                    OverlayAction::ShowDesktop,
                    format!(
                        "{} {}",
                        vexel_i18n::t_en("shell.overlay.cmd_show_desktop"),
                        vexel_i18n::t_en("shell.overlay.cmd_show_desktop_sub")
                    ),
                ),
                cmd_item(
                    "RL",
                    LauncherIconKind::Reload,
                    &vexel_i18n::t("shell.overlay.cmd_reload"),
                    &vexel_i18n::t("shell.overlay.cmd_reload_sub"),
                    "CMD",
                    OverlayAction::Reload,
                    format!(
                        "{} {}",
                        vexel_i18n::t_en("shell.overlay.cmd_reload"),
                        vexel_i18n::t_en("shell.overlay.cmd_reload_sub")
                    ),
                ),
            ]
        };

        if self.kind == OverlayKind::StartMenu {
            for app in apps {
                if let Some(score) = score_desktop_app(q, app) {
                    results.push((
                        score,
                        OverlayItem {
                            badge: app.badge.clone(),
                            icon_name: app.icon.clone(),
                            icon_kind: LauncherIconKind::App,
                            section: OverlaySection::App,
                            title: app.name.clone(),
                            subtitle: app.comment.clone(),
                            tag: "APP",
                            is_calc: false,
                            action: OverlayAction::Spawn(app.exec.clone()),
                        },
                    ));
                }
            }
            if !q.is_empty() {
                results.sort_by_key(|a| std::cmp::Reverse(a.0));
            }
            self.items = results.into_iter().map(|(_, i)| i).collect();
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            self.scroll_offset = 0;
            self.ensure_selected_visible();
            return;
        }

        if self.kind == OverlayKind::Emoji {
            let sub = q.strip_prefix(':').unwrap_or(q).trim();
            let copy_hint = vexel_i18n::t("shell.overlay.emoji_subtitle");
            let locale = vexel_i18n::current_locale();
            self.items = search_emojis(sub)
                .into_iter()
                .map(|e| emoji_item(e, &locale, &copy_hint))
                .collect();
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            self.scroll_offset = 0;
            self.ensure_selected_visible();
            return;
        }

        // Launcher mode:
        if let Some(sub) = q.strip_prefix(':') {
            let copy_hint = vexel_i18n::t("shell.overlay.emoji_subtitle");
            let locale = vexel_i18n::current_locale();
            self.items = search_emojis(sub.trim())
                .into_iter()
                .map(|e| emoji_item(e, &locale, &copy_hint))
                .collect();
            self.selected = self.selected.min(self.items.len().saturating_sub(1));
            self.scroll_offset = 0;
            self.ensure_selected_visible();
            return;
        }

        if let Some((expr, formatted)) = evaluate_math(q) {
            results.push((
                2000,
                OverlayItem {
                    badge: "=".into(),
                    icon_name: String::new(),
                    icon_kind: LauncherIconKind::Calc,
                    section: OverlaySection::Calc,
                    title: format!("{expr} = {formatted}"),
                    subtitle: vexel_i18n::t("shell.overlay.calc_subtitle"),
                    tag: "CALC",
                    is_calc: true,
                    action: OverlayAction::CalcResult(formatted),
                },
            ));
        }

        if let Some(sub) = q.strip_prefix('>') {
            let sub = sub.trim();
            for (cmd, aliases) in cmds() {
                let title_score = fuzzy_score(sub, &cmd.title);
                let meta_score = substring_score(sub, &format!("{} {}", cmd.subtitle, aliases));
                if let Some(score) = title_score.into_iter().chain(meta_score).max() {
                    results.push((score, cmd));
                }
            }
        } else if let Some(sub) = q.strip_prefix('@') {
            let sub = sub.trim();
            for w in windows {
                let title = if !w.title.is_empty() {
                    w.title.clone()
                } else {
                    w.app_id.clone()
                };
                let hay = format!("{} {}", title, w.app_id);
                if let Some(score) = fuzzy_score(sub, &hay) {
                    let icon_name = find_app_for_id(apps, &w.app_id)
                        .map(|a| a.icon.clone())
                        .unwrap_or_else(|| w.app_id.clone());
                    results.push((
                        score,
                        OverlayItem {
                            badge: "@".into(),
                            icon_name,
                            icon_kind: LauncherIconKind::Window,
                            section: OverlaySection::Window,
                            title,
                            subtitle: if w.minimized {
                                vexel_i18n::t("shell.overlay.win_minimized")
                            } else {
                                vexel_i18n::t("shell.overlay.win_focus")
                            },
                            tag: "WIN",
                            is_calc: false,
                            action: OverlayAction::FocusWindow(w.id),
                        },
                    ));
                }
            }
        } else if !q.starts_with('=') {
            for app in apps {
                if let Some(score) = score_desktop_app(q, app) {
                    results.push((
                        score + 50,
                        OverlayItem {
                            badge: app.badge.clone(),
                            icon_name: app.icon.clone(),
                            icon_kind: LauncherIconKind::App,
                            section: OverlaySection::App,
                            title: app.name.clone(),
                            subtitle: app.comment.clone(),
                            tag: "APP",
                            is_calc: false,
                            action: OverlayAction::Spawn(app.exec.clone()),
                        },
                    ));
                }
            }
            if !q.is_empty() {
                for w in windows {
                    let title = if !w.title.is_empty() {
                        w.title.clone()
                    } else {
                        w.app_id.clone()
                    };
                    if let Some(score) = substring_score(q, &format!("{title} {}", w.app_id)) {
                        let icon_name = find_app_for_id(apps, &w.app_id)
                            .map(|a| a.icon.clone())
                            .unwrap_or_else(|| w.app_id.clone());
                        results.push((
                            score + 30,
                            OverlayItem {
                                badge: "@".into(),
                                icon_name,
                                icon_kind: LauncherIconKind::Window,
                                section: OverlaySection::Window,
                                title,
                                subtitle: if w.minimized {
                                    vexel_i18n::t("shell.overlay.win_minimized")
                                } else {
                                    vexel_i18n::t("shell.overlay.win_focus")
                                },
                                tag: "WIN",
                                is_calc: false,
                                action: OverlayAction::FocusWindow(w.id),
                            },
                        ));
                    }
                }
                for (cmd, aliases) in cmds() {
                    let title_score = substring_score(q, &cmd.title);
                    let meta_score = substring_score(q, &format!("{} {}", cmd.subtitle, aliases))
                        .map(|s| s - 20);
                    if let Some(score) = title_score.into_iter().chain(meta_score).max() {
                        results.push((score, cmd));
                    }
                }
            }
        }

        self.items = if q.is_empty() {
            results.into_iter().map(|(_, i)| i).collect()
        } else {
            rank_results(results)
        };
        self.selected = self.selected.min(self.items.len().saturating_sub(1));
        self.scroll_offset = 0;
        self.ensure_selected_visible();
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.items.is_empty() {
            self.selected = 0;
            self.scroll_offset = 0;
            return;
        }
        let len = self.items.len() as isize;
        self.selected = ((self.selected as isize + delta).rem_euclid(len)) as usize;
        self.ensure_selected_visible();
    }

    pub fn hit_test_item(&self, px: f64, py: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (rect, idx) in &self.hit_items {
            if rect.contains(px * s, py * s) {
                return Some(*idx);
            }
        }
        None
    }

    pub fn hit_test_right(&self, px: f64, py: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (rect, idx) in &self.hit_right {
            if rect.contains(px * s, py * s) {
                return Some(*idx);
            }
        }
        None
    }

    pub fn hit_test_power(&self, px: f64, py: f64) -> Option<usize> {
        let s = self.render_scale as f64;
        for (rect, idx) in &self.hit_power {
            if rect.contains(px * s, py * s) {
                return Some(*idx);
            }
        }
        None
    }

    pub fn hit_test_mode(&self, px: f64, py: f64) -> Option<(usize, &'static str)> {
        let s = self.render_scale as f64;
        for (idx, (rect, prefix)) in self.hit_modes.iter().enumerate() {
            if rect.contains(px * s, py * s) {
                return Some((idx, *prefix));
            }
        }
        None
    }

    pub fn hit_test_clear(&self, px: f64, py: f64) -> bool {
        let s = self.render_scale as f64;
        self.hit_clear
            .map(|rect| rect.contains(px * s, py * s))
            .unwrap_or(false)
    }

    pub fn render(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        icons: &mut IconLoader,
        theme: &Theme,
        buf_scale: f32,
    ) {
        self.hit_items.clear();
        self.hit_right.clear();
        self.hit_power.clear();
        self.hit_modes.clear();
        self.hit_clear = None;
        self.render_scale = buf_scale;

        let layout_s = vexel_ui::ui_layout_scale(buf_scale);
        match self.kind {
            OverlayKind::Launcher | OverlayKind::Emoji => {
                self.render_launcher(canvas, text, icons, theme, layout_s)
            }
            OverlayKind::StartMenu => self.render_start_menu(canvas, text, icons, theme, layout_s),
        }
    }

    fn render_launcher(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        icons: &mut IconLoader,
        theme: &Theme,
        s: f32,
    ) {
        let w = canvas.width() as i32;
        let h = canvas.height() as i32;
        let is_dark = theme.meta.appearance == Appearance::Dark;

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(30, 30, 46, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(49, 50, 68, 255));
        let titlebar = Color::from_hex_or(&theme.colors.titlebar, bg);
        let crust = Color::from_hex_or(&theme.colors.titlebar_inactive, titlebar);
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(69, 71, 90, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(203, 166, 247, 255));
        let ok_col = Color::from_hex_or(&theme.colors.ok, Color::rgba(166, 227, 161, 255));
        let warn_col = Color::from_hex_or(&theme.colors.warn, Color::rgba(249, 226, 175, 255));
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(243, 139, 168, 255));
        let info_col = Color::from_hex_or(&theme.colors.info, Color::rgba(116, 199, 236, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(173, 181, 209, 255),
        );
        let text_mut =
            Color::from_hex_or(&theme.colors.text_muted, Color::rgba(140, 148, 181, 255));

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();

        // Modern Raycast-style radius & calm tonal surfaces (no neon outer outline)
        let radius = (14.0 * s).max(theme.geometry.popover_radius as f32 * s);
        let is_fluent = theme.effects.blur_radius > 0;
        let base_panel = if is_dark { titlebar } else { bg };
        let base_foot = if is_dark { crust } else { surface };
        let panel_bg = if is_fluent {
            base_panel.with_alpha(238)
        } else {
            base_panel
        };
        let foot_bg = if is_fluent {
            base_foot.with_alpha(222)
        } else {
            base_foot
        };
        let outer_border = if is_dark {
            border.with_alpha(150)
        } else {
            border.with_alpha(200)
        };
        let hairline = if is_dark {
            text_pri.with_alpha(22)
        } else {
            text_pri.with_alpha(24)
        };
        let top_highlight = if is_dark {
            Color::rgba(255, 255, 255, 18)
        } else {
            Color::rgba(255, 255, 255, 190)
        };

        let head_h = (54.0 * s).round() as i32;
        let foot_h = (36.0 * s).round() as i32;
        let foot_y = h - foot_h;
        let border_w = s.max(1.0);
        let fill_inset = border_w * 0.5;
        let fill_r = (radius - fill_inset).max(0.0);
        let fill_w = (w as f32 - fill_inset * 2.0).max(0.0);
        let div_x = border_w;
        let div_w = (w as f32 - border_w * 2.0).max(0.0);

        canvas.clear(Color::TRANSPARENT);
        // Main panel surface (header + body seamlessly unified)
        canvas.fill_rounded_rect_corners(
            fill_inset,
            fill_inset,
            fill_w,
            (foot_y as f32 - fill_inset).max(0.0),
            fill_r,
            fill_r,
            0.0,
            0.0,
            panel_bg,
        );
        // Subtle darker footer strip
        canvas.fill_rounded_rect_corners(
            fill_inset,
            foot_y as f32,
            fill_w,
            (h as f32 - fill_inset - foot_y as f32).max(0.0),
            0.0,
            0.0,
            fill_r,
            fill_r,
            foot_bg,
        );
        // Hairline horizontal dividers
        canvas.fill_rect(div_x, head_h as f32, div_w, s.max(1.0), hairline);
        canvas.fill_rect(div_x, foot_y as f32, div_w, s.max(1.0), hairline);
        // Subtle inner top highlight (inset cleanly between corners)
        if (w as f32) > radius * 2.0 + 4.0 {
            canvas.fill_rect(
                radius,
                border_w,
                w as f32 - radius * 2.0,
                s.max(1.0),
                top_highlight,
            );
        }
        // Subtle 1px outer frame
        canvas.stroke_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, border_w, outer_border);

        // ── Header: Borderless Search Bar ────────────────────────────────────
        let pad_x = (18.0 * s).round() as i32;
        let search_ico_r = 5.4 * s;
        let search_cx = pad_x as f32 + search_ico_r + 1.0 * s;
        let search_cy = head_h as f32 * 0.5 - 1.0 * s;
        draw_search_icon(
            canvas,
            search_cx,
            search_cy,
            search_ico_r,
            (1.8 * s).max(1.4),
            accent,
        );

        // Soft tinted mode chip on right (no harsh outline)
        let active_mode = self.active_mode();
        let mode_str = vexel_i18n::t(MODES[active_mode].0);
        let mode_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: 10.0 * s,
            bold: true,
            color: accent,
            align: TextAlign::Center,
        };
        let chip_w = (text.measure_width(&mode_str, mode_style) + 16.0 * s)
            .round()
            .max(38.0 * s) as i32;
        let chip_h = (22.0 * s).round() as i32;
        let chip_x = w - pad_x - chip_w;
        let chip_y = (head_h - chip_h) / 2;
        canvas.fill_rounded_rect(
            chip_x as f32,
            chip_y as f32,
            chip_w as f32,
            chip_h as f32,
            6.0 * s,
            accent.with_alpha(if is_dark { 36 } else { 28 }),
        );
        text.draw_text(
            canvas, &mode_str, chip_x, chip_y, chip_w, chip_h, mode_style,
        );

        // Borderless TextInput spanning between search icon and mode chip
        let input_x = pad_x + (26.0 * s).round() as i32;
        let input_w = (chip_x - input_x - (10.0 * s).round() as i32).max(40);
        let placeholder = if self.kind == OverlayKind::Emoji {
            vexel_i18n::t("shell.overlay.emoji_placeholder")
        } else {
            vexel_i18n::t("shell.overlay.launcher_placeholder")
        };
        let inp_h = (head_h - (10.0 * s).round() as i32).max((28.0 * s).round() as i32);
        let inp_y = (head_h - inp_h) / 2;
        let draw_res = self.input.render_borderless(
            canvas,
            text,
            input_x as f32,
            inp_y as f32,
            input_w as f32,
            inp_h as f32,
            s,
            theme,
            &placeholder,
            15.0 * s,
            None,
        );
        self.hit_clear = draw_res.action_rect.map(|r| HitRect {
            x: r.x.round() as i32,
            y: r.y.round() as i32,
            w: r.w.round() as i32,
            h: r.h.round() as i32,
        });

        // ── Footer: Clickable Mode Pills (left) + Crisp <kbd> Keycaps (right) ─
        let foot_pad = (14.0 * s).round() as i32;
        let kbd_bg = if is_dark {
            Color::rgba(255, 255, 255, 16)
        } else {
            Color::rgba(76, 79, 105, 16)
        };
        let kbd_border = if is_dark {
            Color::rgba(255, 255, 255, 34)
        } else {
            Color::rgba(76, 79, 105, 42)
        };
        let kbd_h = (20.0 * s).round() as i32;
        let kbd_y = foot_y + (foot_h - kbd_h) / 2;

        // Right-aligned keycap hints: [↑][↓]   [↵] Start   [Esc]
        let mut rx = w - foot_pad;
        let esc_w = measure_kbd_chip(text, "Esc", &mono_font, s);
        rx -= esc_w;
        draw_kbd_chip(
            canvas, text, rx, kbd_y, esc_w, kbd_h, "Esc", &mono_font, s, kbd_bg, kbd_border,
            text_sec,
        );

        rx -= (10.0 * s).round() as i32;
        // Enter copies in emoji/calc mode; it only "runs" things otherwise.
        let run_lbl = if matches!(active_mode, MODE_EMOJI | MODE_CALC) {
            vexel_i18n::t("shell.overlay.action_copy")
        } else {
            vexel_i18n::t("shell.overlay.kbd_run")
        };
        let run_style = TextStyle {
            font_family: Some(&ui_font),
            monospace: false,
            size: 10.5 * s,
            bold: false,
            color: text_mut,
            align: TextAlign::Left,
        };
        let run_w = text.measure_width(&run_lbl, run_style).ceil() as i32;
        rx -= run_w;
        text.draw_text(canvas, &run_lbl, rx, foot_y, run_w, foot_h, run_style);
        rx -= (4.0 * s).round() as i32;
        let ret_w = measure_kbd_chip(text, "↵", &mono_font, s);
        rx -= ret_w;
        draw_kbd_chip(
            canvas, text, rx, kbd_y, ret_w, kbd_h, "↵", &mono_font, s, kbd_bg, kbd_border, text_sec,
        );

        rx -= (10.0 * s).round() as i32;
        let dn_w = measure_kbd_chip(text, "↓", &mono_font, s);
        rx -= dn_w;
        draw_kbd_chip(
            canvas, text, rx, kbd_y, dn_w, kbd_h, "↓", &mono_font, s, kbd_bg, kbd_border, text_sec,
        );
        rx -= (3.0 * s).round() as i32;
        let up_w = measure_kbd_chip(text, "↑", &mono_font, s);
        rx -= up_w;
        draw_kbd_chip(
            canvas, text, rx, kbd_y, up_w, kbd_h, "↑", &mono_font, s, kbd_bg, kbd_border, text_sec,
        );

        // Left side of footer: clickable mode filter pills (Launcher) or emoji hint (Emoji)
        let left_max_x = rx - (10.0 * s).round() as i32;
        if self.kind == OverlayKind::Emoji {
            let em_hint = vexel_i18n::t("shell.overlay.emoji_subtitle");
            text.draw_text_ellipsized(
                canvas,
                &em_hint,
                foot_pad,
                foot_y,
                (left_max_x - foot_pad).max(40),
                foot_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 10.5 * s,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Left,
                },
            );
        } else {
            let pill_h = (22.0 * s).round() as i32;
            let pill_y = foot_y + (foot_h - pill_h) / 2;
            let mut mx = foot_pad;
            for (m_idx, (m_key, m_prefix)) in MODES.iter().enumerate() {
                let m_label = vexel_i18n::t(m_key);
                let is_active = active_mode == m_idx;
                let is_hov = self.hovered_mode == Some(m_idx);
                let style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 10.5 * s,
                    bold: is_active,
                    color: if is_active {
                        accent
                    } else if is_hov {
                        text_pri
                    } else {
                        text_mut
                    },
                    align: TextAlign::Center,
                };
                let pw = (text.measure_width(&m_label, style) + 14.0 * s).round() as i32;
                if mx + pw > left_max_x {
                    break;
                }
                let rect = HitRect {
                    x: mx,
                    y: pill_y,
                    w: pw,
                    h: pill_h,
                };
                if is_active {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        6.0 * s,
                        accent.with_alpha(if is_dark { 38 } else { 28 }),
                    );
                } else if is_hov {
                    canvas.fill_rounded_rect(
                        rect.x as f32,
                        rect.y as f32,
                        rect.w as f32,
                        rect.h as f32,
                        6.0 * s,
                        surface.with_alpha(190),
                    );
                }
                text.draw_text(canvas, &m_label, rect.x, rect.y, rect.w, rect.h, style);
                self.hit_modes.push((rect, *m_prefix));
                mx += pw + (4.0 * s).round() as i32;
            }
        }

        // ── Results List (Grouped Sections + Calm Raycast Rows) ──────────────
        let metrics = ListMetrics::launcher(s, h);
        if metrics != self.list_metrics {
            // Scale changed since the last layout: re-fit the scroll window to the new rows.
            self.list_metrics = metrics;
            self.ensure_selected_visible();
        }
        let list_y = metrics.top;
        let list_h = (foot_y - list_y - (6.0 * s).round() as i32).max(40);
        let row_h = metrics.row_h;
        let row_gap = metrics.row_gap;
        let sec_h = metrics.sec_h;
        let row_pad = (8.0 * s).round() as i32;

        if self.items.is_empty() {
            // "= " (e.g. after clicking the Calc pill) is not a miss yet: explain what to type.
            let empty_txt = if self.input.text().trim() == "=" {
                vexel_i18n::t("shell.overlay.calc_hint")
            } else {
                vexel_i18n::t("shell.overlay.no_matches")
            };
            text.draw_text(
                canvas,
                &empty_txt,
                pad_x,
                list_y,
                w - pad_x * 2,
                list_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 12.5 * s,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
            return;
        }

        let tile_s = (30.0 * s).round() as i32;
        let vis = self.visible_rows();
        let has_sb = self.max_scroll_offset() > 0;
        let sb_pad = if has_sb { (10.0 * s).round() as i32 } else { 0 };
        let mut cy = list_y;
        let mut last_sec: Option<OverlaySection> = None;

        for (idx, item) in self
            .items
            .iter()
            .enumerate()
            .skip(self.scroll_offset)
            .take(vis)
        {
            if last_sec != Some(item.section) {
                if last_sec.is_some() {
                    cy += metrics.sec_gap;
                }
                if cy + sec_h + row_h > metrics.bottom {
                    break;
                }
                let sec_label = item.section.label();
                text.draw_text(
                    canvas,
                    &sec_label,
                    row_pad + (10.0 * s).round() as i32,
                    cy,
                    w - row_pad * 2 - sb_pad - (16.0 * s).round() as i32,
                    sec_h,
                    TextStyle {
                        font_family: Some(&ui_font),
                        monospace: false,
                        size: 9.8 * s,
                        bold: true,
                        color: text_mut,
                        align: TextAlign::Left,
                    },
                );
                cy += sec_h;
                last_sec = Some(item.section);
            }

            if cy + row_h > metrics.bottom {
                break;
            }

            let rect = HitRect {
                x: row_pad,
                y: cy,
                w: w - row_pad * 2 - sb_pad,
                h: row_h,
            };
            let is_sel = idx == self.selected;
            let armed =
                matches!(item.action, OverlayAction::PowerAction(cmd) if self.power_armed(cmd));
            let row_accent = if armed { err_col } else { accent };

            if is_sel || armed {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    9.0 * s,
                    row_accent.with_alpha(if is_dark { 38 } else { 26 }),
                );
                // Left 3px accent indicator bar (stays cleanly inside the 9px corner curve)
                let bar_w = (3.0 * s).max(2.0);
                let bar_inset = 9.0 * s;
                canvas.fill_rounded_rect_corners(
                    rect.x as f32,
                    rect.y as f32 + bar_inset,
                    bar_w,
                    (rect.h as f32 - bar_inset * 2.0).max(8.0),
                    0.0,
                    bar_w,
                    bar_w,
                    0.0,
                    row_accent,
                );
            }

            // Icon tile (real app icon or semantic soft-tinted vector glyph)
            let bx = rect.x + (12.0 * s).round() as i32;
            let by = rect.y + (rect.h - tile_s) / 2;
            let resolved_icon = if !item.icon_name.is_empty() {
                icons.load_ref(&item.icon_name, None, is_dark, false, 48, text_pri)
            } else {
                None
            };
            if let Some(pix) = resolved_icon {
                let icon_s = ((24.0 * s).round() as i32).clamp(16, tile_s);
                let scale = (icon_s as f32 / pix.width.max(1) as f32)
                    .min(icon_s as f32 / pix.height.max(1) as f32);
                let dw = (pix.width as f32 * scale).round().max(1.0) as i32;
                let dh = (pix.height as f32 * scale).round().max(1.0) as i32;
                canvas.draw_rgba_scaled_smooth(
                    &pix.rgba,
                    pix.width,
                    pix.height,
                    bx + (tile_s - dw) / 2,
                    by + (tile_s - dh) / 2,
                    dw,
                    dh,
                );
            } else {
                let tile_alpha = if is_dark { 36 } else { 28 };
                let (tile_bg, glyph_col) = match item.icon_kind {
                    LauncherIconKind::App => (accent.with_alpha(tile_alpha), accent),
                    LauncherIconKind::Scale
                    | LauncherIconKind::Desktop
                    | LauncherIconKind::Reload => (warn_col.with_alpha(tile_alpha), warn_col),
                    LauncherIconKind::Lock
                    | LauncherIconKind::Logout
                    | LauncherIconKind::Suspend
                    | LauncherIconKind::Reboot
                    | LauncherIconKind::PowerOff => (err_col.with_alpha(tile_alpha), err_col),
                    LauncherIconKind::Window => (info_col.with_alpha(tile_alpha), info_col),
                    LauncherIconKind::Calc => (ok_col.with_alpha(tile_alpha), ok_col),
                    LauncherIconKind::Emoji => (surface.with_alpha(200), text_pri),
                };
                canvas.fill_rounded_rect(
                    bx as f32,
                    by as f32,
                    tile_s as f32,
                    tile_s as f32,
                    8.0 * s,
                    tile_bg,
                );
                if item.icon_kind == LauncherIconKind::Emoji {
                    text.draw_text(
                        canvas,
                        &item.badge,
                        bx,
                        by,
                        tile_s,
                        tile_s,
                        TextStyle {
                            // Ask for the colour font explicitly: DejaVu Sans and Inter
                            // carry monochrome glyphs for some emoji (😍, ❤) and win the
                            // normal fallback.
                            font_family: Some("Noto Color Emoji"),
                            monospace: false,
                            size: 16.5 * s,
                            bold: false,
                            color: text_pri,
                            align: TextAlign::Center,
                        },
                    );
                } else if item.icon_kind == LauncherIconKind::App {
                    text.draw_text(
                        canvas,
                        &item.badge,
                        bx,
                        by,
                        tile_s,
                        tile_s,
                        TextStyle {
                            font_family: Some(&mono_font),
                            monospace: true,
                            size: 10.5 * s,
                            bold: true,
                            color: glyph_col,
                            align: TextAlign::Center,
                        },
                    );
                } else {
                    draw_launcher_glyph(canvas, item.icon_kind, bx, by, tile_s, s, glyph_col);
                }
            }

            // Right side: inline "Öffnen ↵" hint on selected row, calm category chip otherwise
            let right_edge = rect.x + rect.w - (12.0 * s).round() as i32;
            let right_start_x = if is_sel {
                let action_lbl = match item.tag {
                    "APP" => vexel_i18n::t("shell.overlay.action_open"),
                    "WIN" => vexel_i18n::t("shell.overlay.action_focus"),
                    "CALC" | "EMOJI" => vexel_i18n::t("shell.overlay.action_copy"),
                    _ => vexel_i18n::t("shell.overlay.action_run"),
                };
                let act_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 10.8 * s,
                    bold: true,
                    color: row_accent,
                    align: TextAlign::Right,
                };
                let mini_h = (18.0 * s).round() as i32;
                let mini_w = measure_kbd_chip(text, "↵", &mono_font, s);
                let mini_x = right_edge - mini_w;
                let mini_y = rect.y + (rect.h - mini_h) / 2;
                draw_kbd_chip(
                    canvas, text, mini_x, mini_y, mini_w, mini_h, "↵", &mono_font, s, kbd_bg,
                    kbd_border, row_accent,
                );
                let act_w = text.measure_width(&action_lbl, act_style).ceil() as i32;
                let act_x = mini_x - (5.0 * s).round() as i32 - act_w;
                text.draw_text(canvas, &action_lbl, act_x, rect.y, act_w, rect.h, act_style);
                act_x
            } else {
                let tag_txt = match item.tag {
                    "APP" => vexel_i18n::t("shell.overlay.tag_app"),
                    "CMD" => vexel_i18n::t("shell.overlay.tag_cmd"),
                    "WIN" => vexel_i18n::t("shell.overlay.tag_win"),
                    "CALC" => vexel_i18n::t("shell.overlay.tag_calc"),
                    "PWR" => vexel_i18n::t("shell.overlay.tag_pwr"),
                    "EMOJI" => vexel_i18n::t("shell.overlay.tag_emoji"),
                    other => other.to_string(),
                };
                let tag_style = TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 10.2 * s,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                };
                let tag_w = (text.measure_width(&tag_txt, tag_style) + 14.0 * s)
                    .round()
                    .max(36.0 * s) as i32;
                let tag_h = (19.0 * s).round() as i32;
                let tag_x = right_edge - tag_w;
                let tag_y = rect.y + (rect.h - tag_h) / 2;
                canvas.fill_rounded_rect(
                    tag_x as f32,
                    tag_y as f32,
                    tag_w as f32,
                    tag_h as f32,
                    5.0 * s,
                    surface.with_alpha(if is_dark { 175 } else { 210 }),
                );
                text.draw_text(canvas, &tag_txt, tag_x, tag_y, tag_w, tag_h, tag_style);
                tag_x
            };

            // Title & subtitle
            let tx = bx + tile_s + (12.0 * s).round() as i32;
            let tw = (right_start_x - tx - (10.0 * s).round() as i32).max(20);
            let top_h = (rect.h as f32 * 0.54).round() as i32;
            text.draw_text_ellipsized(
                canvas,
                &item.title,
                tx,
                rect.y + (3.0 * s).round() as i32,
                tw,
                top_h,
                TextStyle {
                    font_family: Some(if item.is_calc { &mono_font } else { &ui_font }),
                    monospace: item.is_calc,
                    size: 13.2 * s,
                    bold: true,
                    color: if item.is_calc { ok_col } else { text_pri },
                    align: TextAlign::Left,
                },
            );
            let confirm = armed.then(|| vexel_i18n::t("shell.overlay.power_confirm"));
            text.draw_text_ellipsized(
                canvas,
                confirm.as_deref().unwrap_or(&item.subtitle),
                tx,
                rect.y + top_h - (1.0 * s).round() as i32,
                tw,
                rect.h - top_h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 11.0 * s,
                    bold: armed,
                    color: if armed {
                        err_col
                    } else if is_sel {
                        text_sec
                    } else {
                        text_mut
                    },
                    align: TextAlign::Left,
                },
            );

            self.hit_items.push((rect, idx));
            cy += row_h + row_gap;
        }

        if let Some(sb) = ScrollbarMetrics::compute(
            (w - (8.0 * s).round() as i32) as f32,
            list_y as f32,
            (3.5 * s).max(3.0),
            list_h as f32,
            self.items.len(),
            vis,
            self.scroll_offset,
            24.0 * s,
        ) {
            sb.render(canvas, false, false, theme);
        }
    }

    fn render_start_menu(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        icons: &mut IconLoader,
        theme: &Theme,
        s: f32,
    ) {
        let w = canvas.width() as i32;
        let h = canvas.height() as i32;

        let bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
        let border = Color::from_hex_or(&theme.colors.border, Color::rgba(40, 45, 59, 255));
        let accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let text_pri = Color::from_hex_or(&theme.colors.text_primary, Color::WHITE);
        let text_sec = Color::from_hex_or(
            &theme.colors.text_secondary,
            Color::rgba(154, 163, 181, 255),
        );
        let text_mut = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(96, 105, 125, 255));
        let hover_col = if theme.meta.appearance == Appearance::Light {
            Color::rgba(15, 23, 42, 18)
        } else {
            Color::rgba(255, 255, 255, 20)
        };

        let ui_font = theme.typography.ui_font.clone();
        let mono_font = theme.typography.mono_font.clone();
        let radius = (theme.geometry.popover_radius as f32 * s).max(6.0);

        let is_fluent = theme.effects.blur_radius > 0;
        let bg_draw = if is_fluent { bg.with_alpha(228) } else { bg };
        let surf_draw = if is_fluent {
            surface.with_alpha(206)
        } else {
            surface
        };
        let pop_border = if is_fluent {
            Color::rgba(158, 184, 236, 62)
        } else {
            border
        };

        let head_h = (40.0 * s).round() as i32;
        let foot_h = (36.0 * s).round() as i32;
        let foot_y = h - foot_h;
        let pad = (10.0 * s).round() as i32;
        let border_w = s.max(1.0);
        let (fill_inset, fill_r) = if pop_border.a == 255 {
            let ins = border_w * 0.5;
            (ins, (radius - ins).max(0.0))
        } else {
            (0.0, radius)
        };
        let fill_w = (w as f32 - fill_inset * 2.0).max(0.0);
        let div_x = border_w * 0.5;
        let div_w = (w as f32 - border_w).max(0.0);

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect_corners(
            fill_inset,
            fill_inset,
            fill_w,
            (head_h as f32 - fill_inset).max(0.0),
            fill_r,
            fill_r,
            0.0,
            0.0,
            surf_draw,
        );
        canvas.fill_rect(
            fill_inset,
            head_h as f32,
            fill_w,
            (foot_y - head_h).max(0) as f32,
            bg_draw,
        );
        canvas.fill_rounded_rect_corners(
            fill_inset,
            foot_y as f32,
            fill_w,
            (h as f32 - fill_inset - foot_y as f32).max(0.0),
            0.0,
            0.0,
            fill_r,
            fill_r,
            surf_draw,
        );
        canvas.fill_rect(div_x, head_h as f32, div_w, s.max(1.0), border);
        canvas.fill_rect(div_x, foot_y as f32, div_w, s.max(1.0), border);
        canvas.stroke_rounded_rect(0.0, 0.0, w as f32, h as f32, radius, border_w, pop_border);

        // Search header content

        text.draw_text(
            canvas,
            ">",
            pad,
            0,
            (18.0 * s).round() as i32,
            head_h,
            TextStyle {
                font_family: Some(&mono_font),
                monospace: true,
                size: 14.0 * s,
                bold: true,
                color: accent,
                align: TextAlign::Left,
            },
        );
        let start_ph = vexel_i18n::t("shell.overlay.start_placeholder");
        let inp_x = pad + (18.0 * s).round() as i32;
        let inp_w = (w - pad * 2 - (22.0 * s).round() as i32).max(60);
        let inp_h = (head_h - (10.0 * s).round() as i32).max((24.0 * s).round() as i32);
        let inp_y = (head_h - inp_h) / 2;
        self.input.render(
            canvas,
            text,
            inp_x as f32,
            inp_y as f32,
            inp_w as f32,
            inp_h as f32,
            s,
            theme,
            &start_ph,
            12.0 * s,
            None,
        );

        // Footer with clickable Power Bar (Lock / Logout / Suspend / Reboot / Poweroff)
        let err_col = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));
        let p_gap = (5.0 * s).round() as i32;
        let p_count = self.power_items.len() as i32;
        let p_avail = w - pad * 2 - p_gap * (p_count - 1);
        let p_w = (p_avail / p_count.max(1)).max(40);
        let p_h = (foot_h - (10.0 * s).round() as i32).max(18);
        let p_y = foot_y + (foot_h - p_h) / 2;
        for (p_idx, (label, cmd, danger)) in self.power_items.iter().enumerate() {
            let danger = *danger;
            let armed = self.power_armed(cmd);
            let rect = HitRect {
                x: pad + (p_idx as i32) * (p_w + p_gap),
                y: p_y,
                w: p_w,
                h: p_h,
            };
            let is_hov = self.hovered_power == Some(p_idx);
            let fill = if armed {
                err_col.with_alpha(210)
            } else if is_hov {
                if danger {
                    err_col.with_alpha(52)
                } else {
                    hover_col
                }
            } else {
                bg
            };
            canvas.fill_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                4.0 * s,
                fill,
            );
            canvas.stroke_rounded_rect(
                rect.x as f32,
                rect.y as f32,
                rect.w as f32,
                rect.h as f32,
                4.0 * s,
                1.0,
                if armed || (is_hov && danger) {
                    err_col
                } else {
                    border
                },
            );
            let confirm_lbl = format!("{}?", label);
            let shown_lbl = if armed {
                confirm_lbl.as_str()
            } else {
                label.as_str()
            };
            text.draw_text(
                canvas,
                shown_lbl,
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 10.2 * s,
                    bold: is_hov || armed,
                    color: if armed {
                        Color::WHITE
                    } else if danger {
                        err_col
                    } else if is_hov {
                        text_pri
                    } else {
                        text_sec
                    },
                    align: TextAlign::Center,
                },
            );
            self.hit_power.push((rect, p_idx));
        }

        // Two-column body
        let body_y = head_h + 1;
        let body_h = foot_y - body_y;
        let split_x = (w as f32 * 0.56).round() as i32;
        canvas.fill_rect(
            split_x as f32,
            body_y as f32,
            s.max(1.0),
            body_h as f32,
            border,
        );

        // Section headers only above sections that show something: while filtering, a
        // column without matches must not keep an orphaned APPS / SYSTEM title.
        let query = self.input.text().trim().to_string();
        let shown_system: Vec<usize> = self
            .right_items
            .iter()
            .enumerate()
            .filter(|(_, (label, _, _))| {
                query.is_empty() || substring_score(&query, label).is_some()
            })
            .map(|(idx, _)| idx)
            .collect();
        let sec_h = (22.0 * s).round() as i32;
        let sec_style = TextStyle {
            font_family: Some(&ui_font),
            monospace: false,
            size: 9.5 * s,
            bold: true,
            color: text_mut,
            align: TextAlign::Left,
        };
        if !self.items.is_empty() {
            let sec_apps = vexel_i18n::t("shell.overlay.section_apps");
            text.draw_text(
                canvas,
                &sec_apps,
                pad,
                body_y + (4.0 * s) as i32,
                split_x - pad * 2,
                sec_h,
                sec_style,
            );
        }
        if !shown_system.is_empty() {
            let sec_sys = vexel_i18n::t("shell.overlay.section_system");
            text.draw_text(
                canvas,
                &sec_sys,
                split_x + pad,
                body_y + (4.0 * s) as i32,
                w - split_x - pad * 2,
                sec_h,
                sec_style,
            );
        }

        // Left column: Apps (scrollable + empty state!)
        let row_h = (36.0 * s).round() as i32;
        let badge_s = (22.0 * s).round() as i32;
        let start_y = body_y + sec_h + (4.0 * s) as i32;
        if self.items.is_empty() {
            let empty_txt = vexel_i18n::t("shell.overlay.no_matches");
            text.draw_text(
                canvas,
                &empty_txt,
                pad,
                start_y,
                split_x - pad * 2,
                (foot_y - start_y).max(40),
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 11.5 * s,
                    bold: false,
                    color: text_mut,
                    align: TextAlign::Center,
                },
            );
        }
        let vis = self.visible_rows();
        let has_sb = self.items.len() > vis;
        let sb_pad = if has_sb { (8.0 * s).round() as i32 } else { 0 };
        for (vis_idx, (idx, item)) in self
            .items
            .iter()
            .enumerate()
            .skip(self.scroll_offset)
            .take(vis)
            .enumerate()
        {
            let ry = start_y + (vis_idx as i32) * (row_h + (2.0 * s) as i32);
            if ry + row_h > foot_y - 2 {
                break;
            }
            let rect = HitRect {
                x: (6.0 * s) as i32,
                y: ry,
                w: split_x - (12.0 * s) as i32 - sb_pad,
                h: row_h,
            };
            if self.dragging_item == Some(idx) {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    accent.with_alpha(64),
                );
                canvas.stroke_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    (1.5 * s).max(1.0),
                    accent,
                );
            } else if idx == self.selected {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    accent.with_alpha(44),
                );
            }
            let bx = rect.x + (6.0 * s) as i32;
            let by = rect.y + (rect.h - badge_s) / 2;
            let is_dark = theme.meta.appearance == Appearance::Dark;
            let resolved_icon = if !item.icon_name.is_empty() {
                icons.load_ref(&item.icon_name, None, is_dark, false, 48, text_pri)
            } else {
                None
            };
            if let Some(pix) = resolved_icon {
                let icon_s = ((18.0 * s).round() as i32).clamp(12, badge_s);
                let scale = (icon_s as f32 / pix.width.max(1) as f32)
                    .min(icon_s as f32 / pix.height.max(1) as f32);
                let dw = (pix.width as f32 * scale).round().max(1.0) as i32;
                let dh = (pix.height as f32 * scale).round().max(1.0) as i32;
                canvas.draw_rgba_scaled_smooth(
                    &pix.rgba,
                    pix.width,
                    pix.height,
                    bx + (badge_s - dw) / 2,
                    by + (badge_s - dh) / 2,
                    dw,
                    dh,
                );
            } else {
                canvas.fill_rounded_rect(
                    bx as f32,
                    by as f32,
                    badge_s as f32,
                    badge_s as f32,
                    3.0 * s,
                    surface,
                );
                text.draw_text(
                    canvas,
                    &item.badge,
                    bx,
                    by,
                    badge_s,
                    badge_s,
                    TextStyle {
                        font_family: Some(&mono_font),
                        monospace: true,
                        size: 9.5 * s,
                        bold: true,
                        color: accent,
                        align: TextAlign::Center,
                    },
                );
            }
            let tx = bx + badge_s + (7.0 * s) as i32;
            let tw = (rect.x + rect.w - tx - (6.0 * s) as i32).max(12);
            text.draw_text_ellipsized(
                canvas,
                &item.title,
                tx,
                rect.y,
                tw,
                rect.h,
                TextStyle {
                    font_family: Some(&ui_font),
                    monospace: false,
                    size: 11.8 * s,
                    bold: idx == self.selected,
                    color: text_pri,
                    align: TextAlign::Left,
                },
            );
            self.hit_items.push((rect, idx));
        }

        if let Some(sb) = ScrollbarMetrics::compute(
            (split_x - (7.0 * s).round() as i32) as f32,
            start_y as f32,
            (4.0 * s).max(3.0),
            (foot_y - start_y - (6.0 * s).round() as i32).max(24) as f32,
            self.items.len(),
            vis,
            self.scroll_offset,
            22.0 * s,
        ) {
            sb.render(canvas, false, false, theme);
        }

        // Right column: System links (filtered by the query like the app list)
        let link_h = (28.0 * s).round() as i32;
        let label_style = |hovered: bool| TextStyle {
            font_family: Some(&ui_font),
            monospace: false,
            size: 11.2 * s,
            bold: false,
            color: if hovered { text_pri } else { text_sec },
            align: TextAlign::Left,
        };
        let tag_style = TextStyle {
            font_family: Some(&mono_font),
            monospace: true,
            size: 9.5 * s,
            bold: false,
            color: text_mut,
            align: TextAlign::Right,
        };
        for (row, &idx) in shown_system.iter().enumerate() {
            let (label, tag, _) = &self.right_items[idx];
            let ry = start_y + (row as i32) * (link_h + (2.0 * s) as i32);
            if ry + link_h > foot_y - 2 {
                break;
            }
            let rect = HitRect {
                x: split_x + (6.0 * s) as i32,
                y: ry,
                w: w - split_x - (12.0 * s) as i32,
                h: link_h,
            };
            if self.hovered_right == Some(idx) {
                canvas.fill_rounded_rect(
                    rect.x as f32,
                    rect.y as f32,
                    rect.w as f32,
                    rect.h as f32,
                    4.0 * s,
                    hover_col,
                );
            }
            let lbl_style = label_style(self.hovered_right == Some(idx));
            let lbl_x = rect.x + (6.0 * s) as i32;
            let inner_w = rect.x + rect.w - (4.0 * s) as i32 - lbl_x;
            let tag_w = if tag.is_empty() {
                0
            } else {
                text.measure_width(tag, tag_style).ceil() as i32
            };
            let label_w = text.measure_width(label, lbl_style).ceil() as i32;
            let (label_avail, show_tag) =
                system_link_layout(inner_w, label_w, tag_w, (8.0 * s).round() as i32);
            text.draw_text_ellipsized(canvas, label, lbl_x, rect.y, label_avail, rect.h, lbl_style);
            if show_tag {
                text.draw_text(
                    canvas,
                    tag,
                    rect.x + rect.w - tag_w - (4.0 * s) as i32,
                    rect.y,
                    tag_w,
                    rect.h,
                    tag_style,
                );
            }
            self.hit_right.push((rect, idx));
        }
    }
}

/// Lays out one start-menu SYSTEM row: returns the label width and whether the shortcut
/// hint is drawn. The hint is never clipped; if label + hint don't both fit, the hint is
/// dropped and the label gets the whole row (ellipsized if even that is too narrow).
fn system_link_layout(inner_w: i32, label_w: i32, tag_w: i32, gap: i32) -> (i32, bool) {
    if tag_w > 0 && label_w + gap + tag_w <= inner_w {
        (inner_w - gap - tag_w, true)
    } else {
        (inner_w.max(0), false)
    }
}

fn draw_search_icon(canvas: &mut Canvas, cx: f32, cy: f32, r: f32, sw: f32, color: Color) {
    canvas.draw_arc(cx, cy, r, 0.0, std::f32::consts::TAU, sw, color);
    let d = std::f32::consts::FRAC_1_SQRT_2;
    let x0 = cx + (r + sw * 0.15) * d;
    let y0 = cy + (r + sw * 0.15) * d;
    let handle = r * 0.72;
    canvas.draw_line_aa(x0, y0, x0 + handle * d, y0 + handle * d, sw, color);
}

fn measure_kbd_chip(text: &mut TextEngine, label: &str, mono_font: &str, s: f32) -> i32 {
    let style = TextStyle {
        font_family: Some(mono_font),
        monospace: true,
        size: 9.6 * s,
        bold: true,
        color: Color::WHITE,
        align: TextAlign::Center,
    };
    (text.measure_width(label, style) + 10.0 * s)
        .round()
        .max(20.0 * s) as i32
}

#[allow(clippy::too_many_arguments)]
fn draw_kbd_chip(
    canvas: &mut Canvas,
    text: &mut TextEngine,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    label: &str,
    mono_font: &str,
    s: f32,
    bg: Color,
    border: Color,
    fg: Color,
) {
    let r = 5.0 * s;
    canvas.fill_rounded_rect(x as f32, y as f32, w as f32, h as f32, r, bg);
    canvas.stroke_rounded_rect(
        x as f32,
        y as f32,
        w as f32,
        h as f32,
        r,
        s.max(1.0),
        border,
    );
    text.draw_text(
        canvas,
        label,
        x,
        y,
        w,
        h,
        TextStyle {
            font_family: Some(mono_font),
            monospace: true,
            size: 9.6 * s,
            bold: true,
            color: fg,
            align: TextAlign::Center,
        },
    );
}

fn draw_launcher_glyph(
    canvas: &mut Canvas,
    kind: LauncherIconKind,
    bx: i32,
    by: i32,
    tile_s: i32,
    s: f32,
    col: Color,
) {
    let cx = bx as f32 + tile_s as f32 * 0.5;
    let cy = by as f32 + tile_s as f32 * 0.5;
    let sw = (1.65 * s).max(1.3);
    let u = tile_s as f32 * 0.25; // ~7.5px logical half-extent

    match kind {
        LauncherIconKind::Scale => {
            // Crisp monitor + stand
            let mw = u * 2.1;
            let mh = u * 1.45;
            let mx = cx - mw * 0.5;
            let my = cy - mh * 0.5 - u * 0.22;
            canvas.stroke_rounded_rect(mx, my, mw, mh, 2.2 * s, sw, col);
            canvas.draw_line_aa(cx, my + mh, cx, my + mh + u * 0.42, sw, col);
            canvas.draw_line_aa(
                cx - u * 0.55,
                my + mh + u * 0.42,
                cx + u * 0.55,
                my + mh + u * 0.42,
                sw,
                col,
            );
        }
        LauncherIconKind::Desktop | LauncherIconKind::Window => {
            // Window frame with top titlebar line
            let rw = u * 2.05;
            let rh = u * 1.7;
            let rx = cx - rw * 0.5;
            let ry = cy - rh * 0.5;
            canvas.stroke_rounded_rect(rx, ry, rw, rh, 2.5 * s, sw, col);
            let bar_y = ry + rh * 0.34;
            canvas.draw_line_aa(
                rx + sw * 0.5,
                bar_y,
                rx + rw - sw * 0.5,
                bar_y,
                sw * 0.85,
                col,
            );
        }
        LauncherIconKind::Reload | LauncherIconKind::Reboot => {
            // Circular refresh arc + arrowhead
            let r = u * 0.88;
            canvas.draw_arc(cx, cy, r, -0.55, std::f32::consts::TAU * 0.78, sw, col);
            let tip_x = cx + r * (-0.55_f32).cos();
            let tip_y = cy + r * (-0.55_f32).sin();
            canvas.draw_line_aa(tip_x, tip_y, tip_x - u * 0.48, tip_y + u * 0.08, sw, col);
            canvas.draw_line_aa(tip_x, tip_y, tip_x - u * 0.02, tip_y - u * 0.48, sw, col);
        }
        LauncherIconKind::Lock => {
            // Padlock body + top shackle
            let bw = u * 1.55;
            let bh = u * 1.15;
            let lx = cx - bw * 0.5;
            let ly = cy - u * 0.1;
            canvas.stroke_rounded_rect(lx, ly, bw, bh, 2.0 * s, sw, col);
            canvas.draw_arc(
                cx,
                ly,
                u * 0.48,
                std::f32::consts::PI,
                std::f32::consts::PI,
                sw,
                col,
            );
        }
        LauncherIconKind::Logout => {
            // Door bracket + right-pointing arrow
            let l = cx - u * 0.85;
            let t = cy - u * 0.85;
            let b = cy + u * 0.85;
            canvas.draw_polyline_aa(
                &[(cx - u * 0.15, t), (l, t), (l, b), (cx - u * 0.15, b)],
                sw,
                col,
            );
            let tip = cx + u * 0.9;
            canvas.draw_line_aa(cx - u * 0.25, cy, tip, cy, sw, col);
            canvas.draw_line_aa(tip, cy, tip - u * 0.42, cy - u * 0.42, sw, col);
            canvas.draw_line_aa(tip, cy, tip - u * 0.42, cy + u * 0.42, sw, col);
        }
        LauncherIconKind::Suspend => {
            // Crescent moon arc
            let r = u * 0.88;
            canvas.draw_arc(cx, cy, r, 0.35, std::f32::consts::TAU * 0.68, sw, col);
            canvas.draw_arc(
                cx + u * 0.32,
                cy - u * 0.28,
                r * 0.72,
                0.85,
                std::f32::consts::PI * 0.78,
                sw * 0.9,
                col,
            );
        }
        LauncherIconKind::PowerOff => {
            // Power ring (top gap) + vertical stem
            let r = u * 0.86;
            canvas.draw_arc(
                cx,
                cy + u * 0.06,
                r,
                -std::f32::consts::FRAC_PI_2 + 0.55,
                std::f32::consts::TAU - 1.10,
                sw,
                col,
            );
            canvas.draw_line_aa(cx, cy - u * 0.95, cx, cy - u * 0.12, sw, col);
        }
        LauncherIconKind::Calc => {
            // Crisp equals / calculator symbol
            let half = u * 0.78;
            let off = u * 0.36;
            canvas.draw_line_aa(cx - half, cy - off, cx + half, cy - off, sw * 1.15, col);
            canvas.draw_line_aa(cx - half, cy + off, cx + half, cy + off, sw * 1.15, col);
        }
        LauncherIconKind::App | LauncherIconKind::Emoji => {}
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ActionResult {
    Close,
    OpenLauncher,
    Copied,
    CopyFailed,
}

pub fn execute_action(action: OverlayAction, copy: impl FnOnce(&str) -> bool) -> ActionResult {
    match action {
        OverlayAction::Spawn(cmd) => ipc_client::spawn(&cmd),
        OverlayAction::FocusWindow(id) => ipc_client::focus_window(id),
        OverlayAction::SetScale(scale) => ipc_client::set_scale(scale),
        OverlayAction::ShowDesktop => ipc_client::show_desktop(),
        OverlayAction::Reload => ipc_client::reload(),
        OverlayAction::OpenLauncher => return ActionResult::OpenLauncher,
        OverlayAction::CalcResult(text) | OverlayAction::CopyEmoji(text) => {
            return if copy(&text) {
                ActionResult::Copied
            } else {
                ActionResult::CopyFailed
            }
        }
        OverlayAction::PowerAction(cmd) => crate::run_power_action(cmd),
    }
    ActionResult::Close
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copying_a_result_or_emoji_requires_confirmation() {
        for (action, expected) in [
            (OverlayAction::CalcResult("42".into()), "42"),
            (OverlayAction::CopyEmoji("🦦".into()), "🦦"),
        ] {
            assert_eq!(
                execute_action(action.clone(), |_| false),
                ActionResult::CopyFailed
            );
            assert_eq!(
                execute_action(action, |text| text == expected),
                ActionResult::Copied
            );
        }
    }

    #[test]
    fn launcher_and_start_menu_keep_outer_corners_cleanly_rounded() {
        let themes = [
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
                .expect("parse catppuccin-mocha theme"),
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-frappe.toml"))
                .expect("parse catppuccin-frappe theme"),
            Theme::from_toml_str(include_str!("../../../themes/catppuccin-latte.toml"))
                .expect("parse catppuccin-latte theme"),
        ];
        let mut text = TextEngine::new();
        let mut icons = IconLoader::new();

        for theme in &themes {
            for kind in [OverlayKind::Launcher, OverlayKind::StartMenu] {
                let mut state = OverlayState::new(kind, &[], &[]);
                let (lw, lh) = state.logical_size();
                let (pw, ph) = (lw * 2, lh * 2);
                let mut canvas = Canvas::new(pw, ph).unwrap();
                state.render(&mut canvas, &mut text, &mut icons, theme, 2.0);

                if kind == OverlayKind::Launcher {
                    assert_eq!(
                        state.hit_modes.len(),
                        5,
                        "expected 5 clickable mode pills in launcher footer"
                    );
                }

                let data = canvas.as_rgba_bytes();
                let alpha_at = |x: u32, y: u32| data[((y * pw + x) * 4 + 3) as usize];

                // Outer 3x3 corner pixels must stay completely transparent (no sharp header/footer bleed!)
                for dy in 0..3 {
                    for dx in 0..3 {
                        assert_eq!(
                            alpha_at(dx, dy),
                            0,
                            "{} {kind:?} top-left ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                        assert_eq!(
                            alpha_at(pw - 1 - dx, dy),
                            0,
                            "{} {kind:?} top-right ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                        assert_eq!(
                            alpha_at(dx, ph - 1 - dy),
                            0,
                            "{} {kind:?} bottom-left ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                        assert_eq!(
                            alpha_at(pw - 1 - dx, ph - 1 - dy),
                            0,
                            "{} {kind:?} bottom-right ({dx},{dy}) leaked",
                            theme.meta.id
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn start_menu_hides_headers_of_sections_without_matches() {
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
            .expect("parse catppuccin-mocha theme");
        let mut text = TextEngine::new();
        let mut icons = IconLoader::new();
        let apps = [DesktopApp {
            name: "Terminal".into(),
            comment: String::new(),
            exec: "vexel-term".into(),
            badge: ">_".into(),
            icon: String::new(),
            desktop_id: "vexel-term.desktop".into(),
            alt_names: Vec::new(),
            keywords: String::new(),
        }];

        // Header strips: APPS on the left, SYSTEM on the right of the column split.
        let mut header_has_ink = |query: &str| -> (bool, bool) {
            let mut state = OverlayState::new(OverlayKind::StartMenu, &apps, &[]);
            state.input.set_text(query);
            state.rebuild_items(&apps, &[]);
            let (lw, lh) = state.logical_size();
            let (pw, ph) = (lw * 2, lh * 2);
            let mut canvas = Canvas::new(pw, ph).unwrap();
            state.render(&mut canvas, &mut text, &mut icons, &theme, 2.0);
            let scale = vexel_ui::ui_layout_scale(2.0);
            let data = canvas.as_rgba_bytes();
            let px = |x: u32, y: u32| {
                let o = ((y * pw + x) * 4) as usize;
                [data[o], data[o + 1], data[o + 2], data[o + 3]]
            };
            let body_y = (40.0 * scale).round() as u32 + 1;
            let y0 = body_y + (4.0 * scale) as u32;
            let y1 = y0 + (22.0 * scale).round() as u32;
            let split_x = (pw as f32 * 0.56).round() as u32;
            let pad = (10.0 * scale).round() as u32;
            let ink = |x0: u32, x1: u32| {
                let bg = px(x0, y0);
                (y0..y1).any(|y| (x0..x1).any(|x| px(x, y) != bg))
            };
            (ink(pad, split_x - pad), ink(split_x + pad, pw - pad))
        };

        assert_eq!(header_has_ink(""), (true, true));
        // An app matches, no system link does: no orphaned SYSTEM header.
        assert_eq!(header_has_ink("terminal"), (true, false));
        // Nothing matches: neither header (the "no matches" hint stands alone).
        assert_eq!(header_has_ink("zzqxv"), (false, false));
    }

    fn item(section: OverlaySection, title: &str) -> OverlayItem {
        OverlayItem {
            badge: String::new(),
            icon_name: String::new(),
            icon_kind: LauncherIconKind::App,
            section,
            title: title.into(),
            subtitle: String::new(),
            tag: "APP",
            is_calc: false,
            action: OverlayAction::ShowDesktop,
        }
    }

    #[test]
    fn section_headers_reduce_the_rows_that_fit() {
        use OverlaySection::*;
        let m = ListMetrics::launcher(1.0, 424);
        assert_eq!(rows_that_fit(&m, [App; 8].into_iter()), 6);
        assert_eq!(
            rows_that_fit(&m, [App, App, App, Window, Window, Window].into_iter()),
            6
        );
        // Three headers eat the space of the 6th row.
        assert_eq!(
            rows_that_fit(&m, [App, App, Window, Window, Command, Command].into_iter()),
            5
        );
    }

    #[test]
    fn selected_row_is_always_within_the_drawn_rows() {
        use OverlaySection::*;
        let mut state = OverlayState::new(OverlayKind::Launcher, &[], &[]);
        state.items = [App, App, Window, Window, Command, Command, Command, Emoji]
            .iter()
            .enumerate()
            .map(|(i, sec)| item(*sec, &format!("item {i}")))
            .collect();
        for sel in 0..state.items.len() {
            state.selected = sel;
            state.ensure_selected_visible();
            assert!(state.scroll_offset <= sel);
            assert!(
                sel < state.scroll_offset + state.visible_rows(),
                "row {sel} not drawn (offset {}, rows {})",
                state.scroll_offset,
                state.visible_rows()
            );
        }
        // Scrolling to the end still shows the last item.
        state.scroll_by(100);
        assert!(state.items.len() <= state.scroll_offset + state.visible_rows());
    }

    #[test]
    fn launcher_shows_the_question_before_a_power_action() {
        let theme = Theme::from_toml_str(include_str!("../../../themes/catppuccin-mocha.toml"))
            .expect("parse catppuccin-mocha theme");
        let mut text = TextEngine::new();
        let mut icons = IconLoader::new();
        let mut state = OverlayState::new(OverlayKind::Launcher, &[], &[]);
        state.input.set_text("> poweroff");
        state.query_changed(&[], &[]);
        assert!(matches!(
            state.items[0].action,
            OverlayAction::PowerAction("poweroff")
        ));
        let mut draw = |state: &mut OverlayState| {
            let (w, h) = state.logical_size();
            let mut canvas = Canvas::new(w, h).unwrap();
            state.render(&mut canvas, &mut text, &mut icons, &theme, 1.0);
            canvas.as_rgba_bytes().to_vec()
        };
        let before = draw(&mut state);
        assert_eq!(state.power_confirm_left(), None);

        assert!(!state.check_or_arm_power_confirm("poweroff"));
        assert!(draw(&mut state) != before, "the question is not visible");
        assert!(state.power_confirm_left().unwrap() > Duration::ZERO);
        assert!(!state.expire_power_confirm());

        // Time is up: the question goes away, and the next Enter asks again.
        state.confirm_power = Instant::now()
            .checked_sub(POWER_CONFIRM + Duration::from_millis(1))
            .map(|at| ("poweroff", at));
        assert!(state.expire_power_confirm());
        assert!(draw(&mut state) == before);
        assert!(!state.check_or_arm_power_confirm("poweroff"));
        assert!(state.check_or_arm_power_confirm("poweroff"));
    }

    #[test]
    fn refreshing_apps_keeps_the_selected_program_and_reloads_the_side_labels() {
        let mut apps = crate::apps::builtin_apps();
        let mut state = OverlayState::new(OverlayKind::StartMenu, &apps, &[]);
        state.move_selection(2);
        let selected = state.items[state.selected].action.clone();
        state.right_items[0].0 = "previous locale".into();
        apps.swap(1, 2);
        state.refresh_apps(&apps, &[]);
        assert_eq!(state.selected, 1);
        assert_eq!(state.items[state.selected].action, selected);
        assert_ne!(state.right_items[0].0, "previous locale");
    }

    #[test]
    fn typing_selects_the_best_match_again() {
        let app = |name: &str| DesktopApp {
            name: name.into(),
            comment: String::new(),
            exec: name.to_lowercase(),
            badge: String::new(),
            icon: String::new(),
            desktop_id: format!("{name}.desktop"),
            alt_names: Vec::new(),
            keywords: String::new(),
        };
        let apps = [app("Files"), app("Firefox"), app("Fire Drill"), app("Edit")];
        for kind in [OverlayKind::Launcher, OverlayKind::StartMenu] {
            let mut state = OverlayState::new(kind, &apps, &[]);
            state.move_selection(2);
            assert_eq!(state.selected, 2);
            state.input.set_text("fi");
            state.query_changed(&apps, &[]);
            assert_eq!((state.selected, state.scroll_offset), (0, 0), "{kind:?}");

            // A window list update in the background keeps the chosen row.
            state.move_selection(1);
            state.rebuild_items(&apps, &[]);
            assert_eq!(state.selected, 1, "{kind:?}");
        }
    }

    #[test]
    fn strongest_section_is_listed_first() {
        let ranked = rank_results(vec![
            (366, item(OverlaySection::App, "Firefox Web Browser")),
            (570, item(OverlaySection::Command, "Restart (Reboot)")),
            (300, item(OverlaySection::App, "Other")),
        ]);
        let titles: Vec<&str> = ranked.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(
            titles,
            ["Restart (Reboot)", "Firefox Web Browser", "Other"],
            "sections ordered by best score, items grouped per section"
        );
    }

    #[test]
    fn reboot_command_beats_weak_fuzzy_app_match() {
        let apps = vec![DesktopApp {
            name: "Firefox Web Browser".into(),
            alt_names: vec!["firefox".into()],
            comment: "Browse the World Wide Web".into(),
            keywords: "Internet WWW Browser Web Explorer".into(),
            exec: "firefox".into(),
            icon: "firefox".into(),
            desktop_id: "firefox".into(),
            badge: "FF".into(),
        }];
        let mut state = OverlayState::new(OverlayKind::Launcher, &apps, &[]);
        state.input.set_text("reb");
        state.rebuild_items(&apps, &[]);
        assert_eq!(state.items[0].section, OverlaySection::Command);
        assert!(matches!(
            state.items[0].action,
            OverlayAction::PowerAction("reboot")
        ));
    }

    #[test]
    fn launcher_query_avoids_false_positive_commands_and_groups_sections() {
        let apps = vec![DesktopApp {
            name: "VEXEL Task Manager".into(),
            alt_names: vec![],
            comment: "Processes, live CPU/RAM graphs & VEXEL PSS telemetry".into(),
            keywords: "system;monitor;".into(),
            exec: "vexel-taskmgr".into(),
            icon: "utilities-system-monitor".into(),
            desktop_id: "vexel-taskmgr".into(),
            badge: "TM".into(),
        }];
        let mut state = OverlayState::new(OverlayKind::Launcher, &apps, &[]);
        state.input.set_text("taskm");
        state.rebuild_items(&apps, &[]);
        assert_eq!(state.items.len(), 1);
        assert_eq!(state.items[0].title, "VEXEL Task Manager");
        assert_eq!(state.items[0].section, OverlaySection::App);

        // Prefix '>' searches commands cleanly without leading '>' in titles
        state.input.set_text("> scale");
        state.rebuild_items(&apps, &[]);
        assert!(!state.items.is_empty());
        assert!(state
            .items
            .iter()
            .all(|i| i.section == OverlaySection::Command && !i.title.starts_with('>')));
    }

    #[test]
    fn the_search_field_names_the_mode_like_the_footer() {
        let mut state = OverlayState::new(OverlayKind::Launcher, &[], &[]);
        for (query, key) in [
            ("", "mode_all"),
            ("firefox", "mode_all"),
            (">", "mode_cmd"),
            ("> lock", "mode_cmd"),
            ("@term", "mode_win"),
            (":herz", "mode_emoji"),
            ("= 2", "mode_calc"),
            ("2 * 3", "mode_calc"),
        ] {
            state.input.set_text(query);
            let (name, _) = MODES[state.active_mode()];
            assert_eq!(name, format!("shell.overlay.{key}"), "{query}");
        }
        let emoji = OverlayState::new(OverlayKind::Emoji, &[], &[]);
        assert_eq!(emoji.active_mode(), MODE_EMOJI);
        for (key, _) in MODES {
            assert_ne!(vexel_i18n::t(key), key);
        }
    }
}
