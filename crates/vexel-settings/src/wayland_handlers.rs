use super::*;

/// What a key press means while a shortcut is being recorded.
#[derive(Debug, PartialEq, Eq)]
enum RecordedKey {
    /// A modifier on its own: the key is still to come.
    Pending,
    /// The compositor cannot bind this key.
    Unsupported,
    /// Bound without Super, Ctrl or Alt, the key could not be typed in any program any more.
    NeedsModifier(&'static str),
    /// The key's name in `vexel.kdl`.
    Key(&'static str),
}

/// Only names the compositor knows (`key_name_to_sym` in vexel-wm).
fn record_key(sym: Keysym, mods: VexelMods) -> RecordedKey {
    let typed = match sym {
        Keysym::Shift_L
        | Keysym::Shift_R
        | Keysym::Control_L
        | Keysym::Control_R
        | Keysym::Alt_L
        | Keysym::Alt_R
        | Keysym::Super_L
        | Keysym::Super_R
        | Keysym::Meta_L
        | Keysym::Meta_R
        | Keysym::Hyper_L
        | Keysym::Hyper_R
        | Keysym::ISO_Level3_Shift
        | Keysym::ISO_Level5_Shift
        | Keysym::Num_Lock
        | Keysym::Caps_Lock => return RecordedKey::Pending,
        // These type nothing and may be bound on their own.
        Keysym::Print => return RecordedKey::Key("Print"),
        Keysym::Pause => return RecordedKey::Key("Pause"),
        Keysym::XF86_AudioRaiseVolume => return RecordedKey::Key("XF86AudioRaiseVolume"),
        Keysym::XF86_AudioLowerVolume => return RecordedKey::Key("XF86AudioLowerVolume"),
        Keysym::XF86_AudioMute => return RecordedKey::Key("XF86AudioMute"),
        Keysym::XF86_MonBrightnessUp => return RecordedKey::Key("XF86MonBrightnessUp"),
        Keysym::XF86_MonBrightnessDown => return RecordedKey::Key("XF86MonBrightnessDown"),
        Keysym::F1 => return RecordedKey::Key("F1"),
        Keysym::F2 => return RecordedKey::Key("F2"),
        Keysym::F3 => return RecordedKey::Key("F3"),
        Keysym::F4 => return RecordedKey::Key("F4"),
        Keysym::F5 => return RecordedKey::Key("F5"),
        Keysym::F6 => return RecordedKey::Key("F6"),
        Keysym::F7 => return RecordedKey::Key("F7"),
        Keysym::F8 => return RecordedKey::Key("F8"),
        Keysym::F9 => return RecordedKey::Key("F9"),
        Keysym::F10 => return RecordedKey::Key("F10"),
        Keysym::F11 => return RecordedKey::Key("F11"),
        Keysym::F12 => return RecordedKey::Key("F12"),
        Keysym::Return | Keysym::KP_Enter => "Return",
        Keysym::space => "Space",
        Keysym::Tab => "Tab",
        Keysym::Escape => "Escape",
        Keysym::BackSpace => "BackSpace",
        Keysym::Delete => "Delete",
        Keysym::Insert => "Insert",
        Keysym::Home => "Home",
        Keysym::End => "End",
        Keysym::Page_Up => "Page_Up",
        Keysym::Page_Down => "Page_Down",
        Keysym::Left => "Left",
        Keysym::Right => "Right",
        Keysym::Up => "Up",
        Keysym::Down => "Down",
        Keysym::minus => "minus",
        Keysym::equal => "equal",
        Keysym::plus => "plus",
        Keysym::slash => "slash",
        Keysym::backslash => "backslash",
        Keysym::comma => "comma",
        Keysym::period => "period",
        Keysym::semicolon => "semicolon",
        Keysym::apostrophe => "apostrophe",
        Keysym::grave => "grave",
        Keysym::bracketleft => "bracketleft",
        Keysym::bracketright => "bracketright",
        other => {
            const ALNUM: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
            let name = char::from_u32(other.raw())
                .and_then(|c| ALNUM.find(c.to_ascii_lowercase()))
                .map(|i| &ALNUM[i..i + 1]);
            match name {
                Some(name) => name,
                None => return RecordedKey::Unsupported,
            }
        }
    };
    if mods.super_key || mods.ctrl || mods.alt {
        RecordedKey::Key(typed)
    } else {
        RecordedKey::NeedsModifier(typed)
    }
}

impl CompositorHandler for SettingsApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
            self.mark_dirty();
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
    }
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for SettingsApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for SettingsApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.request_exit();
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let (nw, nh) = configure.new_size;
        if let Some(w) = nw {
            self.width = w.get().max(720);
        }
        if let Some(h) = nh {
            self.height = h.get().max(480);
        }
        self.configured = true;
        self.mark_dirty();
    }
}

