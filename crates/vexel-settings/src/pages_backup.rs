//! The Backup page. The work is done by `vexel-backup`, see there.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use vexel_backup::{Config, Interval, Paths, Progress, State, Target};
use vexel_protocol::sys::tools::format_bytes_human;
use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::fields::{PageInput, TextField};
use crate::pages_disks::Pal;
use crate::ui::{SettingsHit, SettingsRenderer, UiState};

#[derive(Debug, Clone, PartialEq)]
pub struct BackupSnapshot {
    /// An error if the file cannot be read: it must not be replaced by a new one then.
    pub config: Result<Config, String>,
    pub state: State,
    /// Set while a backup is running.
    pub progress: Option<Progress>,
    pub drives: Vec<PathBuf>,
    pub same_disk: bool,
}

impl Default for BackupSnapshot {
    fn default() -> Self {
        Self {
            config: Ok(Config::default()),
            state: State::default(),
            progress: None,
            drives: Vec::new(),
            same_disk: false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BackupPageState {
    pub snap: BackupSnapshot,
    /// Another target is being chosen although there is one.
    changing: bool,
    setting_up: bool,
    pub target: PageInput,
    pub password: PageInput,
    pub repeat: PageInput,
    pub error: Option<String>,
}

impl Default for BackupPageState {
    fn default() -> Self {
        Self {
            snap: BackupSnapshot::default(),
            changing: false,
            setting_up: false,
            target: PageInput::default(),
            password: PageInput::password(),
            repeat: PageInput::password(),
            error: None,
        }
    }
}

impl BackupPageState {
    fn form_shown(&self) -> bool {
        match &self.snap.config {
            Ok(config) => self.changing || config.target.is_none(),
            Err(_) => false,
        }
    }

    pub fn form_usable(&self) -> bool {
        self.form_shown() && !self.setting_up
    }

    pub fn open_form(&mut self) {
        self.close_form();
        self.changing = true;
    }

    /// Also forgets what was typed.
    pub fn close_form(&mut self) {
        *self = Self {
            snap: std::mem::take(&mut self.snap),
            ..Self::default()
        };
    }

    /// What was entered, or nothing and an error to show.
    pub fn submit(&mut self) -> Option<(Target, String)> {
        if !self.form_usable() {
            return None;
        }
        let password = self.password.text().to_string();
        let target = Target::parse(&self.target.text());
        let checked = if password != *self.repeat.text() {
            Err(vexel_i18n::t("settings.backup.mismatch"))
        } else {
            target
        };
        match checked {
            Ok(target) => {
                self.error = None;
                self.setting_up = true;
                Some((target, password))
            }
            Err(error) => {
                self.error = Some(error);
                None
            }
        }
    }

    pub fn set_up_done(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => self.close_form(),
            Err(error) => {
                self.setting_up = false;
                self.error = Some(error);
            }
        }
    }
}

enum BackupCmd {
    /// Reports only what has changed.
    Look,
    Refresh,
    Pause,
    SetUp(Target, String),
    Schedule(bool, Interval),
    Run(Sender<BackupCmd>),
    /// The backup started by `Run` has ended.
    RunDone(Result<(), String>),
    Browse,
}

pub enum BackupEvent {
    Snapshot(Box<BackupSnapshot>),
    SetUp(Result<(), String>),
    Error(String),
}

pub struct BackupWorker {
    tx: Sender<BackupCmd>,
    rx: Receiver<BackupEvent>,
}

impl BackupWorker {
    pub fn spawn() -> Self {
        let (tx, cmds) = mpsc::channel();
        let (events, rx) = crate::waker::channel();
        let _ = thread::Builder::new()
            .name("vexel-settings-backup".into())
            .spawn(move || {
                let Some(paths) = Paths::from_env() else {
                    return;
                };
                let mut run_started = false;
                let mut visible = false;
                let mut shown: Option<BackupSnapshot> = None;
                loop {
                    // Nothing to do before the page is opened. Then it follows the backup, also
                    // one the timer has started.
                    let cmd = match shown.as_ref().filter(|_| visible) {
                        None => cmds.recv().map_err(|_| ()),
                        Some(snap) => {
                            let running = snap.progress.is_some();
                            let wait = Duration::from_secs(if running { 1 } else { 5 });
                            match cmds.recv_timeout(wait) {
                                Err(RecvTimeoutError::Timeout) => Ok(BackupCmd::Look),
                                other => other.map_err(|_| ()),
                            }
                        }
                    };
                    let Ok(cmd) = cmd else { return };
                    let looked = matches!(cmd, BackupCmd::Look);
                    let failed = match cmd {
                        BackupCmd::Look => None,
                        BackupCmd::Refresh => {
                            visible = true;
                            None
                        }
                        BackupCmd::Pause => {
                            visible = false;
                            continue;
                        }
                        BackupCmd::SetUp(target, password) => {
                            let result = vexel_backup::set_up(&paths, target, &password);
                            // The page shows the new target right after the form.
                            let _ = events.send(BackupEvent::Snapshot(Box::new(read(&paths))));
                            let _ = events.send(BackupEvent::SetUp(result));
                            None
                        }
                        BackupCmd::Schedule(enabled, interval) => {
                            vexel_backup::schedule(&paths, enabled, interval).err()
                        }
                        BackupCmd::Run(_) if run_started => continue,
                        BackupCmd::Run(done) => {
                            run_started = true;
                            // Early failures (e.g. a busy repository) need not reach the state file.
                            start("run", move |result| {
                                let _ = done.send(BackupCmd::RunDone(result));
                            })
                            .err()
                            .inspect(|_| run_started = false)
                        }
                        BackupCmd::RunDone(result) => {
                            run_started = false;
                            result.err()
                        }
                        BackupCmd::Browse => {
                            // The process lives as long as the Files window. Keep processing
                            // schedule changes and progress, even while the mount starts.
                            let events = events.clone();
                            start("browse", move |result| {
                                if let Err(error) = result {
                                    let _ = events.send(BackupEvent::Error(error));
                                }
                            })
                            .err()
                        }
                    };
                    if let Some(error) = failed {
                        let _ = events.send(BackupEvent::Error(error));
                    }
                    let mut snap = read(&paths);
                    if run_started {
                        snap.progress.get_or_insert_default();
                    }
                    if looked && shown.as_ref() == Some(&snap) {
                        continue;
                    }
                    shown = Some(snap.clone());
                    if events.send(BackupEvent::Snapshot(Box::new(snap))).is_err() {
                        return;
                    }
                }
            });
        Self { tx, rx }
    }

    pub fn refresh(&self) {
        let _ = self.tx.send(BackupCmd::Refresh);
    }

    pub fn pause(&self) {
        let _ = self.tx.send(BackupCmd::Pause);
    }

    pub fn set_up(&self, target: Target, password: String) {
        let _ = self.tx.send(BackupCmd::SetUp(target, password));
    }

    pub fn schedule(&self, enabled: bool, interval: Interval) {
        let _ = self.tx.send(BackupCmd::Schedule(enabled, interval));
    }

    pub fn run(&self) {
        let _ = self.tx.send(BackupCmd::Run(self.tx.clone()));
    }

    pub fn browse(&self) {
        let _ = self.tx.send(BackupCmd::Browse);
    }

    pub fn poll_event(&self) -> Option<BackupEvent> {
        self.rx.try_recv().ok()
    }
}

/// Runs `vexel-backup <command>` and hands its result to `done`.
fn start(
    command: &str,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) -> Result<(), String> {
    let child = Command::new("vexel-backup")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("vexel-backup: {e}"))?;
    thread::spawn(move || {
        done(
            child
                .wait_with_output()
                .map_err(|e| e.to_string())
                .and_then(command_result),
        )
    });
    Ok(())
}

fn command_result(out: std::process::Output) -> Result<(), String> {
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let last = text.trim_end().lines().next_back().unwrap_or_default();
    let detail = last.trim_start_matches("vexel-backup: ");
    Err(if detail.is_empty() {
        format!("vexel-backup: {}", out.status)
    } else {
        detail.to_string()
    })
}

fn read(paths: &Paths) -> BackupSnapshot {
    let config = Config::load(paths);
    let same_disk = match config.as_ref().map(|c| &c.target) {
        Ok(Some(Target::Folder(folder))) => vexel_backup::on_same_disk(paths, folder),
        _ => false,
    };
    BackupSnapshot {
        config,
        state: State::load(paths),
        progress: vexel_backup::progress(paths),
        drives: vexel_backup::mounted_drives(),
        same_disk,
    }
}

fn time_ago(seconds: u64) -> String {
    let (key, n) = match seconds / 60 {
        0 => return vexel_i18n::t("settings.backup.just_now"),
        m @ 1..=59 => ("settings.backup.minutes", m),
        m if m < 48 * 60 => ("settings.backup.hours", m / 60),
        m => ("settings.backup.days", m / (24 * 60)),
    };
    vexel_i18n::tf(key, &[("n", &n.to_string())])
}

fn last_backup(state: &State, now: u64) -> String {
    let Some(at) = state.last_success else {
        return vexel_i18n::t("settings.backup.never");
    };
    // Keep numbers together with their units when the row wraps.
    let bytes = |n| format_bytes_human(n).replace(' ', "\u{a0}");
    let size = vexel_i18n::tf(
        "settings.backup.size",
        &[
            ("total", &bytes(state.last_total)),
            ("added", &bytes(state.last_added)),
        ],
    );
    format!("{} · {size}", time_ago(now.saturating_sub(at)))
}

const ROW: f32 = 54.0;
const BTN_H: f32 = 28.0;

/// What every part of the page is drawn with.
struct Page<'a, 'b> {
    canvas: &'a mut Canvas,
    text: &'a mut TextEngine,
    s: f32,
    x: f32,
    w: f32,
    st: &'a UiState<'b>,
    p: &'a Pal,
}

impl SettingsRenderer {
    pub(crate) fn render_backup(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        (x, y, w): (f32, f32, f32),
        st: &UiState<'_>,
        p: &Pal,
    ) {
        let mut page = Page {
            canvas,
            text,
            s,
            x,
            w,
            st,
            p,
        };
        page.text.draw_text_ellipsized(
            page.canvas,
            &vexel_i18n::t("settings.backup.title"),
            x.round() as i32,
            y.round() as i32,
            w.round() as i32,
            (26.0 * s).round() as i32,
            TextStyle {
                font_family: Some(st.theme.typography.ui_font.as_str()),
                size: 18.5 * s,
                bold: true,
                color: p.text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        let intro = vexel_i18n::t("settings.backup.intro");
        let cy = page.paragraph(y + 34.0 * s, &intro, p.muted) + 6.0 * s;
        match &st.backup.snap.config {
            Err(error) => {
                page.paragraph(cy, error, p.err);
            }
            Ok(_) if st.backup.form_shown() => self.backup_form(&mut page, cy),
            Ok(config) => self.backup_state(&mut page, cy, config),
        }
    }

    fn backup_form(&mut self, page: &mut Page<'_, '_>, mut cy: f32) {
        let (s, x, w, p) = (page.s, page.x, page.w, page.p);
        let bs = page.st.backup;
        cy = self.backup_header(page, cy, "settings.backup.target_hdr");
        for (i, drive) in bs.snap.drives.iter().enumerate() {
            let name = drive.display().to_string();
            let desc = vexel_i18n::t("settings.backup.drive_desc");
            let action = (
                "settings.backup.drive_use",
                ActionBtnStyle::Secondary,
                SettingsHit::BackupPickDrive(i),
            );
            cy = self.backup_row(page, cy, &name, Some(&desc), Some(action));
        }

        let placeholder = vexel_i18n::t("settings.backup.target_placeholder");
        let fields = [
            (
                TextField::BackupTarget,
                &bs.target,
                placeholder.as_str(),
                "settings.backup.target",
                Some("settings.backup.target_desc"),
            ),
            (
                TextField::BackupPassword,
                &bs.password,
                "",
                "settings.backup.password",
                Some("settings.backup.password_desc"),
            ),
            (
                TextField::BackupRepeat,
                &bs.repeat,
                "",
                "settings.backup.repeat",
                None,
            ),
        ];
        let field_w = (w * 0.56).min(340.0 * s);
        for (field, input, placeholder, title, desc) in fields {
            let desc = desc.map(vexel_i18n::t);
            let label_w = w - field_w - 14.0 * s;
            page.label(self, cy, label_w, &vexel_i18n::t(title), desc.as_deref());
            let rect = (
                x + w - field_w,
                cy + (ROW - 30.0) * 0.5 * s,
                field_w,
                30.0 * s,
            );
            self.draw_text_field(
                page.canvas,
                page.text,
                s,
                rect,
                page.st,
                field,
                input,
                placeholder,
            );
            cy += ROW * s;
            self.draw_row_divider(page.canvas, x, cy - 1.0, w, p.border);
        }
        let note = vexel_i18n::t("settings.backup.password_note");
        cy = page.paragraph(cy + 10.0 * s, &note, p.text_sec);
        if let Some(error) = &bs.error {
            cy = page.paragraph(cy, error, p.err);
        }

        let btn_w = 150.0 * s;
        let mut bx = x + w - btn_w;
        cy += 4.0 * s;
        if bs.setting_up {
            let busy = vexel_i18n::t("settings.backup.setting_up");
            page.paragraph(cy, &busy, p.accent);
            return;
        }
        let set_up = (
            "settings.backup.set_up",
            ActionBtnStyle::Primary,
            SettingsHit::BackupSetUp,
        );
        self.backup_btn(page, (bx, cy, btn_w), set_up);
        if bs.changing {
            bx -= btn_w + 8.0 * s;
            let cancel = (
                "common.cancel",
                ActionBtnStyle::Secondary,
                SettingsHit::BackupCancel,
            );
            self.backup_btn(page, (bx, cy, btn_w), cancel);
        }
    }

    fn backup_state(&mut self, page: &mut Page<'_, '_>, mut cy: f32, config: &Config) {
        let (s, x, w, p, st) = (page.s, page.x, page.w, page.p, page.st);
        let snap = &st.backup.snap;
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        cy = self.backup_header(page, cy, "settings.backup.state_hdr");

        let title = vexel_i18n::t("settings.backup.last");
        match &snap.progress {
            Some(progress) => {
                let percent = progress.percent.min(100);
                let running = vexel_i18n::tf(
                    "settings.backup.running",
                    &[("percent", &percent.to_string())],
                );
                let row_y = cy;
                cy = self.backup_row(page, cy, &title, Some(&running), None);
                let (bar_w, bar_h) = (170.0 * s, 6.0 * s);
                let (bar_x, bar_y) = (x + w - bar_w, row_y + (cy - row_y - bar_h) * 0.5);
                let done = bar_w * f32::from(percent) / 100.0;
                let r = bar_h * 0.5;
                page.canvas
                    .fill_rounded_rect(bar_x, bar_y, bar_w, bar_h, r, p.border);
                if percent > 0 {
                    page.canvas.fill_rounded_rect(
                        bar_x,
                        bar_y,
                        done.max(bar_h),
                        bar_h,
                        r,
                        p.accent,
                    );
                }
            }
            None => {
                let last = last_backup(&snap.state, vexel_backup::now());
                let run = (
                    "settings.backup.run",
                    ActionBtnStyle::Primary,
                    SettingsHit::BackupRun,
                );
                cy = self.backup_row(page, cy, &title, Some(&last), Some(run));
                if snap.state.incomplete {
                    cy = page.paragraph(
                        cy + 8.0 * s,
                        &vexel_i18n::t("backup.err_incomplete"),
                        p.err,
                    );
                }
                if !snap.state.error.is_empty() {
                    cy = page.paragraph(cy + 8.0 * s, &snap.state.error, p.err);
                }
            }
        }

        let target = config.target.as_ref().map(Target::to_string);
        let change = (
            "settings.backup.change",
            ActionBtnStyle::Secondary,
            SettingsHit::BackupChangeTarget,
        );
        cy = self.backup_row(
            page,
            cy,
            &vexel_i18n::t("settings.backup.target"),
            target.as_deref(),
            snap.progress.is_none().then_some(change),
        );
        if snap.same_disk {
            let note = vexel_i18n::t("settings.backup.same_disk");
            cy = page.paragraph(cy + 8.0 * s, &note, p.text_sec);
        }

        cy = self.draw_switch_row(
            page.canvas,
            page.text,
            s,
            x,
            cy,
            w,
            &vexel_i18n::t("settings.backup.auto"),
            Some(&vexel_i18n::t("settings.backup.auto_desc")),
            config.enabled,
            SettingsHit::BackupToggle,
            st.hovered,
            p.bg,
            p.surface,
            p.border,
            p.accent,
            p.accent_txt,
            p.text,
            p.muted,
            ui_font,
        );
        if config.enabled {
            let labels = Interval::ALL.map(|interval| {
                let key = match interval {
                    Interval::Hourly => "settings.backup.hourly",
                    Interval::Daily => "settings.backup.daily",
                    Interval::Weekly => "settings.backup.weekly",
                };
                (vexel_i18n::t(key), interval)
            });
            let tabs = labels.each_ref().map(|(label, interval)| {
                (
                    label.as_str(),
                    *interval == config.interval,
                    SettingsHit::BackupInterval(*interval),
                )
            });
            let left = self.draw_underline_tabs(
                page.canvas,
                page.text,
                s,
                x + w,
                cy,
                ROW * s,
                &tabs,
                st.hovered,
                p.border,
                p.accent,
                p.text,
                p.text_sec,
                p.muted,
                ui_font,
            );
            let how_often = vexel_i18n::t("settings.backup.interval");
            page.label(self, cy, left - x - 14.0 * s, &how_often, None);
            cy += ROW * s;
            self.draw_row_divider(page.canvas, x, cy - 1.0, w, p.border);
        }

        cy = self.backup_header(page, cy + 14.0 * s, "settings.backup.restore_hdr");
        let open = (
            "settings.backup.open",
            ActionBtnStyle::Secondary,
            SettingsHit::BackupBrowse,
        );
        self.backup_row(
            page,
            cy,
            &vexel_i18n::t("settings.backup.browse"),
            Some(&vexel_i18n::t("settings.backup.browse_desc")),
            Some(open),
        );
    }

    fn backup_header(&mut self, page: &mut Page<'_, '_>, y: f32, title: &str) -> f32 {
        self.draw_section_header(
            page.canvas,
            page.text,
            page.s,
            page.x,
            y,
            page.w,
            &vexel_i18n::t(title),
            Some(page.st.theme.typography.ui_font.as_str()),
            page.p.accent,
            page.p.border,
        )
    }

    /// A row with a button at its end. Returns the y below it.
    fn backup_row(
        &mut self,
        page: &mut Page<'_, '_>,
        y: f32,
        title: &str,
        desc: Option<&str>,
        action: Option<(&str, ActionBtnStyle, SettingsHit)>,
    ) -> f32 {
        let (s, x, w) = (page.s, page.x, page.w);
        // The progress bar takes the place of the button.
        let btn_w = 150.0 * s;
        let label_w = (w - btn_w - 34.0 * s).round() as i32;
        let heading = TextStyle {
            font_family: Some(page.st.theme.typography.ui_font.as_str()),
            size: 12.8 * s,
            bold: true,
            color: page.p.text,
            align: TextAlign::Left,
            ..Default::default()
        };
        let detail = TextStyle {
            size: 11.0 * s,
            bold: false,
            color: page.p.muted,
            ..heading
        };
        let desc = desc.unwrap_or_default();
        let title_h = page
            .text
            .measure_wrapped_height(title, label_w, 1.35, heading);
        let desc_h = page
            .text
            .measure_wrapped_height(desc, label_w, 1.35, detail);
        let content_h = (title_h + desc_h) as f32;
        let row_h = (content_h + 16.0 * s).max(ROW * s);
        let top = (y + (row_h - content_h) * 0.5).round() as i32;
        page.text.draw_text_wrapped(
            page.canvas,
            title,
            x.round() as i32,
            top,
            label_w,
            title_h,
            1.35,
            heading,
        );
        page.text.draw_text_wrapped(
            page.canvas,
            desc,
            x.round() as i32,
            top + title_h,
            label_w,
            desc_h,
            1.35,
            detail,
        );
        if let Some(action) = action {
            let by = y + (row_h - BTN_H * s) * 0.5;
            self.backup_btn(page, (x + w - btn_w, by, btn_w), action);
        }
        let below = y + row_h;
        self.draw_row_divider(page.canvas, x, below - 1.0, w, page.p.border);
        below
    }

    fn backup_btn(
        &mut self,
        page: &mut Page<'_, '_>,
        (bx, by, bw): (f32, f32, f32),
        (label, style, hit): (&str, ActionBtnStyle, SettingsHit),
    ) {
        self.disk_btn(
            page.canvas,
            page.text,
            page.s,
            page.st,
            page.p,
            (bx, by, bw, BTN_H * page.s),
            &vexel_i18n::t(label),
            style,
            hit,
        );
    }
}

impl Page<'_, '_> {
    fn label(&mut self, r: &SettingsRenderer, y: f32, w: f32, title: &str, desc: Option<&str>) {
        r.draw_row_info(
            self.canvas,
            self.text,
            self.s,
            self.x,
            y,
            w,
            ROW * self.s,
            title,
            desc,
            Some(self.st.theme.typography.ui_font.as_str()),
            self.p.text,
            self.p.muted,
        );
    }

    /// Text over as many lines as it needs. Returns the y below it.
    fn paragraph(&mut self, y: f32, body: &str, color: Color) -> f32 {
        let style = TextStyle {
            font_family: Some(self.st.theme.typography.ui_font.as_str()),
            size: 11.6 * self.s,
            color,
            align: TextAlign::Left,
            ..Default::default()
        };
        let w = self.w as i32;
        let h = self.text.measure_wrapped_height(body, w, 1.35, style);
        self.text.draw_text_wrapped(
            self.canvas,
            body,
            self.x as i32,
            y as i32,
            w,
            h,
            1.35,
            style,
        );
        y + h as f32 + 10.0 * self.s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_failures_always_have_a_visible_message() {
        use std::os::unix::process::ExitStatusExt;
        let result = |status, stderr: &str| {
            command_result(std::process::Output {
                status: std::process::ExitStatus::from_raw(status),
                stdout: vec![],
                stderr: stderr.as_bytes().to_vec(),
            })
        };
        assert_eq!(result(0, "info"), Ok(()));
        assert_eq!(
            result(256, "info\nvexel-backup: busy\n\n"),
            Err("busy".into())
        );
        assert!(result(9, "").unwrap_err().contains("vexel-backup"));
    }

    #[test]
    fn a_target_is_only_set_up_with_the_same_password_twice() {
        let mut state = BackupPageState::default();
        assert!(state.form_usable(), "nothing is set up yet");
        state.target.set("ml@nas:/backup");
        state.password.set("korrekt-pferd");
        state.repeat.set("korrekt-pfert");
        assert!(state.submit().is_none());
        assert!(state.error.is_some());
        state.repeat.set("korrekt-pferd");
        let (target, password) = state.submit().expect("complete");
        assert_eq!(target.to_string(), "ml@nas:/backup");
        assert_eq!(password, "korrekt-pferd");
        assert!(state.submit().is_none(), "already on it");

        state.set_up_done(Err("falsch".into()));
        assert!(state.form_usable());
        assert!(!state.password.is_empty(), "to correct it");
        state.set_up_done(Ok(()));
        assert!(state.password.is_empty());
    }

    #[test]
    fn the_age_of_a_backup_is_given_in_a_fitting_unit() {
        let n = |key: &str, n: &str| vexel_i18n::tf(key, &[("n", n)]);
        assert_eq!(time_ago(59), vexel_i18n::t("settings.backup.just_now"));
        assert_eq!(time_ago(59 * 60), n("settings.backup.minutes", "59"));
        assert_eq!(time_ago(47 * 3600), n("settings.backup.hours", "47"));
        assert_eq!(time_ago(49 * 3600), n("settings.backup.days", "2"));
    }
}
