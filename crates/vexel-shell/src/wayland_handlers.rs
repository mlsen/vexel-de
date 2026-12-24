use super::*;

/// How far one wheel notch moves the notification list: about one entry.
const NOTIF_SCROLL_PX: f64 = 62.0;

impl CompositorHandler for ShellApp {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        self.for_surface_scale(surface, |scale| scale.set_integer_scale(new_factor));
        self.draw_dirty(qh);
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        for bar in &mut self.bars {
            if bar.layer.wl_surface() == surface {
                bar.frame_pending_since = None;
            }
        }
        if let Some(ov) = &mut self.overlay {
            if ov.layer.wl_surface() == surface {
                ov.frame_pending_since = None;
            }
        }
        if let Some(qs) = &mut self.quick_settings {
            if qs.layer.wl_surface() == surface {
                qs.frame_pending_since = None;
            }
        }
        self.draw_dirty(qh);
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for ShellApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.create_bar_for_output(output, qh);
        self.sync_primary_output(qh);
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if let Some(name) = self.output_state.info(&output).and_then(|i| i.name) {
            if let Some(bar) = self.bars.iter_mut().find(|b| b.wl_output == output) {
                if bar.output_name != name {
                    bar.output_name = name;
                    self.apply_window_filters();
                    self.sync_primary_output(qh);
                }
            }
        }
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.bars.retain(|b| b.wl_output != output);
        self.sync_primary_output(qh);
        self.apply_window_filters();
    }
}

impl LayerShellHandler for ShellApp {
    fn closed(&mut self, _conn: &Connection, qh: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(idx) = self
            .bars
            .iter()
            .position(|b| b.layer.wl_surface() == layer.wl_surface())
        {
            self.bars.remove(idx);
            self.sync_primary_output(qh);
            self.apply_window_filters();
        } else if self
            .quick_settings
            .as_ref()
            .map(|q| q.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_quick_settings();
        } else if self
            .calendar
            .as_ref()
            .map(|c| c.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_calendar();
        } else if self
            .toast_stack
            .as_ref()
            .map(|t| t.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.toast_stack = None;
            self.notifications.forget_hover();
        } else if self
            .popup_menu
            .as_ref()
            .map(|p| p.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_popup_menu();
        } else if self
            .tooltip
            .as_ref()
            .map(|t| t.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.hide_tooltip();
        } else if self
            .osd
            .as_ref()
            .map(|o| o.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.osd = None;
        } else if self
            .overlay
            .as_ref()
            .map(|o| o.layer.wl_surface() == layer.wl_surface())
            .unwrap_or(false)
        {
            self.close_overlay();
        }
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if let Some(idx) = self
            .bars
            .iter()
            .position(|b| b.layer.wl_surface() == layer.wl_surface())
        {
            let bar = &mut self.bars[idx];
            if configure.new_size.0 > 0 {
                bar.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                bar.height = configure.new_size.1;
            }
            bar.configured = true;
            bar.dirty = true;
            self.draw_bar_idx(idx, qh);
        } else if let Some(ov) = &mut self.overlay {
            if layer.wl_surface() == ov.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    ov.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    ov.height = configure.new_size.1;
                }
                ov.configured = true;
                ov.dirty = true;
                self.draw_overlay(qh);
                return;
            }
        }
        if let Some(qs) = &mut self.quick_settings {
            if layer.wl_surface() == qs.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    qs.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    qs.height = configure.new_size.1;
                }
                qs.configured = true;
                qs.dirty = true;
                self.draw_quick_settings(qh);
                return;
            }
        }
        if let Some(cal) = &mut self.calendar {
            if layer.wl_surface() == cal.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    cal.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    cal.height = configure.new_size.1;
                }
                cal.configured = true;
                cal.dirty = true;
                self.draw_calendar(qh);
                return;
            }
        }
        if let Some(ts) = &mut self.toast_stack {
            if layer.wl_surface() == ts.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    ts.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    ts.height = configure.new_size.1;
                }
                ts.configured = true;
                ts.dirty = true;
                self.draw_toast_stack(qh);
                return;
            }
        }
        if let Some(pm) = &mut self.popup_menu {
            if layer.wl_surface() == pm.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    pm.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    pm.height = configure.new_size.1;
                }
                pm.configured = true;
                pm.dirty = true;
                self.draw_popup_menu(qh);
                return;
            }
        }
        if let Some(tt) = &mut self.tooltip {
            if layer.wl_surface() == tt.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    tt.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    tt.height = configure.new_size.1;
                }
                tt.configured = true;
                tt.dirty = true;
                self.draw_tooltip(qh);
            }
        }
        if let Some(osd) = &mut self.osd {
            if layer.wl_surface() == osd.layer.wl_surface() {
                if configure.new_size.0 > 0 {
                    osd.width = configure.new_size.0;
                }
                if configure.new_size.1 > 0 {
                    osd.height = configure.new_size.1;
                }
                osd.configured = true;
                osd.dirty = true;
                self.draw_osd(qh);
            }
        }
    }
}

impl SeatHandler for ShellApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(pointer) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(pointer);
            }
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(keyboard) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(keyboard);
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Pointer {
            if let Some(p) = self.pointer.take() {
                p.release();
            }
        }
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {
    }
}