impl SeatHandler for SettingsApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kb);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(ptr);
            }
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for SettingsApp {
    vexel_ui::follow_keyboard_repeat!(key_repeater);

    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.key_repeater.clear();
        // Shortcuts trigger their action again, so there is nothing to record any more.
        if self.capturing_row.take().is_some() {
            self.mark_dirty();
        }
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let sym = event.keysym;

        // 0. Confirmation modal
        if let Some(question) = &self.confirm {
            match sym {
                Keysym::Escape => self.answer(false),
                Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left | Keysym::Right => {
                    let on_accept = self
                        .renderer
                        .hovered_confirm
                        .unwrap_or(question.enter_accepts());
                    self.renderer.hovered_confirm = Some(!on_accept);
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    let yes = self
                        .renderer
                        .hovered_confirm
                        .unwrap_or(question.enter_accepts());
                    self.answer(yes);
                }
                _ => {}
            }
            return;
        }

        // 0a. Disks: "all data will be lost" dialog. Cancel has the focus first and Enter
        // activates the focused button, so Enter alone never confirms.
        if self.tools_state.disk_dlg.confirm && self.page == SettingsPage::Disks {
            match sym {
                Keysym::Escape => self.handle_click(SettingsHit::DiskConfirmCancel, 0.0),
                Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left | Keysym::Right => {
                    let dlg = &mut self.tools_state.disk_dlg;
                    dlg.confirm_on_danger = !dlg.confirm_on_danger;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                    let hit = if self.tools_state.disk_dlg.confirm_on_danger {
                        SettingsHit::DiskConfirm
                    } else {
                        SettingsHit::DiskConfirmCancel
                    };
                    self.handle_click(hit, 0.0);
                }
                _ => {}
            }
            return;
        }

        // 0b. Open Dropdown Filter / Escape dismissal
        if self.open_dropdown.is_some() {
            if sym == Keysym::Escape {
                self.open_dropdown = None;
                self.dropdown_filter.clear();
                self.dropdown_filter.focused = false;
                self.dropdown_scroll = 0.0;
                self.mark_dirty();
                return;
            }
            if self.dropdown_filter.focused {
                let key = keysym_to_input_key(sym, event.utf8.as_deref());
                match self.dropdown_filter.handle_key(
                    key,
                    event.utf8.as_deref(),
                    self.modifiers.ctrl,
                    self.modifiers.shift,
                    self.modifiers.alt,
                ) {
                    TextInputEvent::Changed => {
                        self.dropdown_scroll = 0.0;
                        self.mark_dirty();
                        if !matches!(sym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter) {
                            self.key_repeater
                                .on_press((event.raw_code, sym, event.utf8));
                        }
                    }
                    TextInputEvent::Moved => {
                        self.mark_dirty();
                    }
                    TextInputEvent::Cancelled | TextInputEvent::Submitted => {
                        self.open_dropdown = None;
                        self.dropdown_filter.clear();
                        self.dropdown_filter.focused = false;
                        self.dropdown_scroll = 0.0;
                        self.mark_dirty();
                    }
                    TextInputEvent::Ignored => {}
                }
                return;
            }
        }

        // 1. Live shortcut capture mode
        if let Some(target) = self.capturing_row {
            if sym == Keysym::Escape
                && !self.modifiers.ctrl
                && !self.modifiers.alt
                && !self.modifiers.logo
                && !self.modifiers.shift
            {
                self.capturing_row = None;
                self.mark_dirty();
                return;
            }
            let mods = VexelMods {
                super_key: self.modifiers.logo,
                alt: self.modifiers.alt,
                ctrl: self.modifiers.ctrl,
                shift: self.modifiers.shift,
            };
            let key_name = match record_key(sym, mods) {
                RecordedKey::Pending => return,
                RecordedKey::Unsupported => {
                    self.set_status(vexel_i18n::t("settings.keybinds.key_unsupported"));
                    return;
                }
                RecordedKey::NeedsModifier(key) => {
                    let msg =
                        vexel_i18n::tf("settings.keybinds.key_needs_modifier", &[("key", key)]);
                    self.set_status_for(msg, Duration::from_secs(8));
                    return;
                }
                RecordedKey::Key(key) => key.to_string(),
            };
            match target {
                None => {
                    self.new_mods = mods;
                    self.new_key = key_name;
                }
                Some(row_idx) => {
                    if let Some(kb) = self.config.keybinds.get_mut(row_idx) {
                        kb.mods = mods;
                        kb.key = key_name;
                        let kb = kb.clone();
                        // The row takes the combination over from whatever had it.
                        let replaced =
                            take_conflicting_binds(&mut self.config.keybinds, &kb, Some(row_idx));
                        self.unsaved = true;
                        let mut msg = vexel_i18n::tf(
                            "ux.settings_bind_updated",
                            &[("key", &kb.combo_string())],
                        );
                        msg.push_str(&replaced_binds_note(&replaced));
                        self.set_status(msg);
                    }
                }
            }
            self.capturing_row = None;
            self.mark_dirty();
            return;
        }

        // Global Save / Quit / Search shortcuts
        if self.modifiers.ctrl && (sym == Keysym::s || sym == Keysym::S) {
            self.save_and_apply();
            return;
        }
        if self.modifiers.ctrl && (sym == Keysym::q || sym == Keysym::Q) {
            self.request_exit();
            return;
        }
        if self.modifiers.ctrl && (sym == Keysym::f || sym == Keysym::F) {
            self.search_input.focused = true;
            self.new_cmd_focused = false;
            self.mark_dirty();
            return;
        }
        if self.modifiers.ctrl && matches!(sym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            let delta = if self.modifiers.shift || sym == Keysym::ISO_Left_Tab {
                -1
            } else {
                1
            };
            self.step_sidebar_page(delta, true);
            return;
        }

        // 2b. Inline Network text input (Wi-Fi password / IPv4 / Gateway / DNS)
        if let Some(field) = self.net_state.focused_field {
            match sym {
                Keysym::Escape => {
                    if field == NetTextField::WifiPassword {
                        self.net_state.pw_ssid = None;
                        self.net_state.pw_text.clear();
                    }
                    self.net_state.focused_field = None;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    if field == NetTextField::WifiPassword {
                        self.handle_click(SettingsHit::NetPwSubmit, 0.0);
                    } else {
                        self.handle_click(SettingsHit::NetEditSave, 0.0);
                    }
                }
                Keysym::Tab => {
                    self.net_state.focused_field = Some(match field {
                        NetTextField::WifiPassword => NetTextField::WifiPassword,
                        NetTextField::Ip4Addr => NetTextField::Ip4Gateway,
                        NetTextField::Ip4Gateway => NetTextField::Ip4Dns,
                        NetTextField::Ip4Dns => NetTextField::Ip4Addr,
                    });
                    self.mark_dirty();
                }
                Keysym::BackSpace => {
                    let target = match field {
                        NetTextField::WifiPassword => &mut self.net_state.pw_text,
                        NetTextField::Ip4Addr => &mut self.net_state.edit_addr,
                        NetTextField::Ip4Gateway => &mut self.net_state.edit_gateway,
                        NetTextField::Ip4Dns => &mut self.net_state.edit_dns,
                    };
                    target.pop();
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        let target = match field {
                            NetTextField::WifiPassword => &mut self.net_state.pw_text,
                            NetTextField::Ip4Addr => &mut self.net_state.edit_addr,
                            NetTextField::Ip4Gateway => &mut self.net_state.edit_gateway,
                            NetTextField::Ip4Dns => &mut self.net_state.edit_dns,
                        };
                        let mut changed = false;
                        for ch in utf8.chars() {
                            if !ch.is_control() && target.len() < 128 {
                                target.push(ch);
                                changed = true;
                            }
                        }
                        if changed {
                            self.mark_dirty();
                        }
                    }
                }
            }
            return;
        }

        // 2b''. Bluetooth pairing card: Escape calls the pairing off, and a PIN or passkey the
        // device asks for is typed here.
        if self.page == SettingsPage::Bluetooth {
            if let Some(dialog) = self.bt_state.pairing.as_mut() {
                let typing = dialog.awaits_input();
                match sym {
                    Keysym::Escape if !dialog.cancelling => {
                        self.handle_click(SettingsHit::BtPairCancel, 0.0);
                        return;
                    }
                    Keysym::Return | Keysym::KP_Enter if typing => {
                        self.handle_click(SettingsHit::BtPairAccept, 0.0);
                        return;
                    }
                    Keysym::BackSpace if typing => {
                        dialog.pop_char();
                        self.mark_dirty();
                        return;
                    }
                    _ if typing => {
                        if let Some(ref utf8) = event.utf8 {
                            let mut changed = false;
                            for ch in utf8.chars() {
                                changed |= dialog.push_char(ch);
                            }
                            if changed {
                                self.mark_dirty();
                            }
                        }
                        return;
                    }
                    _ => {}
                }
            }
        }

        // 2b'. Users page form fields
        if let Some(field) = self.users_state.focused {
            match sym {
                Keysym::Escape => {
                    self.handle_click(SettingsHit::UsersCancel, 0.0);
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.handle_click(SettingsHit::UsersSubmit, 0.0);
                    if self.users_state.error.is_some() {
                        // Invalid input: stay in the field to fix it.
                        self.users_state.focused = Some(field);
                    }
                }
                Keysym::Tab | Keysym::ISO_Left_Tab => {
                    let fields = self.users_state.fields();
                    if let Some(i) = fields.iter().position(|&f| f == field) {
                        let back = self.modifiers.shift || sym == Keysym::ISO_Left_Tab;
                        let n = fields.len();
                        let next = if back { (i + n - 1) % n } else { (i + 1) % n };
                        self.users_state.focused = Some(fields[next]);
                    }
                    self.mark_dirty();
                }
                Keysym::BackSpace => {
                    self.users_state.field_mut(field).pop();
                    self.users_state.after_edit(field);
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        let target = self.users_state.field_mut(field);
                        let mut changed = false;
                        for ch in utf8.chars() {
                            if !ch.is_control() && target.chars().count() < 128 {
                                target.push(ch);
                                changed = true;
                            }
                        }
                        if changed {
                            self.users_state.after_edit(field);
                            self.mark_dirty();
                        }
                    }
                }
            }
            return;
        }

        // 2b''. Disks page: file system label
        if self.tools_state.disk_dlg.label_focused {
            match sym {
                Keysym::Escape | Keysym::Tab | Keysym::ISO_Left_Tab => {
                    self.tools_state.disk_dlg.label_focused = false;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.handle_click(SettingsHit::DiskFormNext, 0.0);
                }
                Keysym::BackSpace => {
                    self.tools_state.disk_dlg.label.pop();
                    self.tools_state.disk_dlg.error = None;
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        let dlg = &mut self.tools_state.disk_dlg;
                        let mut changed = false;
                        for ch in utf8.chars() {
                            if !ch.is_control() && dlg.label.chars().count() < 64 {
                                dlg.label.push(ch);
                                changed = true;
                            }
                        }
                        if changed {
                            dlg.error = None;
                            self.mark_dirty();
                        }
                    }
                }
            }
            return;
        }

        // 2c. Inline Date/Time text input (Manual time / Timezone filter)
        if let Some(field) = self.time_state.focused_field {
            match sym {
                Keysym::Escape => {
                    self.time_state.focused_field = None;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    if field == TimeTextField::ManualTime {
                        self.handle_click(SettingsHit::TimeSetManual, 0.0);
                    } else if field == TimeTextField::NtpServer {
                        self.handle_click(SettingsHit::TimeSetNtpServer, 0.0);
                    } else {
                        self.time_state.focused_field = None;
                        self.mark_dirty();
                    }
                }
                Keysym::BackSpace => {
                    let target = match field {
                        TimeTextField::ManualTime => &mut self.time_state.manual_input,
                        TimeTextField::NtpServer => &mut self.time_state.ntp_server_input,
                        TimeTextField::TzFilter => &mut self.time_state.tz_filter,
                    };
                    target.pop();
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        let target = match field {
                            TimeTextField::ManualTime => &mut self.time_state.manual_input,
                            TimeTextField::NtpServer => &mut self.time_state.ntp_server_input,
                            TimeTextField::TzFilter => &mut self.time_state.tz_filter,
                        };
                        let mut changed = false;
                        for ch in utf8.chars() {
                            if !ch.is_control() && target.len() < 128 {
                                target.push(ch);
                                changed = true;
                            }
                        }
                        if changed {
                            self.mark_dirty();
                        }
                    }
                }
            }
            return;
        }

        // 2d. Inline Autostart command input
        if self.tools_state.autostart_focused {
            match sym {
                Keysym::Escape => {
                    self.tools_state.autostart_focused = false;
                    self.mark_dirty();
                }
                Keysym::Return | Keysym::KP_Enter => {
                    self.handle_click(SettingsHit::AutostartAdd, 0.0);
                }
                Keysym::BackSpace => {
                    self.tools_state.autostart_input.pop();
                    self.mark_dirty();
                }
                _ => {
                    if let Some(ref utf8) = event.utf8 {
                        for ch in utf8.chars() {
                            if !ch.is_control() && self.tools_state.autostart_input.len() < 160 {
                                self.tools_state.autostart_input.push(ch);
                                self.mark_dirty();
                            }
                        }
                    }
                }
            }
            return;
        }

        // 2a. Sidebar Search Input
        if self.search_input.focused {
            if matches!(sym, Keysym::Down | Keysym::Up) {
                let delta = if sym == Keysym::Down { 1 } else { -1 };
                self.step_sidebar_page(delta, false);
                self.key_repeater
                    .on_press((event.raw_code, sym, event.utf8));
                return;
            }
            let key = keysym_to_input_key(sym, event.utf8.as_deref());
            match self.search_input.handle_key(
                key,
                event.utf8.as_deref(),
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            ) {
                TextInputEvent::Changed | TextInputEvent::Moved => {
                    self.sidebar_scroll = 0.0;
                    self.mark_dirty();
                    if !matches!(sym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter) {
                        self.key_repeater
                            .on_press((event.raw_code, sym, event.utf8));
                    }
                }
                TextInputEvent::Cancelled => {
                    if !self.search_input.is_empty() {
                        self.search_input.clear();
                        self.sidebar_scroll = 0.0;
                    } else {
                        self.search_input.focused = false;
                    }
                    self.mark_dirty();
                }
                TextInputEvent::Submitted => {
                    let pages = filtered_nav_pages(self.search_input.text());
                    if let Some(&first) = pages.first() {
                        if !pages.contains(&self.page) {
                            self.ensure_sidebar_index_visible(0);
                            self.select_page(first);
                        }
                    }
                    self.search_input.focused = false;
                    self.mark_dirty();
                }
                TextInputEvent::Ignored => {}
            }
            return;
        }

        // 2b. Command input text box
        if self.new_cmd_focused {
            let key = keysym_to_input_key(sym, event.utf8.as_deref());
            match self.new_cmd_input.handle_key(
                key,
                event.utf8.as_deref(),
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            ) {
                TextInputEvent::Changed | TextInputEvent::Moved => {
                    self.mark_dirty();
                    if !matches!(sym, Keysym::Escape | Keysym::Return | Keysym::KP_Enter) {
                        self.key_repeater
                            .on_press((event.raw_code, sym, event.utf8));
                    }
                }
                TextInputEvent::Cancelled => {
                    self.new_cmd_focused = false;
                    self.new_cmd_input.focused = false;
                    self.mark_dirty();
                }
                TextInputEvent::Submitted => {
                    self.new_cmd_focused = false;
                    self.new_cmd_input.focused = false;
                    self.key_repeater.clear();
                    self.handle_click(SettingsHit::AddKeybind, 0.0);
                }
                TextInputEvent::Ignored => {}
            }
            return;
        }

        // 3. Sidebar keyboard navigation & page shortcuts (never exit on bare Escape!)
        match sym {
            Keysym::Down | Keysym::j => {
                self.step_sidebar_page(1, false);
                if sym == Keysym::Down {
                    self.key_repeater
                        .on_press((event.raw_code, sym, event.utf8));
                }
            }
            Keysym::Up | Keysym::k => {
                self.step_sidebar_page(-1, false);
                if sym == Keysym::Up {
                    self.key_repeater
                        .on_press((event.raw_code, sym, event.utf8));
                }
            }
            Keysym::Home => self.select_sidebar_edge(false),
            Keysym::End => self.select_sidebar_edge(true),
            Keysym::Page_Down => {
                self.page_scroll =
                    (self.page_scroll + 240.0).clamp(0.0, self.renderer.content_max_scroll);
                self.mark_dirty();
            }
            Keysym::Page_Up => {
                self.page_scroll =
                    (self.page_scroll - 240.0).clamp(0.0, self.renderer.content_max_scroll);
                self.mark_dirty();
            }
            Keysym::slash => {
                self.search_input.focused = true;
                self.mark_dirty();
            }
            Keysym::_1 => self.select_page(SettingsPage::Appearance),
            Keysym::_2 => self.select_page(SettingsPage::Fonts),
            Keysym::_3 => self.select_page(SettingsPage::Displays),
            Keysym::_4 => self.select_page(SettingsPage::Input),
            Keysym::_5 => self.select_page(SettingsPage::Desktop),
            Keysym::_6 => self.select_page(SettingsPage::Keybinds),
            Keysym::_7 => self.select_page(SettingsPage::Network),
            Keysym::_8 => self.select_page(SettingsPage::Bluetooth),
            Keysym::_9 => self.select_page(SettingsPage::Audio),
            Keysym::_0 => self.select_page(SettingsPage::System),
            _ => {}
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key_repeater
            .on_release_if(|(code, _, _)| *code == event.raw_code);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for SettingsApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let bs = self.scale.factor();
        for ev in events {
            let px = (ev.position.0 * bs) as f32;
            let py = (ev.position.1 * bs) as f32;

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if self.confirm.is_some() {
                        let next_hov = self.renderer.confirm_rects.and_then(|(ok, cancel)| {
                            if ok.contains(px, py) {
                                Some(true)
                            } else if cancel.contains(px, py) {
                                Some(false)
                            } else {
                                None
                            }
                        });
                        if next_hov != self.renderer.hovered_confirm {
                            self.renderer.hovered_confirm = next_hov;
                            self.mark_dirty();
                        }
                        continue;
                    }
                    if let Some((is_kb, grab_off)) = self.dragging_scrollbar {
                        if is_kb {
                            if let Some(sb) = self.renderer.kb_scrollbar {
                                let next = sb.offset_for_pointer(py, grab_off);
                                if next != self.kb_scroll {
                                    self.kb_scroll = next;
                                    self.mark_dirty();
                                }
                            }
                        } else if let Some(sb) = self.renderer.content_scrollbar {
                            let next = (sb.offset_for_pointer(py, grab_off) as f32)
                                .clamp(0.0, self.renderer.content_max_scroll);
                            if (next - self.page_scroll).abs() > 0.25 {
                                self.page_scroll = next;
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    if self.dragging_volume {
                        if let Some(pct) = self.renderer.volume_from_px(px) {
                            if pct != self.audio_net.volume_pct {
                                self.audio_net.volume_pct = pct;
                                self.audio_net.muted = false;
                                if let Some(s) = self
                                    .audio_state
                                    .snapshot
                                    .sinks
                                    .iter_mut()
                                    .find(|s| s.is_default)
                                {
                                    s.volume_pct = pct;
                                    s.muted = false;
                                }
                                self.sys_worker.set_volume(pct);
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    if self.dragging_scale_slider {
                        if let Some(pct) = self.renderer.scale_pct_from_px(px) {
                            let cur = (self
                                .config
                                .ui_scale
                                .unwrap_or(self.theme.typography.ui_scale)
                                * 100.0)
                                .round() as u32;
                            if pct != cur {
                                self.apply_global_scale(pct as f32 / 100.0);
                            }
                        }
                        continue;
                    }
                    if self.dragging_night_slider {
                        if let Some(k) = self.renderer.night_temp_from_px(px) {
                            if k != self.config.night_light_temp_k {
                                self.config.night_light_temp_k = k;
                                self.config.night_light_enabled = k < 6500;
                                self.unsaved = true;
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    if self.dragging_accel_slider {
                        if let Some(val) = self.renderer.accel_from_px(px) {
                            let cur =
                                (self.config.input.pointer.accel_speed * 100.0).round() as i32;
                            if val != cur {
                                self.config.input.pointer.accel_speed = val as f64 / 100.0;
                                self.unsaved = true;
                                self.mark_dirty();
                            }
                        }
                        continue;
                    }
                    let sb_hov = self
                        .renderer
                        .hit_test_scrollbar(px, py, bs as f32)
                        .is_some();
                    if sb_hov != self.renderer.hovered_scrollbar {
                        self.renderer.hovered_scrollbar = sb_hov;
                        self.mark_dirty();
                    }
                    let hit = self.renderer.hit_test(px, py);
                    if hit != self.hovered {
                        let r1 = self
                            .hovered
                            .as_ref()
                            .and_then(|h| self.renderer.hit_rect_for(h));
                        let r2 = hit.as_ref().and_then(|h| self.renderer.hit_rect_for(h));
                        self.hovered = hit;
                        self.mark_hover_dirty(union_damage_rects(r1, r2));
                    }
                }
                PointerEventKind::Leave { .. } => {
                    // Keep dragging_volume and dragging_scrollbar alive until Release
                    if self.hovered.is_some()
                        || self.renderer.hovered_scrollbar
                        || self.renderer.hovered_confirm.is_some()
                    {
                        let rect = if self.renderer.hovered_scrollbar
                            || self.renderer.hovered_confirm.is_some()
                        {
                            None
                        } else {
                            self.hovered
                                .as_ref()
                                .and_then(|h| self.renderer.hit_rect_for(h))
                        };
                        self.hovered = None;
                        self.renderer.hovered_scrollbar = false;
                        self.renderer.hovered_confirm = None;
                        self.mark_hover_dirty(rect);
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if self.confirm.is_some() {
                        if let Some((ok, cancel)) = self.renderer.confirm_rects {
                            if ok.contains(px, py) {
                                self.answer(true);
                            } else if cancel.contains(px, py) {
                                self.answer(false);
                            }
                        }
                        continue;
                    }

                    // Active dropdown overlay captures clicks first (filter clear, item pick, or dismiss)
                    if self.open_dropdown.is_some() {
                        if let Some(draw_res) = self.renderer.dropdown_filter_draw {
                            if draw_res.action_rect.is_some_and(|r| r.contains(px, py)) {
                                self.dropdown_filter.clear();
                                self.dropdown_filter.focused = true;
                                self.dropdown_scroll = 0.0;
                                self.mark_dirty();
                                continue;
                            }
                        }
                        if let Some(hit) = self.renderer.hit_test(px, py) {
                            self.hover_damage_only = None;
                            self.handle_click(hit, px);
                        } else {
                            self.open_dropdown = None;
                            self.dropdown_filter.clear();
                            self.dropdown_filter.focused = false;
                            self.mark_dirty();
                        }
                        continue;
                    }

                    // Search box click & clear button
                    if let Some(draw_res) = self.renderer.search_input_draw {
                        if draw_res.action_rect.is_some_and(|r| r.contains(px, py)) {
                            self.search_input.clear();
                            self.search_input.focused = true;
                            self.new_cmd_focused = false;
                            self.mark_dirty();
                            continue;
                        }
                        if draw_res.box_rect.contains(px, py) {
                            self.search_input.focused = true;
                            self.new_cmd_focused = false;
                            self.capturing_row = None;
                            self.mark_dirty();
                            continue;
                        }
                    }

                    // Keybind command clear button
                    if let Some(draw_res) = self.renderer.cmd_input_draw {
                        if draw_res.action_rect.is_some_and(|r| r.contains(px, py)) {
                            self.new_cmd_input.clear();
                            self.new_cmd_focused = true;
                            self.mark_dirty();
                            continue;
                        }
                    }

                    // Scrollbar click/drag
                    if let Some((is_kb, sb, sb_hit)) =
                        self.renderer.hit_test_scrollbar(px, py, bs as f32)
                    {
                        match sb_hit {
                            ScrollbarHit::Thumb => {
                                self.dragging_scrollbar = Some((is_kb, py - sb.thumb.y));
                                self.mark_dirty();
                            }
                            ScrollbarHit::TrackAbove => {
                                if is_kb {
                                    self.kb_scroll = self
                                        .kb_scroll
                                        .saturating_sub(self.renderer.kb_visible_rows.max(1));
                                } else {
                                    self.page_scroll = (self.page_scroll - 160.0).max(0.0);
                                }
                                self.mark_dirty();
                            }
                            ScrollbarHit::TrackBelow => {
                                if is_kb {
                                    let vis = self.renderer.kb_visible_rows.max(1);
                                    let max_s = self.config.keybinds.len().saturating_sub(vis);
                                    self.kb_scroll = (self.kb_scroll + vis).min(max_s);
                                } else {
                                    self.page_scroll = (self.page_scroll + 160.0)
                                        .min(self.renderer.content_max_scroll);
                                }
                                self.mark_dirty();
                            }
                            ScrollbarHit::None => {}
                        }
                        continue;
                    }

                    if let Some(hit) = self.renderer.hit_test(px, py) {
                        self.hover_damage_only = None;
                        self.handle_click(hit, px);
                    } else {
                        self.capturing_row = None;
                        self.new_cmd_focused = false;
                        self.search_input.focused = false;
                        self.mark_dirty();
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    self.dragging_volume = false;
                    if self.dragging_scale_slider {
                        self.dragging_scale_slider = false;
                        self.save_and_apply();
                    }
                    if self.dragging_night_slider {
                        self.dragging_night_slider = false;
                        self.save_and_apply();
                    }
                    if self.dragging_accel_slider {
                        self.dragging_accel_slider = false;
                        self.save_and_apply();
                    }
                    if self.dragging_scrollbar.take().is_some() {
                        self.mark_dirty();
                    }
                }
                PointerEventKind::Axis {
                    vertical, source, ..
                } => {
                    if self.confirm.is_some() || self.tools_state.disk_dlg.confirm {
                        continue;
                    }
                    let axis =
                        AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
                    // The offsets count in layout units, which are a bit larger than the
                    // logical pixels a finger moves by.
                    let unit = vexel_ui::ui_layout_scale(bs as f32) as f64 / bs;
                    let scrolled =
                        |offset: f32, max: f32, by: f64| (offset + by as f32).clamp(0.0, max);
                    if self.open_dropdown.is_some() {
                        let by = self.scroll.pixels(axis, 36.0 * unit) / unit;
                        let max = self.renderer.dropdown_max_scroll;
                        let next = scrolled(self.dropdown_scroll, max.max(0.0), by);
                        if max > 0.5 && next != self.dropdown_scroll {
                            self.dropdown_scroll = next;
                            self.mark_dirty();
                        }
                    } else if ev.position.0 < SIDEBAR_W as f64 * unit
                        && self.renderer.sidebar_max_scroll > 0.5
                    {
                        let by = self.scroll.pixels(axis, 36.0 * unit) / unit;
                        let next =
                            scrolled(self.sidebar_scroll, self.renderer.sidebar_max_scroll, by);
                        if next != self.sidebar_scroll {
                            self.sidebar_scroll = next;
                            self.mark_dirty();
                        }
                    } else if self.page == SettingsPage::Keybinds {
                        let row_px = KB_ROW_H as f64 * unit;
                        let rows = self.scroll.rows(axis, row_px, 2.0);
                        let vis = self.renderer.kb_visible_rows.max(1);
                        let max = self.config.keybinds.len().saturating_sub(vis);
                        let next = self
                            .kb_scroll
                            .min(max)
                            .saturating_add_signed(rows as isize)
                            .min(max);
                        if next != self.kb_scroll {
                            self.kb_scroll = next;
                            self.mark_dirty();
                        }
                    } else {
                        let by = self.scroll.pixels(axis, 44.0 * unit) / unit;
                        let max = self.renderer.content_max_scroll;
                        let next = scrolled(self.page_scroll, max.max(0.0), by);
                        if max > 0.5 && next != self.page_scroll {
                            self.page_scroll = next;
                            self.mark_dirty();
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for SettingsApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(SettingsApp);
vexel_ui::delegate_fractional_scale!(SettingsApp);

impl vexel_ui::FractionalScaleHandler for SettingsApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.mark_dirty();
    }
}
delegate_output!(SettingsApp);
delegate_shm!(SettingsApp);
delegate_seat!(SettingsApp);
delegate_keyboard!(SettingsApp);
delegate_pointer!(SettingsApp);
delegate_xdg_shell!(SettingsApp);
delegate_xdg_window!(SettingsApp);
delegate_registry!(SettingsApp);

impl ProvidesRegistryState for SettingsApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_refuses_keys_that_are_needed_for_typing() {
        let none = VexelMods::default();
        let shift = VexelMods {
            shift: true,
            ..none
        };
        let logo = VexelMods {
            super_key: true,
            ..none
        };
        for sym in [
            Keysym::e,
            Keysym::E,
            Keysym::_5,
            Keysym::space,
            Keysym::Return,
        ] {
            for mods in [none, shift] {
                assert!(
                    matches!(record_key(sym, mods), RecordedKey::NeedsModifier(_)),
                    "{sym:?}"
                );
            }
        }
        assert_eq!(record_key(Keysym::e, logo), RecordedKey::Key("e"));
        assert_eq!(record_key(Keysym::E, logo), RecordedKey::Key("e"));
        assert_eq!(record_key(Keysym::period, logo), RecordedKey::Key("period"));
        assert_eq!(record_key(Keysym::F5, none), RecordedKey::Key("F5"));
        assert_eq!(record_key(Keysym::Print, none), RecordedKey::Key("Print"));
        assert_eq!(record_key(Keysym::Super_L, none), RecordedKey::Pending);
        assert_eq!(
            record_key(Keysym::ISO_Level3_Shift, none),
            RecordedKey::Pending
        );
        for sym in [Keysym::adiaeresis, Keysym::exclam, Keysym::dead_acute] {
            assert_eq!(record_key(sym, logo), RecordedKey::Unsupported);
        }
    }
}
