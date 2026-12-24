use super::*;
use std::path::Path;

/// Minimum interval between ext-idle-notify activity resets.
const IDLE_NOTIFY_THROTTLE: std::time::Duration = std::time::Duration::from_millis(250);

impl VexelState {
    pub fn resolve_first_party_bin(&self, program: &str) -> PathBuf {
        if let Some(ref dev_dir) = self.dev_bin_dir {
            let candidate = dev_dir.join(program);
            if candidate.is_file() {
                return candidate;
            }
        }
        if let Some(sibling) = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|dir| dir.join(program)))
            .filter(|p| p.is_file())
        {
            return sibling;
        }
        PathBuf::from(program)
    }

    fn apply_session_env(&self, cmd: &mut Command) {
        cmd.env("WAYLAND_DISPLAY", &self.socket_name);
        if let Some(ref disp) = self.xwayland_display {
            cmd.env("DISPLAY", disp);
        } else {
            cmd.env_remove("DISPLAY");
        }
        // Ensure Nix user profile bin directories are on PATH even when the very first
        // package was installed via `vexel-store` after session login.
        if let Ok(home) = std::env::var("HOME") {
            let cur_path = std::env::var("PATH").unwrap_or_default();
            let mut extra: Vec<String> = Vec::new();
            for rel in [".nix-profile/bin", ".local/state/nix/profiles/profile/bin"] {
                let p = PathBuf::from(&home).join(rel);
                if p.is_dir() {
                    let s = p.to_string_lossy().into_owned();
                    if !cur_path.split(':').any(|part| part == s) {
                        extra.push(s);
                    }
                }
            }
            if !extra.is_empty() {
                if cur_path.is_empty() {
                    cmd.env("PATH", extra.join(":"));
                } else {
                    cmd.env("PATH", format!("{}:{cur_path}", extra.join(":")));
                }
            }
        }
    }

    pub(super) fn start_shell(&mut self, override_bin: Option<&str>) -> Result<String, String> {
        let bin = match override_bin {
            Some(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
            _ => self.resolve_first_party_bin("vexel-shell"),
        };

        let mut cmd = Command::new(&bin);
        self.apply_session_env(&mut cmd);
        match cmd.spawn() {
            Ok(child) => {
                let resolved = bin.display().to_string();
                info!(path = %resolved, pid = child.id(), "spawned vexel-shell");
                self.shell.started(child);
                Ok(resolved)
            }
            Err(err) => {
                warn!(path = %bin.display(), error = %err, "failed to spawn vexel-shell");
                Err(format!("failed to spawn {}: {err}", bin.display()))
            }
        }
    }

    pub fn spawn_shell_if_enabled(&mut self) {
        if let Some(cmd_line) = self.greeter_cmd.clone() {
            self.spawn_greeter_process(&cmd_line);
            return;
        }
        if self.apply_host_theme_sync {
            self.bootstrap_session_daemons();
        }
        // Sync GTK/Qt/xdg-desktop-portal color-scheme AFTER session env is exported to systemd/D-Bus
        self.spawn_theme_sync();
        if !self.auto_spawn_shell {
            return;
        }
        if let Err(err) = self.start_shell(None) {
            info!(error = %err, "vexel-shell binary not found — run `cargo build` to enable auto-spawned taskbar");
        }
    }

    fn spawn_greeter_process(&mut self, cmd_line: &str) {
        let Some((program, args)) = crate::autostart::parse_desktop_exec(cmd_line) else {
            error!(command = %cmd_line, "invalid --greeter command line — exiting compositor");
            self.request_exit();
            return;
        };

        let bin = if program.starts_with("vexel-") && !program.contains('/') {
            self.resolve_first_party_bin(&program)
        } else {
            PathBuf::from(&program)
        };

        let mut cmd = Command::new(&bin);
        cmd.args(&args);
        cmd.env("XDG_CURRENT_DESKTOP", "VEXEL");
        cmd.env("XDG_SESSION_TYPE", "wayland");
        self.apply_session_env(&mut cmd);

        match cmd.spawn() {
            Ok(mut child) => {
                let pid = child.id();
                self.greeter_pid = Some(pid);
                info!(bin = %bin.display(), pid, "spawned greeter process");

                let (tx, rx) = calloop_channel::channel::<()>();
                if let Err(err) = self.loop_handle.insert_source(rx, |evt, _, state| {
                    if matches!(
                        evt,
                        calloop_channel::Event::Msg(()) | calloop_channel::Event::Closed
                    ) {
                        state.greeter_pid = None;
                        state.request_exit();
                    }
                }) {
                    warn!(error = %err, "failed to register greeter exit channel");
                }

                let _ = std::thread::Builder::new()
                    .name("vexel-greeter-wait".into())
                    .spawn(move || {
                        match child.wait() {
                            Ok(status) => info!(pid, status = %status, "greeter process exited — shutting down compositor"),
                            Err(err) => warn!(pid, error = %err, "failed waiting on greeter process — shutting down compositor"),
                        }
                        let _ = tx.send(());
                    });
            }
            Err(err) => {
                error!(bin = %bin.display(), error = %err, "failed to spawn greeter process — exiting compositor");
                self.request_exit();
            }
        }
    }

    pub fn restart_shell(&mut self, override_bin: Option<&str>) -> Result<String, String> {
        // Terminate the tracked shell process before launching the replacement.
        let was_wanted = self.shell.is_wanted();
        self.shell.stop();
        let started = self.start_shell(override_bin);
        if started.is_err() && was_wanted {
            // Without the replacement the usual shell comes back.
            self.shell.schedule_restart("vexel-shell", Instant::now());
        }
        started
    }

    fn pick_free_x11_display() -> String {
        for n in 0..16 {
            let sock = PathBuf::from(format!("/tmp/.X11-unix/X{n}"));
            let lock = PathBuf::from(format!("/tmp/.X{n}-lock"));
            if !sock.exists() && !lock.exists() {
                return format!(":{n}");
            }
        }
        ":0".to_string()
    }

    /// True for the WM of a real login session (DRM backend, no greeter).
    pub(crate) fn owns_graphical_session() -> bool {
        std::env::var("VEXEL_SESSION_BACKEND").as_deref() == Ok("drm")
    }

    fn bootstrap_session_daemons(&mut self) {
        std::env::set_var("XDG_CURRENT_DESKTOP", "VEXEL");
        std::env::set_var("XDG_SESSION_TYPE", "wayland");

        // 1. Auto-start xwayland-satellite first and briefly wait for its X11 socket
        let x_disp = Self::pick_free_x11_display();
        let x_num = x_disp.trim_start_matches(':');
        if self.start_xwayland(&x_disp) {
            let x_sock = PathBuf::from(format!("/tmp/.X11-unix/X{x_num}"));
            for _ in 0..20 {
                if x_sock.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            std::env::set_var("DISPLAY", &x_disp);
            self.xwayland_display = Some(x_disp.clone());
            info!(display = %x_disp, "auto-started xwayland-satellite bridge");
        }

        // 2. Export full Wayland (+ XWayland, cursor, Qt/Ozone/Mozilla) session variables to systemd/D-Bus
        let mut dbus_args = vec![
            "--systemd",
            "WAYLAND_DISPLAY",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_TYPE",
            "VEXEL_SESSION_BACKEND",
            "XDG_DATA_DIRS",
            "XCURSOR_THEME",
            "XCURSOR_SIZE",
            "QT_QPA_PLATFORM",
            "QT_QPA_PLATFORMTHEME",
            "NIXOS_OZONE_WL",
            "MOZ_ENABLE_WAYLAND",
        ];
        if self.xwayland_display.is_some() {
            dbus_args.push("DISPLAY");
        }
        if std::env::var_os("SSH_AUTH_SOCK").is_some() {
            dbus_args.push("SSH_AUTH_SOCK");
        }
        let mut dbus_cmd = Command::new("dbus-update-activation-environment");
        dbus_cmd.args(&dbus_args);
        self.apply_session_env(&mut dbus_cmd);
        let _ = dbus_cmd.status();

        // A real (DRM) session activates graphical-session.target through vexel-session.target;
        // xdg-desktop-portal refuses to start without it. Nested/winit runs leave the
        // host session's targets alone.
        if Self::owns_graphical_session() {
            let _ = Command::new("systemctl")
                .args(["--user", "--no-block", "start", "vexel-session.target"])
                .status();
        }

        // Restart already-running portals in the background so hot-reloading WM never leaves
        // xdg-desktop-portal-wlr/gtk bound to a dead Wayland socket.
        let _ = Command::new("systemctl")
            .args([
                "--user",
                "try-restart",
                "xdg-desktop-portal-wlr.service",
                "xdg-desktop-portal-gtk.service",
                // Its file picker inherits WAYLAND_DISPLAY from the running portal.
                "xdg-desktop-portal-vexel.service",
                "xdg-desktop-portal.service",
            ])
            .spawn();

        // 3. Auto-start native PolicyKit agent (dev_bin_dir -> sibling -> PATH)
        self.start_polkit_agent();

        // 4. Run XDG autostart (.desktop) and vexel.kdl `autostart { spawn "..."; }` once per login session
        self.run_session_autostart();
    }

    pub(super) fn start_xwayland(&mut self, display: &str) -> bool {
        let spawned = Command::new("xwayland-satellite")
            .arg(display)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .spawn();
        match spawned {
            Ok(child) => {
                self.xwayland.started(child);
                true
            }
            Err(err) => {
                warn!(error = %err, "failed to start xwayland-satellite");
                false
            }
        }
    }

    pub(super) fn start_polkit_agent(&mut self) -> bool {
        let polkit_bin = self.resolve_first_party_bin("vexel-polkit");
        let mut polkit_cmd = Command::new(&polkit_bin);
        self.apply_session_env(&mut polkit_cmd);
        // The agent only opens a Wayland connection while a dialog is up, so it
        // would outlive a crashed WM; the next WM then starts a second agent
        // and the stale one cannot show dialogs. Let it die with us.
        let wm_pid = std::process::id() as libc::pid_t;
        unsafe {
            use std::os::unix::process::CommandExt;
            polkit_cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != wm_pid {
                    // We already died between fork and prctl.
                    libc::_exit(0);
                }
                Ok(())
            });
        }
        match polkit_cmd.spawn() {
            Ok(child) => {
                info!(bin = %polkit_bin.display(), "started vexel-polkit authentication agent");
                self.polkit_agent.started(child);
                true
            }
            Err(err) => {
                warn!(bin = %polkit_bin.display(), error = %err, "failed to start vexel-polkit");
                false
            }
        }
    }

    fn run_session_autostart(&self) {
        // Guard against re-spawning autostart apps when vexel-wm hot-restarts in the same login session
        let marker = std::env::var_os("XDG_RUNTIME_DIR").map(|dir| {
            let session = std::env::var("XDG_SESSION_ID").ok();
            autostart_marker(Path::new(&dir), session.as_deref())
        });
        if let Some(ref m) = marker {
            if m.exists() {
                info!(marker = %m.display(), "skipping session autostart (already ran in this session)");
                return;
            }
            let _ = fs::write(m, format!("{}\n", std::process::id()));
        }

        for entry in crate::autostart::discover_xdg_autostart() {
            let mut cmd = Command::new(&entry.program);
            cmd.args(&entry.args);
            self.apply_session_env(&mut cmd);
            match cmd.spawn() {
                Ok(child) => {
                    self.track_child(child);
                    info!(
                        desktop = %entry.desktop_file,
                        program = %entry.program,
                        "launched XDG autostart app"
                    );
                }
                Err(err) => warn!(
                    desktop = %entry.desktop_file,
                    program = %entry.program,
                    error = %err,
                    "failed to launch XDG autostart app"
                ),
            }
        }

        // Launch the first-boot Welcome Guide once on fresh installed desktops (skip Live-ISO & greeter)
        let is_live_iso = std::path::Path::new("/etc/vexel-os/offline-inputs").exists()
            || std::path::Path::new("/iso").exists();
        if !self.is_greeter_mode() && self.apply_host_theme_sync && !is_live_iso {
            if let Some(marker) = vexel_protocol::welcome_done_marker_path() {
                if !marker.exists() {
                    // Record "shown" before launching so the guide appears only once even if
                    // the user closes it without pressing Dismiss.
                    match vexel_protocol::mark_welcome_done() {
                        Ok(()) => self.spawn_command("vexel-settings --welcome"),
                        Err(err) => {
                            warn!(%err, "cannot write welcome marker; skipping welcome guide")
                        }
                    }
                }
            }
        }

        for raw in &self.config.autostart {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((prog, args)) = crate::autostart::parse_desktop_exec(trimmed) {
                let mut cmd = Command::new(&prog);
                cmd.args(&args);
                self.apply_session_env(&mut cmd);
                match cmd.spawn() {
                    Ok(child) => {
                        self.track_child(child);
                        info!(command = trimmed, "launched vexel.kdl autostart app");
                    }
                    Err(err) => warn!(
                        command = trimmed,
                        error = %err,
                        "failed to launch vexel.kdl autostart app"
                    ),
                }
            }
        }
    }

    pub fn notify_shell(&self, cmd: &str) {
        // Unit tests must not touch the appearance stamp of a live session on this machine
        // (every running app would reload its theme).
        if cfg!(test) {
            let _ = self.shell_notify_tx.try_send(cmd.to_string());
            return;
        }
        if cmd == "theme_changed" || cmd.starts_with("locale_changed") {
            Self::touch_appearance_stamp();
        }
        let _ = self.shell_notify_tx.try_send(cmd.to_string());
    }

    /// Rewrites `<ipc-socket>.state/appearance` so apps watching it with inotify
    /// (`vexel_ui::AppearanceWatcher`) re-query theme/locale only when they really changed.
    fn touch_appearance_stamp() {
        use std::os::unix::fs::PermissionsExt;
        static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = vexel_protocol::ipc::wm_state_dir();
        if std::fs::create_dir_all(&dir).is_ok() {
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let gen = GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let _ = std::fs::write(
            dir.join(vexel_protocol::ipc::APPEARANCE_STAMP_FILE),
            gen.to_string(),
        );
    }

    pub fn spawn_command(&self, cmd: &str) {
        self.spawn_command_with_token(cmd, None);
    }

    /// Starts an app the user asked for just now (launcher, start menu, taskbar, key
    /// binding). It gets an xdg-activation token in `XDG_ACTIVATION_TOKEN`, as the protocol
    /// intends for launchers: a single-instance app that is already running hands the token
    /// to its window, which may then come to the front (see `request_activation`). Without
    /// one, starting e.g. the mail client a second time looked as if nothing happened.
    pub fn spawn_user_command(&mut self, cmd: &str) {
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() < crate::handlers::ACTIVATION_TOKEN_TTL);
        let token = self
            .xdg_activation_state
            .create_external_token(None)
            .0
            .as_str()
            .to_string();
        self.spawn_command_with_token(cmd, Some(&token));
    }

    fn spawn_command_with_token(&self, cmd: &str, activation_token: Option<&str>) {
        let Some((program, args)) = crate::autostart::parse_desktop_exec(cmd) else {
            return;
        };
        // Resolve first-party VEXEL binaries via dev_bin_dir -> sibling -> PATH
        let resolved = if program.starts_with("vexel-") {
            self.resolve_first_party_bin(&program)
        } else {
            PathBuf::from(&program)
        };
        let mut command = Command::new(&resolved);
        command.args(&args);
        self.apply_session_env(&mut command);
        match activation_token {
            Some(token) => command.env("XDG_ACTIVATION_TOKEN", token),
            // Never pass on a token this process may have been started with.
            None => command.env_remove("XDG_ACTIVATION_TOKEN"),
        };
        if let Some(ref loc) = self.config.locale {
            let trimmed = loc.trim();
            if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("auto") {
                command.env("VEXEL_LOCALE", trimmed);
            } else {
                command.env_remove("VEXEL_LOCALE");
            }
        } else {
            command.env_remove("VEXEL_LOCALE");
        }
        match command.spawn() {
            Ok(child) => {
                move_into_app_scope(&program, child.id());
                self.track_child(child);
                info!(command = cmd, resolved = %resolved.display(), wayland_display = %self.socket_name, "spawned Wayland app");
            }
            Err(err) => warn!(command = cmd, error = %err, "failed to spawn app"),
        }
    }

    pub fn load_theme(&mut self, name: &str) -> Result<String, String> {
        let trimmed = name.trim();
        if trimmed.is_empty()
            || trimmed.contains('/')
            || trimmed.contains('\\')
            || trimmed.contains("..")
            || trimmed.contains('\0')
        {
            return Err(format!("invalid theme name: {name:?}"));
        }
        let filename = if trimmed.ends_with(".toml") {
            trimmed.to_string()
        } else {
            format!("{trimmed}.toml")
        };
        let path = self.themes_dir.join(&filename);
        let mut theme = Theme::from_file(&path)
            .map_err(|e| format!("failed to load theme from {}: {e}", path.display()))?;
        self.config.apply_to_theme(&mut theme);
        // `ui { scale }` is only the fallback when no output reports a DPI; the live scale
        // comes from the outputs (auto-DPI, per-output overrides, Super+7..0). A theme
        // switch must not reset e.g. an auto-detected 1.75 to the config's 1.25; scale
        // changes in vexel.kdl are applied by `reload_config_and_theme` afterwards.
        if !self.outputs.is_empty() {
            theme.typography.ui_scale = self.theme.typography.ui_scale;
        }
        let display_name = theme.meta.name.clone();
        self.theme = theme;
        self.title_cache.clear();
        self.alt_tab_cache = None;
        self.spawn_theme_sync();
        self.notify_shell("theme_changed");
        Ok(display_name)
    }

    /// Applies the effective XCursor theme to `XCURSOR_THEME` so `CursorAtlas` and newly spawned
    /// Wayland/XWayland clients immediately pick up Bibata / Catppuccin / Adwaita cursor switches.
    pub fn apply_cursor_theme(&self) {
        let preferred = self
            .theme
            .effective_cursor_theme(self.config.cursor_theme.as_deref());
        let resolved =
            vexel_protocol::select_installed_cursor_theme(&preferred).unwrap_or(preferred);
        let current = std::env::var("XCURSOR_THEME").unwrap_or_default();
        if current != resolved {
            std::env::set_var("XCURSOR_THEME", &resolved);
            crate::cursors::notify_cursor_theme_changed();
            if self.apply_host_theme_sync {
                let mut cmd = Command::new("dbus-update-activation-environment");
                cmd.args(["--systemd", "XCURSOR_THEME"]);
                if let Ok(child) = cmd.spawn() {
                    self.track_child(child);
                }
            }
            info!(cursor_theme = %resolved, "updated active XCursor theme");
        }
    }

    /// Queues GTK/Qt/Portal theme sync on the serialized background worker so theme switches stay instant.
    pub fn spawn_theme_sync(&self) {
        self.apply_cursor_theme();
        // The worker writes ~/.config/vexel/generated/*: never from a unit test.
        if cfg!(test) {
            return;
        }
        let _ = self.theme_sync_tx.try_send((
            self.theme.clone(),
            self.config.color_scheme,
            self.config.cursor_theme.clone(),
            self.apply_host_theme_sync,
        ));
    }

    pub fn apply_pointer_config_to_device(cfg: &PointerConfig, device: &mut LibinputDevice) {
        let is_touchpad = device.config_tap_finger_count() > 0;
        let name_lower = device.name().to_ascii_lowercase();
        let is_trackpoint = !is_touchpad
            && (name_lower.contains("trackpoint") || name_lower.contains("pointing stick"));

        if is_touchpad {
            let _ = device.config_tap_set_enabled(cfg.tap_to_click);
            let _ = device.config_tap_set_drag_enabled(cfg.tap_to_click);
            if device.config_dwt_is_available() {
                let _ = device.config_dwt_set_enabled(cfg.disable_while_typing);
            }
            if device
                .config_click_methods()
                .contains(&ClickMethod::Clickfinger)
            {
                let _ = device.config_click_set_method(ClickMethod::Clickfinger);
            }
            if device.config_scroll_has_natural_scroll() {
                let _ = device.config_scroll_set_natural_scroll_enabled(cfg.natural_scroll);
            }
            if device.config_accel_is_available() {
                // Keep adaptive accel on touchpads even when gaming mice request Flat accel
                let _ = device.config_accel_set_profile(AccelProfile::Adaptive);
                let _ = device.config_accel_set_speed(cfg.accel_speed.clamp(-1.0, 1.0));
            }
        } else if is_trackpoint {
            // Enable classic ThinkPad middle-button TrackPoint scrolling out of the box!
            if device
                .config_scroll_methods()
                .contains(&ScrollMethod::OnButtonDown)
            {
                let _ = device.config_scroll_set_method(ScrollMethod::OnButtonDown);
            }
            if device.config_accel_is_available() {
                let _ = device.config_accel_set_profile(AccelProfile::Adaptive);
                let _ = device.config_accel_set_speed(cfg.accel_speed.clamp(-1.0, 1.0));
            }
        } else {
            // External mouse: never invert scroll wheel just because laptop touchpad uses natural scroll
            if device.config_scroll_has_natural_scroll() {
                let _ = device.config_scroll_set_natural_scroll_enabled(cfg.mouse_natural_scroll);
            }
            if device.config_accel_is_available() {
                let profile = if cfg.flat_accel {
                    AccelProfile::Flat
                } else {
                    AccelProfile::Adaptive
                };
                let _ = device.config_accel_set_profile(profile);
                let _ = device.config_accel_set_speed(cfg.accel_speed.clamp(-1.0, 1.0));
            }
        }
    }

    pub fn apply_input_config(&mut self) {
        let kb_cfg = self.config.input.keyboard.clone();
        let delay = kb_cfg.repeat_delay.clamp(100, 1000);
        let rate = kb_cfg.repeat_rate.clamp(5, 100);
        if let Some(kb) = self.seat.get_keyboard() {
            let xkb_cfg = XkbConfig {
                rules: "",
                model: kb_cfg.model.as_str(),
                layout: kb_cfg.layout.as_str(),
                variant: kb_cfg.variant.as_str(),
                options: if kb_cfg.options.is_empty() {
                    None
                } else {
                    Some(kb_cfg.options.clone())
                },
            };
            if let Err(err) = kb.set_xkb_config(self, xkb_cfg) {
                warn!(layout = %kb_cfg.layout, error = ?err, "failed to apply XKB layout config");
            }
            kb.change_repeat_info(rate, delay);
        }
        let ptr_cfg = self.config.input.pointer.clone();
        for dev in &mut self.libinput_devices {
            Self::apply_pointer_config_to_device(&ptr_cfg, dev);
        }
        self.notify_shell("layout_changed");
    }

    pub fn keyboard_layout_info(&mut self) -> KeyboardLayoutInfo {
        let configured: Vec<String> = self
            .config
            .input
            .keyboard
            .layout
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let (active_idx, xkb_names) = if let Some(kb) = self.seat.get_keyboard() {
            kb.with_xkb_state(self, |ctx| {
                let xkb = ctx.xkb().lock().unwrap();
                let active = xkb.active_layout().0 as usize;
                let names: Vec<String> = xkb
                    .layouts()
                    .map(|l| xkb.layout_name(l).to_string())
                    .collect();
                (active, names)
            })
        } else {
            (0, Vec::new())
        };

        let layouts = if !configured.is_empty() {
            configured
        } else if !xkb_names.is_empty() {
            xkb_names
        } else {
            vec!["us".to_string()]
        };
        let active_index = active_idx.min(layouts.len().saturating_sub(1));
        let active_short = layouts
            .get(active_index)
            .map(|s| {
                let code: String = s
                    .chars()
                    .filter(|c| c.is_ascii_alphabetic())
                    .take(2)
                    .collect::<String>()
                    .to_ascii_uppercase();
                if code.is_empty() {
                    "US".to_string()
                } else {
                    code
                }
            })
            .unwrap_or_else(|| "US".to_string());

        KeyboardLayoutInfo {
            layouts,
            active_index,
            active_short,
        }
    }

    pub fn switch_keyboard_layout(&mut self) -> KeyboardLayoutInfo {
        if let Some(kb) = self.seat.get_keyboard() {
            kb.with_xkb_state(self, |mut ctx| {
                ctx.cycle_next_layout();
            });
        }
        let info = self.keyboard_layout_info();
        info!(layout = %info.active_short, index = info.active_index, "switched XKB keyboard layout");
        self.notify_shell("layout_changed");
        self.notify_shell(&format!("osd layout {}", info.active_short));
        self.mark_dirty();
        info
    }

    pub fn night_light_info(&self) -> NightLightInfo {
        NightLightInfo {
            enabled: self.night_light_enabled,
            temp_k: self.night_light_temp_k,
            vrr: self.vrr_mode,
            method: self.night_light_method,
        }
    }

    pub fn set_night_light(&mut self, enabled: bool, temp_k: Option<u32>) -> NightLightInfo {
        self.night_light_enabled = enabled;
        if let Some(k) = temp_k {
            self.night_light_temp_k = k.clamp(2500, 6500);
        }
        self.night_light_dirty = true;
        self.remember_night_light();
        self.notify_shell("nightlight_changed");
        self.mark_dirty();
        self.night_light_info()
    }

    pub fn set_vrr_mode(&mut self, mode: VrrMode) -> NightLightInfo {
        self.vrr_mode = mode;
        self.vrr_dirty = true;
        self.mark_dirty();
        self.night_light_info()
    }

    pub fn window_is_fullscreen(&self, window: &Window) -> bool {
        Self::window_key(window)
            .and_then(|k| self.window_meta.get(&k))
            .map(|m| m.fullscreen_saved_ssd.is_some())
            .unwrap_or(false)
    }

    pub fn desired_vrr_for_output(&self, output_name: &str) -> bool {
        match self.vrr_mode {
            VrrMode::Off => false,
            VrrMode::Always => true,
            // Only enable adaptive sync on outputs actively displaying a true Fullscreen window
            // (prevents VRR flicker when maximizing browsers/terminals on 144Hz VA/OLED panels).
            VrrMode::OnDemand => self.space.elements().any(|w| {
                self.window_is_visible(w)
                    && self.window_is_fullscreen(w)
                    && self
                        .output_for_window(w)
                        .map(|o| o.name() == output_name)
                        .unwrap_or(false)
            }),
        }
    }

    #[cfg(test)]
    pub fn desired_vrr_enabled(&self) -> bool {
        match self.vrr_mode {
            VrrMode::Off => false,
            VrrMode::Always => true,
            VrrMode::OnDemand => self
                .space
                .elements()
                .any(|w| self.window_is_visible(w) && self.window_is_fullscreen(w)),
        }
    }

    pub fn reload_config_and_theme(&mut self) -> Result<(), String> {
        let prev_theme = self.config.theme.clone();
        let prev_wallpaper = self.config.wallpaper.clone();
        let prev_output_scales = self.config.output_scales.clone();
        let prev_input = self.config.input.clone();
        let prev_night_light = super::night_light_memory::configured(&self.config);
        let prev_vrr = self.config.vrr;
        let (overall_scale_edited, relearn_layout);

        {
            match load_vexel_config(self.config_path.as_deref(), &self.themes_dir) {
                Ok(cfg) => {
                    info!(binds = cfg.keybinds.len(), "reloaded vexel.kdl");
                    self.explicit_outputs = cfg.outputs.clone();
                    self.explicit_output_scales = cfg.output_scales.clone();
                    self.config = cfg;
                    (overall_scale_edited, relearn_layout) = self.follow_edited_output_config();
                    // Re-apply the current monitor profile on top of the new explicit
                    // values, so a reload neither forgets nor re-learns it.
                    self.merge_output_profile_into_config();
                    self.output_modes_dirty = true;
                }
                Err(err) => {
                    warn!(error = %err, "failed to reload vexel.kdl");
                    return Err(format!("config reload failed: {err}"));
                }
            }
        }
        let theme_id = self.config.theme.clone();
        self.load_theme(&theme_id)?;

        let scale_changed = overall_scale_edited || self.config.output_scales != prev_output_scales;
        if scale_changed {
            let scale = self
                .config
                .ui_scale
                .unwrap_or(self.theme.typography.ui_scale);
            self.apply_output_scale(scale);
            let overrides: Vec<(String, f32)> = self
                .config
                .output_scales
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            for (name, out_scale) in overrides {
                let _ = self.apply_single_output_scale(&name, out_scale);
            }
        } else {
            // The overall slider went away and back again: monitors with a scale of their own
            // still have the overall one.
            for (name, out_scale) in self.differing_output_scales() {
                self.apply_single_output_scale(&name, out_scale);
            }
        }

        if self.config.theme != prev_theme || self.config.wallpaper != prev_wallpaper {
            self.wallpaper_cache.clear();
            self.blurred_wallpaper_cache.clear();
        }

        self.desktop_count = self.config.desktops.clamp(1, 9).max(self.active_desktop);
        // Both can be switched without the file: only what was changed in it takes effect.
        let night_light = super::night_light_memory::configured(&self.config);
        if night_light != prev_night_light {
            (self.night_light_enabled, self.night_light_temp_k) = night_light;
            self.night_light_dirty = true;
            self.remember_night_light();
        }
        if self.config.vrr != prev_vrr {
            self.vrr_mode = self.config.vrr;
            self.vrr_dirty = true;
        }
        let loc_spec = self.config.locale.as_deref().unwrap_or("auto");
        vexel_i18n::set_locale(loc_spec);
        if self.config.input != prev_input {
            self.apply_input_config();
        }
        let places = self.output_places();
        self.relayout_outputs();
        if self.output_places() != places {
            self.follow_moved_outputs();
        }
        if relearn_layout {
            self.relearn_output_layout();
        }
        self.notify_shell("reload_config");
        self.notify_shell(&format!(
            "locale_changed {}",
            vexel_i18n::configured_locale()
        ));
        self.mark_dirty();
        Ok(())
    }

    pub fn touch_activity(&mut self) {
        let now = Instant::now();
        self.last_user_activity = now;
        self.idle_since = now;
        // Called for every input event (1 kHz mice): resetting every idle timer each
        // time is wasted work. The first event after a pause always goes through, so
        // idle clients are woken immediately.
        if self
            .last_idle_notify
            .is_none_or(|t| now.duration_since(t) >= IDLE_NOTIFY_THROTTLE)
        {
            self.last_idle_notify = Some(now);
            self.idle_notifier_state.notify_activity(&self.seat);
        }
        if self.dpms_off {
            self.dpms_off = false;
            self.dpms_dirty = true;
            self.mark_dirty();
        }
    }

    pub fn check_idle_lock(&mut self) {
        if self.is_greeter_mode() {
            return;
        }
        // The lock screen crashed: the session stays locked, but nothing could unlock it
        // any more. Start a new one (it takes the lock over, see `SessionLockHandler::lock`).
        if self
            .session_lock
            .as_ref()
            .is_some_and(|l| !l.locker_alive())
            && self
                .lock_respawned_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(5))
        {
            warn!("lock client died while the session is locked — starting a new one");
            self.lock_respawned_at = Some(Instant::now());
            self.spawn_command("vexel-lock");
        }
        let inhibited = self.has_active_idle_inhibitor();
        // Automatically power off monitors (DPMS) 30s after idle while screen is locked
        // to save ThinkPad battery and protect OLED panels.
        if self.is_screen_locked() {
            if !self.dpms_off && self.last_user_activity.elapsed() >= Duration::from_secs(30) {
                info!("screen locked and idle for 30s — powering off displays (DPMS)");
                self.dpms_off = true;
                self.dpms_dirty = true;
            }
            return;
        }
        if inhibited {
            self.last_user_activity = Instant::now();
            return;
        }
        let Some(secs) = self.config.idle_lock_secs.filter(|&s| s >= 15) else {
            return;
        };
        if self.last_user_activity.elapsed() >= std::time::Duration::from_secs(secs) {
            info!(
                idle_secs = secs,
                "idle timeout reached — launching vexel-lock"
            );
            self.last_user_activity = Instant::now();
            self.spawn_command("vexel-lock");
        }
    }

    /// Puts the machine to sleep after `idle { suspend-seconds }` without input. Only the DRM
    /// session calls this: a nested one must not send its host to sleep.
    pub fn check_idle_suspend(&mut self) {
        if !self.idle_suspend_due() {
            return;
        }
        info!(
            idle_secs = self.config.idle_suspend_secs,
            "idle timeout reached — suspending"
        );
        // The shell locks the screen on logind's PrepareForSleep, before the kernel sleeps.
        let spawned = std::thread::Builder::new()
            .name("vexel-idle-suspend".into())
            .spawn(|| {
                if let Some(what) = vexel_protocol::sys::power::idle_suspend_blocker() {
                    info!(inhibited = %what, "not suspending: a program holds an inhibitor");
                    return;
                }
                if let Err(err) = vexel_protocol::sys::power::suspend_system() {
                    warn!(error = %err, "automatic suspend failed");
                }
            });
        if let Err(err) = spawned {
            warn!(error = %err, "automatic suspend failed");
        }
    }

    /// Whether the idle time is up. Starts it anew when it is, and while a visible video
    /// keeps the session awake.
    pub(super) fn idle_suspend_due(&mut self) -> bool {
        let Some(secs) = self.config.idle_suspend_secs.filter(|&s| s >= 60) else {
            return false;
        };
        if self.is_greeter_mode() || self.idle_since.elapsed() < Duration::from_secs(secs) {
            return false;
        }
        self.idle_since = Instant::now();
        !self.has_active_idle_inhibitor()
    }
}