impl KeyboardHandler for ShellApp {
    vexel_ui::follow_keyboard_repeat!(key_repeater);

    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        let is_overlay = self
            .overlay
            .as_ref()
            .map(|o| o.layer.wl_surface() == surface)
            .unwrap_or(false);
        self.key_repeater.clear();
        if is_overlay {
            self.close_overlay();
            self.draw_dirty(qh);
        }
        let is_qs = self
            .quick_settings
            .as_ref()
            .map(|q| q.layer.wl_surface() == surface)
            .unwrap_or(false);
        if is_qs {
            self.close_quick_settings();
            self.draw_dirty(qh);
        }
        let is_cal = self
            .calendar
            .as_ref()
            .map(|c| c.layer.wl_surface() == surface)
            .unwrap_or(false);
        if is_cal {
            self.close_calendar();
            self.draw_dirty(qh);
        }
        let is_pm = self
            .popup_menu
            .as_ref()
            .map(|p| p.layer.wl_surface() == surface)
            .unwrap_or(false);
        if is_pm {
            self.close_popup_menu();
            self.draw_dirty(qh);
        }
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if self.popup_menu.is_some() {
            match event.keysym {
                Keysym::Escape => {
                    self.close_popup_menu();
                    self.draw_dirty(qh);
                }
                Keysym::Down | Keysym::Tab => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state
                            .move_selection(if self.modifiers.shift { -1 } else { 1 });
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::ISO_Left_Tab | Keysym::Up => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state.move_selection(-1);
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::Home => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state.select_edge(true);
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::End => {
                    if let Some(pm) = &mut self.popup_menu {
                        pm.state.select_edge(false);
                        pm.dirty = true;
                    }
                    self.draw_dirty(qh);
                }
                Keysym::Left | Keysym::Right => {
                    let forward = event.keysym == Keysym::Right;
                    let act = self
                        .popup_menu
                        .as_ref()
                        .and_then(|p| p.state.submenu_action(forward));
                    if let Some(action) = act {
                        self.execute_popup_action(action, qh);
                    }
                }
                Keysym::Return | Keysym::KP_Enter => {
                    let act = self
                        .popup_menu
                        .as_ref()
                        .and_then(|p| p.state.selected_action());
                    if let Some(action) = act {
                        self.execute_popup_action(action, qh);
                    }
                }
                _ => {}
            }
            return;
        }
        if let Some(qs) = &mut self.quick_settings {
            if qs.state.view == QuickSettingsView::Network && qs.state.net_pw_ssid.is_some() {
                match event.keysym {
                    Keysym::Escape => {
                        qs.state.net_pw_ssid = None;
                        qs.state.net_pw_input.clear();
                        qs.dirty = true;
                    }
                    Keysym::BackSpace => {
                        qs.state.net_pw_input.pop();
                        qs.dirty = true;
                    }
                    Keysym::Return | Keysym::KP_Enter => {
                        if let Some(ssid) = qs.state.net_pw_ssid.take() {
                            let pw = std::mem::take(&mut qs.state.net_pw_input);
                            qs.state.net_loading = true;
                            qs.state.net_status_msg = Some((
                                true,
                                vexel_i18n::tf(
                                    "shell.quick_settings.net_connecting",
                                    &[("ssid", &ssid)],
                                ),
                            ));
                            qs.dirty = true;
                            self.sys_worker.connect_wifi(ssid, Some(pw));
                        }
                    }
                    _ => {
                        if let Some(ref utf8) = event.utf8 {
                            for ch in utf8.chars() {
                                if !ch.is_control() && qs.state.net_pw_input.len() < 128 {
                                    qs.state.net_pw_input.push(ch);
                                    qs.dirty = true;
                                }
                            }
                        }
                    }
                }
                self.draw_dirty(qh);
                return;
            }
            if event.keysym == Keysym::Escape {
                if qs.state.view != QuickSettingsView::Main {
                    qs.state.view = QuickSettingsView::Main;
                    qs.state.sub_scroll = 0;
                    qs.dirty = true;
                } else {
                    self.close_quick_settings();
                }
                self.draw_dirty(qh);
            }
            return;
        }
        if self.calendar.is_some() {
            match event.keysym {
                Keysym::Escape => self.close_calendar(),
                Keysym::Left | Keysym::Page_Up => {
                    if let Some(cal) = &mut self.calendar {
                        if self.modifiers.shift {
                            cal.state.prev_year();
                        } else {
                            cal.state.prev_month();
                        }
                        cal.dirty = true;
                    }
                }
                Keysym::Right | Keysym::Page_Down => {
                    if let Some(cal) = &mut self.calendar {
                        if self.modifiers.shift {
                            cal.state.next_year();
                        } else {
                            cal.state.next_month();
                        }
                        cal.dirty = true;
                    }
                }
                Keysym::Up => {
                    if let Some(cal) = &mut self.calendar {
                        cal.state.prev_year();
                        cal.dirty = true;
                    }
                }
                Keysym::Down => {
                    if let Some(cal) = &mut self.calendar {
                        cal.state.next_year();
                        cal.dirty = true;
                    }
                }
                Keysym::Home => {
                    if let Some(cal) = &mut self.calendar {
                        cal.state.jump_today();
                        cal.dirty = true;
                    }
                }
                _ => {}
            }
            self.draw_dirty(qh);
            return;
        }
        if self.overlay.is_none() {
            return;
        }

        match event.keysym {
            Keysym::Escape => {
                self.close_overlay();
                self.draw_dirty(qh);
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                let action = self
                    .overlay
                    .as_ref()
                    .and_then(|ov| ov.state.items.get(ov.state.selected))
                    .map(|item| item.action.clone());
                if let Some(act) = action {
                    self.trigger_overlay_action(act, qh);
                }
                return;
            }
            _ => {}
        }

