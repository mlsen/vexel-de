//! The text fields on the pages: what they hold, and how keys and clicks get into them.
//! The sidebar search and the filter of a dropdown are separate, they lie over the pages.

use std::cell::{Ref, RefCell, RefMut};

use smithay_client_toolkit::seat::keyboard::Keysym;
use vexel_ui::{Canvas, TextEngine, TextInput, TextInputEvent};

use crate::focus::Focus;
use crate::pages_disks::DiskForm;
use crate::pages_users::UserField;
use crate::pages_vpn::VpnField;
use crate::ui::{NewActionKind, SettingsHit, SettingsPage, SettingsRenderer, UiState};
use crate::SettingsApp;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextField {
    NewCommand,
    WifiPassword,
    Ip4Addr,
    Ip4Gateway,
    Ip4Dns,
    NtpServer,
    ManualTime,
    Autostart,
    DiskLabel,
    BackupTarget,
    BackupPassword,
    BackupRepeat,
    User(UserField),
    Vpn(VpnField),
}

impl TextField {
    /// How many characters fit.
    fn max_chars(self) -> usize {
        match self {
            Self::NewCommand | Self::Autostart | Self::BackupTarget => 1024,
            Self::DiskLabel => 64,
            Self::Vpn(_) => 256,
            _ => 128,
        }
    }
}

/// The content of a text field. Drawing scrolls the text to the caret, and a page is drawn
/// from a shared reference, hence the cell.
#[derive(Debug, Clone, Default)]
pub struct PageInput(RefCell<TextInput>);

impl PageInput {
    /// Hides what is typed behind dots and overwrites it in memory when it is dropped.
    pub fn password() -> Self {
        Self(RefCell::new(TextInput::new_password()))
    }

    pub fn text(&self) -> Ref<'_, str> {
        Ref::map(self.0.borrow(), |input| input.text())
    }

    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }

    pub fn set(&mut self, text: impl Into<String>) {
        self.0.get_mut().set_text(text);
    }

    pub fn clear(&mut self) {
        self.0.get_mut().clear();
    }

    pub fn input(&mut self) -> &mut TextInput {
        self.0.get_mut()
    }

    fn for_drawing(&self) -> RefMut<'_, TextInput> {
        self.0.borrow_mut()
    }
}

/// Runs `edit` on `input`. An edit that leaves more than `max` characters is undone and
/// reported as an error.
fn edit_limited(
    input: &mut TextInput,
    max: usize,
    edit: impl FnOnce(&mut TextInput) -> TextInputEvent,
) -> Result<TextInputEvent, ()> {
    let before = input.clone();
    let event = edit(input);
    let count = input.text().chars().count();
    if event == TextInputEvent::Changed && count > max && count > before.text().chars().count() {
        *input = before;
        return Err(());
    }
    Ok(event)
}

impl SettingsApp {
    /// The text field that gets the keys: the one last clicked, if it is still on screen.
    pub(crate) fn focused_field(&self) -> Option<TextField> {
        self.focused_field.filter(|&field| match field {
            TextField::NewCommand => {
                self.page == SettingsPage::Keybinds && self.new_action_kind == NewActionKind::Spawn
            }
            TextField::WifiPassword => {
                self.page == SettingsPage::Network && self.net_state.pw_ssid.is_some()
            }
            TextField::Ip4Addr | TextField::Ip4Gateway | TextField::Ip4Dns => {
                self.page == SettingsPage::Network
                    && self.net_state.edit_uuid.is_some()
                    && !self.net_state.edit_loading
            }
            TextField::NtpServer => {
                self.page == SettingsPage::DateTime && self.time_state.snapshot.ntp_enabled
            }
            TextField::ManualTime => {
                self.page == SettingsPage::DateTime && !self.time_state.snapshot.ntp_enabled
            }
            TextField::Autostart => self.page == SettingsPage::Apps,
            TextField::DiskLabel => {
                let dlg = &self.tools_state.disk_dlg;
                self.page == SettingsPage::Disks
                    && matches!(dlg.form, DiskForm::Format { .. })
                    && !dlg.busy()
            }
            TextField::BackupTarget | TextField::BackupPassword | TextField::BackupRepeat => {
                self.page == SettingsPage::Backup && self.backup_state.form_usable()
            }
            TextField::User(field) => {
                self.page == SettingsPage::Users && self.users_state.fields().contains(&field)
            }
            TextField::Vpn(field) => {
                let form = self.net_state.vpn.form.as_ref();
                self.page == SettingsPage::Network
                    && form.is_some_and(|f| f.fields().contains(&field))
            }
        })
    }