/// The file that says autostart already ran in login session `session`. The runtime directory
/// belongs to the user, not to the session: it outlives a quick logout and login, and any
/// other session (SSH, a console) keeps it alive for good.
fn autostart_marker(runtime_dir: &Path, session: Option<&str>) -> PathBuf {
    match session.filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric())) {
        Some(id) => runtime_dir.join(format!("vexel-autostart-{id}.done")),
        None => runtime_dir.join("vexel-autostart.done"),
    }
}

/// Systemd unit name for a launched app: `app-vexel-<name>-<pid>.scope`.
/// Only `[A-Za-z0-9:_.-]` are valid in unit names; everything else becomes `_`, and the
/// name part is capped so the unit stays far below systemd's 255-byte limit.
pub(crate) fn app_scope_unit_name(program: &str, pid: u32) -> String {
    let base = std::path::Path::new(program)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut name: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();
    if name.is_empty() || name.chars().all(|c| c == '_' || c == '.') {
        name = "app".into();
    }
    format!("app-vexel-{name}-{pid}.scope")
}

/// Moves a freshly spawned app into its own transient user scope, so systemd-oomd (and
/// `systemctl --user`) can act on a single app instead of the whole session scope.
/// Runs on a short-lived thread; failure is only logged and never affects the launch.
fn move_into_app_scope(program: &str, pid: u32) {
    let unit = app_scope_unit_name(program, pid);
    let spawned = std::thread::Builder::new()
        .name("vexel-app-scope".into())
        .spawn(move || {
            let out = Command::new("busctl")
                .args([
                    "--user",
                    "--quiet",
                    "call",
                    "org.freedesktop.systemd1",
                    "/org/freedesktop/systemd1",
                    "org.freedesktop.systemd1.Manager",
                    "StartTransientUnit",
                    "ssa(sv)a(sa(sv))",
                    &unit,
                    "fail",
                    "2",
                    "PIDs",
                    "au",
                    "1",
                    &pid.to_string(),
                    "CollectMode",
                    "s",
                    "inactive-or-failed",
                    "0",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output();
            match out {
                Ok(o) if o.status.success() => tracing::debug!(unit = %unit, "moved app into its own scope"),
                Ok(o) => tracing::debug!(
                    unit = %unit,
                    error = %String::from_utf8_lossy(&o.stderr).trim(),
                    "could not create app scope"
                ),
                Err(e) => tracing::debug!(unit = %unit, error = %e, "busctl unavailable, app stays in session scope"),
            }
        });
    if let Err(e) = spawned {
        tracing::debug!(error = %e, "could not start app scope thread");
    }
}

/// Loads the configuration: only `explicit` if given (`--config`), else the
/// built-in defaults, the system config and the user's file layered on top
/// of each other. Binds to themes that are not installed are dropped.
pub fn load_vexel_config(
    explicit: Option<&Path>,
    themes_dir: &Path,
) -> Result<VexelConfig, String> {
    let mut cfg = match explicit {
        Some(path) => {
            let cfg =
                VexelConfig::from_file(path).map_err(|e| format!("{}: {e}", path.display()))?;
            info!(path = %path.display(), "loaded vexel.kdl");
            cfg
        }
        None => {
            let layered = VexelConfig::load_layered();
            if let (Some(path), Some(err)) = (&layered.system_path, &layered.system_error) {
                warn!(path = %path.display(), error = %err, "ignoring unreadable system vexel.kdl");
            }
            if let (Some(path), Some(err)) = (&layered.user_path, &layered.user_error) {
                return Err(format!("{}: {err}", path.display()));
            }
            info!(
                system = ?layered.system_path,
                user = ?layered.user_path.as_ref().filter(|p| p.is_file()),
                "loaded layered vexel.kdl"
            );
            layered.config
        }
    };
    let dropped = cfg.retain_known_theme_binds(|id| {
        let file = if id.ends_with(".toml") {
            id.to_string()
        } else {
            format!("{id}.toml")
        };
        !id.contains('/') && themes_dir.join(file).is_file()
    });
    if !dropped.is_empty() {
        warn!(binds = ?dropped, "ignoring keybinds to themes that are not installed");
    }
    Ok(cfg)
}

#[cfg(test)]
mod app_scope_tests {
    use super::{app_scope_unit_name, autostart_marker};

    #[test]
    fn autostart_runs_once_per_login_session() {
        let dir = std::path::Path::new("/run/user/1000");
        let first = autostart_marker(dir, Some("3"));
        assert_eq!(first, autostart_marker(dir, Some("3")), "WM restarted");
        assert_ne!(first, autostart_marker(dir, Some("5")), "logged in again");
        // No session manager, or an id that is no plain name: one marker for all.
        assert_eq!(
            autostart_marker(dir, None),
            autostart_marker(dir, Some("../x"))
        );
    }

    #[test]
    fn app_scope_names_are_valid_systemd_unit_names() {
        assert_eq!(
            app_scope_unit_name("firefox", 42),
            "app-vexel-firefox-42.scope"
        );
        assert_eq!(
            app_scope_unit_name("/nix/store/abc-foo/bin/vexel-files", 7),
            "app-vexel-vexel-files-7.scope"
        );
        assert_eq!(
            app_scope_unit_name("my app (beta)", 1),
            "app-vexel-my_app__beta_-1.scope"
        );
        assert_eq!(app_scope_unit_name("", 9), "app-vexel-app-9.scope");
        assert_eq!(app_scope_unit_name("äöü", 3), "app-vexel-app-3.scope");
        let long = app_scope_unit_name(&"x".repeat(500), u32::MAX);
        assert!(long.len() < 100);
        let valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '-');
        assert!(app_scope_unit_name("we!rd$name\\x", 5).chars().all(valid));
    }
}
