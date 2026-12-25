//! VPN on the Network page: importing a profile and the form with its login.

use std::sync::mpsc::Receiver;
use std::sync::Arc;

use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::fields::{PageInput, TextField};
use crate::pages_disks::Pal;
use crate::ui::{SettingsHit, SettingsPage, SettingsRenderer, UiState};
use crate::vpn::{self, Challenge, ConnectError, Login, Profile, VpnControl};
use crate::vpn_import::{self, Imported};
use crate::waker::{self, WakeSender};
use crate::SettingsApp;

fn msg(key: &str) -> String {
    vexel_i18n::t(&format!("settings.vpn.{key}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpnField {
    User,
    Password,
    Code,
    KeyPassword,
    /// The reply to what the server asks after the password.
    Answer,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum VpnPhase {
    #[default]
    Login,
    Connecting,
    Challenge(Challenge),
}

/// The login of one profile.
#[derive(Debug, Clone, Default)]
pub struct VpnForm {
    pub profile: Profile,
    pub phase: VpnPhase,
    pub error: Option<String>,
    /// What the imported file asks for and the profile does not do.
    pub notes: Vec<String>,
    pub user: PageInput,
    pub password: PageInput,
    pub code: PageInput,
    pub key_password: PageInput,
    pub answer: PageInput,
    pub remember: bool,
    pub all_traffic: bool,
}

impl VpnForm {
    pub fn new(profile: Profile) -> Self {
        let mut form = Self {
            remember: profile.saved && (profile.user_pass || profile.key_password),
            all_traffic: profile.all_traffic,
            password: PageInput::password(),
            key_password: PageInput::password(),
            profile,
            ..Self::default()
        };
        form.user.set(form.profile.username.clone());
        form
    }

    pub fn fields(&self) -> Vec<VpnField> {
        let mut fields = Vec::new();
        match self.phase {
            VpnPhase::Challenge(_) => fields.push(VpnField::Answer),
            VpnPhase::Connecting => {}
            VpnPhase::Login => {
                if self.profile.user_pass {
                    fields.extend([VpnField::User, VpnField::Password, VpnField::Code]);
                }
                if self.profile.key_password {
                    fields.push(VpnField::KeyPassword);
                }
            }
        }
        fields
    }

    pub fn field(&self, field: VpnField) -> &PageInput {
        match field {
            VpnField::User => &self.user,
            VpnField::Password => &self.password,
            VpnField::Code => &self.code,
            VpnField::KeyPassword => &self.key_password,
            VpnField::Answer => &self.answer,
        }
    }

    pub fn field_mut(&mut self, field: VpnField) -> &mut PageInput {
        match field {
            VpnField::User => &mut self.user,
            VpnField::Password => &mut self.password,
            VpnField::Code => &mut self.code,
            VpnField::KeyPassword => &mut self.key_password,
            VpnField::Answer => &mut self.answer,
        }
    }

    /// The first field that still has to be filled in, and what is missing.
    fn missing(&self) -> Option<(VpnField, &'static str)> {
        let p = &self.profile;
        let code = !self.code.text().trim().is_empty();
        if p.user_pass && self.user.text().trim().is_empty() {
            return Some((VpnField::User, "need_user"));
        }
        // Changing one password or turning off storage makes NetworkManager
        // ask the agent for all secrets. Do not mix in a previous user's login.
        let reuse = p.saved
            && self.remember
            && !code
            && self.password.is_empty()
            && self.key_password.is_empty()
            && self.user.text().trim() == p.username;
        if p.user_pass && self.password.is_empty() && !reuse {
            return Some((VpnField::Password, "need_password"));
        }
        if p.key_password && self.key_password.is_empty() && !reuse {
            return Some((VpnField::KeyPassword, "need_key_password"));
        }
        None
    }

    /// Where typing goes when the form opens.
    fn first_field(&self) -> Option<VpnField> {
        let first = || self.fields().first().copied();
        match self.phase {
            VpnPhase::Login => self.missing().map(|(field, _)| field).or_else(first),
            _ => first(),
        }
    }

    fn login(&self) -> Login {
        Login {
            username: self.user.text().trim().to_string(),
            password: self.password.text().to_string(),
            code: self.code.text().split_whitespace().collect(),
            key_password: self.key_password.text().to_string(),
            remember: self.remember,
            all_traffic: self.all_traffic,
        }
    }

    /// The form as a login, if it is complete; else it says what is missing.
    pub fn submit(&mut self) -> Option<Login> {
        if self.phase != VpnPhase::Login {
            return None;
        }
        self.error = self.missing().map(|(_, key)| msg(key));
        if self.error.is_some() {
            return None;
        }
        self.phase = VpnPhase::Connecting;
        Some(self.login())
    }

    /// Back to the login after an attempt that failed.
    fn failed(&mut self, error: ConnectError) {
        self.phase = VpnPhase::Login;
        self.answer.clear();
        // It works once.
        self.code.clear();
        self.error = Some(match error {
            ConnectError::Failed(text) => text,
            ConnectError::Cancelled => return self.error = None,
            ConnectError::Login => {
                let typed = !self.password.is_empty() || !self.key_password.is_empty();
                self.password.clear();
                self.key_password.clear();
                // What is stored did not work either.
                self.profile.saved = false;
                msg(if typed || self.remember {
                    "err_login"
                } else {
                    "need_password"
                })
            }
        });
    }
}

#[derive(Debug, Clone, Default)]
pub struct VpnPageState {
    pub importing: bool,
    pub form: Option<VpnForm>,
}

impl VpnPageState {
    pub fn connecting(&self) -> bool {
        self.form
            .as_ref()
            .is_some_and(|f| f.phase != VpnPhase::Login)
    }
}

#[derive(Debug, Clone)]
pub enum VpnEvent {
    /// `Ok(None)`: no file was picked.
    Imported(Result<Option<(Imported, Option<Profile>)>, String>),
    Loaded {
        uuid: String,
        connect: bool,
        profile: Result<Profile, String>,
    },
    Challenge(Challenge),
    Ended(Result<(), ConnectError>),
}

pub struct VpnWorker {
    tx: WakeSender<VpnEvent>,
    rx: Receiver<VpnEvent>,
    /// Reaches the attempt in progress.
    ctl: VpnControl,
}

impl VpnWorker {
    pub fn new() -> Self {
        let (tx, rx) = waker::channel();
        Self {
            tx,
            rx,
            ctl: VpnControl::default(),
        }
    }

    /// Each job has its own thread: a file dialog and a connection attempt take as long as
    /// the user does.
    fn run(&self, job: impl FnOnce(&WakeSender<VpnEvent>) -> VpnEvent + Send + 'static) {
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new()
            .name("vexel-settings-vpn".into())
            .spawn(move || {
                let event = job(&tx);
                let _ = tx.send(event);
            });
    }

    pub fn import(&self) {
        self.run(|_| {
            let picked = crate::disks::pick_file(
                &msg("pick_title"),
                &msg("pick_accept"),
                &msg("pick_filter"),
                // The last three only to say what to download instead.
                &["*.ovpn", "*.conf", "*.pro", "*.scx", "*.tgb"],
            );
            VpnEvent::Imported(picked.and_then(|path| {
                path.map(|path| {
                    let imported = vpn_import::import(&path)?;
                    let profile = imported
                        .openvpn
                        .then(|| vpn::load(&imported.uuid))
                        .transpose()?;
                    Ok((imported, profile))
                })
                .transpose()
            }))
        });
    }

    pub fn load(&self, uuid: String, connect: bool) {
        self.run(move |_| VpnEvent::Loaded {
            profile: vpn::load(&uuid),
            uuid,
            connect,
        });
    }

    pub fn connect(&mut self, uuid: String, login: Option<Login>) {
        self.ctl = VpnControl::default();
        let ctl = self.ctl.clone();
        self.run(move |tx| {
            let tx = tx.clone();
            let notify: vpn::Notify = Arc::new(move |challenge| {
                let _ = tx.send(VpnEvent::Challenge(challenge));
            });
            VpnEvent::Ended(vpn::connect(&uuid, login.as_ref(), notify, &ctl))
        });
    }

    pub fn answer(&self, answer: String) {
        self.ctl.answer(Some(answer));
    }

    pub fn cancel(&self) {
        self.ctl.cancel();
    }

    pub fn poll_event(&self) -> Option<VpnEvent> {
        self.rx.try_recv().ok()
    }
}

/// The profile in `--page vpn:<uuid>`, which the Quick Settings open for a login.
pub fn profile_in_page_arg(arg: &str) -> Option<&str> {
    arg.trim()
        .strip_prefix("vpn:")
        .filter(|uuid| !uuid.is_empty())
}

impl SettingsApp {
    /// Connects the VPN `uuid`, with a stop at the form if it needs a login.
    pub(crate) fn connect_vpn(&mut self, uuid: String) {
        if self.vpn_is_idle() {
            self.net_state.loading = true;
            self.vpn_worker.load(uuid, true);
            self.mark_dirty();
        }
    }

    fn vpn_is_idle(&mut self) -> bool {
        let connecting = self.net_state.vpn.connecting();
        if connecting {
            self.set_status(msg("busy"));
        }
        !connecting
    }

    fn open_vpn_form(&mut self, form: VpnForm) {
        let field = form.first_field();
        self.net_state.vpn.form = Some(form);
        // It opens above the list, which may be scrolled past it.
        self.reveal = Some(SettingsHit::NetVpnCancel);
        if let Some(field) = field.filter(|_| self.page == SettingsPage::Network) {
            self.focus_field(TextField::Vpn(field));
        }
        self.mark_dirty();
    }

    pub(crate) fn handle_vpn_hit(&mut self, hit: SettingsHit) {
        let vpn = &mut self.net_state.vpn;
        match hit {
            SettingsHit::NetVpnImport if !vpn.importing => {
                vpn.importing = true;
                self.vpn_worker.import();
            }
            SettingsHit::NetVpnEdit(uuid) => {
                if self.vpn_is_idle() {
                    self.vpn_worker.load(uuid, false);
                }
            }
            SettingsHit::NetVpnRemember => {
                if let Some(form) = &mut vpn.form {
                    form.remember = !form.remember;
                }
            }
            SettingsHit::NetVpnAllTraffic => {
                if let Some(form) = &mut vpn.form {
                    form.all_traffic = !form.all_traffic;
                }
            }
            SettingsHit::NetVpnSubmit => {
                let Some(form) = &mut vpn.form else { return };
                if matches!(form.phase, VpnPhase::Challenge(_)) {
                    let answer = form.answer.text().trim().to_string();
                    if !answer.is_empty() {
                        form.answer.clear();
                        form.phase = VpnPhase::Connecting;
                        self.vpn_worker.answer(answer);
                    }
                } else if let Some(login) = form.submit() {
                    let uuid = form.profile.uuid.clone();
                    self.vpn_worker.connect(uuid, Some(login));
                } else if let Some(field) = form.first_field() {
                    self.focus_field(TextField::Vpn(field));
                }
            }
            SettingsHit::NetVpnCancel => {
                // An attempt in progress ends with an event, which closes the form.
                if vpn.connecting() {
                    self.vpn_worker.cancel();
                } else {
                    vpn.form = None;
                }
            }
            _ => {}
        }
        self.mark_dirty();
    }

    pub(crate) fn handle_vpn_event(&mut self, event: VpnEvent) {
        use std::time::Duration;
        match event {
            VpnEvent::Imported(result) => {
                self.net_state.vpn.importing = false;
                match result {
                    Ok(None) => {}
                    Ok(Some((imported, profile))) => {
                        self.net_state.loading = true;
                        self.net_worker.refresh(false);
                        self.set_status_for(
                            vexel_i18n::tf("settings.vpn.imported", &[("name", &imported.name)]),
                            Duration::from_secs(8),
                        );
                        if let Some(profile) = profile.filter(|_| !self.net_state.vpn.connecting())
                        {
                            let mut form = VpnForm::new(profile);
                            form.notes = imported.notes;
                            // Nothing is stored yet, whatever the flags in the file say.
                            form.profile.saved = false;
                            form.remember = false;
                            self.open_vpn_form(form);
                        }
                    }
                    Err(error) => self.set_status_for(error, Duration::from_secs(12)),
                }
            }
            VpnEvent::Loaded {
                uuid,
                connect,
                profile,
            } => {
                self.net_state.loading = false;
                match profile {
                    _ if self.net_state.vpn.connecting() => {}
                    Ok(profile) if profile.openvpn => {
                        let ready = connect && !profile.needs_login();
                        let mut form = VpnForm::new(profile);
                        if ready {
                            form.phase = VpnPhase::Connecting;
                            self.vpn_worker.connect(uuid, None);
                        }
                        self.open_vpn_form(form);
                    }
                    // Another plugin: nmcli says whether it works.
                    Ok(_) if connect => {
                        self.net_state.loading = true;
                        self.net_worker.activate_conn(uuid);
                    }
                    Ok(_) => self.set_status_for(msg("only_openvpn"), Duration::from_secs(8)),
                    Err(error) => self.set_status_for(error, Duration::from_secs(8)),
                }
            }
            VpnEvent::Challenge(challenge) => {
                if let Some(mut form) = self.net_state.vpn.form.take() {
                    form.answer = if challenge.echo {
                        PageInput::default()
                    } else {
                        PageInput::password()
                    };
                    form.phase = VpnPhase::Challenge(challenge);
                    self.open_vpn_form(form);
                }
            }
            VpnEvent::Ended(result) => {
                self.net_state.loading = true;
                self.net_worker.refresh(false);
                match (result, self.net_state.vpn.form.take()) {
                    (Ok(()), form) => {
                        let name = form.map(|f| f.profile.name).unwrap_or_default();
                        self.set_status(vexel_i18n::tf(
                            "sys.network.connected",
                            &[("name", &name)],
                        ));
                    }
                    (Err(ConnectError::Cancelled), _) => self.set_status(msg("cancelled")),
                    (Err(error), Some(mut form)) => {
                        form.failed(error);
                        self.open_vpn_form(form);
                    }
                    (Err(_), None) => {}
                }
            }
        }
        self.mark_dirty();
    }
}

const ROW: f32 = 46.0;
const SWITCH_ROW: f32 = 54.0;
const PAD: f32 = 14.0;

impl SettingsRenderer {
    /// The open form; returns the y below it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_vpn_form(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        (x, y, w): (f32, f32, f32),
        st: &UiState<'_>,
        form: &VpnForm,
        p: &Pal,
    ) -> f32 {
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let style = |color: Color| TextStyle {
            font_family: ui_font,
            size: 11.6 * s,
            color,
            align: TextAlign::Left,
            ..Default::default()
        };
        let (ix, iw) = (x + PAD * s, w - 2.0 * PAD * s);
        let login = form.phase == VpnPhase::Login;
        let has_secret = form.profile.user_pass || form.profile.key_password;

        let mut lines: Vec<(String, Color)> = Vec::new();
        match &form.phase {
            VpnPhase::Login => {
                lines.extend(form.error.iter().map(|e| (e.clone(), p.err)));
                lines.extend(form.notes.iter().map(|n| (n.clone(), p.text_sec)));
            }
            VpnPhase::Connecting => lines.push((msg("connecting"), p.accent)),
            VpnPhase::Challenge(c) if c.text.trim().is_empty() => {
                lines.push((msg("challenge"), p.text));
            }
            VpnPhase::Challenge(c) => lines.push((c.text.trim().to_string(), p.text)),
        }
        let heights: Vec<f32> = lines
            .iter()
            .map(|(line, color)| {
                text.measure_wrapped_height(line, iw as i32, 1.35, style(*color)) as f32 + 8.0 * s
            })
            .collect();
        let fields = form.fields();
        let switches = if login {
            1 + usize::from(has_secret)
        } else {
            0
        };
        let h = (38.0 + 48.0) * s
            + heights.iter().sum::<f32>()
            + fields.len() as f32 * ROW * s
            + switches as f32 * SWITCH_ROW * s;

        let top = y + 8.0 * s;
        canvas.fill_rounded_rect(x, top, w, h, 6.0 * s, p.surface.with_alpha(110));
        canvas.stroke_rounded_rect(x, top, w, h, 6.0 * s, 1.3 * s, p.accent);
        text.draw_text_ellipsized(
            canvas,
            &vexel_i18n::tf("settings.vpn.form_hdr", &[("name", &form.profile.name)]),
            ix as i32,
            (top + 10.0 * s) as i32,
            iw as i32,
            (20.0 * s) as i32,
            TextStyle {
                size: 12.4 * s,
                bold: true,
                ..style(p.text)
            },
        );
        let mut cy = top + 38.0 * s;
        for ((line, color), height) in lines.iter().zip(heights) {
            text.draw_text_wrapped(
                canvas,
                line,
                ix as i32,
                cy as i32,
                iw as i32,
                height as i32,
                1.35,
                style(*color),
            );
            cy += height;
        }

        let field_w = (iw * 0.56).min(320.0 * s);
        for field in fields {
            let (title, desc, placeholder) = match field {
                VpnField::User => ("user", None, ""),
                VpnField::Password if form.profile.saved && form.remember => {
                    ("password", None, "password_saved")
                }
                VpnField::Password => ("password", None, ""),
                VpnField::Code => ("code", Some("code_desc"), ""),
                VpnField::KeyPassword => ("key_password", None, ""),
                VpnField::Answer => ("answer", None, ""),
            };
            let placeholder = if placeholder.is_empty() {
                String::new()
            } else {
                msg(placeholder)
            };
            self.draw_row_info(
                canvas,
                text,
                s,
                ix,
                cy,
                iw - field_w - 14.0 * s,
                ROW * s,
                &msg(title),
                desc.map(msg).as_deref(),
                ui_font,
                p.text,
                p.muted,
            );
            self.draw_text_field(
                canvas,
                text,
                s,
                (
                    ix + iw - field_w,
                    cy + (ROW - 30.0) * 0.5 * s,
                    field_w,
                    30.0 * s,
                ),
                st,
                TextField::Vpn(field),
                form.field(field),
                &placeholder,
            );
            cy += ROW * s;
        }

        let mut rows = Vec::new();
        if login && has_secret {
            rows.push(("remember", form.remember, SettingsHit::NetVpnRemember));
        }
        if login {
            rows.push((
                "all_traffic",
                form.all_traffic,
                SettingsHit::NetVpnAllTraffic,
            ));
        }
        for (key, on, hit) in rows {
            cy = self.draw_switch_row(
                canvas,
                text,
                s,
                ix,
                cy,
                iw,
                &msg(key),
                Some(&msg(&format!("{key}_desc"))),
                on,
                hit,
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
        }

        let (btn_w, btn_h) = (112.0 * s, 28.0 * s);
        let by = top + h - 38.0 * s;
        let mut bx = ix + iw - btn_w;
        if form.phase != VpnPhase::Connecting {
            let label = if login {
                vexel_i18n::t("settings.network.connect")
            } else {
                msg("send")
            };
            self.disk_btn(
                canvas,
                text,
                s,
                st,
                p,
                (bx, by, btn_w, btn_h),
                &label,
                ActionBtnStyle::Primary,
                SettingsHit::NetVpnSubmit,
            );
            bx -= btn_w + 8.0 * s;
        }
        self.disk_btn(
            canvas,
            text,
            s,
            st,
            p,
            (bx, by, btn_w, btn_h),
            &vexel_i18n::t("common.cancel"),
            ActionBtnStyle::Ghost,
            SettingsHit::NetVpnCancel,
        );
        top + h + 10.0 * s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn company() -> Profile {
        Profile {
            uuid: "u1".into(),
            name: "Firma".into(),
            openvpn: true,
            user_pass: true,
            ..Profile::default()
        }
    }

    #[test]
    fn the_form_asks_for_what_is_missing() {
        let mut form = VpnForm::new(company());
        assert_eq!(form.first_field(), Some(VpnField::User));
        assert!(form.submit().is_none());
        assert_eq!(form.error, Some(msg("need_user")));
        form.user.set(" m.muster ");
        assert_eq!(form.first_field(), Some(VpnField::Password));
        assert!(form.submit().is_none());
        form.password.set("geheim ");
        form.code.set("123 456");
        let login = form.submit().expect("complete");
        assert_eq!(login.username, "m.muster");
        assert_eq!(login.password, "geheim ", "blanks belong to a password");
        assert_eq!(login.code, "123456");
        assert!(form.submit().is_none(), "already on it");
    }

    #[test]
    fn a_stored_password_does_not_have_to_be_typed() {
        let mut form = VpnForm::new(Profile {
            username: "m.muster".into(),
            saved: true,
            ..company()
        });
        assert!(form.remember);
        form.code.set("123456");
        assert_eq!(form.missing(), Some((VpnField::Password, "need_password")));
        form.code.clear();
        assert!(form.submit().is_some());
        // It turned out to be wrong.
        form.failed(ConnectError::Login);
        assert_eq!(form.error, Some(msg("err_login")));
        assert_eq!(form.first_field(), Some(VpnField::Password));
        assert!(form.submit().is_none());
    }

    #[test]
    fn changing_a_saved_login_requires_all_the_secrets_before_submit() {
        let saved = Profile {
            username: "a".into(),
            saved: true,
            key_password: true,
            ..company()
        };
        let mut form = VpnForm::new(saved.clone());
        assert_eq!(form.missing(), None);
        form.remember = false;
        assert_eq!(form.missing(), Some((VpnField::Password, "need_password")));
        form.remember = true;
        form.user.set("b");
        assert_eq!(form.missing(), Some((VpnField::Password, "need_password")));
        form.user.set("a");
        form.password.set("new");
        assert_eq!(
            form.missing(),
            Some((VpnField::KeyPassword, "need_key_password"))
        );
        form.key_password.set("key");
        assert!(form.submit().is_some());
        let mut form = VpnForm::new(saved);
        form.key_password.set("new");
        assert_eq!(form.missing(), Some((VpnField::Password, "need_password")));
    }

    #[test]
    fn a_failed_attempt_keeps_the_login_but_not_the_code() {
        let mut form = VpnForm::new(company());
        form.user.set("m.muster");
        form.password.set("geheim");
        form.code.set("123456");
        assert!(form.submit().is_some());
        form.failed(ConnectError::Failed("offline".into()));
        assert_eq!(form.error.as_deref(), Some("offline"));
        assert!(!form.password.is_empty() && form.code.is_empty());
        assert_eq!(form.phase, VpnPhase::Login);
    }

    #[test]
    fn the_page_argument_can_name_a_profile() {
        assert_eq!(profile_in_page_arg("vpn:u-1"), Some("u-1"));
        assert_eq!(profile_in_page_arg("vpn:"), None);
        assert_eq!(profile_in_page_arg("vpn"), None);
        assert_eq!(SettingsPage::from_arg("vpn:u-1"), SettingsPage::Network);
    }
}