        if self.apply_overlay_key(event.keysym, event.utf8.as_deref(), qh) {
            self.key_repeater
                .on_press((event.raw_code, event.keysym, event.utf8));
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        self.key_repeater
            .on_release_if(|(code, _, _)| *code == event.raw_code);
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _layout: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for ShellApp {
    fn pointer_frame(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        _pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for event in events {
            let is_cal = self
                .calendar
                .as_ref()
                .map(|c| c.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_cal {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(cal) = &mut self.calendar {
                            let next = cal.state.hit_test(event.position.0, event.position.1);
                            if next != cal.state.hovered {
                                cal.state.hovered = next;
                                cal.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(cal) = &mut self.calendar {
                            if cal.state.hovered.is_some() {
                                cal.state.hovered = None;
                                cal.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Press {
                        button: BTN_LEFT, ..
                    } => {
                        let hit = self
                            .calendar
                            .as_ref()
                            .and_then(|c| c.state.hit_test(event.position.0, event.position.1));
                        match hit {
                            Some(CalendarHit::PrevMonth) => {
                                if let Some(cal) = &mut self.calendar {
                                    cal.state.prev_month();
                                    cal.dirty = true;
                                }
                            }
                            Some(CalendarHit::NextMonth) => {
                                if let Some(cal) = &mut self.calendar {
                                    cal.state.next_month();
                                    cal.dirty = true;
                                }
                            }
                            Some(CalendarHit::Today) => {
                                if let Some(cal) = &mut self.calendar {
                                    cal.state.jump_today();
                                    cal.dirty = true;
                                }
                            }
                            Some(CalendarHit::OpenDateTimeSettings) => {
                                self.close_calendar();
                                ipc_client::spawn("vexel-settings --page time");
                            }
                            Some(CalendarHit::Close) => self.close_calendar(),
                            None => {}
                        }
                    }
                    PointerEventKind::Axis {
                        vertical, source, ..
                    } => {
                        let axis = vexel_ui::AxisInput::new(
                            vertical.absolute,
                            vertical.discrete,
                            vertical.stop,
                            source,
                        );
                        let steps = self.scroll.steps(axis);
                        if steps != 0 {
                            if let Some(cal) = &mut self.calendar {
                                for _ in 0..steps.abs().min(6) {
                                    if steps > 0 {
                                        cal.state.next_month();
                                    } else {
                                        cal.state.prev_month();
                                    }
                                }
                                cal.dirty = true;
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_qs = self
                .quick_settings
                .as_ref()
                .map(|q| q.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_qs {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        let (dragging_vol, dragging_br) = self
                            .quick_settings
                            .as_ref()
                            .map(|q| (q.state.dragging_volume, q.state.dragging_brightness))
                            .unwrap_or((false, false));
                        if dragging_vol {
                            if let Some(pct) = self
                                .quick_settings
                                .as_ref()
                                .and_then(|q| q.state.volume_pct_from_x(event.position.0))
                            {
                                if pct != self.system_status.volume_pct {
                                    self.system_status.volume_pct = pct;
                                    self.system_status.muted = false;
                                    self.sys_worker.set_volume(pct);
                                    self.sync_taskbar_status_fields();
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                        } else if dragging_br {
                            if let Some(pct) = self
                                .quick_settings
                                .as_ref()
                                .and_then(|q| q.state.brightness_pct_from_x(event.position.0))
                            {
                                if self.system_status.brightness_pct != Some(pct) {
                                    self.system_status.brightness_pct = Some(pct);
                                    self.sys_worker.set_brightness(pct);
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                        } else if let Some(qs) = &mut self.quick_settings {
                            let next = qs.state.hit_test(event.position.0, event.position.1);
                            if next != qs.state.hovered {
                                qs.state.hovered = next;
                                qs.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(qs) = &mut self.quick_settings {
                            qs.state.dragging_volume = false;
                            qs.state.dragging_brightness = false;
                            if qs.state.hovered.is_some() {
                                qs.state.hovered = None;
                                qs.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Release {
                        button: BTN_LEFT, ..
                    } => {
                        if let Some(qs) = &mut self.quick_settings {
                            qs.state.dragging_volume = false;
                            qs.state.dragging_brightness = false;
                        }
                    }
                    PointerEventKind::Press {
                        button: BTN_LEFT, ..
                    } => {
                        let hit = self
                            .quick_settings
                            .as_ref()
                            .and_then(|q| q.state.hit_test(event.position.0, event.position.1));
                        match hit {
                            Some(QuickSettingsHit::Close) => self.close_quick_settings(),
                            Some(QuickSettingsHit::BackToMain) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.view = QuickSettingsView::Main;
                                    qs.state.sub_scroll = 0;
                                    qs.state.net_pw_ssid = None;
                                    qs.state.net_pw_input.clear();
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::OpenSubView(view)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.view = view;
                                    qs.state.sub_scroll = 0;
                                    qs.state.hovered = None;
                                    if view == QuickSettingsView::Network {
                                        qs.state.net_loading = true;
                                        qs.state.net_status_msg = None;
                                        self.sys_worker.refresh_network(false);
                                    } else if view == QuickSettingsView::Bluetooth {
                                        qs.state.bt_loading = true;
                                        qs.state.bt_status_msg = None;
                                        self.sys_worker.refresh_bluetooth(false);
                                    } else if view == QuickSettingsView::Audio {
                                        qs.state.audio_loading = true;
                                        self.sys_worker.refresh_audio_devices();
                                    }
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::OpenSettings) => {
                                self.close_quick_settings();
                                ipc_client::spawn("vexel-settings");
                            }
                            Some(QuickSettingsHit::OpenSettingsPage(page)) => {
                                self.close_quick_settings();
                                ipc_client::spawn(&format!("vexel-settings --page {page}"));
                            }
                            Some(QuickSettingsHit::ToggleMute) => {
                                self.sys_worker.toggle_mute();
                                self.system_status.muted = !self.system_status.muted;
                                self.sync_taskbar_status_fields();
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleWifi) => {
                                let in_net_subview = self
                                    .quick_settings
                                    .as_ref()
                                    .map(|q| q.state.view == QuickSettingsView::Network)
                                    .unwrap_or(false);
                                if !in_net_subview
                                    && (self.system_status.net_kind == NetKind::Ethernet
                                        || (self.system_status.net_kind == NetKind::Offline
                                            && self.system_status.wifi_enabled))
                                {
                                    // Ethernet active, or Wi-Fi is ON but disconnected -> open Network sub-view
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.state.view = QuickSettingsView::Network;
                                        qs.state.sub_scroll = 0;
                                        qs.state.net_loading = true;
                                        qs.state.net_status_msg = None;
                                        qs.dirty = true;
                                    }
                                    self.sys_worker.refresh_network(false);
                                } else {
                                    let next = !self.system_status.wifi_enabled;
                                    self.sys_worker.toggle_wifi(self.system_status.wifi_enabled);
                                    self.system_status.wifi_enabled = next;
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.state.net_snapshot.wifi_enabled = next;
                                        if in_net_subview {
                                            qs.state.net_loading = true;
                                            self.sys_worker.refresh_network(false);
                                        }
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::NetRescan) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_loading = true;
                                    qs.state.net_status_msg = None;
                                    qs.dirty = true;
                                }
                                self.sys_worker.refresh_network(true);
                            }
                            Some(QuickSettingsHit::NetConnectWifi(idx)) => {
                                let net_opt = self.quick_settings.as_ref().and_then(|q| {
                                    q.state.net_snapshot.wifi_networks.get(idx).cloned()
                                });
                                if let Some(net) = net_opt {
                                    if net.in_use {
                                        if let Some(dev) = self
                                            .quick_settings
                                            .as_ref()
                                            .and_then(|q| q.state.net_snapshot.wifi_device.clone())
                                        {
                                            if let Some(qs) = &mut self.quick_settings {
                                                qs.state.net_loading = true;
                                                qs.dirty = true;
                                            }
                                            self.sys_worker.disconnect_net_device(dev);
                                        }
                                    } else if net.saved || !net.is_secured() {
                                        if let Some(qs) = &mut self.quick_settings {
                                            qs.state.net_pw_ssid = None;
                                            qs.state.net_pw_input.clear();
                                            qs.state.net_loading = true;
                                            qs.state.net_status_msg = Some((
                                                true,
                                                vexel_i18n::tf(
                                                    "shell.quick_settings.net_connecting",
                                                    &[("ssid", &net.ssid)],
                                                ),
                                            ));
                                            qs.dirty = true;
                                        }
                                        self.sys_worker.connect_wifi(net.ssid, None);
                                    } else if let Some(qs) = &mut self.quick_settings {
                                        qs.state.ask_wifi_password(net.ssid, false);
                                        qs.state.net_status_msg = None;
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::NetDisconnectDevice(dev)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.disconnect_net_device(dev);
                            }
                            Some(QuickSettingsHit::NetToggleVpn(uuid, active)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.toggle_vpn(uuid, active);
                            }
                            Some(QuickSettingsHit::NetPwSubmit) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    if let Some(ssid) = qs.state.net_pw_ssid.take() {
                                        let pw = std::mem::take(&mut qs.state.net_pw_input);
                                        qs.state.net_loading = true;
                                        qs.state.net_status_msg = Some((
                                            true,
                                            vexel_i18n::tf(
                                                "shell.quick_settings.net_connecting",
                                                &[("ssid", &ssid)],
                                            ),
                                        ));
                                        qs.dirty = true;
                                        self.sys_worker.connect_wifi(ssid, Some(pw));
                                    }
                                }
                            }
                            Some(QuickSettingsHit::NetPwCancel) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_pw_ssid = None;
                                    qs.state.net_pw_input.clear();
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::NetPwToggleReveal) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.net_pw_reveal = !qs.state.net_pw_reveal;
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleDnd) => {
                                self.notifications.dnd = !self.notifications.dnd;
                                self.sync_taskbar_status_fields();
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleNightLight) => {
                                let next = !self.night_light_enabled;
                                if let Some(info) = ipc_client::set_night_light(next, None) {
                                    self.night_light_enabled = info.enabled;
                                    self.night_light_temp_k = info.temp_k;
                                } else {
                                    self.night_light_enabled = next;
                                }
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleBluetooth) => {
                                let cur = self.system_status.bluetooth.powered;
                                self.sys_worker.toggle_bluetooth(cur);
                                self.system_status.bluetooth.powered = !cur;
                                if cur {
                                    self.system_status.bluetooth.connected_name = None;
                                }
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.bt_snapshot.powered = !cur;
                                    if qs.state.view == QuickSettingsView::Bluetooth {
                                        qs.state.bt_loading = true;
                                        self.sys_worker.refresh_bluetooth(false);
                                    }
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::BtRescan) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.bt_loading = true;
                                    qs.state.bt_status_msg = None;
                                    qs.dirty = true;
                                }
                                self.sys_worker.refresh_bluetooth(true);
                            }
                            Some(QuickSettingsHit::BtDeviceAction(idx)) => {
                                let dev_opt = self
                                    .quick_settings
                                    .as_ref()
                                    .and_then(|q| q.state.bt_snapshot.devices.get(idx).cloned());
                                if let Some(dev) = dev_opt {
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.state.bt_loading = true;
                                        qs.dirty = true;
                                    }
                                    if dev.connected {
                                        self.sys_worker.disconnect_bt(dev.mac);
                                    } else if dev.paired {
                                        self.sys_worker.connect_bt(dev.mac);
                                    } else {
                                        self.sys_worker.pair_bt(dev.mac);
                                    }
                                }
                            }
                            Some(QuickSettingsHit::AudioRefresh) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.audio_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.refresh_audio_devices();
                            }
                            Some(QuickSettingsHit::AudioSelectSink(name)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.audio_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.set_default_sink(name);
                            }
                            Some(QuickSettingsHit::AudioSelectSource(name)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.audio_loading = true;
                                    qs.dirty = true;
                                }
                                self.sys_worker.set_default_source(name);
                            }
                            Some(QuickSettingsHit::AudioToggleMicMute) => {
                                self.sys_worker.toggle_mic_mute(false);
                                self.sys_worker.refresh_audio_devices();
                            }
                            Some(QuickSettingsHit::MediaPrev) => {
                                self.sys_worker.media_control("previous");
                            }
                            Some(QuickSettingsHit::MediaPlayPause) => {
                                self.sys_worker.media_control("play-pause");
                                if let Some(ref mut media) = self.system_status.media {
                                    media.playing = !media.playing;
                                }
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::MediaNext) => {
                                self.sys_worker.media_control("next");
                            }
                            Some(QuickSettingsHit::VolumeSlider) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.dragging_volume = true;
                                }
                                if let Some(pct) = self
                                    .quick_settings
                                    .as_ref()
                                    .and_then(|q| q.state.volume_pct_from_x(event.position.0))
                                {
                                    self.system_status.volume_pct = pct;
                                    self.system_status.muted = false;
                                    self.sys_worker.set_volume(pct);
                                    self.sync_taskbar_status_fields();
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::BrightnessSlider) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.dragging_brightness = true;
                                }
                                if let Some(pct) = self
                                    .quick_settings
                                    .as_ref()
                                    .and_then(|q| q.state.brightness_pct_from_x(event.position.0))
                                {
                                    self.system_status.brightness_pct = Some(pct);
                                    self.sys_worker.set_brightness(pct);
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            }
                            Some(QuickSettingsHit::SetScale(pct)) => {
                                ipc_client::set_scale((pct as f32) / 100.0);
                                self.sync_theme_from_wm();
                                self.sync_from_wm();
                            }
                            Some(QuickSettingsHit::SetPowerProfile(prof)) => {
                                self.system_status.power_profile = Some(prof);
                                self.sys_worker.set_power_profile(prof);
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ClearNotifications) => {
                                self.notifications.clear_all();
                                self.sync_taskbar_status_fields();
                                self.sync_toast_surface(qh);
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            Some(QuickSettingsHit::ToggleNotification(id)) => {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.toggle_notification(id);
                                    qs.dirty = true;
                                }
                            }
                            Some(
                                hit @ (QuickSettingsHit::ActivateNotification(id)
                                | QuickSettingsHit::NotificationAction(id, _)),
                            ) => {
                                let cmd = self.notifications.activate(match hit {
                                    QuickSettingsHit::NotificationAction(_, idx) => {
                                        ToastHit::Action(id, idx)
                                    }
                                    _ => ToastHit::Default(id),
                                });
                                self.sync_taskbar_status_fields();
                                self.sync_toast_surface(qh);
                                self.close_quick_settings();
                                if let Some(cmd) = cmd {
                                    ipc_client::spawn(&cmd);
                                }
                            }
                            Some(QuickSettingsHit::DismissNotification(id)) => {
                                self.notifications.close(id);
                                self.sync_taskbar_status_fields();
                                self.sync_toast_surface(qh);
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            }
                            None => {}
                        }
                    }
                    PointerEventKind::Axis {
                        vertical, source, ..
                    } => {
                        let axis = vexel_ui::AxisInput::new(
                            vertical.absolute,
                            vertical.discrete,
                            vertical.stop,
                            source,
                        );
                        if let Some(qs) = self.quick_settings.as_mut().filter(|q| {
                            q.state.view == QuickSettingsView::Main
                                && q.state
                                    .is_over_notifications(event.position.0, event.position.1)
                        }) {
                            let px = self.scroll.pixels(axis, NOTIF_SCROLL_PX);
                            if px != 0.0 {
                                qs.state.scroll_notifications(px);
                                qs.dirty = true;
                            }
                            continue;
                        }
                        let steps = self.scroll.steps(axis);
                        if steps != 0 {
                            let step: i32 = -5 * steps.clamp(-4, 4);
                            let hit = self
                                .quick_settings
                                .as_ref()
                                .and_then(|q| q.state.hit_test(event.position.0, event.position.1));
                            let over_list = self
                                .quick_settings
                                .as_ref()
                                .map(|q| {
                                    q.state
                                        .is_over_notifications(event.position.0, event.position.1)
                                })
                                .unwrap_or(false);
                            if matches!(hit, Some(QuickSettingsHit::VolumeSlider)) {
                                let next = (self.system_status.volume_pct as i32 + step)
                                    .clamp(0, 100) as u8;
                                self.system_status.volume_pct = next;
                                self.system_status.muted = false;
                                self.sys_worker.set_volume(next);
                                self.sync_taskbar_status_fields();
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.dirty = true;
                                }
                            } else if matches!(hit, Some(QuickSettingsHit::BrightnessSlider)) {
                                if let Some(cur) = self.system_status.brightness_pct {
                                    let next = (cur as i32 + step).clamp(5, 100) as u8;
                                    self.system_status.brightness_pct = Some(next);
                                    self.sys_worker.set_brightness(next);
                                    if let Some(qs) = &mut self.quick_settings {
                                        qs.dirty = true;
                                    }
                                }
                            } else if over_list {
                                if let Some(qs) = &mut self.quick_settings {
                                    qs.state.scroll_sublist(steps.clamp(-4, 4) as isize);
                                    qs.dirty = true;
                                }
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_toast = self
                .toast_stack
                .as_ref()
                .map(|t| t.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_toast {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        self.notifications.hovered_toast_id = self
                            .notifications
                            .hit_test_toast(event.position.0, event.position.1)
                            .map(ToastHit::id);
                    }
                    PointerEventKind::Leave { .. } => {
                        self.notifications.hovered_toast_id = None;
                    }
                    PointerEventKind::Press {
                        button: BTN_LEFT, ..
                    } => {
                        if let Some(hit) = self
                            .notifications
                            .hit_test_toast(event.position.0, event.position.1)
                        {
                            match hit {
                                ToastHit::Action(..) | ToastHit::Default(_) => {
                                    let cmd = self.notifications.activate(hit);
                                    self.notifications.hovered_toast_id = None;
                                    self.sync_taskbar_status_fields();
                                    self.sync_toast_surface(qh);
                                    if let Some(cmd) = cmd {
                                        ipc_client::spawn(&cmd);
                                    }
                                }
                                ToastHit::Dismiss(id) => {
                                    self.notifications.dismiss_toast(id);
                                    self.notifications.hovered_toast_id = None;
                                    self.sync_toast_surface(qh);
                                }
                            }
                        }
                    }
                    PointerEventKind::Press {
                        button: BTN_MIDDLE, ..
                    } => {
                        if let Some(hit) = self
                            .notifications
                            .hit_test_toast(event.position.0, event.position.1)
                        {
                            self.notifications.close(hit.id());
                            self.notifications.hovered_toast_id = None;
                            self.sync_taskbar_status_fields();
                            self.sync_toast_surface(qh);
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_popup_menu = self
                .popup_menu
                .as_ref()
                .map(|p| p.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_popup_menu {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(pm) = &mut self.popup_menu {
                            let next = pm.state.hit_test(event.position.0, event.position.1);
                            if next != pm.state.hovered {
                                pm.state.hovered = next;
                                pm.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(pm) = &mut self.popup_menu {
                            if pm.state.hovered.is_some() {
                                pm.state.hovered = None;
                                pm.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Press {
                        button: BTN_LEFT, ..
                    } => {
                        let act = self
                            .popup_menu
                            .as_ref()
                            .and_then(|pm| pm.state.action_at(event.position.0, event.position.1));
                        if let Some(action) = act {
                            self.execute_popup_action(action, qh);
                        } else {
                            self.close_popup_menu();
                        }
                    }
                    PointerEventKind::Press {
                        button: BTN_RIGHT, ..
                    } => {
                        let act = self
                            .popup_menu
                            .as_ref()
                            .and_then(|pm| pm.state.action_at(event.position.0, event.position.1));
                        self.close_popup_menu();
                        // A listed tray icon has a menu of its own, like one in the taskbar.
                        if let Some(PopupMenuAction::TrayItem { key, anchor_x }) = act {
                            if let Some(item) = self.tray_items.iter().find(|i| i.key == key) {
                                self.tray_worker
                                    .open_context_menu(item, anchor_x, anchor_x, 0);
                            }
                        }
                    }
                    PointerEventKind::Axis {
                        vertical, source, ..
                    } => {
                        let axis = vexel_ui::AxisInput::new(
                            vertical.absolute,
                            vertical.discrete,
                            vertical.stop,
                            source,
                        );
                        let steps = self.scroll.steps(axis);
                        if steps != 0 {
                            if let Some(pm) = &mut self.popup_menu {
                                pm.state.scroll_by((steps.clamp(-4, 4) * 2) as isize);
                                pm.dirty = true;
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            let is_overlay = self
                .overlay
                .as_ref()
                .map(|o| o.layer.wl_surface() == &event.surface)
                .unwrap_or(false);

            if is_overlay {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(mut drag) = self.start_menu_drag.take() {
                            let dx = event.position.0 - drag.start_pos.0;
                            let dy = event.position.1 - drag.start_pos.1;
                            if !drag.active && (dx * dx + dy * dy).sqrt() >= DRAG_THRESHOLD_PX {
                                drag.active = true;
                                if let Some(ov) = &mut self.overlay {
                                    ov.state.dragging_item = Some(drag.item_idx);
                                    ov.dirty = true;
                                }
                            }
                            if drag.active {
                                let ov_h = self.overlay.as_ref().map(|o| o.height).unwrap_or(0);
                                let bar_x = event.position.0 + 6.0;
                                let bar_y = event.position.1 - (ov_h as f64 + 6.0);
                                let mut next_target = None;
                                if let Some(b_idx) = self.overlay_target_bar_index() {
                                    let bar_h = self.bars[b_idx].height;
                                    let insert_idx = self.bars[b_idx]
                                        .taskbar
                                        .hit_pinned_drop_zone(bar_x, bar_y, bar_h);
                                    next_target = insert_idx.map(|ins| (b_idx, ins));
                                    let next_vis = Some(TaskbarDragVisual::ExternalPin {
                                        label: drag.name.clone(),
                                        insert_idx,
                                    });
                                    for (i, bar) in self.bars.iter_mut().enumerate() {
                                        let want = if i == b_idx { next_vis.clone() } else { None };
                                        if bar.taskbar.drag_visual != want {
                                            bar.taskbar.drag_visual = want;
                                            bar.dirty = true;
                                        }
                                    }
                                }
                                drag.drop_target = next_target;
                            }
                            self.start_menu_drag = Some(drag);
                        } else if let Some(ov) = &mut self.overlay {
                            if let Some(idx) =
                                ov.state.hit_test_item(event.position.0, event.position.1)
                            {
                                // Only a real movement picks a row: a list that merely opens
                                // under a resting pointer keeps its keyboard selection.
                                let idx = match event.kind {
                                    PointerEventKind::Enter { .. } => ov.state.selected,
                                    _ => idx,
                                };
                                if ov.state.selected != idx
                                    || ov.state.hovered_right.is_some()
                                    || ov.state.hovered_power.is_some()
                                    || ov.state.hovered_mode.is_some()
                                {
                                    ov.state.selected = idx;
                                    ov.state.hovered_right = None;
                                    ov.state.hovered_power = None;
                                    ov.state.hovered_mode = None;
                                    ov.dirty = true;
                                }
                            } else if let Some((m_idx, _)) =
                                ov.state.hit_test_mode(event.position.0, event.position.1)
                            {
                                if ov.state.hovered_mode != Some(m_idx)
                                    || ov.state.hovered_right.is_some()
                                    || ov.state.hovered_power.is_some()
                                {
                                    ov.state.hovered_mode = Some(m_idx);
                                    ov.state.hovered_right = None;
                                    ov.state.hovered_power = None;
                                    ov.dirty = true;
                                }
                            } else if let Some(p_idx) =
                                ov.state.hit_test_power(event.position.0, event.position.1)
                            {
                                if ov.state.hovered_power != Some(p_idx)
                                    || ov.state.hovered_right.is_some()
                                    || ov.state.hovered_mode.is_some()
                                {
                                    ov.state.hovered_power = Some(p_idx);
                                    ov.state.hovered_right = None;
                                    ov.state.hovered_mode = None;
                                    ov.dirty = true;
                                }
                            } else {
                                let r_idx =
                                    ov.state.hit_test_right(event.position.0, event.position.1);
                                if r_idx != ov.state.hovered_right
                                    || ov.state.hovered_power.is_some()
                                    || ov.state.hovered_mode.is_some()
                                {
                                    ov.state.hovered_right = r_idx;
                                    ov.state.hovered_power = None;
                                    ov.state.hovered_mode = None;
                                    ov.dirty = true;
                                }
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        if let Some(ov) = &mut self.overlay {
                            if ov.state.hovered_right.is_some()
                                || ov.state.hovered_power.is_some()
                                || ov.state.hovered_mode.is_some()
                            {
                                ov.state.hovered_right = None;
                                ov.state.hovered_power = None;
                                ov.state.hovered_mode = None;
                                ov.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Axis {
                        vertical, source, ..
                    } => {
                        let axis = vexel_ui::AxisInput::new(
                            vertical.absolute,
                            vertical.discrete,
                            vertical.stop,
                            source,
                        );
                        let steps = self.scroll.steps(axis);
                        if steps != 0 {
                            if let Some(ov) = &mut self.overlay {
                                ov.state.scroll_by((steps.clamp(-4, 4) * 2) as isize);
                                ov.dirty = true;
                            }
                        }
                    }
                    PointerEventKind::Press {
                        button: BTN_RIGHT, ..
                    } => {
                        let item_info = self.overlay.as_ref().and_then(|ov| {
                            let idx = ov.state.hit_test_item(event.position.0, event.position.1)?;
                            let item = ov.state.items.get(idx)?;
                            if let crate::overlay::OverlayAction::Spawn(ref exec) = item.action {
                                Some((item.title.clone(), exec.clone(), item.icon_name.clone()))
                            } else {
                                None
                            }
                        });
                        if let Some((name, exec, icon)) = item_info {
                            let pinned = self.is_exec_pinned(&exec);
                            let entry = if pinned {
                                PopupMenuEntry::Item {
                                    label: vexel_i18n::t("shell.menu.unpin_taskbar"),
                                    shortcut: None,
                                    enabled: true,
                                    checked: false,
                                    danger: false,
                                    action: PopupMenuAction::UnpinApp(exec),
                                }
                            } else {
                                PopupMenuEntry::Item {
                                    label: vexel_i18n::t("shell.menu.pin_taskbar"),
                                    shortcut: None,
                                    enabled: true,
                                    checked: false,
                                    danger: false,
                                    action: PopupMenuAction::PinApp { name, exec, icon },
                                }
                            };
                            if let Some((x, y, output)) =
                                self.overlay_point_on_output(event.position)
                            {
                                self.open_popup_menu(vec![entry], x, Some(y), output.as_ref(), qh);
                            }
                        }
                    }
                    PointerEventKind::Press {
                        button: BTN_LEFT, ..
                    } => {
                        let clear_hit = self
                            .overlay
                            .as_ref()
                            .map(|ov| ov.state.hit_test_clear(event.position.0, event.position.1))
                            .unwrap_or(false);
                        if clear_hit {
                            if let Some(ov) = &mut self.overlay {
                                ov.state.input.clear();
                                ov.state.query_changed(&self.apps, &self.all_windows);
                                ov.dirty = true;
                            }
                            continue;
                        }
                        let mode_hit = self.overlay.as_ref().and_then(|ov| {
                            ov.state
                                .hit_test_mode(event.position.0, event.position.1)
                                .map(|(_, prefix)| prefix)
                        });
                        if let Some(prefix) = mode_hit {
                            if let Some(ov) = &mut self.overlay {
                                if prefix.is_empty() {
                                    ov.state.input.clear();
                                } else {
                                    ov.state.input.set_text(prefix);
                                }
                                ov.state.query_changed(&self.apps, &self.all_windows);
                                ov.dirty = true;
                            }
                            continue;
                        }
                        let power_act = self.overlay.as_ref().and_then(|ov| {
                            ov.state
                                .hit_test_power(event.position.0, event.position.1)
                                .and_then(|idx| ov.state.power_items.get(idx))
                                .map(|(_, cmd, _)| crate::overlay::OverlayAction::PowerAction(cmd))
                        });
                        if let Some(act) = power_act {
                            self.trigger_overlay_action(act, qh);
                            continue;
                        }
                        let left_hit = self.overlay.as_ref().and_then(|ov| {
                            let idx = ov.state.hit_test_item(event.position.0, event.position.1)?;
                            let item = ov.state.items.get(idx)?;
                            Some((ov.state.kind, idx, item.title.clone(), item.action.clone()))
                        });
                        if let Some((kind, idx, title, act)) = left_hit {
                            if kind == OverlayKind::StartMenu {
                                if let crate::overlay::OverlayAction::Spawn(exec) = act {
                                    self.start_menu_drag = Some(StartMenuDrag {
                                        item_idx: idx,
                                        name: title,
                                        exec,
                                        start_pos: event.position,
                                        active: false,
                                        drop_target: None,
                                    });
                                    continue;
                                }
                            }
                            self.trigger_overlay_action(act, qh);
                            continue;
                        }
                        let right_act = self.overlay.as_ref().and_then(|ov| {
                            ov.state
                                .hit_test_right(event.position.0, event.position.1)
                                .and_then(|idx| ov.state.right_items.get(idx))
                                .map(|(_, _, a)| a.clone())
                        });
                        if let Some(act) = right_act {
                            self.trigger_overlay_action(act, qh);
                            continue;
                        }
                    }
                    PointerEventKind::Release {
                        button: BTN_LEFT, ..
                    } => {
                        if let Some(drag) = self.start_menu_drag.take() {
                            if let Some(ov) = &mut self.overlay {
                                if ov.state.dragging_item.take().is_some() {
                                    ov.dirty = true;
                                }
                            }
                            self.clear_bar_drag_visuals();
                            if !drag.active {
                                self.trigger_overlay_action(
                                    crate::overlay::OverlayAction::Spawn(drag.exec),
                                    qh,
                                );
                            } else if let Some((_, insert_idx)) = drag.drop_target {
                                let existing = self.find_pinned_index(&drag.exec);
                                if insert_or_move_pinned(
                                    &mut self.pinned_execs,
                                    existing,
                                    drag.exec,
                                    insert_idx,
                                ) {
                                    self.save_pinned_execs();
                                }
                            }
                        }
                    }
                    _ => {}
                }
                continue;
            }

            if let Some(bar_idx) = self
                .bars
                .iter()
                .position(|b| b.layer.wl_surface() == &event.surface)
            {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        if let Some(mut drag) = self.taskbar_drag.take() {
                            match &mut drag {
                                TaskbarDrag::Task {
                                    bar_idx: drag_bar,
                                    win_id,
                                    start_x,
                                    active,
                                } if *drag_bar == bar_idx => {
                                    if !*active
                                        && (event.position.0 - *start_x).abs() >= DRAG_THRESHOLD_PX
                                    {
                                        *active = true;
                                        self.hide_tooltip();
                                        self.close_all_popups();
                                        self.bars[bar_idx].taskbar.drag_visual =
                                            Some(TaskbarDragVisual::Task(*win_id));
                                        self.bars[bar_idx].dirty = true;
                                    }
                                    if *active {
                                        if let Some(target_vis_idx) = self.bars[bar_idx]
                                            .taskbar
                                            .task_drop_index(event.position.0)
                                        {
                                            let vis_ids: Vec<u64> = self.bars[bar_idx]
                                                .taskbar
                                                .task_rects
                                                .iter()
                                                .map(|(id, _)| *id)
                                                .collect();
                                            if reorder_visible_window(
                                                &mut self.window_order,
                                                &vis_ids,
                                                *win_id,
                                                target_vis_idx,
                                            ) {
                                                sync_window_order(
                                                    &mut self.window_order,
                                                    &mut self.all_windows,
                                                );
                                                self.apply_window_filters();
                                                self.bars[bar_idx].dirty = true;
                                            }
                                        }
                                    }
                                }
                                TaskbarDrag::Pinned {
                                    bar_idx: drag_bar,
                                    idx,
                                    start_x,
                                    active,
                                } if *drag_bar == bar_idx => {
                                    if !*active
                                        && (event.position.0 - *start_x).abs() >= DRAG_THRESHOLD_PX
                                    {
                                        *active = true;
                                        self.hide_tooltip();
                                        self.close_all_popups();
                                        self.bars[bar_idx].taskbar.drag_visual =
                                            Some(TaskbarDragVisual::Pinned(*idx));
                                        self.bars[bar_idx].dirty = true;
                                    }
                                    if *active {
                                        if let Some(target_idx) = self.bars[bar_idx]
                                            .taskbar
                                            .pinned_reorder_index(event.position.0)
                                        {
                                            if target_idx != *idx
                                                && *idx < self.pinned_execs.len()
                                                && target_idx < self.pinned_execs.len()
                                            {
                                                let moved = self.pinned_execs.remove(*idx);
                                                self.pinned_execs.insert(target_idx, moved);
                                                *idx = target_idx;
                                                self.rebuild_pinned_entries();
                                                self.bars[bar_idx].taskbar.drag_visual =
                                                    Some(TaskbarDragVisual::Pinned(target_idx));
                                                self.bars[bar_idx].dirty = true;
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                            self.taskbar_drag = Some(drag);
                        } else {
                            let next = self.bars[bar_idx]
                                .taskbar
                                .hit_test(event.position.0, event.position.1);
                            let bar_out = self.bars[bar_idx].wl_output.clone();
                            if next != self.bars[bar_idx].taskbar.hovered {
                                self.bars[bar_idx].taskbar.hovered = next;
                                self.bars[bar_idx].dirty = true;
                                match next {
                                    Some(TaskbarHit::TrayBtn(idx)) => {
                                        if let Some(item) = self.tray_items.get(idx) {
                                            let lbl = item.display_title();
                                            let ax = event.position.0.round() as i32;
                                            self.show_tooltip(lbl, ax, Some(&bar_out), qh);
                                        }
                                    }
                                    Some(TaskbarHit::TrayOverflowBtn) => {
                                        let lbl = vexel_i18n::t("shell.tray_more");
                                        let ax = event.position.0.round() as i32;
                                        self.show_tooltip(lbl, ax, Some(&bar_out), qh);
                                    }
                                    Some(TaskbarHit::PinnedBtn(idx)) => {
                                        if let Some(pin) = self.pinned_apps.get(idx) {
                                            let lbl = pin.name.clone();
                                            let ax = event.position.0.round() as i32;
                                            self.show_tooltip(lbl, ax, Some(&bar_out), qh);
                                        }
                                    }
                                    Some(TaskbarHit::TaskBtn(id)) => {
                                        if let Some(win) =
                                            self.all_windows.iter().find(|w| w.id == id)
                                        {
                                            let lbl = if !win.title.is_empty() {
                                                win.title.clone()
                                            } else {
                                                win.app_id.clone()
                                            };
                                            let minimized = win.minimized;
                                            let ax = event.position.0.round() as i32;
                                            self.show_window_preview_tooltip(
                                                id,
                                                lbl,
                                                minimized,
                                                ax,
                                                Some(&bar_out),
                                                qh,
                                            );
                                        }
                                    }
                                    _ => {
                                        self.hide_tooltip();
                                    }
                                }
                            }
                        }
                    }
                    PointerEventKind::Leave { .. } => {
                        // In Wayland, implicit pointer grab keeps Leave suppressed until button release;
                        // receiving Leave while a drag is still active means release happened off-surface.
                        if let Some(drag) = self.taskbar_drag.take() {
                            self.clear_bar_drag_visuals();
                            if let TaskbarDrag::Pinned { active: true, .. } = drag {
                                self.save_pinned_execs();
                            }
                        }
                        if self.bars[bar_idx].taskbar.hovered.is_some() {
                            self.bars[bar_idx].taskbar.hovered = None;
                            self.bars[bar_idx].dirty = true;
                        }
                        self.hide_tooltip();
                    }
                    PointerEventKind::Press { button, .. } => {
                        self.hide_tooltip();
                        let hit = self.bars[bar_idx]
                            .taskbar
                            .hit_test(event.position.0, event.position.1);
                        let bar_out = self.bars[bar_idx].wl_output.clone();
                        let click_x = event.position.0.round() as i32;
                        match (hit, button) {
                            (Some(TaskbarHit::TaskBtn(id)), BTN_LEFT) => {
                                self.taskbar_drag = Some(TaskbarDrag::Task {
                                    bar_idx,
                                    win_id: id,
                                    start_x: event.position.0,
                                    active: false,
                                });
                            }
                            (Some(TaskbarHit::TaskBtn(id)), BTN_MIDDLE) => {
                                self.close_popup_menu();
                                ipc_client::close_window(id);
                                self.sync_from_wm();
                            }
                            (Some(TaskbarHit::OverflowBtn), BTN_LEFT) => {
                                let overflow = self.bars[bar_idx].taskbar.overflow_windows.clone();
                                if !overflow.is_empty() {
                                    let entries: Vec<PopupMenuEntry> = overflow
                                        .into_iter()
                                        .map(|w| {
                                            let lbl = if !w.title.is_empty() {
                                                w.title
                                            } else {
                                                w.app_id
                                            };
                                            PopupMenuEntry::Item {
                                                label: lbl,
                                                shortcut: None,
                                                enabled: true,
                                                checked: w.focused && !w.minimized,
                                                danger: false,
                                                action: PopupMenuAction::ToggleWindow(w.id),
                                            }
                                        })
                                        .collect();
                                    self.open_popup_menu(
                                        entries,
                                        click_x,
                                        None,
                                        Some(&bar_out),
                                        qh,
                                    );
                                }
                            }
                            (Some(TaskbarHit::PinnedBtn(idx)), BTN_LEFT) => {
                                self.taskbar_drag = Some(TaskbarDrag::Pinned {
                                    bar_idx,
                                    idx,
                                    start_x: event.position.0,
                                    active: false,
                                });
                            }
                            (Some(TaskbarHit::PinnedBtn(idx)), BTN_MIDDLE) => {
                                self.close_all_popups();
                                if let Some(pin) = self.pinned_apps.get(idx).cloned() {
                                    ipc_client::spawn(&pin.exec);
                                }
                            }
                            (Some(TaskbarHit::PinnedBtn(idx)), BTN_RIGHT) => {
                                if let Some(pin) = self.pinned_apps.get(idx).cloned() {
                                    let entries = vec![
                                        PopupMenuEntry::Item {
                                            label: vexel_i18n::tf(
                                                "shell.menu.launch_pinned",
                                                &[("name", &pin.name)],
                                            ),
                                            shortcut: None,
                                            enabled: true,
                                            checked: false,
                                            danger: false,
                                            action: PopupMenuAction::Spawn(pin.exec.clone()),
                                        },
                                        PopupMenuEntry::Separator,
                                        PopupMenuEntry::Item {
                                            label: vexel_i18n::t("shell.menu.unpin_taskbar"),
                                            shortcut: None,
                                            enabled: true,
                                            checked: false,
                                            danger: true,
                                            action: PopupMenuAction::UnpinApp(pin.config_key),
                                        },
                                    ];
                                    self.open_popup_menu(
                                        entries,
                                        click_x,
                                        None,
                                        Some(&bar_out),
                                        qh,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TaskBtn(id)), BTN_RIGHT) => {
                                self.open_window_context_menu(
                                    id,
                                    click_x,
                                    None,
                                    Some(&bar_out),
                                    qh,
                                );
                            }
                            (Some(TaskbarHit::StartBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_overlay(
                                    OverlayKind::StartMenu,
                                    Some(&bar_out),
                                    qh,
                                );
                            }
                            (Some(TaskbarHit::LauncherBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_overlay(
                                    OverlayKind::Launcher,
                                    Some(&bar_out),
                                    qh,
                                );
                            }
                            (Some(TaskbarHit::DesktopBtn(d)), BTN_LEFT) => {
                                self.close_all_popups();
                                ipc_client::switch_desktop(d);
                                self.sync_windows_from_wm();
                            }
                            (Some(TaskbarHit::TrayOverflowBtn), BTN_LEFT) => {
                                let entries = tray_overflow_entries(
                                    self.bars[bar_idx].taskbar.tray_overflow(),
                                    click_x,
                                );
                                self.open_popup_menu(entries, click_x, None, Some(&bar_out), qh);
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_LEFT) => {
                                self.close_all_popups();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.activate(
                                        item,
                                        click_x,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_MIDDLE) => {
                                self.close_all_popups();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.secondary_activate(
                                        item,
                                        click_x,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TrayBtn(idx)), BTN_RIGHT) => {
                                self.close_all_popups();
                                if let Some(item) = self.tray_items.get(idx) {
                                    self.tray_worker.open_context_menu(
                                        item,
                                        click_x,
                                        click_x,
                                        event.position.1.round() as i32,
                                    );
                                }
                            }
                            (Some(TaskbarHit::TelemetryBtn), BTN_LEFT) => {
                                self.close_all_popups();
                                ipc_client::spawn("vexel-taskmgr --tab vexel");
                            }
                            (Some(TaskbarHit::LayoutBtn), BTN_LEFT) => {
                                self.close_all_popups();
                                if let Some(info) = ipc_client::switch_keyboard_layout() {
                                    let count = info.layouts.len().max(1);
                                    self.kb_layout_short = info.active_short.clone();
                                    self.kb_layout_count = count;
                                    for bar in &mut self.bars {
                                        bar.taskbar.kb_layout_short = info.active_short.clone();
                                        bar.taskbar.kb_layout_count = count;
                                        bar.dirty = true;
                                    }
                                }
                            }
                            (Some(TaskbarHit::QuickSettingsBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_quick_settings(Some(&bar_out), qh);
                            }
                            (Some(TaskbarHit::ClockBtn), BTN_LEFT) => {
                                self.close_popup_menu();
                                self.open_or_toggle_calendar(Some(&bar_out), qh);
                            }
                            (Some(TaskbarHit::ShowDesktop), BTN_LEFT) => {
                                self.close_overlay();
                                self.close_quick_settings();
                                self.close_calendar();
                                self.close_popup_menu();
                                ipc_client::show_desktop();
                                self.sync_from_wm();
                            }
                            _ => {
                                self.close_all_popups();
                            }
                        }
                    }
                    PointerEventKind::Release {
                        button: BTN_LEFT, ..
                    } => {
                        if let Some(drag) = self.taskbar_drag.take() {
                            self.clear_bar_drag_visuals();
                            match drag {
                                TaskbarDrag::Task { win_id, active, .. } => {
                                    if !active {
                                        self.close_all_popups();
                                        ipc_client::toggle_window(win_id);
                                        self.sync_from_wm();
                                    }
                                }
                                TaskbarDrag::Pinned { idx, active, .. } => {
                                    if active {
                                        self.save_pinned_execs();
                                    } else {
                                        self.close_all_popups();
                                        if let Some(pin) = self.pinned_apps.get(idx).cloned() {
                                            if let Some(win) = self
                                                .all_windows
                                                .iter()
                                                .find(|w| pin.owns_window(&w.app_id))
                                            {
                                                ipc_client::toggle_window(win.id);
                                            } else {
                                                ipc_client::spawn(&pin.exec);
                                            }
                                            self.sync_from_wm();
                                        }
                                    }
                                }
                            }
                        }
                    }
                    PointerEventKind::Axis {
                        vertical, source, ..
                    } => {
                        let axis = vexel_ui::AxisInput::new(
                            vertical.absolute,
                            vertical.discrete,
                            vertical.stop,
                            source,
                        );
                        let steps = self.scroll.steps(axis);
                        if steps != 0 {
                            let hit = self.bars[bar_idx]
                                .taskbar
                                .hit_test(event.position.0, event.position.1);
                            match hit {
                                Some(TaskbarHit::QuickSettingsBtn) => {
                                    let cmd = if steps < 0 { "vol_up" } else { "vol_down" };
                                    self.handle_osd_command(cmd, qh);
                                }
                                Some(TaskbarHit::DesktopBtn(_)) => {
                                    let count = self.desktop_state.count.clamp(1, 9) as i16;
                                    let cur = self.desktop_state.active as i16;
                                    let delta = if steps > 0 { 1 } else { -1 };
                                    let next = ((cur - 1 + delta).rem_euclid(count) + 1) as u8;
                                    ipc_client::switch_desktop(next);
                                    self.sync_windows_from_wm();
                                }
                                Some(TaskbarHit::TrayBtn(idx)) => {
                                    if let Some(item) = self.tray_items.get(idx) {
                                        self.tray_worker
                                            .scroll(item, if steps < 0 { 15 } else { -15 });
                                    }
                                }
                                Some(TaskbarHit::TaskBtn(id)) => {
                                    let wins = &self.bars[bar_idx].taskbar.windows;
                                    if wins.len() > 1 {
                                        if let Some(pos) = wins.iter().position(|w| w.id == id) {
                                            let next_idx = if steps > 0 {
                                                (pos + 1) % wins.len()
                                            } else {
                                                (pos + wins.len() - 1) % wins.len()
                                            };
                                            let next_id = wins[next_idx].id;
                                            ipc_client::focus_window(next_id);
                                            self.sync_from_wm();
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        self.draw_dirty(qh);
    }
}

impl ShmHandler for ShellApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(ShellApp);
vexel_ui::delegate_fractional_scale!(ShellApp);

impl vexel_ui::FractionalScaleHandler for ShellApp {
    fn fractional_scale_changed(&mut self, surface: &wl_surface::WlSurface, _factor: f64) {
        // The new factor is already stored in the surface's SurfaceScale.
        self.for_surface_scale(surface, |_| true);
    }
}

impl ShellApp {
    /// Runs `f` on the scale of the shell surface `surface` and marks that
    /// surface dirty if `f` reports a change.
    fn for_surface_scale(
        &mut self,
        surface: &wl_surface::WlSurface,
        mut f: impl FnMut(&mut vexel_ui::SurfaceScale) -> bool,
    ) {
        macro_rules! visit {
            ($s:expr) => {
                if $s.layer.wl_surface() == surface && f(&mut $s.scale) {
                    $s.dirty = true;
                }
            };
        }
        for bar in &mut self.bars {
            visit!(bar);
        }
        if let Some(s) = &mut self.overlay {
            visit!(s);
        }
        if let Some(s) = &mut self.quick_settings {
            visit!(s);
        }
        if let Some(s) = &mut self.calendar {
            visit!(s);
        }
        if let Some(s) = &mut self.toast_stack {
            visit!(s);
        }
        if let Some(s) = &mut self.popup_menu {
            visit!(s);
        }
        if let Some(s) = &mut self.tooltip {
            visit!(s);
        }
        if let Some(s) = &mut self.osd {
            visit!(s);
        }
    }
}
delegate_output!(ShellApp);
delegate_shm!(ShellApp);
delegate_seat!(ShellApp);
delegate_pointer!(ShellApp);
delegate_keyboard!(ShellApp);
delegate_layer!(ShellApp);
delegate_registry!(ShellApp);

impl ProvidesRegistryState for ShellApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}
