use vexel_ui::{Canvas, Color, TextAlign, TextEngine, TextStyle};

use crate::design_b::ActionBtnStyle;
use crate::ui::{SettingsHit, SettingsRenderer, UiState};
use crate::users::{LocalUser, UserOp};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserField {
    RealName,
    Username,
    Password,
    Confirm,
}

/// The inline form open on the Users page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UserForm {
    #[default]
    None,
    NewUser,
    Password(String),
    RealName(String),
    Delete {
        uid: u32,
        name: String,
    },
}

#[derive(Debug, Clone, Default)]
pub struct UsersPageState {
    pub users: Vec<LocalUser>,
    pub form: UserForm,
    pub real_name: String,
    pub username: String,
    /// The user typed a login name: stop deriving it from the real name.
    pub username_touched: bool,
    pub password: String,
    pub confirm: String,
    pub new_admin: bool,
    pub remove_files: bool,
    pub focused: Option<UserField>,
    pub busy: bool,
    pub error: Option<String>,
}

impl UsersPageState {
    pub fn open(&mut self, form: UserForm) {
        self.real_name = match &form {
            UserForm::RealName(name) => self
                .users
                .iter()
                .find(|u| &u.name == name)
                .map(|u| u.real_name.clone())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.focused = match form {
            UserForm::NewUser | UserForm::RealName(_) => Some(UserField::RealName),
            UserForm::Password(_) => Some(UserField::Password),
            _ => None,
        };
        self.form = form;
        self.username.clear();
        self.username_touched = false;
        self.clear_secrets();
        self.new_admin = false;
        self.remove_files = false;
        self.error = None;
    }

    pub fn close(&mut self) {
        self.open(UserForm::None);
    }

    fn clear_secrets(&mut self) {
        // Overwrite before dropping so the plaintext doesn't linger in freed memory.
        for s in [&mut self.password, &mut self.confirm] {
            let n = s.len();
            s.clear();
            s.extend(std::iter::repeat_n('\0', n));
            s.clear();
        }
    }

    /// Fields of the open form, in Tab order.
    pub fn fields(&self) -> &'static [UserField] {
        match self.form {
            UserForm::NewUser => &[
                UserField::RealName,
                UserField::Username,
                UserField::Password,
                UserField::Confirm,
            ],
            UserForm::Password(_) => &[UserField::Password, UserField::Confirm],
            UserForm::RealName(_) => &[UserField::RealName],
            _ => &[],
        }
    }

    pub fn field_mut(&mut self, f: UserField) -> &mut String {
        match f {
            UserField::RealName => &mut self.real_name,
            UserField::Username => &mut self.username,
            UserField::Password => &mut self.password,
            UserField::Confirm => &mut self.confirm,
        }
    }

    /// Typed text into `f`; keeps the suggested login name in step with the real name.
    pub fn after_edit(&mut self, f: UserField) {
        match f {
            UserField::Username => self.username_touched = true,
            UserField::RealName if self.form == UserForm::NewUser && !self.username_touched => {
                self.username = suggest_username(&self.real_name);
            }
            _ => {}
        }
    }

    /// Validates the open form and turns it into the change to make.
    pub fn build_op(&self) -> Result<UserOp, String> {
        use crate::users::{validate_new_password, validate_real_name, validate_username};
        match &self.form {
            UserForm::NewUser => {
                validate_real_name(self.real_name.trim())?;
                validate_username(&self.username)?;
                if self.users.iter().any(|u| u.name == self.username) {
                    return Err(vexel_i18n::t("settings.users.err_exists"));
                }
                validate_new_password(&self.password, &self.confirm)?;
                Ok(UserOp::Create {
                    name: self.username.clone(),
                    real_name: self.real_name.trim().to_string(),
                    admin: self.new_admin,
                    password: self.password.clone(),
                })
            }
            UserForm::Password(name) => {
                validate_new_password(&self.password, &self.confirm)?;
                Ok(UserOp::SetPassword {
                    name: name.clone(),
                    password: self.password.clone(),
                })
            }
            UserForm::RealName(name) => {
                validate_real_name(self.real_name.trim())?;
                Ok(UserOp::SetRealName {
                    name: name.clone(),
                    real_name: self.real_name.trim().to_string(),
                })
            }
            UserForm::Delete { uid, .. } => Ok(UserOp::Delete {
                uid: *uid,
                remove_files: self.remove_files,
            }),
            UserForm::None => Err(String::new()),
        }
    }
}