    /// Gives `field` the keyboard and scrolls it into view.
    pub(crate) fn focus_field(&mut self, field: TextField) {
        let hit = SettingsHit::FocusField(field);
        self.search_input.focused = false;
        self.focused_field = Some(field);
        self.reveal = Some(hit.clone());
        self.focus = Some(Focus::new(hit));
        self.mark_dirty();
    }

    fn field_input(&mut self, field: TextField) -> &mut TextInput {
        match field {
            TextField::NewCommand => &mut self.new_cmd_input,
            TextField::WifiPassword => self.net_state.pw_text.input(),
            TextField::Ip4Addr => self.net_state.edit_addr.input(),
            TextField::Ip4Gateway => self.net_state.edit_gateway.input(),
            TextField::Ip4Dns => self.net_state.edit_dns.input(),
            TextField::NtpServer => self.time_state.ntp_server_input.input(),
            TextField::ManualTime => self.time_state.manual_input.input(),
            TextField::Autostart => self.tools_state.autostart_input.input(),
            TextField::DiskLabel => self.tools_state.disk_dlg.label.input(),
            TextField::BackupTarget => self.backup_state.target.input(),
            TextField::BackupPassword => self.backup_state.password.input(),
            TextField::BackupRepeat => self.backup_state.repeat.input(),
            TextField::User(field) => self.users_state.field_mut(field).input(),
            TextField::Vpn(field) => {
                let form = self.net_state.vpn.form.get_or_insert_default();
                form.field_mut(field).input()
            }
        }
    }

    fn after_field_edit(&mut self, field: TextField) {
        match field {
            TextField::User(field) => self.users_state.after_edit(field),
            TextField::DiskLabel => self.tools_state.disk_dlg.error = None,
            TextField::BackupTarget | TextField::BackupPassword | TextField::BackupRepeat => {
                self.backup_state.error = None
            }
            _ => {}
        }
        self.mark_dirty();
    }

    /// Feeds a key press or its repeat into `field`.
    pub(crate) fn edit_field(
        &mut self,
        field: TextField,
        sym: Keysym,
        utf8: Option<&str>,
    ) -> TextInputEvent {
        let mods = self.modifiers;
        let edited = edit_limited(self.field_input(field), field.max_chars(), |input| {
            input.handle_keysym(sym.raw(), utf8, mods.ctrl, mods.shift, mods.alt)
        });
        match edited {
            Ok(TextInputEvent::Changed) => self.after_field_edit(field),
            Ok(TextInputEvent::Moved) => self.mark_dirty(),
            Ok(_) => {}
            Err(()) => self.set_status(vexel_i18n::tf(
                "settings.status.text_too_long",
                &[("max", &field.max_chars().to_string())],
            )),
        }
        edited.unwrap_or(TextInputEvent::Moved)
    }

    /// A key press while `field` has the keyboard.
    pub(crate) fn press_in_field(&mut self, field: TextField, sym: Keysym, utf8: Option<&str>) {
        if matches!(sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            let back = self.modifiers.shift || sym == Keysym::ISO_Left_Tab;
            self.move_focus(back);
            return;
        }
        match self.edit_field(field, sym, utf8) {
            TextInputEvent::Submitted => self.submit_field(field),
            TextInputEvent::Cancelled => match field {
                TextField::WifiPassword => self.handle_click(SettingsHit::NetPwCancel, 0.0),
                TextField::User(_) => self.handle_click(SettingsHit::UsersCancel, 0.0),
                TextField::Vpn(_) => self.handle_click(SettingsHit::NetVpnCancel, 0.0),
                _ => {
                    self.focused_field = None;
                    self.mark_dirty();
                }
            },
            _ => {}
        }
    }

