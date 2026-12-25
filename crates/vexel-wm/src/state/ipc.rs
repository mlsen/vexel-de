use super::*;

const MAX_PENDING_CAPTURES: usize = 8;

/// Of `windows`, the one shown on `output` that comes first in `mru`. A visible window that
/// never had the focus counts only when there is no other.
fn last_used_window(
    windows: Vec<WindowInfo>,
    mru: &[u64],
    active_desktop: u8,
    output: &str,
) -> Option<WindowInfo> {
    windows
        .into_iter()
        .filter(|w| w.output == output && !w.minimized && (w.sticky || w.desktop == active_desktop))
        .min_by_key(|w| mru.iter().position(|&id| id == w.id).unwrap_or(usize::MAX))
}

impl VexelState {
    pub fn list_window_infos(&self) -> Vec<WindowInfo> {
        let focused = self.seat.get_keyboard().and_then(|kb| kb.current_focus());

        let mut list: Vec<WindowInfo> = self
            .space
            .elements()
            .filter_map(|win| {
                let toplevel = win.toplevel()?;
                let surface = toplevel.wl_surface();
                let key = Self::surface_key(surface);
                let meta = self.window_meta.get(&key);
                let (title, app_id) = Self::window_title_and_app_id(win);
                let minimized = meta.map(|m| m.minimized).unwrap_or(false);
                let output_name = self
                    .output_for_window(win)
                    .map(|o| o.name())
                    .unwrap_or_else(|| "winit-0".to_string());

                let loc = self.space.element_location(win).unwrap_or_default();
                let geo = win.geometry();
                let tb_h = if self.window_has_ssd(win) {
                    self.theme.geometry.titlebar_height.max(26) as i32
                } else {
                    0
                };
                Some(WindowInfo {
                    id: meta
                        .map(|m| m.id)
                        .unwrap_or_else(|| key.protocol_id() as u64),
                    toplevel_id: meta
                        .and_then(|m| m.foreign_handle.as_ref())
                        .map(|h| h.identifier())
                        .unwrap_or_default(),
                    app_id,
                    title,
                    output: output_name,
                    desktop: meta.map(|m| m.desktop.clamp(1, 9)).unwrap_or(1),
                    focused: !minimized && focused.as_ref().map(|s| s == surface).unwrap_or(false),
                    minimized,
                    sticky: meta.map(|m| m.sticky).unwrap_or(false),
                    snap: meta.and_then(|m| m.snap),
                    x: loc.x,
                    y: loc.y - tb_h,
                    width: geo.size.w.max(0),
                    height: (geo.size.h + tb_h).max(0),
                })
            })
            .collect();

        list.sort_by_key(|w| w.id);
        list
    }

    /// The visible window on `output` that was used last.
    fn last_used_window_on_output(&self, output: &str) -> Option<WindowInfo> {
        last_used_window(
            self.list_window_infos(),
            &self.window_mru,
            self.active_desktop,
            output,
        )
    }

    pub fn list_layer_surface_infos(&self) -> Vec<LayerSurfaceInfo> {
        let mut out = Vec::new();
        let layers = [
            (Layer::Background, "background"),
            (Layer::Bottom, "bottom"),
            (Layer::Top, "top"),
            (Layer::Overlay, "overlay"),
        ];
        for output in &self.outputs {
            let out_name = output.name();
            let out_geo = self.output_geometry_or_default(Some(output));
            let map = layer_map_for_output(output);
            for (layer_kind, layer_name) in layers {
                for layer in map.layers_on(layer_kind) {
                    let geo = map.layer_geometry(layer).unwrap_or_default();
                    let exclusive_zone = match layer.cached_state().exclusive_zone {
                        ExclusiveZone::Exclusive(px) => px as i32,
                        ExclusiveZone::Neutral => 0,
                        ExclusiveZone::DontCare => -1,
                    };
                    out.push(LayerSurfaceInfo {
                        output: out_name.clone(),
                        namespace: layer.namespace().to_string(),
                        layer: layer_name.to_string(),
                        x: out_geo.loc.x + geo.loc.x,
                        y: out_geo.loc.y + geo.loc.y,
                        width: geo.size.w,
                        height: geo.size.h,
                        exclusive_zone,
                    });
                }
            }
        }
        out
    }