/// "Anna Müller" → "anna": the first word, folded to what `useradd` accepts.
pub fn suggest_username(real_name: &str) -> String {
    let first = real_name.split_whitespace().next().unwrap_or("");
    let mut out = String::new();
    for c in first.chars().flat_map(char::to_lowercase) {
        match c {
            'ä' => out.push_str("ae"),
            'ö' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            c if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' => {
                out.push(c)
            }
            _ => {}
        }
    }
    let out = out.trim_start_matches(|c: char| c.is_ascii_digit() || c == '-');
    out.chars().take(32).collect()
}

/// Theme colours the page passes around.
#[derive(Clone, Copy)]
struct Pal {
    bg: Color,
    surface: Color,
    border: Color,
    accent: Color,
    accent_txt: Color,
    text: Color,
    text_sec: Color,
    muted: Color,
    ok: Color,
    err: Color,
}

impl SettingsRenderer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_users(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        _h: f32,
        st: &UiState<'_>,
        c_bg: Color,
        c_surface: Color,
        c_border: Color,
        c_accent: Color,
        c_accent_txt: Color,
        c_text: Color,
        c_text_sec: Color,
        c_muted: Color,
        c_ok: Color,
        c_err: Color,
    ) {
        let p = Pal {
            bg: c_bg,
            surface: c_surface,
            border: c_border,
            accent: c_accent,
            accent_txt: c_accent_txt,
            text: c_text,
            text_sec: c_text_sec,
            muted: c_muted,
            ok: c_ok,
            err: c_err,
        };
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let us = st.users;

        text.draw_text(
            canvas,
            &vexel_i18n::t("settings.users.title"),
            x.round() as i32,
            y.round() as i32,
            (w - 160.0 * s).max(120.0 * s).round() as i32,
            (26.0 * s).round() as i32,
            TextStyle {
                font_family: ui_font,
                size: 18.5 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
        if us.form != UserForm::NewUser {
            self.users_btn(
                canvas,
                text,
                s,
                st,
                &p,
                (x + w - 150.0 * s, y, 150.0 * s),
                &vexel_i18n::t("settings.users.add"),
                ActionBtnStyle::Primary,
                SettingsHit::UsersOpen(UserForm::NewUser),
            );
        }
        let mut cy = y + 40.0 * s;

        if us.form == UserForm::NewUser {
            cy = self.users_form(canvas, text, s, x, cy, w, st, &p);
        }

        if us.users.iter().any(|u| u.declared) {
            let note = vexel_i18n::t("settings.users.declared_note");
            text.draw_text_ellipsized(
                canvas,
                &note,
                x as i32,
                cy as i32,
                w as i32,
                (22.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    color: c_muted,
                    align: TextAlign::Left,
                    monospace: false,
                    bold: false,
                },
            );
            cy += 26.0 * s;
        }

        let hdr = vexel_i18n::tf(
            "settings.users.accounts_hdr",
            &[("count", &us.users.len().to_string())],
        );
        cy = self.draw_section_header(canvas, text, s, x, cy, w, &hdr, ui_font, c_accent, c_border);

        for u in &us.users {
            let rh = 60.0 * s;
            // Avatar: initials on an accent disc.
            let av = 38.0 * s;
            let ay = cy + (rh - av) * 0.5;
            canvas.fill_rounded_rect(x, ay, av, av, av * 0.5, c_accent.with_alpha(60));
            text.draw_text(
                canvas,
                &u.initials(),
                x as i32,
                ay as i32,
                av as i32,
                av as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 13.0 * s,
                    bold: true,
                    color: c_accent,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            let mut tags = vec![u.name.clone()];
            tags.push(vexel_i18n::t(if u.admin {
                "settings.users.role_admin"
            } else {
                "settings.users.role_standard"
            }));
            if u.is_self {
                tags.push(vexel_i18n::t("settings.users.tag_self"));
            }
            if u.declared {
                tags.push(vexel_i18n::t("settings.users.tag_declared"));
            }

            // Actions, right to left.
            let bh = 26.0 * s;
            let by = cy + (rh - bh) * 0.5;
            let mut bx = x + w;
            let mut btn = |me: &mut Self,
                           canvas: &mut Canvas,
                           text: &mut TextEngine,
                           bw: f32,
                           label: String,
                           style: ActionBtnStyle,
                           hit: SettingsHit| {
                bx -= bw;
                me.users_btn(canvas, text, s, st, &p, (bx, by, bw), &label, style, hit);
                bx -= 8.0 * s;
            };
            // Neither yourself nor accounts NixOS recreates can be deleted or demoted here,
            // and never the last administrator.
            let locked = u.is_self || u.declared || crate::users::is_last_admin(&us.users, u);
            if !locked {
                btn(
                    self,
                    canvas,
                    text,
                    84.0 * s,
                    vexel_i18n::t("settings.users.delete"),
                    ActionBtnStyle::Danger,
                    SettingsHit::UsersOpen(UserForm::Delete {
                        uid: u.uid,
                        name: u.name.clone(),
                    }),
                );
                btn(
                    self,
                    canvas,
                    text,
                    130.0 * s,
                    vexel_i18n::t(if u.admin {
                        "settings.users.make_standard"
                    } else {
                        "settings.users.make_admin"
                    }),
                    ActionBtnStyle::Secondary,
                    SettingsHit::UsersSetAdmin(u.name.clone(), !u.admin),
                );
            }
            btn(
                self,
                canvas,
                text,
                128.0 * s,
                vexel_i18n::t("settings.users.password"),
                ActionBtnStyle::Secondary,
                SettingsHit::UsersOpen(UserForm::Password(u.name.clone())),
            );
            btn(
                self,
                canvas,
                text,
                84.0 * s,
                vexel_i18n::t("settings.users.rename"),
                ActionBtnStyle::Ghost,
                SettingsHit::UsersOpen(UserForm::RealName(u.name.clone())),
            );

            let info_x = x + av + 12.0 * s;
            self.draw_row_info(
                canvas,
                text,
                s,
                info_x,
                cy,
                (bx - info_x - 8.0 * s).max(80.0 * s),
                rh,
                u.display_name(),
                Some(&tags.join(" · ")),
                ui_font,
                c_text,
                c_muted,
            );
            cy += rh;

            let row_form = match &us.form {
                UserForm::Password(n) | UserForm::RealName(n) => n == &u.name,
                UserForm::Delete { uid, .. } => *uid == u.uid,
                _ => false,
            };
            if row_form {
                cy = self.users_form(canvas, text, s, x, cy, w, st, &p);
            }
            self.draw_row_divider(canvas, x, cy - 1.0, w, c_border);
        }
        self.track_bottom(cy + 16.0 * s);
    }

    /// The open inline form; returns the `y` below it.
    #[allow(clippy::too_many_arguments)]
    fn users_form(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        x: f32,
        y: f32,
        w: f32,
        st: &UiState<'_>,
        p: &Pal,
    ) -> f32 {
        let us = st.users;
        let ui_font = Some(st.theme.typography.ui_font.as_str());
        let pad = 14.0 * s;
        let fx = x + pad;
        let fw = w - pad * 2.0;
        let mut cy = y + pad;
        let start = y + 4.0 * s;
        // The card goes under the fields, so its height is worked out up front from the
        // fixed row heights.
        let field_h = 30.0 * s;
        let row_h = 52.0 * s;
        let n_fields = us.fields().len() as f32;
        let extra = match us.form {
            UserForm::NewUser => 54.0 * s,
            UserForm::Delete { .. } => 30.0 * s + 54.0 * s,
            UserForm::Password(ref n) if us.users.iter().any(|u| &u.name == n && u.is_self) => {
                24.0 * s
            }
            _ => 0.0,
        };
        let err_h = if us.error.is_some() { 24.0 * s } else { 0.0 };
        let card_h = pad + n_fields * row_h + extra + err_h + 26.0 * s + pad + pad;
        canvas.fill_rounded_rect(x, start, w, card_h, 8.0 * s, p.surface);
        canvas.stroke_rounded_rect(x, start, w, card_h, 8.0 * s, 1.0, p.border);

        let label_w = (170.0 * s).min(fw * 0.35);
        for &f in us.fields() {
            let (label, value, secret) = match f {
                UserField::RealName => ("settings.users.f_real_name", &us.real_name, false),
                UserField::Username => ("settings.users.f_username", &us.username, false),
                UserField::Password => ("settings.users.f_password", &us.password, true),
                UserField::Confirm => ("settings.users.f_confirm", &us.confirm, true),
            };
            text.draw_text(
                canvas,
                &vexel_i18n::t(label),
                fx as i32,
                cy as i32,
                label_w as i32,
                field_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: p.text,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            let focused = us.focused == Some(f);
            let shown = if secret {
                "•".repeat(value.chars().count())
            } else {
                value.clone()
            };
            let display = if focused {
                format!("{shown}▏")
            } else {
                shown.clone()
            };
            let placeholder = shown.is_empty() && !focused;
            self.draw_inline_field(
                canvas,
                text,
                s,
                fx + label_w,
                cy,
                (fw - label_w).min(420.0 * s),
                field_h,
                if placeholder { "…" } else { &display },
                placeholder,
                focused,
                p.bg,
                p.border,
                p.accent,
                p.text,
                p.muted,
                ui_font,
                SettingsHit::UsersFocus(f),
            );
            cy += row_h;
        }

        let hint = |text: &mut TextEngine, canvas: &mut Canvas, cy: f32, msg: &str, c: Color| {
            text.draw_text(
                canvas,
                msg,
                fx as i32,
                cy as i32,
                fw as i32,
                (20.0 * s) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.0 * s,
                    color: c,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        };

        let submit_lbl;
        let mut submit_style = ActionBtnStyle::Primary;
        match &us.form {
            UserForm::NewUser => {
                cy = self.draw_switch_row(
                    canvas,
                    text,
                    s,
                    fx,
                    cy - 6.0 * s,
                    fw,
                    &vexel_i18n::t("settings.users.f_admin"),
                    Some(&vexel_i18n::t("settings.users.f_admin_desc")),
                    us.new_admin,
                    SettingsHit::UsersToggleNewAdmin,
                    st.hovered,
                    p.surface,
                    p.bg,
                    p.border,
                    p.accent,
                    p.accent_txt,
                    p.text,
                    p.muted,
                    ui_font,
                ) + 6.0 * s;
                submit_lbl = vexel_i18n::t("settings.users.create");
            }
            UserForm::Password(name) => {
                if us.users.iter().any(|u| &u.name == name && u.is_self) {
                    hint(
                        text,
                        canvas,
                        cy - 8.0 * s,
                        &vexel_i18n::t("settings.users.pw_self_hint"),
                        p.muted,
                    );
                    cy += 24.0 * s;
                }
                submit_lbl = vexel_i18n::t("settings.users.save");
            }
            UserForm::RealName(_) => {
                submit_lbl = vexel_i18n::t("settings.users.save");
            }
            UserForm::Delete { name, .. } => {
                hint(
                    text,
                    canvas,
                    cy,
                    &vexel_i18n::tf("settings.users.delete_confirm", &[("name", name)]),
                    p.text,
                );
                cy += 30.0 * s;
                cy = self.draw_switch_row(
                    canvas,
                    text,
                    s,
                    fx,
                    cy - 6.0 * s,
                    fw,
                    &vexel_i18n::tf("settings.users.f_remove_files", &[("name", name)]),
                    Some(&vexel_i18n::t("settings.users.f_remove_files_desc")),
                    us.remove_files,
                    SettingsHit::UsersToggleRemoveFiles,
                    st.hovered,
                    p.surface,
                    p.bg,
                    p.border,
                    p.accent,
                    p.accent_txt,
                    p.text,
                    p.muted,
                    ui_font,
                ) + 6.0 * s;
                submit_lbl = vexel_i18n::t("settings.users.delete");
                submit_style = ActionBtnStyle::Danger;
            }
            UserForm::None => return y,
        }

        if let Some(err) = &us.error {
            hint(text, canvas, cy, err, p.err);
            cy += 24.0 * s;
        }

        let bh = 26.0;
        let submit = if us.busy {
            vexel_i18n::t("settings.users.busy")
        } else {
            submit_lbl
        };
        self.users_btn(
            canvas,
            text,
            s,
            st,
            p,
            (fx, cy, 140.0 * s),
            &submit,
            submit_style,
            SettingsHit::UsersSubmit,
        );
        self.users_btn(
            canvas,
            text,
            s,
            st,
            p,
            (fx + 150.0 * s, cy, 110.0 * s),
            &vexel_i18n::t("settings.users.cancel"),
            ActionBtnStyle::Ghost,
            SettingsHit::UsersCancel,
        );
        cy += bh * s + pad;
        (start + card_h).max(cy) + 10.0 * s
    }

    #[allow(clippy::too_many_arguments)]
    fn users_btn(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        st: &UiState<'_>,
        p: &Pal,
        (bx, by, bw): (f32, f32, f32),
        label: &str,
        style: ActionBtnStyle,
        hit: SettingsHit,
    ) {
        let hovered = st.hovered == Some(&hit);
        self.draw_action_btn(
            canvas,
            text,
            s,
            bx,
            by,
            bw,
            26.0 * s,
            label,
            style,
            hovered,
            hit,
            p.bg,
            p.surface,
            p.border,
            p.accent,
            p.accent_txt,
            p.text,
            p.text_sec,
            p.muted,
            p.ok,
            p.err,
            Some(st.theme.typography.ui_font.as_str()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_login_names() {
        assert_eq!(suggest_username("Anna Müller"), "anna");
        assert_eq!(suggest_username("Jörg"), "joerg");
        assert_eq!(suggest_username("  Ünal-Can  B."), "uenal-can");
        assert_eq!(suggest_username("42 Grad"), "");
        assert_eq!(suggest_username(""), "");
    }

    #[test]
    fn new_user_form_validates_before_building_the_op() {
        let mut st = UsersPageState::default();
        st.open(UserForm::NewUser);
        st.real_name = "Anna Müller".into();
        st.after_edit(UserField::RealName);
        assert_eq!(st.username, "anna");
        st.password = "pw".into();
        st.confirm = "px".into();
        assert!(st.build_op().is_err());
        st.confirm = "pw".into();
        assert!(matches!(st.build_op(), Ok(UserOp::Create { ref name, .. }) if name == "anna"));
        // A typed login name is kept when the real name changes afterwards.
        st.username = "amueller".into();
        st.after_edit(UserField::Username);
        st.real_name = "Anna M.".into();
        st.after_edit(UserField::RealName);
        assert_eq!(st.username, "amueller");
        st.close();
        assert!(st.password.is_empty() && st.form == UserForm::None);
    }
}