    fn submit_field(&mut self, field: TextField) {
        let hit = match field {
            TextField::NewCommand => SettingsHit::AddKeybind,
            TextField::WifiPassword => SettingsHit::NetPwSubmit,
            TextField::Ip4Addr | TextField::Ip4Gateway | TextField::Ip4Dns => {
                SettingsHit::NetEditSave
            }
            TextField::NtpServer => SettingsHit::TimeSetNtpServer,
            TextField::ManualTime => SettingsHit::TimeSetManual,
            TextField::Autostart => SettingsHit::AutostartAdd,
            TextField::DiskLabel => SettingsHit::DiskFormNext,
            TextField::BackupTarget | TextField::BackupPassword | TextField::BackupRepeat => {
                SettingsHit::BackupSetUp
            }
            TextField::User(_) => SettingsHit::UsersSubmit,
            TextField::Vpn(_) => SettingsHit::NetVpnSubmit,
        };
        self.handle_click(hit, 0.0);
        // Invalid input: stay in the field to fix it.
        let invalid = match field {
            TextField::User(_) => self.users_state.error.is_some(),
            TextField::DiskLabel => self.tools_state.disk_dlg.error.is_some(),
            TextField::BackupTarget | TextField::BackupPassword | TextField::BackupRepeat => {
                self.backup_state.error.is_some()
            }
            _ => false,
        };
        if invalid {
            self.focus_field(field);
        }
    }

    /// The button inside the field: shows or hides a password, empties any other field.
    pub(crate) fn press_field_button(&mut self, field: TextField) {
        let input = self.field_input(field);
        if input.masked {
            input.toggle_reveal();
        } else {
            input.clear();
            self.after_field_edit(field);
        }
        self.focus_field(field);
    }
}

impl SettingsRenderer {
    /// Draws `input` as the text field `field`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_text_field(
        &mut self,
        canvas: &mut Canvas,
        text: &mut TextEngine,
        s: f32,
        (x, y, w, h): (f32, f32, f32, f32),
        st: &UiState<'_>,
        field: TextField,
        input: &PageInput,
        placeholder: &str,
    ) {
        let mut input = input.for_drawing();
        input.focused = st.focused_field == Some(field);
        let drawn = input.render(
            canvas,
            text,
            x,
            y,
            w,
            h,
            s,
            st.theme,
            placeholder,
            11.5 * s,
            None,
        );
        self.push_hit(x, y, w, h, SettingsHit::FocusField(field));
        if let Some(r) = drawn.action_rect {
            self.push_hit(r.x, r.y, r.w, r.h, SettingsHit::FieldButton(field));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_that_does_not_fit_leaves_the_field_as_it_was() {
        let mut input = TextInput::with_text("abc");
        input.move_home(false);
        let paste = |text: &'static str| {
            move |input: &mut TextInput| {
                input.paste_text(text);
                TextInputEvent::Changed
            }
        };
        assert_eq!(edit_limited(&mut input, 5, paste("xyz")), Err(()));
        assert_eq!((input.text(), input.cursor()), ("abc", 0));
        assert!(edit_limited(&mut input, 5, paste("xy")).is_ok());
        assert_eq!((input.text(), input.cursor()), ("xyabc", 2));
        // A text that was too long from the start can still be shortened.
        let mut long = TextInput::with_text("abcdefgh");
        let shorten = |input: &mut TextInput| {
            input.backspace();
            TextInputEvent::Changed
        };
        assert!(edit_limited(&mut long, 5, shorten).is_ok());
        assert_eq!(long.text(), "abcdefg");
    }

    #[test]
    fn a_password_can_be_pasted_and_corrected_in_the_middle() {
        let mut field = PageInput::password();
        let input = field.input();
        assert!(input.paste_text("korrekt-pferd\n"));
        input.handle_keysym(Keysym::Home.raw(), None, false, false, false);
        input.handle_keysym(Keysym::Delete.raw(), None, false, false, false);
        input.handle_keysym(Keysym::K.raw(), Some("K"), false, true, false);
        assert_eq!(&*field.text(), "Korrekt-pferd");
        assert!(field.input().masked);
    }
}