    /// Compositor PSS in KiB, re-read from `/proc/self/smaps_rollup` at most every 2 s.
    pub fn current_pss_kib(&self) -> u64 {
        static LAST_SAMPLE_MS: AtomicU64 = AtomicU64::new(0);
        let now_ms = self.start_time.elapsed().as_millis() as u64 + 1;
        let last = LAST_SAMPLE_MS.load(Ordering::Relaxed);
        if last == 0 || now_ms.saturating_sub(last) >= 2000 {
            LAST_SAMPLE_MS.store(now_ms, Ordering::Relaxed);
            let kib = read_self_pss_kib();
            if kib > 0 {
                self.wm_pss_kib.store(kib, Ordering::Relaxed);
            }
        }
        self.wm_pss_kib.load(Ordering::Relaxed)
    }

    pub fn debug_snapshot(&mut self) -> DebugSnapshot {
        let windows = self.list_window_infos();
        let focused_window_id = windows.iter().find(|w| w.focused).map(|w| w.id);
        let stats = SystemStats {
            wm_pss_kib: self.current_pss_kib(),
            active_theme: self.theme.meta.id.clone(),
            ui_scale: self.theme.typography.ui_scale,
            window_count: self.space.elements().count(),
        };
        let locale = LocaleStateInfo {
            configured: vexel_i18n::configured_locale(),
            active: vexel_i18n::current_locale(),
        };
        DebugSnapshot {
            compositor: "vexel-wm".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            uptime_ms: self.start_time.elapsed().as_millis() as u64,
            wayland_socket: self.socket_name.clone(),
            ipc_socket: vexel_protocol::ipc::default_socket_path()
                .display()
                .to_string(),
            xwayland_display: self.xwayland_display.clone(),
            greeter_mode: self.is_greeter_mode(),
            session_locked: self.session_lock.is_some(),
            dpms_off: self.dpms_off,
            lid_closed: self.lid_closed,
            damage_generation: self.damage_generation,
            pointer_x: self.pointer_location.x,
            pointer_y: self.pointer_location.y,
            focused_window_id,
            window_mru: self.window_mru.clone(),
            dev_bin_dir: self.dev_bin_dir.as_ref().map(|p| p.display().to_string()),
            shell_pid: self.shell.pid(),
            stats,
            desktops: self.desktop_state_info(),
            locale,
            keyboard_layout: self.keyboard_layout_info(),
            night_light: self.night_light_info(),
            outputs: self.list_output_infos(),
            windows,
            layer_surfaces: self.list_layer_surface_infos(),
        }
    }

    /// Whether the focused window is recording a key combination ([`IpcMethod::CaptureShortcuts`]).
    pub fn is_recording_shortcut(&mut self) -> bool {
        // A focus that is merely gone is not announced to `focus_changed`.
        if self.shortcut_capture.is_some()
            && self.seat.get_keyboard().and_then(|kb| kb.current_focus()) != self.shortcut_capture
        {
            self.shortcut_capture = None;
        }
        self.shortcut_capture.is_some()
    }

    pub fn handle_ipc_request(&mut self, req: IpcRequest) -> IpcResponse {
        if !matches!(
            req.call,
            IpcMethod::Ping
                | IpcMethod::GetStats
                | IpcMethod::GetTheme
                | IpcMethod::ListWindows
                | IpcMethod::ListOutputs
                | IpcMethod::GetDesktops
                | IpcMethod::GetKeyboardLayout
                | IpcMethod::GetNightLight
                | IpcMethod::GetLocale
                | IpcMethod::CaptureScreen { .. }
                | IpcMethod::CaptureWindowThumbnail { .. }
                | IpcMethod::DebugDump
        ) {
            self.mark_dirty();
        }
        match req.call {
            IpcMethod::Ping => IpcResponse::ok(
                req.id,
                json!({
                    "pong": true,
                    "compositor": "vexel-wm",
                    "outputs": self.outputs.iter().map(|o| o.name()).collect::<Vec<_>>(),
                    "version": env!("CARGO_PKG_VERSION"),
                }),
            ),
            IpcMethod::GetStats => {
                let stats = SystemStats {
                    wm_pss_kib: self.current_pss_kib(),
                    active_theme: self.theme.meta.id.clone(),
                    ui_scale: self.theme.typography.ui_scale,
                    window_count: self.space.elements().count(),
                };
                IpcResponse::ok(req.id, serde_json::to_value(stats).unwrap())
            }
            IpcMethod::GetTheme => {
                IpcResponse::ok(req.id, serde_json::to_value(&self.theme).unwrap())
            }
            IpcMethod::ListWindows => IpcResponse::ok(
                req.id,
                serde_json::to_value(self.list_window_infos()).unwrap(),
            ),
            IpcMethod::ListOutputs => IpcResponse::ok(
                req.id,
                serde_json::to_value(self.list_output_infos()).unwrap(),
            ),
            IpcMethod::GetDesktops => IpcResponse::ok(
                req.id,
                serde_json::to_value(self.desktop_state_info()).unwrap(),
            ),
            IpcMethod::SwitchDesktop { desktop } => {
                self.switch_desktop(desktop);
                IpcResponse::ok(
                    req.id,
                    serde_json::to_value(self.desktop_state_info()).unwrap(),
                )
            }
            IpcMethod::MoveWindowToDesktop { id, desktop } => {
                if let Some(win) = self.find_window_by_id(id) {
                    self.move_window_to_desktop(&win, desktop);
                    IpcResponse::ok(req.id, json!({ "id": id, "desktop": desktop.clamp(1, 9) }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::ToggleWindowSticky { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    self.toggle_window_sticky(&win);
                    IpcResponse::ok(
                        req.id,
                        json!({ "id": id, "sticky": self.window_is_sticky(&win) }),
                    )
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::GetKeyboardLayout => {
                let info = self.keyboard_layout_info();
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SwitchKeyboardLayout => {
                let info = self.switch_keyboard_layout();
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::GetNightLight => IpcResponse::ok(
                req.id,
                serde_json::to_value(self.night_light_info()).unwrap(),
            ),
            IpcMethod::SetNightLight { enabled, temp_k } => {
                let info = self.set_night_light(enabled, temp_k);
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SetVrr { mode } => {
                let info = self.set_vrr_mode(mode);
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::FocusWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.focus_window(&win, serial);
                    IpcResponse::ok(req.id, json!({ "focused": id }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::MinimizeWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    self.minimize_window(&win);
                    IpcResponse::ok(req.id, json!({ "minimized": id }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::ToggleWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    let is_min = self.window_is_minimized(&win);
                    let is_focused = self.focused_window().as_ref() == Some(&win);
                    if !is_min && is_focused {
                        self.minimize_window(&win);
                        IpcResponse::ok(req.id, json!({ "id": id, "action": "minimized" }))
                    } else {
                        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                        self.focus_window(&win, serial);
                        IpcResponse::ok(req.id, json!({ "id": id, "action": "focused" }))
                    }
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::CloseWindow { id } => {
                if let Some(win) = self.find_window_by_id(id) {
                    if let Some(toplevel) = win.toplevel() {
                        toplevel.send_close();
                        let _ = self.display_handle.flush_clients();
                    }
                    IpcResponse::ok(req.id, json!({ "closed": id }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("window {id} not found"))
                }
            }
            IpcMethod::ShowDesktop => {
                self.show_desktop_toggle();
                IpcResponse::ok(req.id, json!({ "ok": true }))
            }
            IpcMethod::SetTheme { name } => match self.load_theme(&name) {
                Ok(display_name) => {
                    info!(theme = %name, "switched active theme via IPC");
                    IpcResponse::ok(req.id, json!({ "theme": name, "name": display_name }))
                }
                Err(msg) => IpcResponse::err(req.id, -32602, msg),
            },
            IpcMethod::GetLocale => {
                let info = LocaleStateInfo {
                    configured: vexel_i18n::configured_locale(),
                    active: vexel_i18n::current_locale(),
                };
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SetLocale { locale } => {
                let trimmed = locale.trim();
                self.config.locale = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(trimmed.to_string())
                };
                let active = vexel_i18n::set_locale(trimmed);
                info!(configured = %vexel_i18n::configured_locale(), active = %active, "switched active locale via IPC");
                self.notify_shell(&format!(
                    "locale_changed {}",
                    vexel_i18n::configured_locale()
                ));
                let info = LocaleStateInfo {
                    configured: vexel_i18n::configured_locale(),
                    active,
                };
                IpcResponse::ok(req.id, serde_json::to_value(info).unwrap())
            }
            IpcMethod::SetScale { scale } => {
                if !scale.is_finite() || !(0.5..=3.0).contains(&scale) {
                    return IpcResponse::err(req.id, -32602, "scale must be between 0.5 and 3.0");
                }
                self.apply_output_scale(scale);
                self.remember_output_layout();
                let primary_geo = self.output_geometry_or_default(self.primary_output().as_ref());
                info!(scale, "updated fractional output & UI scale via IPC");
                IpcResponse::ok(
                    req.id,
                    json!({
                        "ui_scale": scale,
                        "logical_width": primary_geo.size.w,
                        "logical_height": primary_geo.size.h,
                    }),
                )
            }
            IpcMethod::SetOutputScale { name, scale } => {
                if !scale.is_finite() || !(0.5..=3.0).contains(&scale) {
                    return IpcResponse::err(req.id, -32602, "scale must be between 0.5 and 3.0");
                }
                if self.apply_single_output_scale(&name, scale) {
                    self.explicit_output_scales
                        .insert(name.clone(), scale.clamp(0.5, 3.0));
                    self.remember_output_layout();
                    info!(output = %name, scale, "updated per-output scale via IPC");
                    IpcResponse::ok(req.id, json!({ "output": name, "scale": scale }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("output '{name}' not found"))
                }
            }
            IpcMethod::SetOutputConfig {
                name,
                x,
                y,
                transform,
                primary,
                width,
                height,
                refresh_mhz,
            } => {
                if self.apply_output_config(
                    &name,
                    x,
                    y,
                    transform,
                    primary,
                    width,
                    height,
                    refresh_mhz,
                ) {
                    self.remember_output_layout();
                    info!(output = %name, ?x, ?y, ?transform, ?primary, "updated output config via IPC");
                    IpcResponse::ok(req.id, json!({ "output": name, "applied": true }))
                } else {
                    IpcResponse::err(req.id, -32004, format!("output '{name}' not found"))
                }
            }
            IpcMethod::CreateActivationToken => {
                self.xdg_activation_state.retain_tokens(|_, d| {
                    d.timestamp.elapsed() < crate::handlers::ACTIVATION_TOKEN_TTL
                });
                let token = self.xdg_activation_state.create_external_token(None).0;
                IpcResponse::ok(req.id, json!({ "token": token.as_str() }))
            }
            IpcMethod::ResetOutputPositions => {
                self.reset_output_positions();
                self.remember_output_layout();
                info!("monitors line up side by side again via IPC");
                IpcResponse::ok(req.id, json!({ "ok": true }))
            }
            IpcMethod::CaptureShortcuts { enabled } => {
                self.shortcut_capture = self
                    .seat
                    .get_keyboard()
                    .filter(|_| enabled)
                    .and_then(|kb| kb.current_focus());
                IpcResponse::ok(
                    req.id,
                    json!({ "capturing": self.shortcut_capture.is_some() }),
                )
            }
            IpcMethod::SnapFocused { zone } => {
                if let Some(win) = self.focused_window() {
                    self.snap_window(&win, zone);
                    IpcResponse::ok(req.id, json!({ "snapped": true, "zone": zone }))
                } else {
                    IpcResponse::err(req.id, -32001, "no focused window")
                }
            }
            IpcMethod::Spawn { command } => {
                if self.is_greeter_mode() {
                    return IpcResponse::err(req.id, -32003, "disabled in greeter mode");
                }
                self.spawn_user_command(&command);
                IpcResponse::ok(req.id, json!({ "spawned": command }))
            }
            IpcMethod::CaptureScreen { path, output } => {
                self.expire_screenshots();
                if self.pending_screenshots.len() >= MAX_PENDING_CAPTURES {
                    return IpcResponse::err(req.id, -32000, "screenshot queue is full");
                }
                // The output under the pointer. A layer surface without an output is mapped
                // there too, so vexel-shot's overlay shows the monitor it covers (it used to
                // get whichever output rendered first).
                // The reply names it, and the window in use there: once the overlay is up it
                // has the keyboard and no window counts as focused any more.
                let target = match output {
                    Some(name) => self.output_by_name(&name),
                    None => self.active_output(),
                };
                let Some(target) = target else {
                    return IpcResponse::err(req.id, -32602, "no such output");
                };
                let output = target.name();
                let window = self.last_used_window_on_output(&output);
                self.pending_screenshots.push_back(PendingScreenshot {
                    output: target,
                    path: PathBuf::from(&path),
                    requested: Instant::now(),
                });
                IpcResponse::ok(
                    req.id,
                    json!({ "queued": path, "output": output, "window": window }),
                )
            }
            IpcMethod::CaptureWindowThumbnail { id, path } => {
                if self.is_screen_locked() {
                    return IpcResponse::err(req.id, -32003, "session locked");
                }
                if self.pending_window_thumbs.len() >= MAX_PENDING_CAPTURES {
                    return IpcResponse::err(req.id, -32000, "thumbnail queue is full");
                }
                self.pending_window_thumbs
                    .push_back((id, PathBuf::from(&path)));
                IpcResponse::ok(req.id, json!({ "queued": path, "id": id }))
            }
            IpcMethod::SetClipboard { text, png_path } => {
                use crate::handlers::ServerClipboardData;
                use smithay::wayland::selection::data_device::set_data_device_selection;

                if let Some(txt) = text {
                    let bytes = txt.into_bytes();
                    set_data_device_selection(
                        &self.display_handle,
                        &self.seat,
                        vec![
                            "text/plain;charset=utf-8".to_string(),
                            "UTF8_STRING".to_string(),
                            "text/plain".to_string(),
                        ],
                        ServerClipboardData { bytes },
                    );
                    IpcResponse::ok(req.id, json!({ "ok": true }))
                } else if let Some(path) = png_path {
                    use std::io::ErrorKind;
                    match vexel_protocol::sys::files::read_bounded_file(
                        std::path::Path::new(&path),
                        vexel_protocol::ipc::MAX_CLIPBOARD_PNG_BYTES,
                    ) {
                        Ok(bytes) if bytes.starts_with(b"\x89PNG\r\n\x1a\n") => {
                            set_data_device_selection(
                                &self.display_handle,
                                &self.seat,
                                vec!["image/png".to_string()],
                                ServerClipboardData { bytes },
                            );
                            IpcResponse::ok(req.id, json!({ "ok": true }))
                        }
                        Ok(_) => IpcResponse::err(req.id, -32602, "missing PNG signature"),
                        Err(e) if e.kind() == ErrorKind::FileTooLarge => IpcResponse::err(
                            req.id,
                            -32602,
                            "png_path exceeds 16 MiB clipboard limit",
                        ),
                        Err(e) => IpcResponse::err(req.id, -32000, format!("read png failed: {e}")),
                    }
                } else {
                    IpcResponse::err(req.id, -32602, "missing text or png_path")
                }
            }
            IpcMethod::RestartShell { bin } => {
                if self.is_greeter_mode() {
                    return IpcResponse::err(req.id, -32003, "disabled in greeter mode");
                }
                match self.restart_shell(bin.as_deref()) {
                    Ok(path) => IpcResponse::ok(req.id, json!({ "restarted": true, "bin": path })),
                    Err(msg) => IpcResponse::err(req.id, -32000, msg),
                }
            }
            IpcMethod::SetDevBinDir { dir } => {
                if self.is_greeter_mode() {
                    return IpcResponse::err(req.id, -32003, "disabled in greeter mode");
                }
                match dir {
                    Some(ref raw) if !raw.trim().is_empty() => {
                        let p = PathBuf::from(raw.trim());
                        if !p.is_dir() {
                            return IpcResponse::err(
                                req.id,
                                -32602,
                                format!("directory does not exist: {}", p.display()),
                            );
                        }
                        self.dev_bin_dir = Some(p.clone());
                        info!(dir = %p.display(), "updated VEXEL dev binary override directory");
                        IpcResponse::ok(req.id, json!({ "dev_bin_dir": p.display().to_string() }))
                    }
                    _ => {
                        self.dev_bin_dir = None;
                        info!("cleared VEXEL dev binary override directory");
                        IpcResponse::ok(req.id, json!({ "dev_bin_dir": null }))
                    }
                }
            }
            IpcMethod::DebugDump => {
                IpcResponse::ok(req.id, serde_json::to_value(self.debug_snapshot()).unwrap())
            }
            IpcMethod::Reload => match self.reload_config_and_theme() {
                Ok(()) => IpcResponse::ok(
                    req.id,
                    json!({
                        "reloaded": true,
                        "theme": self.theme.meta.id,
                        "ui_scale": self.theme.typography.ui_scale,
                        "keybinds": self.config.keybinds.len(),
                    }),
                ),
                Err(msg) => IpcResponse::err(req.id, -32000, msg),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::make_test_state;
    use super::*;
    use smithay::output::{Mode as OutputMode, PhysicalProperties, Subpixel};

    fn window(id: u64, output: &str, desktop: u8) -> WindowInfo {
        WindowInfo {
            id,
            toplevel_id: String::new(),
            app_id: String::new(),
            title: String::new(),
            output: output.into(),
            desktop,
            focused: false,
            minimized: false,
            sticky: false,
            snap: None,
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        }
    }

    #[test]
    fn the_last_used_window_is_looked_for_on_the_wanted_output_only() {
        let pick = |windows: Vec<WindowInfo>, mru: &[u64], output: &str| {
            last_used_window(windows, mru, 1, output).map(|w| w.id)
        };
        let windows = || {
            vec![
                window(1, "DP-1", 1),
                window(2, "DP-1", 1),
                window(3, "HDMI-A-1", 1),
                window(4, "DP-1", 2),
            ]
        };
        assert_eq!(pick(windows(), &[4, 3, 2, 1], "DP-1"), Some(2));
        assert_eq!(pick(windows(), &[4, 1, 2, 3], "DP-1"), Some(1));
        assert_eq!(pick(windows(), &[1, 2, 4], "HDMI-A-1"), Some(3));
        assert_eq!(pick(windows(), &[1, 2, 3, 4], "eDP-1"), None);

        let mut hidden = windows();
        hidden[1].minimized = true;
        hidden[3].sticky = true;
        assert_eq!(pick(hidden.clone(), &[2, 4, 1], "DP-1"), Some(4));
        hidden[3].sticky = false;
        assert_eq!(pick(hidden, &[2, 4, 1], "DP-1"), Some(1));
    }

    #[test]
    fn an_activation_token_can_be_asked_for() {
        let (_event_loop, _display, mut state) = make_test_state();
        let resp = state.handle_ipc_request(IpcRequest::new(1, IpcMethod::CreateActivationToken));
        let token = resp.result.unwrap()["token"].as_str().unwrap().to_string();
        assert!(!token.is_empty());
        assert!(state
            .xdg_activation_state
            .data_for_token(&token.into())
            .is_some());
    }

    #[test]
    fn a_screenshot_reply_names_the_output_it_is_taken_from() {
        let (_event_loop, _display, mut state) = make_test_state();
        let second = Output::new(
            "TEST-2".into(),
            PhysicalProperties {
                size: (600, 340).into(),
                subpixel: Subpixel::Unknown,
                make: "VEXEL".into(),
                model: "Test".into(),
            },
        );
        second.change_current_state(
            Some(OutputMode {
                size: (2560, 1440).into(),
                refresh: 60_000,
            }),
            None,
            None,
            None,
        );
        state.outputs.push(second);
        state.relayout_outputs();

        for (x, name) in [(100.0, "TEST-1"), (2600.0, "TEST-2")] {
            state.pointer_location = (x, 100.0).into();
            let resp = state.handle_ipc_request(IpcRequest::new(
                1,
                IpcMethod::CaptureScreen {
                    path: format!("/nonexistent/{name}.rgba"),
                    output: None,
                },
            ));
            let result = resp.result.unwrap();
            assert_eq!(result["output"], name);
            assert!(result["window"].is_null());
        }
        for name in ["TEST-2", "TEST-1"] {
            let output = state.output_by_name(name).unwrap();
            assert_eq!(
                state.take_screenshot_for(&output),
                Some(PathBuf::from(format!("/nonexistent/{name}.rgba")))
            );
        }
        assert!(state.pending_screenshots.is_empty());
    }

    #[test]
    fn a_queued_capture_never_switches_monitors_after_hot_unplug() {
        let (_event_loop, _display, mut state) = make_test_state();
        let capture = |output| {
            IpcRequest::new(
                1,
                IpcMethod::CaptureScreen {
                    path: "/nonexistent/frame".into(),
                    output,
                },
            )
        };
        for requested in [None, Some("TEST-1".to_string())] {
            let reply = state.handle_ipc_request(capture(requested));
            assert_eq!(reply.result.unwrap()["output"], "TEST-1");
        }
        let unplugged = state.outputs.pop().unwrap();
        let replacement = Output::new(unplugged.name(), unplugged.physical_properties());
        state.outputs.push(replacement.clone());
        assert!(state.take_screenshot_for(&replacement).is_none());
        state.expire_screenshots();
        assert!(state.pending_screenshots.is_empty());
        state.outputs.clear();
        assert!(state.handle_ipc_request(capture(None)).error.is_some());
    }

    #[test]
    fn overlapping_captures_preserve_order_and_reject_overflow() {
        let (_event_loop, _display, mut state) = make_test_state();
        let generation = state.damage_generation;
        for i in 0..=MAX_PENDING_CAPTURES {
            for call in [
                IpcMethod::CaptureScreen {
                    path: i.to_string(),
                    output: None,
                },
                IpcMethod::CaptureWindowThumbnail {
                    path: i.to_string(),
                    id: i as u64,
                },
            ] {
                let reply = state.handle_ipc_request(IpcRequest::new(1, call));
                assert_eq!(reply.error.is_some(), i == MAX_PENDING_CAPTURES);
            }
        }
        assert_eq!(state.damage_generation, generation);
        let output = state.primary_output().unwrap();
        for i in 0..MAX_PENDING_CAPTURES {
            let path = PathBuf::from(i.to_string());
            assert_eq!(
                state.pending_window_thumbs.pop_front(),
                Some((i as u64, path.clone()))
            );
            assert_eq!(state.take_screenshot_for(&output), Some(path));
        }
    }

    #[test]
    fn a_stale_capture_does_not_run_on_wake() {
        let (_event_loop, _display, mut state) = make_test_state();
        let output = state.primary_output().unwrap();
        state.pending_screenshots.push_back(PendingScreenshot {
            output: output.clone(),
            path: "expired".into(),
            requested: Instant::now() - Duration::from_secs(10),
        });
        state.expire_screenshots();
        assert!(state.take_screenshot_for(&output).is_none());
    }

    #[test]
    fn a_locked_session_rejects_window_previews() {
        let (_event_loop, _display, mut state) = make_test_state();
        state.session_lock = Some(ActiveSessionLock::default());
        let reply = state.handle_ipc_request(IpcRequest::new(
            1,
            IpcMethod::CaptureWindowThumbnail {
                path: "test".into(),
                id: 3,
            },
        ));
        assert!(reply.error.is_some());
        assert!(state.pending_window_thumbs.is_empty());
    }
}
