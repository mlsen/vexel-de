mod arrange;
mod backend;
mod bt_agent;
mod bt_pair;
mod config_file;
mod design_b;
mod disks;
mod fields;
mod focus;
mod keyboard;
mod managed_state;
mod pages_audio;
mod pages_backup;
mod pages_bt;
mod pages_core;
mod pages_disks;
mod pages_net;
mod pages_power;
mod pages_rebuild;
mod pages_time;
mod pages_tools;
mod pages_users;
mod pages_vpn;
mod ui;
mod users;
mod vpn;
mod vpn_import;
mod waker;
mod wayland_handlers;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::{
    BindAction, FontConfig, Keybind, Modifiers as VexelMods, NightLightMethod, OutputInfo,
    SnapZone, SystemStats, Theme, VexelConfig, WindowRule,
};
use vexel_ui::{
    query_wm_locale, AxisInput, Canvas, InputKey, KeyRepeater, ModalFocus, ModalKey,
    ScrollAccumulator, ScrollbarHit, TextEngine, TextInput, TextInputEvent,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::backend::{
    bind_settings_socket, bundled_theme_choices, fallback_theme, ipc_capture_shortcuts,
    ipc_get_stats, ipc_get_theme, ipc_list_outputs, ipc_night_light_method, ipc_reload,
    ipc_reset_output_positions, ipc_set_locale, ipc_set_output_config, ipc_set_output_scale,
    ipc_set_scale, ipc_set_theme, ipc_spawn, load_active_config, read_host_info,
    settings_socket_path, try_forward_to_running_instance, AudioNetStatus, AudioWorker,
    BluetoothWorker, BtEvent, HostInfo, NetEvent, NetworkWorker, PowerEvent, PowerWorker,
    SysControlWorker, ThemeChoice, TimeEvent, TimeWorker, ToolsEvent, ToolsWorker,
};
use crate::config_file::{follow_theme_switch, ConfigFile};
use crate::design_b::DropdownId;
use crate::fields::TextField;
use crate::focus::Focus;
use crate::keyboard::KbLayout;
use crate::pages_audio::AudioPageState;
use crate::pages_backup::{BackupEvent, BackupPageState, BackupWorker};
use crate::pages_bt::BtPageState;
use crate::pages_disks::{actions_allowed, DiskForm, DiskJob};
use crate::pages_net::NetPageState;
use crate::pages_power::PowerPageState;
use crate::pages_time::TimePageState;
use crate::pages_tools::ToolsPageState;
use crate::pages_users::{UserForm, UsersPageState};
use crate::pages_vpn::VpnWorker;
use crate::ui::{
    filtered_nav_pages, Confirm, NewActionKind, SettingsHit, SettingsPage, SettingsRenderer,
    UiState, KB_ROW_H, SIDEBAR_W,
};

const BTN_LEFT: u32 = 0x110;
/// Refresh interval of the sidebar WM summary (PSS, window count).
const STATS_POLL: Duration = Duration::from_secs(10);
/// Present anyway if a frame callback has not come back after this long.
const FRAME_FALLBACK: Duration = Duration::from_millis(33);

fn parse_page_arg() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--welcome" {
            return Some("welcome".to_string());
        }
        let val = if arg == "--page" {
            args.next()
        } else {
            arg.strip_prefix("--page=").map(str::to_string)
        };
        if val.is_some() {
            return val;
        }
    }
    None
}

fn parse_initial_page(page_arg: Option<&str>) -> SettingsPage {
    page_arg
        .map(SettingsPage::from_arg)
        .unwrap_or(SettingsPage::Appearance)
}

type ManagedApplyResult =
    Result<(String, vexel_protocol::VexelManagedConfig), vexel_protocol::ManagedApplyFailure>;

struct SettingsApp {
    registry_state: RegistryState,
    #[allow(dead_code)]
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    xdg_shell: XdgShell,

    window: Window,
    pool: SlotPool,
    width: u32,
    height: u32,
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    themes: Vec<ThemeChoice>,
    config: VexelConfig,
    config_file: ConfigFile,
    unsaved: bool,
    /// The config as last loaded or saved, to tell whether changes were undone.
    saved: VexelConfig,
    page: SettingsPage,

    outputs: Vec<OutputInfo>,
    selected_output: usize,
    night_light_method: Option<NightLightMethod>,
    stats: Option<SystemStats>,
    host: HostInfo,
    audio_net: AudioNetStatus,
    sys_worker: SysControlWorker,
    net_state: NetPageState,
    vpn_worker: VpnWorker,
    net_worker: NetworkWorker,
    bt_state: BtPageState,
    bt_worker: BluetoothWorker,
    audio_state: AudioPageState,
    audio_worker: AudioWorker,
    power_state: PowerPageState,
    power_worker: PowerWorker,
    time_state: TimePageState,
    time_worker: TimeWorker,
    backup_state: BackupPageState,
    backup_worker: BackupWorker,
    tools_state: ToolsPageState,
    tools_worker: ToolsWorker,
    users_state: UsersPageState,
    /// Result of the AccountsService call running on a worker thread: status text or error.
    users_rx: Option<Receiver<Result<String, String>>>,
    /// Progress and result of the format / image write running on a worker thread.
    disk_job_rx: Option<Receiver<disks::DiskJobEvent>>,
    /// The image file picker (`vexel-files --choose`): path, `None` = cancelled.
    disk_pick_rx: Option<Receiver<Result<Option<PathBuf>, String>>>,
    managed_nix: vexel_protocol::VexelManagedConfig,
    /// State of `vexel-managed.nix` when it was last read; Apply merges only the user's
    /// changes relative to this onto the live file.
    managed_nix_base: vexel_protocol::VexelManagedConfig,
    /// What the running rebuild was started with; later edits wait for the next one.
    managed_nix_requested: vexel_protocol::VexelManagedConfig,
    managed_nix_available: bool,
    managed_nix_dirty: bool,
    managed_nix_busy: bool,
    managed_nix_rx: Option<Receiver<ManagedApplyResult>>,
    /// Output of the last failed rebuild, shown under the Apply button until dismissed.
    managed_nix_failure: Option<vexel_protocol::ManagedApplyFailure>,
    managed_nix_failure_expanded: bool,

    // Discovered installed fonts & pagination (loaded lazily on Fonts page)
    fonts_loaded: bool,
    ui_fonts: Vec<String>,
    mono_fonts: Vec<String>,
    ui_font_page: usize,
    mono_font_page: usize,

    // Keybinds editor state
    kb_scroll: usize,
    capturing_row: Option<Option<usize>>,
    /// Whether the compositor was told that a shortcut is being recorded.
    capture_announced: bool,
    new_mods: VexelMods,
    new_key: String,
    new_action_kind: NewActionKind,
    new_cmd_input: TextInput,
    /// The text field on the page that was clicked last; [`Self::focused_field`] says
    /// whether it still gets the keys.
    focused_field: Option<TextField>,
    other_layouts: Vec<KbLayout>,
    /// The control Tab goes on from, and whether it shows the ring.
    focus: Option<Focus>,
    /// Scroll this into view after the next drawing.
    reveal: Option<SettingsHit>,

    // Search, page scrolling, dropdowns, modals & async wallpaper picker
    search_input: TextInput,
    open_dropdown: Option<DropdownId>,
    dropdown_filter: TextInput,
    dropdown_scroll: f32,
    dropdown_sel: Option<usize>,
    /// Enter waits for the list that belongs to the text typed in the filter.
    accept_when_drawn: bool,
    page_scroll: f32,
    sidebar_scroll: f32,
    scroll: ScrollAccumulator,
    confirm: Option<Confirm>,
    /// The button Enter presses in the dialog for `confirm`.
    confirm_focus: ModalFocus,
    dragging_scrollbar: Option<(bool, f32)>,
    wallpaper_tx: waker::WakeSender<Option<String>>,
    wallpaper_rx: Receiver<Option<String>>,
    wallpaper_picking: bool,

    hovered: Option<SettingsHit>,
    /// Minimal hover-only physical damage rect `(x, y, w, h)` to avoid full-window
    /// SHM uploads when gliding the cursor across dense buttons (eliminates hover lag!).
    hover_damage_only: Option<(i32, i32, i32, i32)>,
    dragging_volume: bool,
    dragging_scale_slider: bool,
    dragging_night_slider: bool,
    dragging_accel_slider: bool,
    status_msg: String,
    status_until: Option<Instant>,
    /// What went wrong when saving. Shown instead of the "done" message of whatever saved.
    save_problem: Option<String>,
    /// One more disk rescan shortly after a format/write job: udiskie (or another
    /// automounter) mounts the new file system only after the job has finished.
    disk_rescan_at: Option<Instant>,
    last_poll: Instant,
    /// inotify watch on the WM appearance stamp (theme / locale changes).
    appearance: vexel_ui::AppearanceWatcher,
    frame_pending: bool,
    last_commit: Instant,

    text_engine: TextEngine,
    renderer: SettingsRenderer,
    canvas: Option<Canvas>,

    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl SettingsApp {
    fn ensure_fonts_loaded(&mut self) {
        if !self.fonts_loaded {
            let (ui, mono) = self.text_engine.list_installed_fonts();
            self.ui_fonts = ui;
            self.mono_fonts = mono;
            self.fonts_loaded = true;
        }
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.hover_damage_only = None;
    }

    fn mark_hover_dirty(&mut self, rect: Option<(i32, i32, i32, i32)>) {
        if !self.dirty || self.hover_damage_only.is_some() {
            if let Some(r) = rect {
                self.hover_damage_only = union_damage_rects(self.hover_damage_only, Some(r));
            } else {
                self.hover_damage_only = None;
            }
        }
        self.dirty = true;
    }

    /// Runs an AccountsService change off the UI thread; polkit may ask for a password.
    fn start_user_op(&mut self, op: users::UserOp) {
        if self.users_state.busy {
            return;
        }
        let done = match &op {
            users::UserOp::Create { name, .. } => {
                vexel_i18n::tf("settings.users.done_create", &[("name", name)])
            }
            users::UserOp::SetPassword { .. } => vexel_i18n::t("settings.users.done_password"),
            users::UserOp::SetRealName { .. } => vexel_i18n::t("settings.users.done_rename"),
            users::UserOp::SetAdmin { name, admin: true } => {
                vexel_i18n::tf("settings.users.done_admin", &[("name", name)])
            }
            users::UserOp::SetAdmin { name, admin: false } => {
                vexel_i18n::tf("settings.users.done_standard", &[("name", name)])
            }
            users::UserOp::Delete { .. } => vexel_i18n::t("settings.users.done_delete"),
        };
        let (tx, rx) = waker::channel();
        self.users_state.busy = true;
        self.users_state.error = None;
        self.users_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("vexel-users-op".into())
            .spawn(move || {
                let _ = tx.send(users::run_op(&op).map(|()| done));
            });
        self.mark_dirty();
    }

    /// Runs a format / image write off the UI thread; polkit may ask for a password.
    fn start_disk_job(&mut self, op: disks::DiskOp) {
        if self.tools_state.disk_dlg.busy() {
            return;
        }
        let job = DiskJob {
            phase: vexel_i18n::t("settings.disks.phase_start"),
            ..Default::default()
        };
        let cancel = job.cancel.clone();
        let (tx, rx) = waker::channel();
        self.tools_state.disk_dlg.job = Some(job);
        self.tools_state.disk_dlg.error = None;
        self.disk_job_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("vexel-disk-job".into())
            .spawn(move || {
                let res = disks::run_op(&op, &tx, &cancel);
                let _ = tx.send(disks::DiskJobEvent::Done(res));
            });
        self.mark_dirty();
    }

    fn start_image_pick(&mut self) {
        if self.tools_state.disk_dlg.picking {
            return;
        }
        self.tools_state.disk_dlg.picking = true;
        let (tx, rx) = waker::channel();
        self.disk_pick_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("vexel-disk-pick".into())
            .spawn(move || {
                let _ = tx.send(disks::pick_image());
            });
        self.mark_dirty();
    }

    /// Whether the Network page is shown and nothing on it or above it takes the keyboard.
    fn network_page_is_idle(&self) -> bool {
        self.page == SettingsPage::Network
            && !self.search_input.focused
            && self.focused_field().is_none()
            && self.open_dropdown.is_none()
            && self.confirm.is_none()
    }

    /// `poll()` timeout derived from the next real deadline; -1 (block) when idle.
    /// Wayland events, worker results (eventfd), the control socket and theme changes
    /// wake the loop through their fds.
    fn poll_timeout_ms(&self) -> i32 {
        let now = Instant::now();
        let mut next: Option<Instant> = None;
        let mut consider = |t: Instant| next = Some(next.map_or(t, |n: Instant| n.min(t)));
        if self.dirty {
            if self.frame_pending {
                // Present without the frame callback after FRAME_FALLBACK (see main loop).
                consider(self.last_commit + FRAME_FALLBACK);
            } else if self.configured {
                // Rendering failed (no buffer, ...): retry like the old idle poll did.
                // Before the first configure, that event wakes us.
                consider(now + Duration::from_millis(300));
            }
        }
        if !self.frame_pending {
            consider(self.last_poll + STATS_POLL);
            if self.page == SettingsPage::DateTime {
                // Live clock: wake right at the next second boundary.
                let sub_us = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.subsec_micros() as u64)
                    .unwrap_or(0);
                consider(now + Duration::from_micros(1_000_000 - sub_us + 1_000));
            }
        }
        if let Some(until) = self.status_until {
            consider(until);
        }
        if let Some(at) = self.disk_rescan_at {
            consider(at);
        }
        let mut ms = match next {
            // Round up so we do not wake a millisecond early and spin.
            Some(t) => t
                .saturating_duration_since(now)
                .as_micros()
                .div_ceil(1000)
                .min(i32::MAX as u128) as i32,
            None => -1,
        };
        let mut cap = |c: i32| {
            if ms < 0 || c < ms {
                ms = c;
            }
        };
        if self.key_repeater.is_active() {
            cap(self.key_repeater.poll_timeout_ms(i32::MAX));
        }
        if let Some(c) = self.appearance.max_sleep_ms() {
            cap(c);
        }
        if waker::fd().is_none() {
            // No eventfd: worker results can only be noticed by polling.
            cap(300);
        }
        ms
    }

    fn set_status(&mut self, msg: impl Into<String>) {
        self.set_status_for(msg, Duration::from_secs(4));
    }

    /// A status line that stays for `shown`: errors of long operations need more than the
    /// usual four seconds to be read.
    fn set_status_for(&mut self, msg: impl Into<String>, shown: Duration) {
        self.status_msg = msg.into();
        self.status_until = Some(Instant::now() + shown);
        self.mark_dirty();
    }

    fn refresh_wm_state(&mut self) {
        if let Some(t) = ipc_get_theme() {
            self.show_live_theme(t);
        }
        self.stats = ipc_get_stats();
        self.night_light_method = ipc_night_light_method();
        let outs = ipc_list_outputs();
        if !outs.is_empty() {
            self.outputs = outs;
            if self.selected_output >= self.outputs.len() {
                self.selected_output = 0;
            }
        }
        self.mark_dirty();
    }

    fn show_live_theme(&mut self, live: Theme) {
        follow_theme_switch(
            &self.theme.meta.id,
            &live.meta.id,
            &mut self.config,
            &mut self.saved,
        );
        self.theme = live;
    }

    fn save_and_apply(&mut self) {
        self.mark_dirty();
        let backup = match self.config_file.save(&mut self.config) {
            Ok(backup) => backup,
            Err(err) => {
                self.unsaved = true;
                self.save_problem = Some(vexel_i18n::tf(
                    "settings.status.save_failed",
                    &[("error", &err)],
                ));
                return;
            }
        };
        self.config.apply_to_theme(&mut self.theme);
        self.unsaved = false;
        self.saved = self.config.clone();
        match ipc_reload() {
            Ok(()) => {
                self.refresh_wm_state();
                self.set_status(vexel_i18n::tf(
                    "settings.status.saved_live",
                    &[("path", &self.config_file.path().display().to_string())],
                ));
            }
            Err(err) => {
                self.save_problem = Some(vexel_i18n::tf(
                    "settings.status.saved_wm_err",
                    &[("error", &err)],
                ));
            }
        }
        if let Some(copy) = backup {
            self.save_problem = Some(vexel_i18n::tf(
                "settings.status.config_backed_up",
                &[("path", &copy.display().to_string())],
            ));
        }
    }

    /// Shows what was changed in `vexel.kdl` outside of Settings. Unsaved edits stay.
    fn reread_config(&mut self) -> Result<(), String> {
        self.config_file
            .refresh([&mut self.config, &mut self.saved])?;
        self.mark_dirty();
        Ok(())
    }

    fn new_combo_display(&self) -> String {
        if self.new_key.is_empty() {
            return String::new();
        }
        Keybind {
            mods: self.new_mods,
            key: self.new_key.clone(),
            action: BindAction::Reload,
        }
        .combo_string()
    }

    fn select_page(&mut self, p: SettingsPage) {
        if self.page == SettingsPage::Backup && p != SettingsPage::Backup {
            self.backup_worker.pause();
        }
        self.page = p;
        self.page_scroll = 0.0;
        self.scroll.reset();
        self.close_dropdown();
        self.focused_field = None;
        self.focus = None;
        // What was drawn belongs to the page left behind.
        self.renderer.targets.clear();
        // The "all data will be lost" dialog is only drawn on the Disks page. Left open, it
        // would keep taking Tab/Enter unseen on the page switched to (`--page` from a second
        // instance switches pages even while the dialog is up).
        if p != SettingsPage::Disks {
            self.tools_state.disk_dlg.confirm = false;
            self.tools_state.disk_dlg.confirm_on_danger = false;
        }
        if p == SettingsPage::Users {
            self.users_state.users = users::list_users();
        }
        if p == SettingsPage::Fonts {
            self.ensure_fonts_loaded();
        } else if p == SettingsPage::Displays {
            self.refresh_wm_state();
        } else if p == SettingsPage::Audio {
            self.sys_worker.refresh();
            self.audio_state.loading = true;
            self.audio_worker.refresh();
        } else if p == SettingsPage::Network {
            self.net_state.loading = true;
            self.net_worker.refresh(false);
        } else if p == SettingsPage::Bluetooth {
            self.bt_state.loading = true;
            self.bt_worker.refresh();
        } else if p == SettingsPage::Power {
            self.power_state.loading = true;
            self.power_worker.refresh();
        } else if p == SettingsPage::DateTime {
            self.time_state.loading = true;
            self.time_worker.refresh(true);
        } else if p == SettingsPage::Apps {
            self.tools_worker.refresh_apps();
        } else if p == SettingsPage::Printers {
            self.tools_state.printers_loading = true;
            self.tools_worker.refresh_printers(false);
        } else if p == SettingsPage::Disks {
            self.tools_state.disks_loading = true;
            self.tools_worker.refresh_disks();
        } else if p == SettingsPage::Backup {
            self.backup_worker.refresh();
        }
        self.mark_dirty();
    }

    fn ensure_sidebar_index_visible(&mut self, idx: usize) {
        let step = self.renderer.sidebar_nav_step_logical.max(24.0);
        let avail = self.renderer.sidebar_nav_avail_logical.max(step);
        let item_top = idx as f32 * step;
        let item_bot = item_top + step;
        if item_top < self.sidebar_scroll {
            self.sidebar_scroll = item_top;
        } else if item_bot > self.sidebar_scroll + avail {
            self.sidebar_scroll = (item_bot - avail).max(0.0);
        }
        self.sidebar_scroll = self
            .sidebar_scroll
            .clamp(0.0, self.renderer.sidebar_max_scroll);
    }

    fn step_sidebar_page(&mut self, delta: isize, wrap: bool) {
        let pages = filtered_nav_pages(self.search_input.text());
        if pages.is_empty() {
            return;
        }
        let next_idx = match pages.iter().position(|&p| p == self.page) {
            Some(cur) => {
                if wrap {
                    ((cur as isize + delta).rem_euclid(pages.len() as isize)) as usize
                } else {
                    (cur as isize + delta).clamp(0, pages.len() as isize - 1) as usize
                }
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    pages.len() - 1
                }
            }
        };
        let target = pages[next_idx];
        self.ensure_sidebar_index_visible(next_idx);
        if target != self.page {
            self.select_page(target);
        } else {
            self.mark_dirty();
        }
    }

    fn select_sidebar_edge(&mut self, end: bool) {
        let pages = filtered_nav_pages(self.search_input.text());
        if pages.is_empty() {
            return;
        }
        let idx = if end { pages.len() - 1 } else { 0 };
        let target = pages[idx];
        self.ensure_sidebar_index_visible(idx);
        if target != self.page {
            self.select_page(target);
        } else {
            self.mark_dirty();
        }
    }

    /// Clears `unsaved` once the edits are undone (switching the theme and back).
    fn sync_unsaved(&mut self) {
        if self.unsaved && self.config_file.same_content(&self.config, &self.saved) {
            self.unsaved = false;
        }
    }

    fn request_exit(&mut self) {
        // Closing mid-write would leave a half-written drive behind.
        if self.tools_state.disk_dlg.busy() {
            self.set_status(vexel_i18n::t("settings.disks.busy_exit"));
            return;
        }
        // The rebuild writes to pipes this process holds: exiting would kill
        // `nixos-rebuild switch` with SIGPIPE wherever it happens to be.
        if self.managed_nix_busy {
            self.set_status(vexel_i18n::t("settings.system.managed_applying"));
            return;
        }
        self.sync_unsaved();
        if self.unsaved {
            self.ask(Confirm::Discard);
        } else {
            self.exit = true;
        }
    }

    fn close_dropdown(&mut self) {
        self.open_dropdown = None;
        self.dropdown_filter.clear();
        self.dropdown_filter.focused = false;
        self.dropdown_scroll = 0.0;
        self.dropdown_sel = None;
        self.accept_when_drawn = false;
        self.mark_dirty();
    }

    fn set_volume(&mut self, pct: u8) {
        self.audio_net.volume_pct = pct;
        self.audio_net.muted = false;
        let sinks = &mut self.audio_state.snapshot.sinks;
        if let Some(sink) = sinks.iter_mut().find(|s| s.is_default) {
            sink.volume_pct = pct;
            sink.muted = false;
        }
        self.sys_worker.set_volume(pct);
        self.mark_dirty();
    }

    fn set_night_light_temp(&mut self, kelvin: u32) {
        self.config.night_light_temp_k = kelvin;
        self.config.night_light_enabled = kelvin < 6500;
        self.unsaved = true;
        self.mark_dirty();
    }

    fn ask(&mut self, question: Confirm) {
        self.confirm = Some(question);
        self.confirm_focus = ModalFocus::initial(true);
        self.renderer.hovered_confirm = None;
        self.mark_dirty();
    }

    fn answer(&mut self, yes: bool) {
        match self.confirm.take() {
            Some(Confirm::Discard) if yes => self.exit = true,
            Some(Confirm::DeleteConn { uuid, .. }) if yes => {
                if self.net_state.edit_uuid.as_deref() == Some(uuid.as_str()) {
                    self.net_state.edit_uuid = None;
                }
                let form = &mut self.net_state.vpn.form;
                if form.as_ref().is_some_and(|f| f.profile.uuid == uuid) {
                    self.vpn_worker.cancel();
                    *form = None;
                }
                self.net_state.loading = true;
                self.net_worker.delete_conn(uuid);
            }
            _ => {}
        }
        self.mark_dirty();
    }

    fn handle_click(&mut self, hit: SettingsHit, px: f32) {
        self.capturing_row = None;
        self.focused_field = None;
        self.search_input.focused = false;
        if !matches!(
            hit,
            SettingsHit::ToggleDropdown(_) | SettingsHit::FocusDropdownFilter
        ) {
            self.close_dropdown();
        }

        match hit {
            SettingsHit::Nav(p) => {
                self.select_page(p);
            }
            SettingsHit::SelectTheme(idx) => {
                if let Some(choice) = self.themes.get(idx).cloned() {
                    self.config.theme = choice.id.to_string();
                    self.theme = choice.theme.clone();
                    self.unsaved = true;
                    match ipc_set_theme(choice.id) {
                        Ok(()) => {
                            if let Some(live) = ipc_get_theme() {
                                self.theme = live;
                            }
                            self.set_status(vexel_i18n::tf(
                                "settings.status.theme_live",
                                &[("name", choice.name)],
                            ));
                        }
                        Err(e) => {
                            self.set_status(vexel_i18n::tf(
                                "settings.status.theme_selected",
                                &[("name", choice.name), ("error", &e)],
                            ));
                        }
                    }
                }
            }
            SettingsHit::SetGlobalScale(pct) => {
                let scale = (pct as f32 / 100.0).clamp(0.5, 3.0);
                self.apply_global_scale(scale);
            }
            SettingsHit::ScaleStep(delta) => {
                let cur = self
                    .config
                    .ui_scale
                    .unwrap_or(self.theme.typography.ui_scale);
                let next_pct = ((cur * 100.0).round() as i32 + delta).clamp(75, 250);
                self.apply_global_scale(next_pct as f32 / 100.0);
            }
            SettingsHit::SetColorScheme(pref) => {
                self.config.color_scheme = pref;
                self.save_and_apply();
            }
            SettingsHit::SetCursorTheme(cur) => {
                self.config.cursor_theme = cur;
                self.save_and_apply();
            }
            SettingsHit::RunThemeSync => {
                let is_nested = match std::env::var("VEXEL_SESSION_BACKEND").as_deref() {
                    Ok("drm") => false,
                    Ok("winit") => true,
                    _ => std::env::var_os("DISPLAY").is_some(),
                };
                match vexel_protocol::sync_theme_with_options(
                    &self.theme,
                    self.config.color_scheme,
                    self.config.cursor_theme.as_deref(),
                    !is_nested,
                ) {
                    Ok(rep) => {
                        let host_lbl = if rep.host_applied {
                            if rep.portal_synced {
                                vexel_i18n::t("settings.status.theme_sync_active_portal")
                            } else {
                                vexel_i18n::t("settings.status.theme_sync_active_no_portal")
                            }
                        } else {
                            vexel_i18n::t("settings.status.theme_sync_nested")
                        };
                        self.set_status(vexel_i18n::tf(
                            "settings.status.theme_sync_ok",
                            &[
                                ("count", &rep.written_files.len().to_string()),
                                ("host", &host_lbl),
                            ],
                        ));
                    }
                    Err(e) => self.set_status(vexel_i18n::tf(
                        "settings.status.theme_sync_err",
                        &[("error", &e.to_string())],
                    )),
                }
            }
            SettingsHit::SetGlobalUiFont(font) => {
                self.config.fonts.ui_font = font;
                self.save_and_apply();
            }
            SettingsHit::SetGlobalMonoFont(font) => {
                self.config.fonts.mono_font = font;
                self.save_and_apply();
            }
            SettingsHit::StepGlobalUiSize(delta_tenths) => {
                if delta_tenths == 0 {
                    self.config.fonts.ui_size = None;
                } else {
                    let cur = self
                        .config
                        .fonts
                        .ui_size
                        .unwrap_or(self.theme.typography.base_size);
                    let next =
                        ((cur * 10.0).round() as i32 + delta_tenths).clamp(90, 220) as f32 / 10.0;
                    self.config.fonts.ui_size = Some(next);
                }
                self.save_and_apply();
            }
            SettingsHit::StepGlobalMonoSize(delta_tenths) => {
                if delta_tenths == 0 {
                    self.config.fonts.mono_size = None;
                } else {
                    let cur = self
                        .config
                        .fonts
                        .mono_size
                        .unwrap_or(self.theme.typography.mono_size);
                    let next =
                        ((cur * 10.0).round() as i32 + delta_tenths).clamp(80, 240) as f32 / 10.0;
                    self.config.fonts.mono_size = Some(next);
                }
                self.save_and_apply();
            }
            SettingsHit::PageUiFonts(delta) => {
                let pages = self.ui_fonts.len().div_ceil(7).max(1);
                let cur = self.ui_font_page as i32;
                self.ui_font_page = (cur + delta).rem_euclid(pages as i32) as usize;
                self.mark_dirty();
            }
            SettingsHit::PageMonoFonts(delta) => {
                let pages = self.mono_fonts.len().div_ceil(7).max(1);
                let cur = self.mono_font_page as i32;
                self.mono_font_page = (cur + delta).rem_euclid(pages as i32) as usize;
                self.mark_dirty();
            }
            SettingsHit::ResetFonts => {
                self.config.fonts = FontConfig::default();
                self.save_and_apply();
            }
            SettingsHit::SelectOutput(idx) => {
                if idx < self.outputs.len() {
                    self.selected_output = idx;
                    self.mark_dirty();
                }
            }
            SettingsHit::SetOutputScale(pct) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    if pct == 0 {
                        self.config.output_scales.remove(&out.name);
                        if let Some(ocfg) = self.config.outputs.get_mut(&out.name) {
                            ocfg.scale = None;
                        }
                        let global = self
                            .config
                            .ui_scale
                            .unwrap_or(self.theme.typography.ui_scale);
                        let _ = ipc_set_output_scale(&out.name, global);
                        self.save_and_apply();
                        self.set_status(vexel_i18n::tf(
                            "settings.status.output_auto",
                            &[("name", &out.name)],
                        ));
                    } else {
                        let sc = (pct as f32 / 100.0).clamp(0.5, 3.0);
                        self.config.output_scales.insert(out.name.clone(), sc);
                        self.config
                            .outputs
                            .entry(out.name.clone())
                            .or_default()
                            .scale = Some(sc);
                        match ipc_set_output_scale(&out.name, sc) {
                            Ok(()) => {
                                self.save_and_apply();
                                self.set_status(vexel_i18n::tf(
                                    "settings.status.output_scale_live",
                                    &[("name", &out.name), ("pct", &pct.to_string())],
                                ));
                            }
                            Err(e) => self.set_status(format!("{}: {e}", out.name)),
                        }
                    }
                }
            }
            SettingsHit::SetOutputPrimary => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    for ocfg in self.config.outputs.values_mut() {
                        ocfg.primary = false;
                    }
                    self.config
                        .outputs
                        .entry(out.name.clone())
                        .or_default()
                        .primary = true;
                    let _ = ipc_set_output_config(
                        &out.name,
                        None,
                        None,
                        None,
                        Some(true),
                        None,
                        None,
                        None,
                    );
                    self.selected_output = 0;
                    self.save_and_apply();
                    self.refresh_wm_state();
                }
            }
            SettingsHit::SetOutputTransform(tr) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    self.config
                        .outputs
                        .entry(out.name.clone())
                        .or_default()
                        .transform = tr;
                    let _ = ipc_set_output_config(
                        &out.name,
                        None,
                        None,
                        Some(tr),
                        None,
                        None,
                        None,
                        None,
                    );
                    self.save_and_apply();
                    self.refresh_wm_state();
                }
            }
            SettingsHit::SetOutputMode(w, h, hz) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    self.config
                        .outputs
                        .entry(out.name.clone())
                        .or_default()
                        // Fractional rates kept: "@60" would pick 60.00 Hz over the 59.94 Hz
                        // mode chosen here on the next reload.
                        .mode = Some(vexel_protocol::output_profiles::format_output_mode(
                        w, h, hz,
                    ));
                    let _ = ipc_set_output_config(
                        &out.name,
                        None,
                        None,
                        None,
                        None,
                        Some(w),
                        Some(h),
                        Some(hz),
                    );
                    self.save_and_apply();
                    self.refresh_wm_state();
                }
            }
            SettingsHit::PlaceOutput(dx, dy) => {
                if let Some(out) = self.outputs.get(self.selected_output).cloned() {
                    if dx == 0 && dy == 0 {
                        for ocfg in self.config.outputs.values_mut() {
                            ocfg.x = None;
                            ocfg.y = None;
                        }
                        // The compositor also remembers positions that are not in the file.
                        let _ = ipc_reset_output_positions();
                        self.save_and_apply();
                        self.refresh_wm_state();
                    } else if let Some(pos) =
                        arrange::beside_all_others(&self.outputs, self.selected_output, (dx, dy))
                    {
                        // Monitors without a position line up after the others, so moving one
                        // alone would take them along: all of them get theirs. The moved one
                        // comes last, when the others stay put.
                        let mut places: Vec<_> = self
                            .outputs
                            .iter()
                            .filter(|o| o.name != out.name)
                            .map(|o| (o.name.clone(), (o.x, o.y)))
                            .collect();
                        places.push((out.name, pos));
                        for (name, (x, y)) in places {
                            let _ = ipc_set_output_config(
                                &name,
                                Some(x),
                                Some(y),
                                None,
                                None,
                                None,
                                None,
                                None,
                            );
                            let ocfg = self.config.outputs.entry(name).or_default();
                            ocfg.x = Some(x);
                            ocfg.y = Some(y);
                        }
                        self.save_and_apply();
                        self.refresh_wm_state();
                    }
                }
            }
            SettingsHit::RefreshOutputs => {
                self.refresh_wm_state();
                self.set_status(vexel_i18n::tf(
                    "settings.status.monitors_detected",
                    &[("count", &self.outputs.len().to_string())],
                ));
            }
            SettingsHit::ToggleNightLight => {
                self.config.night_light_enabled = !self.config.night_light_enabled;
                self.save_and_apply();
            }
            SettingsHit::SetNightLightTemp(k) => {
                self.config.night_light_temp_k = k.clamp(2500, 6500);
                self.config.night_light_enabled = k < 6500;
                self.save_and_apply();
            }
            SettingsHit::SetVrrMode(mode) => {
                self.config.vrr = mode;
                self.save_and_apply();
            }
            SettingsHit::StartCaptureNew => {
                self.capturing_row = Some(None);
                self.mark_dirty();
            }
            SettingsHit::CycleNewActionKind => {
                self.new_action_kind = self.new_action_kind.next();
                self.mark_dirty();
            }
            SettingsHit::FocusField(field) => self.focus_field(field),
            SettingsHit::FieldButton(field) => self.press_field_button(field),
            SettingsHit::AddKeybind => {
                if self.new_key.is_empty() {
                    self.set_status(vexel_i18n::t("settings.status.capture_first"));
                    return;
                }
                let action = match self.new_action_kind {
                    NewActionKind::Spawn => {
                        let cmd = self.new_cmd_input.text().trim();
                        if cmd.is_empty() {
                            self.set_status(vexel_i18n::t("settings.status.enter_cmd_first"));
                            return;
                        }
                        BindAction::Spawn(cmd.to_string())
                    }
                    NewActionKind::ToggleLauncher => BindAction::ToggleLauncher,
                    NewActionKind::ToggleStartMenu => BindAction::ToggleStartMenu,
                    NewActionKind::ToggleMaximize => BindAction::ToggleMaximize,
                    NewActionKind::CloseFocused => BindAction::CloseFocused,
                    NewActionKind::SnapLeft => BindAction::Snap(SnapZone::Left),
                    NewActionKind::SnapRight => BindAction::Snap(SnapZone::Right),
                    NewActionKind::SwitchKeyboardLayout => BindAction::SwitchKeyboardLayout,
                    NewActionKind::Reload => BindAction::Reload,
                };
                let kb = Keybind {
                    mods: self.new_mods,
                    key: self.new_key.clone(),
                    action,
                };
                let lbl = kb.combo_string();
                let replaced = take_conflicting_binds(&mut self.config.keybinds, &kb, None);
                self.config.keybinds.push(kb);
                self.new_key.clear();
                self.new_mods = VexelMods::default();
                self.new_cmd_input.clear();
                self.unsaved = true;
                let mut msg = vexel_i18n::tf("settings.status.keybind_added", &[("combo", &lbl)]);
                msg.push_str(&replaced_binds_note(&replaced));
                self.set_status(msg);
            }
            SettingsHit::RecaptureRow(idx) => {
                if idx < self.config.keybinds.len() {
                    self.capturing_row = Some(Some(idx));
                    self.mark_dirty();
                }
            }
            SettingsHit::DeleteRow(idx) => {
                if idx < self.config.keybinds.len() {
                    let removed = self.config.keybinds.remove(idx);
                    self.unsaved = true;
                    self.set_status(vexel_i18n::tf(
                        "settings.status.keybind_removed",
                        &[("combo", &removed.combo_string())],
                    ));
                }
            }
            SettingsHit::VolumeSlider => {
                self.dragging_volume = true;
                if let Some(pct) = self.renderer.volume_from_px(px) {
                    self.set_volume(pct);
                }
            }
            SettingsHit::ToggleMute => {
                self.audio_net.muted = !self.audio_net.muted;
                if let Some(s) = self
                    .audio_state
                    .snapshot
                    .sinks
                    .iter_mut()
                    .find(|s| s.is_default)
                {
                    s.muted = self.audio_net.muted;
                }
                self.sys_worker.toggle_mute();
                self.audio_worker.refresh();
                self.mark_dirty();
            }
            SettingsHit::AudioRefresh => {
                self.sys_worker.refresh();
                self.audio_state.loading = true;
                self.audio_worker.refresh();
                self.mark_dirty();
            }
            SettingsHit::AudioSelectSink(name) => {
                self.audio_state.loading = true;
                self.audio_worker.select_sink(name);
                self.mark_dirty();
            }
            SettingsHit::AudioSelectSource(name) => {
                self.audio_state.loading = true;
                self.audio_worker.select_source(name);
                self.mark_dirty();
            }
            SettingsHit::AudioStepMic(delta) => {
                let cur = self
                    .audio_state
                    .snapshot
                    .default_source()
                    .map(|d| d.volume_pct as i32)
                    .unwrap_or(100);
                let next = (cur + delta).clamp(0, 100) as u8;
                if let Some(s) = self
                    .audio_state
                    .snapshot
                    .sources
                    .iter_mut()
                    .find(|s| s.is_default)
                {
                    s.volume_pct = next;
                    s.muted = false;
                }
                self.audio_worker.set_mic_vol(next);
                self.mark_dirty();
            }
            SettingsHit::AudioToggleMicMute => {
                if let Some(s) = self
                    .audio_state
                    .snapshot
                    .sources
                    .iter_mut()
                    .find(|s| s.is_default)
                {
                    s.muted = !s.muted;
                }
                self.audio_worker.toggle_mic_mute();
                self.mark_dirty();
            }
            SettingsHit::AudioStepStream(idx, delta) => {
                if let Some(st) = self
                    .audio_state
                    .snapshot
                    .streams
                    .iter_mut()
                    .find(|s| s.index == idx)
                {
                    let next = (st.volume_pct as i32 + delta).clamp(0, 100) as u8;
                    st.volume_pct = next;
                    st.muted = false;
                    self.audio_worker.set_stream_vol(idx, next);
                    self.mark_dirty();
                }
            }
            SettingsHit::AudioMuteStream(idx, mute) => {
                if let Some(st) = self
                    .audio_state
                    .snapshot
                    .streams
                    .iter_mut()
                    .find(|s| s.index == idx)
                {
                    st.muted = mute;
                    self.audio_worker.set_stream_mute(idx, mute);
                    self.mark_dirty();
                }
            }
            SettingsHit::ToggleWifi => {
                let next = !self.net_state.snapshot.wifi_enabled;
                self.audio_net.wifi_enabled = next;
                self.net_state.snapshot.wifi_enabled = next;
                self.net_state.loading = true;
                self.net_worker.set_wifi(next);
                self.mark_dirty();
            }
            SettingsHit::NetRescan => {
                self.net_state.loading = true;
                self.net_worker.refresh(true);
                self.mark_dirty();
            }
            SettingsHit::NetToggleHotspot => {
                let enable = !self.net_state.snapshot.hotspot_active;
                let ssid = format!("{}-Hotspot", self.host.hostname);
                self.net_state.hotspot_secret = None;
                let password = if enable {
                    match pages_net::generate_hotspot_password() {
                        Ok(pw) => pw,
                        Err(err) => {
                            self.set_status(err);
                            return;
                        }
                    }
                } else {
                    String::new()
                };
                if enable {
                    self.net_state.hotspot_secret = Some((ssid.clone(), password.clone()));
                }
                self.net_state.loading = true;
                self.net_worker.toggle_hotspot(enable, ssid, password);
                self.mark_dirty();
            }
            SettingsHit::NetWifiAction(idx) => {
                if let Some(ap) = self.net_state.snapshot.wifi_networks.get(idx).cloned() {
                    if ap.in_use {
                        if let Some(dev) = self.net_state.snapshot.wifi_device.clone() {
                            self.net_state.loading = true;
                            self.net_worker.disconnect_device(dev);
                            self.mark_dirty();
                        }
                    } else if ap.saved || !ap.is_secured() {
                        self.net_state.pw_ssid = None;
                        self.net_state.pw_text.clear();
                        self.net_state.loading = true;
                        self.set_status(vexel_i18n::tf(
                            "shell.quick_settings.net_connecting",
                            &[("ssid", &ap.ssid)],
                        ));
                        self.net_worker.connect_wifi(ap.ssid, None);
                    } else {
                        self.net_state.ask_password(ap.ssid, false);
                        self.focus_field(TextField::WifiPassword);
                    }
                }
            }
            SettingsHit::NetDisconnectDevice(dev) => {
                self.net_state.loading = true;
                self.net_worker.disconnect_device(dev);
                self.mark_dirty();
            }
            SettingsHit::NetVpnImport
            | SettingsHit::NetVpnEdit(_)
            | SettingsHit::NetVpnSubmit
            | SettingsHit::NetVpnCancel
            | SettingsHit::NetVpnRemember
            | SettingsHit::NetVpnAllTraffic => self.handle_vpn_hit(hit),
            SettingsHit::NetToggleConn(uuid, false) if self.net_state.is_plugin_vpn(&uuid) => {
                self.connect_vpn(uuid);
            }
            SettingsHit::NetToggleConn(uuid, active) => {
                self.net_state.loading = true;
                if active {
                    self.net_worker.deactivate_conn(uuid);
                } else {
                    self.net_worker.activate_conn(uuid);
                }
                self.mark_dirty();
            }
            SettingsHit::NetDeleteConn(uuid) => {
                let name = self.net_state.connection_name(&uuid);
                self.ask(Confirm::DeleteConn { uuid, name });
            }
            SettingsHit::NetToggleAutoconnect(uuid, en) => {
                self.net_state.loading = true;
                self.net_worker.set_autoconnect(uuid, en);
                self.mark_dirty();
            }
            SettingsHit::NetEditConn(uuid, name) => {
                self.net_state.open_ip4_editor(uuid.clone(), name);
                // It opens above the list, which may be scrolled past it.
                self.reveal = Some(SettingsHit::NetEditClose);
                self.net_worker.load_conn_ip4(uuid);
                self.mark_dirty();
            }
            SettingsHit::NetEditSetManual(manual) => {
                self.net_state.edit_manual = manual;
                self.mark_dirty();
            }
            SettingsHit::NetEditSave => {
                let uuid = self.net_state.edit_uuid.clone();
                if let Some(uuid) = uuid.filter(|_| !self.net_state.edit_loading) {
                    self.net_state.loading = true;
                    self.net_worker.save_conn_ip4(
                        uuid,
                        self.net_state.edit_manual,
                        self.net_state.edit_addr.text().to_string(),
                        self.net_state.edit_gateway.text().to_string(),
                        self.net_state.edit_dns.text().to_string(),
                    );
                    self.mark_dirty();
                }
            }
            SettingsHit::NetEditClose => {
                self.net_state.edit_uuid = None;
                self.mark_dirty();
            }
            SettingsHit::NetPwSubmit => {
                if let Some(ssid) = self.net_state.pw_ssid.take() {
                    let pw = self.net_state.pw_text.text().to_string();
                    self.net_state.pw_text.clear();
                    self.net_state.loading = true;
                    self.set_status(vexel_i18n::tf(
                        "shell.quick_settings.net_connecting",
                        &[("ssid", &ssid)],
                    ));
                    self.net_worker.connect_wifi(ssid, Some(pw));
                }
            }
            SettingsHit::NetPwCancel => {
                self.net_state.pw_ssid = None;
                self.net_state.pw_text.clear();
                self.mark_dirty();
            }
            SettingsHit::BtScan => {
                self.bt_state.loading = true;
                self.bt_worker.scan();
                self.mark_dirty();
            }
            SettingsHit::BtTogglePower => {
                let next = !self.bt_state.snapshot.powered;
                self.bt_state.snapshot.powered = next;
                self.bt_state.loading = true;
                self.bt_worker.set_power(next);
                self.mark_dirty();
            }
            SettingsHit::BtToggleDiscoverable => {
                let next = !self.bt_state.snapshot.discoverable;
                self.bt_state.snapshot.discoverable = next;
                self.bt_worker.set_discoverable(next);
                self.mark_dirty();
            }
            SettingsHit::BtToggleConnect(mac, connected) => {
                self.bt_state.loading = true;
                if connected {
                    self.bt_worker.disconnect(mac);
                } else {
                    self.bt_worker.connect(mac);
                }
                self.mark_dirty();
            }
            SettingsHit::BtPair(mac) => {
                // One pairing at a time: the card of the running one stays.
                if self.bt_state.pairing.is_none() {
                    let name = self
                        .bt_state
                        .snapshot
                        .devices
                        .iter()
                        .find(|d| d.mac == mac)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| mac.clone());
                    self.bt_state.pairing = Some(bt_pair::PairDialog::new(mac.clone(), name));
                    self.bt_worker.pair(mac);
                    self.page_scroll = 0.0;
                    self.mark_dirty();
                }
            }
            SettingsHit::BtPairAccept => {
                if let Some(dialog) = self.bt_state.pairing.as_mut() {
                    if let Some(answer) = dialog.accept() {
                        self.bt_worker.pair_answer(answer);
                    }
                    self.mark_dirty();
                }
            }
            SettingsHit::BtPairInput => {}
            SettingsHit::BtPairCancel => {
                if let Some(dialog) = self.bt_state.pairing.as_mut() {
                    dialog.cancelling = true;
                    self.bt_worker.pair_cancel();
                    self.mark_dirty();
                }
            }
            SettingsHit::BtTrust(mac, trusted) => {
                self.bt_worker.trust(mac, trusted);
                self.mark_dirty();
            }
            SettingsHit::BtRemove(mac) => {
                self.bt_state.loading = true;
                self.bt_worker.remove(mac);
                self.mark_dirty();
            }
            SettingsHit::PowerRefresh => {
                self.power_state.loading = true;
                self.power_worker.refresh();
                self.mark_dirty();
            }
            SettingsHit::PowerSetProfile(prof) => {
                self.power_state.snapshot.active_profile = Some(prof);
                self.power_worker.set_profile(prof);
                self.mark_dirty();
            }
            SettingsHit::PowerSetChargeLimit(bat, pct) => {
                self.power_state.loading = true;
                self.power_worker.set_charge_limit(bat, pct);
                self.mark_dirty();
            }
            SettingsHit::PowerSuspendNow => {
                self.power_worker.suspend_now();
            }
            SettingsHit::SetIdleSuspend(secs) => {
                self.config.idle_suspend_secs = if secs > 0 { Some(secs) } else { None };
                self.save_and_apply();
            }
            SettingsHit::BackupPickDrive(idx) => {
                if let Some(drive) = self.backup_state.snap.drives.get(idx) {
                    let path = drive.display().to_string();
                    self.backup_state.target.set(path);
                    self.backup_state.error = None;
                    self.focus_field(TextField::BackupPassword);
                }
            }
            SettingsHit::BackupSetUp => {
                if let Some((target, password)) = self.backup_state.submit() {
                    self.backup_worker.set_up(target, password);
                }
                self.mark_dirty();
            }
            SettingsHit::BackupChangeTarget => {
                self.backup_state.open_form();
                self.backup_worker.refresh();
                self.mark_dirty();
            }
            SettingsHit::BackupCancel => {
                self.backup_state.close_form();
                self.mark_dirty();
            }
            SettingsHit::BackupRun => {
                self.backup_state.snap.progress = Some(Default::default());
                self.backup_worker.run();
                self.mark_dirty();
            }
            SettingsHit::BackupBrowse => {
                self.set_status(vexel_i18n::t("settings.backup.opening"));
                self.backup_worker.browse();
            }
            SettingsHit::BackupToggle => {
                if let Ok(config) = &mut self.backup_state.snap.config {
                    config.enabled = !config.enabled;
                    self.backup_worker.schedule(config.enabled, config.interval);
                }
                self.mark_dirty();
            }
            SettingsHit::BackupInterval(interval) => {
                if let Ok(config) = &mut self.backup_state.snap.config {
                    config.interval = interval;
                    self.backup_worker.schedule(config.enabled, config.interval);
                }
                self.mark_dirty();
            }
            SettingsHit::TimeRefresh => {
                self.time_state.loading = true;
                self.time_worker.refresh(false);
                self.mark_dirty();
            }
            SettingsHit::TimeToggleNtp => {
                if pages_time::ntp_unavailable(&self.time_state.snapshot) {
                    self.set_status(vexel_i18n::t("settings.time.ntp_unavailable"));
                    self.mark_dirty();
                    return;
                }
                let next = !self.time_state.snapshot.ntp_enabled;
                self.time_state.loading = true;
                self.time_worker.set_ntp(next);
                self.mark_dirty();
            }
            SettingsHit::TimeSetNtpServer => {
                let val = self.time_state.ntp_server_input.text().trim().to_string();
                self.time_state.loading = true;
                self.time_worker.set_ntp_servers(val);
                self.mark_dirty();
            }
            SettingsHit::TimeSetTimezone(tz) => {
                self.time_state.loading = true;
                self.time_worker.set_timezone(tz);
                self.mark_dirty();
            }
            SettingsHit::TimeSetManual => {
                let val = self.time_state.manual_input.text().trim().to_string();
                if !val.is_empty() {
                    self.time_state.loading = true;
                    self.time_worker.set_manual_time(val);
                    self.mark_dirty();
                }
            }
            SettingsHit::AppsRefresh => {
                self.tools_worker.refresh_apps();
            }
            SettingsHit::SetDefaultApp(slot_idx, desktop_id) => {
                if let Some(slot) = self.tools_state.default_apps.get_mut(slot_idx) {
                    slot.current = desktop_id.clone();
                    let mimes = slot.apply_mimes.clone();
                    self.tools_worker.set_default_app(desktop_id, mimes);
                    self.mark_dirty();
                }
            }
            SettingsHit::UsersOpen(form) => {
                if !self.users_state.busy {
                    self.users_state.users = users::list_users();
                    self.users_state.open(form);
                    if let Some(&first) = self.users_state.fields().first() {
                        self.focus_field(TextField::User(first));
                    }
                    self.mark_dirty();
                }
            }
            SettingsHit::UsersToggleNewAdmin => {
                self.users_state.new_admin = !self.users_state.new_admin;
                self.mark_dirty();
            }
            SettingsHit::UsersToggleRemoveFiles => {
                self.users_state.remove_files = !self.users_state.remove_files;
                self.mark_dirty();
            }
            SettingsHit::UsersCancel => {
                if !self.users_state.busy {
                    self.users_state.close();
                    self.mark_dirty();
                }
            }
            SettingsHit::UsersSubmit => match self.users_state.build_op() {
                Ok(op) => self.start_user_op(op),
                Err(err) => {
                    self.users_state.error = Some(err);
                    self.mark_dirty();
                }
            },
            SettingsHit::UsersSetAdmin(name, admin) => {
                self.start_user_op(users::UserOp::SetAdmin { name, admin });
            }
            SettingsHit::AutostartAdd => {
                let cmd = self.tools_state.autostart_input.text().trim().to_string();
                if !cmd.is_empty() && !self.config.autostart.iter().any(|c| c == &cmd) {
                    self.config.autostart.push(cmd);
                    self.tools_state.autostart_input.clear();
                    self.save_and_apply();
                }
            }
            SettingsHit::AutostartRemove(idx) => {
                if idx < self.config.autostart.len() {
                    self.config.autostart.remove(idx);
                    self.save_and_apply();
                }
            }
            SettingsHit::PrintersRefresh => {
                self.tools_state.printers_loading = true;
                self.tools_worker.refresh_printers(false);
                self.mark_dirty();
            }
            SettingsHit::PrintersDiscover => {
                self.tools_state.printers_loading = true;
                self.tools_worker.refresh_printers(true);
                self.mark_dirty();
            }
            SettingsHit::PrinterSetDefault(name) => {
                self.tools_worker.set_default_printer(name);
            }
            SettingsHit::PrinterTestPage(name) => {
                self.tools_worker.print_test_page(name);
            }
            SettingsHit::PrinterCancelJob(id) => {
                self.tools_worker.cancel_job(id);
            }
            SettingsHit::PrinterAddUri(uri) => {
                self.tools_state.printers_loading = true;
                self.tools_worker.add_printer_uri(uri);
                self.mark_dirty();
            }
            SettingsHit::DisksRefresh => {
                self.tools_state.disks_loading = true;
                self.tools_worker.refresh_disks();
                self.mark_dirty();
            }
            SettingsHit::DiskToggleMount(path, mounted) => {
                self.tools_state.disks_loading = true;
                if mounted {
                    self.tools_worker.unmount_part(path);
                } else {
                    self.tools_worker.mount_part(path);
                }
                self.mark_dirty();
            }
            SettingsHit::DiskEject(path) => {
                self.tools_state.disks_loading = true;
                self.tools_worker.eject_disk(path);
                self.mark_dirty();
            }
            SettingsHit::DiskOpenFormat(disk, part) => {
                let dlg = &mut self.tools_state.disk_dlg;
                if !dlg.busy() {
                    if let Some(dev) = self
                        .tools_state
                        .disks
                        .devices
                        .iter()
                        .find(|d| d.path == disk)
                    {
                        if actions_allowed(dev) {
                            dlg.open(
                                DiskForm::Format { disk, part },
                                dev,
                                &self.tools_state.fs_support,
                            );
                        }
                    }
                    self.mark_dirty();
                }
            }
            SettingsHit::DiskOpenWrite(disk) => {
                let dlg = &mut self.tools_state.disk_dlg;
                if !dlg.busy() {
                    if let Some(dev) = self
                        .tools_state
                        .disks
                        .devices
                        .iter()
                        .find(|d| d.path == disk)
                    {
                        if actions_allowed(dev) {
                            dlg.open(DiskForm::Write { disk }, dev, &self.tools_state.fs_support);
                            self.start_image_pick();
                        }
                    }
                    self.mark_dirty();
                }
            }
            SettingsHit::DiskSetFs(fs) => {
                let dlg = &mut self.tools_state.disk_dlg;
                let missing = self
                    .tools_state
                    .fs_support
                    .iter()
                    .any(|(f, m)| *f == fs && m.is_some());
                if !missing && !dlg.busy() {
                    dlg.fs = fs;
                    dlg.error = None;
                    self.mark_dirty();
                }
            }
            SettingsHit::DiskToggleErase => {
                let dlg = &mut self.tools_state.disk_dlg;
                dlg.erase = !dlg.erase;
                self.mark_dirty();
            }
            SettingsHit::DiskPickImage => self.start_image_pick(),
            SettingsHit::DiskFormCancel => {
                if !self.tools_state.disk_dlg.busy() {
                    self.tools_state.disk_dlg.close();
                    self.mark_dirty();
                }
            }
            SettingsHit::DiskFormNext => {
                let dlg = &self.tools_state.disk_dlg;
                if !dlg.busy() {
                    match dlg.build_op(&self.tools_state.disks) {
                        Ok(_) => {
                            let dlg = &mut self.tools_state.disk_dlg;
                            dlg.error = None;
                            dlg.confirm = true;
                            dlg.confirm_on_danger = false;
                        }
                        Err(err) => self.tools_state.disk_dlg.error = Some(err),
                    }
                    self.mark_dirty();
                }
            }
            SettingsHit::DiskConfirm => {
                self.tools_state.disk_dlg.confirm = false;
                // Built again from the current listing; it refuses system disks.
                match self.tools_state.disk_dlg.build_op(&self.tools_state.disks) {
                    Ok(op) => self.start_disk_job(op),
                    Err(err) => self.tools_state.disk_dlg.error = Some(err),
                }
                self.mark_dirty();
            }
            SettingsHit::DiskConfirmCancel => {
                self.tools_state.disk_dlg.confirm = false;
                self.mark_dirty();
            }
            SettingsHit::DiskJobCancel => {
                if let Some(job) = self.tools_state.disk_dlg.job.as_mut() {
                    job.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                    job.cancelling = true;
                    self.mark_dirty();
                }
            }
            SettingsHit::DiskModalScrim => {}
            SettingsHit::RefreshAudioNet => {
                self.sys_worker.refresh();
                self.set_status(vexel_i18n::t("settings.status.audio_net_refreshed"));
            }
            SettingsHit::OpenTaskMgr => {
                ipc_spawn("vexel-taskmgr");
            }
            SettingsHit::PickWallpaper => {
                if !self.wallpaper_picking {
                    self.wallpaper_picking = true;
                    let tx = self.wallpaper_tx.clone();
                    let title = vexel_i18n::t("ux.settings_pick_wallpaper");
                    let filter = vexel_i18n::t("ux.settings_images_filter");
                    let _ = std::thread::Builder::new()
                        .name("vexel-wallpaper-pick".into())
                        .spawn(move || {
                            let res = pick_wallpaper_dialog(&title, &filter);
                            let _ = tx.send(res);
                        });
                }
            }
            SettingsHit::ClearWallpaper => {
                self.config.wallpaper = None;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.wallpaper_default"));
            }
            SettingsHit::SetLocale(spec) => {
                let is_auto = spec.is_empty() || spec.eq_ignore_ascii_case("auto");
                self.config.locale = if is_auto { None } else { Some(spec.clone()) };
                let active = vexel_i18n::set_locale(&spec);
                self.window
                    .set_title(vexel_i18n::t("settings.window_title"));
                let _ = ipc_set_locale(if is_auto { "auto" } else { &spec });
                self.save_and_apply();
                let meta = vexel_i18n::current_meta();
                let lbl = if is_auto {
                    vexel_i18n::t("common.auto")
                } else {
                    meta.name
                };
                self.set_status(vexel_i18n::tf(
                    "settings.status.locale_set",
                    &[("label", &lbl), ("code", &active)],
                ));
            }
            SettingsHit::SetIdleLock(secs) => {
                self.config.idle_lock_secs = if secs > 0 { Some(secs) } else { None };
                self.save_and_apply();
                if secs == 0 {
                    self.set_status(vexel_i18n::t("settings.status.idle_lock_off"));
                } else {
                    self.set_status(vexel_i18n::tf(
                        "settings.status.idle_lock_min",
                        &[("mins", &(secs / 60).to_string())],
                    ));
                }
            }
            SettingsHit::ToggleUpdatesEnabled => {
                self.config.updates.enabled = !self.config.updates.enabled;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::ToggleUpdatesSystem => {
                self.config.updates.check_system = !self.config.updates.check_system;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::ToggleUpdatesProfile => {
                self.config.updates.check_profile = !self.config.updates.check_profile;
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::SetUpdateInterval(hours) => {
                self.config.updates.interval_hours = hours.clamp(1, 720);
                self.save_and_apply();
                self.set_status(vexel_i18n::t("settings.status.updates_saved"));
            }
            SettingsHit::RunUpdateCheckNow => {
                let _ = std::process::Command::new("vexel-store")
                    .args(["--check-updates", "--notify", "--force"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn();
                self.set_status(vexel_i18n::t("settings.status.updates_checking"));
            }
            SettingsHit::SetKbLayout(KbLayout { layout, variant }) => {
                // The layout left behind stays on offer, whatever it is.
                keyboard::remember(
                    &mut self.other_layouts,
                    KbLayout::of(&self.config.input.keyboard),
                );
                self.config.input.keyboard.layout = layout.clone();
                self.config.input.keyboard.variant = variant.clone();
                self.save_and_apply();
                if variant.is_empty() {
                    self.set_status(vexel_i18n::tf(
                        "settings.status.kb_layout_set",
                        &[("layout", &layout)],
                    ));
                } else {
                    self.set_status(vexel_i18n::tf(
                        "settings.status.kb_layout_variant_set",
                        &[("layout", &layout), ("variant", &variant)],
                    ));
                }
            }
            SettingsHit::ToggleCapsEscape => {
                let mut opts: Vec<String> = self
                    .config
                    .input
                    .keyboard
                    .options
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if let Some(pos) = opts.iter().position(|o| o == "caps:escape") {
                    opts.remove(pos);
                    self.config.input.keyboard.options = opts.join(",");
                    self.save_and_apply();
                    self.set_status(vexel_i18n::t("settings.status.caps_escape_off"));
                } else {
                    opts.push("caps:escape".to_string());
                    self.config.input.keyboard.options = opts.join(",");
                    self.save_and_apply();
                    self.set_status(vexel_i18n::t("settings.status.caps_escape_on"));
                }
            }
            SettingsHit::StepRepeatDelay(delta) => {
                let next = (self.config.input.keyboard.repeat_delay + delta).clamp(100, 1000);
                self.config.input.keyboard.repeat_delay = next;
                self.save_and_apply();
            }
            SettingsHit::StepRepeatRate(delta) => {
                let next = (self.config.input.keyboard.repeat_rate + delta).clamp(5, 100);
                self.config.input.keyboard.repeat_rate = next;
                self.save_and_apply();
            }
            SettingsHit::ToggleTapToClick => {
                self.config.input.pointer.tap_to_click = !self.config.input.pointer.tap_to_click;
                self.save_and_apply();
            }
            SettingsHit::ToggleNaturalScroll => {
                self.config.input.pointer.natural_scroll =
                    !self.config.input.pointer.natural_scroll;
                self.save_and_apply();
            }
            SettingsHit::ToggleFlatAccel => {
                self.config.input.pointer.flat_accel = !self.config.input.pointer.flat_accel;
                self.save_and_apply();
            }
            SettingsHit::StepAccelSpeed(delta_hundredths) => {
                if delta_hundredths == 0 {
                    self.config.input.pointer.accel_speed = 0.0;
                } else {
                    let next = ((self.config.input.pointer.accel_speed * 100.0).round() as i32
                        + delta_hundredths)
                        .clamp(-100, 100) as f64
                        / 100.0;
                    self.config.input.pointer.accel_speed = next;
                }
                self.save_and_apply();
            }
            SettingsHit::ToggleFocusFollowsMouse => {
                self.config.focus_follows_mouse = !self.config.focus_follows_mouse;
                self.save_and_apply();
            }
            SettingsHit::SetDesktopCount(cnt) => {
                self.config.desktops = cnt.clamp(1, 9);
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarTelemetry => {
                self.config.taskbar.show_telemetry = !self.config.taskbar.show_telemetry;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarDesktops => {
                self.config.taskbar.show_desktops = !self.config.taskbar.show_desktops;
                self.save_and_apply();
            }
            SettingsHit::SetTaskbarKbLayout(mode) => {
                self.config.taskbar.show_keyboard_layout = mode;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarSearch => {
                self.config.taskbar.show_search = !self.config.taskbar.show_search;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarDate => {
                self.config.taskbar.show_date = !self.config.taskbar.show_date;
                self.save_and_apply();
            }
            SettingsHit::ToggleTaskbarSliver => {
                self.config.taskbar.show_desktop_sliver = !self.config.taskbar.show_desktop_sliver;
                self.save_and_apply();
            }
            SettingsHit::AddPresetRule(pid) => {
                let rule = match pid {
                    0 => WindowRule {
                        app_id: Some("pavucontrol".into()),
                        floating: Some(true),
                        center: Some(true),
                        width: Some(820),
                        height: Some(540),
                        ..Default::default()
                    },
                    1 => WindowRule {
                        app_id: Some("vexel-taskmgr".into()),
                        desktop: Some(2),
                        ..Default::default()
                    },
                    _ => WindowRule {
                        app_id: Some("vexel-clip".into()),
                        floating: Some(true),
                        center: Some(true),
                        sticky: Some(true),
                        ..Default::default()
                    },
                };
                self.config.window_rules.push(rule);
                self.save_and_apply();
            }
            SettingsHit::DeleteWindowRule(idx) => {
                if idx < self.config.window_rules.len() {
                    self.config.window_rules.remove(idx);
                    self.save_and_apply();
                }
            }
            SettingsHit::ReloadWm => match ipc_reload() {
                Ok(()) => {
                    vexel_i18n::reload();
                    self.window
                        .set_title(vexel_i18n::t("settings.window_title"));
                    let reread = self.reread_config();
                    self.refresh_wm_state();
                    match reread {
                        Ok(()) => self.set_status(vexel_i18n::t("settings.status.wm_reloaded")),
                        Err(e) => self.set_status(vexel_i18n::tf(
                            "settings.status.reload_failed",
                            &[("error", &e)],
                        )),
                    }
                }
                Err(e) => self.set_status(vexel_i18n::tf(
                    "settings.status.reload_failed",
                    &[("error", &e)],
                )),
            },
            SettingsHit::ToggleManagedThemeSync => {
                if self.managed_nix.theme.as_deref() == Some(self.config.theme.as_str()) {
                    self.managed_nix.theme = None;
                } else {
                    self.managed_nix.theme = Some(self.config.theme.clone());
                }
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedDev => {
                let next = !managed_state::effective(
                    self.managed_nix.profile_dev,
                    managed_state::ManagedSwitch::Dev,
                );
                self.managed_nix.profile_dev = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedGaming => {
                let next = !managed_state::effective(
                    self.managed_nix.profile_gaming,
                    managed_state::ManagedSwitch::Gaming,
                );
                self.managed_nix.profile_gaming = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedFlatpak => {
                let next = !managed_state::effective(
                    self.managed_nix.flatpak,
                    managed_state::ManagedSwitch::Flatpak,
                );
                self.managed_nix.flatpak = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedSnapshots => {
                let next = !managed_state::effective(
                    self.managed_nix.snapshots,
                    managed_state::ManagedSwitch::Snapshots,
                );
                self.managed_nix.snapshots = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedTpm2 => {
                let next = !managed_state::effective(
                    self.managed_nix.tpm2,
                    managed_state::ManagedSwitch::Tpm2,
                );
                self.managed_nix.tpm2 = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedSecureBoot => {
                let next = !self.managed_nix.secure_boot.unwrap_or(false);
                self.managed_nix.secure_boot = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedHibernation => {
                let next = !managed_state::effective(
                    self.managed_nix.hibernation,
                    managed_state::ManagedSwitch::Hibernation,
                );
                self.managed_nix.hibernation = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedFingerprint => {
                let next = !managed_state::effective(
                    self.managed_nix.fingerprint,
                    managed_state::ManagedSwitch::Fingerprint,
                );
                self.managed_nix.fingerprint = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedOcr => {
                let next = !managed_state::effective(
                    self.managed_nix.ocr,
                    managed_state::ManagedSwitch::Ocr,
                );
                self.managed_nix.ocr = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedScreenRec => {
                let next = !managed_state::effective(
                    self.managed_nix.screen_recording,
                    managed_state::ManagedSwitch::ScreenRec,
                );
                self.managed_nix.screen_recording = Some(next);
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::SetManagedKernel(kernel) => {
                self.managed_nix.kernel = kernel;
                self.open_dropdown = None;
                self.managed_nix_dirty = true;
                self.mark_dirty();
            }
            SettingsHit::ToggleManagedService(id) => {
                if let Some(svc) = vexel_protocol::managed_service(id) {
                    let on = self
                        .managed_nix
                        .services
                        .get(id)
                        .copied()
                        .unwrap_or_else(|| vexel_protocol::managed_service_active_in_system(svc));
                    self.managed_nix.services.insert(id.to_string(), !on);
                    self.managed_nix_dirty = true;
                    self.mark_dirty();
                }
            }
            SettingsHit::ApplyManagedNix => {
                if self.managed_nix_available && !self.managed_nix_busy {
                    let base = self.managed_nix_base.clone();
                    let cfg = self.managed_nix.clone();
                    self.managed_nix_requested = cfg.clone();
                    let (tx, rx) = waker::channel();
                    self.managed_nix_busy = true;
                    self.managed_nix_rx = Some(rx);
                    self.managed_nix_failure = None;
                    self.managed_nix_failure_expanded = false;
                    self.set_status(vexel_i18n::t("settings.system.managed_applying"));
                    let _ = std::thread::Builder::new()
                        .name("vexel-managed-apply".into())
                        .spawn(move || {
                            let res = vexel_protocol::apply_managed_nix_detailed(&base, &cfg, true);
                            let _ = tx.send(res);
                        });
                    self.mark_dirty();
                }
            }
            SettingsHit::ToggleRebuildLog => {
                self.managed_nix_failure_expanded = !self.managed_nix_failure_expanded;
                self.mark_dirty();
            }
            SettingsHit::CopyRebuildLog => {
                if let Some(failure) = &self.managed_nix_failure {
                    let copied =
                        vexel_ui::widgets::write_clipboard_text(&rebuild_log_text(failure));
                    self.set_status(vexel_i18n::t(if copied {
                        "settings.system.rebuild_copied"
                    } else {
                        "settings.system.rebuild_copy_failed"
                    }));
                }
            }
            SettingsHit::DismissRebuildLog => {
                self.managed_nix_failure = None;
                self.managed_nix_failure_expanded = false;
                self.mark_dirty();
            }
            SettingsHit::EnrollTpm2 => {
                ipc_spawn(&tpm2_enroll_command(&vexel_i18n::t("common.close")));
            }
            SettingsHit::DismissWelcome => {
                if let Err(err) = vexel_protocol::mark_welcome_done() {
                    warn!(%err, "failed to write welcome marker");
                }
                // Persist the theme picked on the welcome page; stay open if saving failed so
                // the error in the status line is visible.
                if self.unsaved {
                    self.save_and_apply();
                }
                // Not while a rebuild or a disk write runs, like any other way to close.
                if !self.unsaved {
                    self.request_exit();
                }
            }
            SettingsHit::LaunchStore => {
                ipc_spawn("vexel-store");
            }
            SettingsHit::OpenConfigDir => {
                let dir = self
                    .config_file
                    .path()
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ".".to_string());
                let _ = std::fs::create_dir_all(&dir);
                ipc_spawn(&format!("vexel-files {dir}"));
            }
            SettingsHit::ResetDefaults => {
                // Edits made by hand meanwhile are reset like everything else.
                if let Err(err) = self.reread_config() {
                    warn!(%err, "resetting without the current vexel.kdl");
                }
                self.config = self.config_file.base().clone();
                self.unsaved = true;
                self.set_status(vexel_i18n::t("settings.status.defaults_loaded"));
            }
            SettingsHit::SaveAndApply => {
                self.save_and_apply();
            }
            SettingsHit::ToggleDropdown(id) => {
                let reopen = self.open_dropdown != Some(id);
                self.close_dropdown();
                if reopen {
                    self.open_dropdown = Some(id);
                    self.dropdown_filter.focused = true;
                }
            }
            SettingsHit::CloseDropdown => self.close_dropdown(),
            SettingsHit::FocusDropdownFilter => {
                self.dropdown_filter.focused = true;
                self.mark_dirty();
            }
            SettingsHit::ScaleSlider => {
                self.dragging_scale_slider = true;
                if let Some(pct) = self.renderer.scale_pct_from_px(px) {
                    self.apply_global_scale(pct as f32 / 100.0);
                }
            }
            SettingsHit::NightLightSlider => {
                self.dragging_night_slider = true;
                if let Some(k) = self.renderer.night_temp_from_px(px) {
                    self.set_night_light_temp(k);
                }
            }
            SettingsHit::AccelSlider => {
                self.dragging_accel_slider = true;
                if let Some(val) = self.renderer.accel_from_px(px) {
                    self.config.input.pointer.accel_speed = val as f64 / 100.0;
                    self.unsaved = true;
                    self.mark_dirty();
                }
            }
            SettingsHit::SetNewActionKind(kind) => {
                self.new_action_kind = kind;
                self.mark_dirty();
            }
        }
    }

    fn apply_global_scale(&mut self, scale: f32) {
        self.config.ui_scale = Some(scale);
        self.theme.typography.ui_scale = scale;
        self.unsaved = true;
        let pct = format!("{:.0}", scale * 100.0);
        match ipc_set_scale(scale) {
            Ok(()) => {
                self.refresh_wm_state();
                self.set_status(vexel_i18n::tf(
                    "settings.status.scale_live",
                    &[("pct", &pct)],
                ));
            }
            Err(e) => self.set_status(vexel_i18n::tf(
                "settings.status.scale_staged",
                &[("pct", &pct), ("error", &e)],
            )),
        }
    }

    fn render(&mut self, qh: &QueueHandle<Self>) {
        if !self.configured || self.width < 16 || self.height < 16 {
            return;
        }
        self.sync_unsaved();

        let (phys_w, phys_h) = self.scale.buffer_size(self.width, self.height);
        let scale = self.scale.factor() as f32;

        let new_combo = self.new_combo_display();
        let focused_field = self.focused_field();

        let need_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.canvas = Canvas::new(phys_w, phys_h);
            self.hover_damage_only = None;
        }
        let Some(canvas) = self.canvas.as_mut() else {
            return;
        };

        let status_now = if self
            .status_until
            .map(|t| Instant::now() < t)
            .unwrap_or(false)
        {
            self.status_msg.as_str()
        } else {
            ""
        };

        let search_query = self.search_input.text().to_string();
        let ui_state = UiState {
            theme: &self.theme,
            themes: &self.themes,
            config: &self.config,
            config_path: self.config_file.path(),
            unsaved: self.unsaved,
            page: self.page,
            outputs: &self.outputs,
            selected_output: self.selected_output,
            night_light_method: self.night_light_method,
            stats: self.stats.as_ref(),
            host: &self.host,
            audio_net: &self.audio_net,
            net: &self.net_state,
            bt: &self.bt_state,
            audio: &self.audio_state,
            power: &self.power_state,
            time: &self.time_state,
            tools: &self.tools_state,
            users: &self.users_state,
            backup: &self.backup_state,
            managed_nix: &self.managed_nix,
            managed_nix_available: self.managed_nix_available,
            managed_nix_dirty: self.managed_nix_dirty,
            managed_nix_busy: self.managed_nix_busy,
            managed_nix_failure: self.managed_nix_failure.as_ref(),
            managed_nix_failure_expanded: self.managed_nix_failure_expanded,
            ui_fonts: &self.ui_fonts,
            mono_fonts: &self.mono_fonts,
            ui_font_page: self.ui_font_page,
            mono_font_page: self.mono_font_page,
            kb_scroll: self.kb_scroll,
            capturing_row: self.capturing_row,
            new_combo_label: &new_combo,
            new_action_kind: self.new_action_kind,
            focused_field,
            focus: self.focus.as_ref(),
            dropdown_sel: self.dropdown_sel,
            other_layouts: &self.other_layouts,
            page_scroll: self.page_scroll,
            sidebar_scroll: self.sidebar_scroll,
            open_dropdown: self.open_dropdown,
            dropdown_scroll: self.dropdown_scroll,
            confirm: self.confirm.as_ref().map(|c| (c, self.confirm_focus)),
            dragging_scrollbar: self.dragging_scrollbar.is_some(),
            search_query: &search_query,
            hovered: self.hovered.as_ref(),
            status_msg: status_now,
        };

        self.renderer.render(
            canvas,
            &mut self.text_engine,
            scale,
            &ui_state,
            &mut self.search_input,
            &mut self.new_cmd_input,
            &mut self.dropdown_filter,
        );
        self.renderer.refresh_focus(&mut self.focus);
        let mut again = false;
        // Drawing tells where things are; if the wanted one is out of view, draw again.
        if let Some(hit) = self.reveal.take() {
            if let Some(offset) = self.renderer.scroll_to_show(&hit, self.page_scroll) {
                self.page_scroll = offset;
                again = true;
            }
        }

        let stride = (phys_w * 4) as i32;
        let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) else {
            warn!("failed to allocate shm buffer for vexel-settings");
            return;
        };

        canvas.write_wl_shm_argb8888(shm_slice);

        let surf = self.window.wl_surface();
        self.scale.apply(surf, self.width, self.height);
        let _ = buffer.attach_to(surf);
        if let Some((dx, dy, dw, dh)) = self.hover_damage_only.take() {
            let cx = dx.clamp(0, phys_w as i32);
            let cy = dy.clamp(0, phys_h as i32);
            let cw = dw.min((phys_w as i32 - cx).max(1));
            let ch = dh.min((phys_h as i32 - cy).max(1));
            surf.damage_buffer(cx, cy, cw, ch);
        } else {
            surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
        }
        surf.frame(qh, surf.clone());
        self.frame_pending = true;
        self.last_commit = Instant::now();
        surf.commit();
        self.dirty = again;
    }
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    let page_arg = parse_page_arg();
    if try_forward_to_running_instance(page_arg.as_deref()) {
        return;
    }
    let initial_page = parse_initial_page(page_arg.as_deref());
    let ctl_listener: Option<UnixListener> = bind_settings_socket();

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to connect to Wayland display: {e}");
            std::process::exit(1);
        }
    };

    let (globals, mut event_queue) =
        registry_queue_init(&conn).expect("failed to init wayland registry");
    let qh = event_queue.handle();

    let compositor_state =
        CompositorState::bind(&globals, &qh).expect("wl_compositor not available");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_shell not available");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm not available");
    let pool = SlotPool::new(1080 * 680 * 4 * 4, &shm).expect("failed to create shm pool");

    let surface = compositor_state.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&surface, &qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(vexel_i18n::t("settings.window_title"));
    window.set_app_id("vexel-settings");
    window.set_min_size(Some((760, 500)));
    window.commit();

    let theme = ipc_get_theme().unwrap_or_else(fallback_theme);
    let (mut config, config_base, config_path, config_load_error) = load_active_config();
    let (initial_status_msg, initial_status_until) = if let Some(ref err) = config_load_error {
        (
            vexel_i18n::tf("settings.status.config_unreadable", &[("error", err)]),
            Some(Instant::now() + Duration::from_secs(12)),
        )
    } else {
        (String::new(), None)
    };
    let config_file = ConfigFile::new(config_path, config_base, config.clone());
    // Sync active theme from compositor without clobbering unset/auto global ui_scale on multi-monitor setups!
    let initial_stats = ipc_get_stats();
    if let Some(ref stats) = initial_stats {
        config.theme = stats.active_theme.clone();
        if config.ui_scale.is_some() && config.output_scales.is_empty() {
            config.ui_scale = Some(stats.ui_scale);
        }
    }

    let text_engine = TextEngine::new();
    let needs_fonts_now = initial_page == SettingsPage::Fonts;
    let (ui_fonts, mono_fonts) = if needs_fonts_now {
        text_engine.list_installed_fonts()
    } else {
        (Vec::new(), Vec::new())
    };

    let (wallpaper_tx, wallpaper_rx) = waker::channel::<Option<String>>();
    let mut search_input = TextInput::new();
    search_input.focused = false;
    let mut new_cmd_input = TextInput::new();
    new_cmd_input.focused = false;

    let managed_nix_initial = vexel_protocol::VexelManagedConfig::load_default();
    let mut app = SettingsApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,

        window,
        pool,
        width: 960,
        height: 620,
        scale,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        themes: bundled_theme_choices(),
        saved: config.clone(),
        config,
        config_file,
        unsaved: false,
        page: initial_page,

        outputs: ipc_list_outputs(),
        selected_output: 0,
        night_light_method: ipc_night_light_method(),
        stats: initial_stats,
        host: read_host_info(),
        audio_net: AudioNetStatus::default(),
        sys_worker: SysControlWorker::spawn(),
        net_state: NetPageState::default(),
        vpn_worker: VpnWorker::new(),
        net_worker: NetworkWorker::spawn(),
        bt_state: BtPageState::default(),
        bt_worker: BluetoothWorker::spawn(),
        audio_state: AudioPageState::default(),
        audio_worker: AudioWorker::spawn(),
        power_state: PowerPageState::default(),
        power_worker: PowerWorker::spawn(),
        time_state: TimePageState::default(),
        time_worker: TimeWorker::spawn(),
        backup_state: BackupPageState::default(),
        backup_worker: BackupWorker::spawn(),
        tools_state: ToolsPageState::default(),
        users_state: UsersPageState::default(),
        users_rx: None,
        disk_job_rx: None,
        disk_pick_rx: None,
        tools_worker: ToolsWorker::spawn(),
        managed_nix: managed_nix_initial.clone(),
        managed_nix_requested: managed_nix_initial.clone(),
        managed_nix_base: managed_nix_initial,
        managed_nix_available: vexel_protocol::is_vexel_os_managed_available(),
        managed_nix_dirty: false,
        managed_nix_busy: false,
        managed_nix_rx: None,
        managed_nix_failure: None,
        managed_nix_failure_expanded: false,

        fonts_loaded: needs_fonts_now,
        ui_fonts,
        mono_fonts,
        ui_font_page: 0,
        mono_font_page: 0,

        kb_scroll: 0,
        capturing_row: None,
        capture_announced: false,
        new_mods: VexelMods::default(),
        new_key: String::new(),
        new_action_kind: NewActionKind::Spawn,
        new_cmd_input,
        focused_field: None,
        other_layouts: Vec::new(),
        focus: None,
        reveal: None,

        search_input,
        open_dropdown: None,
        dropdown_filter: TextInput::new(),
        dropdown_scroll: 0.0,
        dropdown_sel: None,
        accept_when_drawn: false,
        page_scroll: 0.0,
        sidebar_scroll: 0.0,
        scroll: ScrollAccumulator::default(),
        confirm: None,
        confirm_focus: ModalFocus::Cancel,
        dragging_scrollbar: None,
        wallpaper_tx,
        wallpaper_rx,
        wallpaper_picking: false,

        hovered: None,
        hover_damage_only: None,
        dragging_volume: false,
        dragging_scale_slider: false,
        dragging_night_slider: false,
        dragging_accel_slider: false,
        status_msg: initial_status_msg,
        status_until: initial_status_until,
        save_problem: None,
        disk_rescan_at: None,
        last_poll: Instant::now(),
        appearance: vexel_ui::AppearanceWatcher::new(),
        frame_pending: false,
        last_commit: Instant::now() - Duration::from_secs(1),

        text_engine,
        renderer: SettingsRenderer::new(),
        canvas: None,

        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
    };

    // Pre-warm async hardware probes off-thread so Network/Bluetooth/Printers open without a flash
    app.net_state.loading = true;
    app.net_worker.refresh(false);
    if let Some(uuid) = page_arg.as_deref().and_then(pages_vpn::profile_in_page_arg) {
        app.connect_vpn(uuid.to_string());
    }
    app.bt_state.loading = true;
    app.bt_worker.refresh();
    app.tools_state.printers_loading = true;
    app.tools_worker.refresh_printers(false);
    // Two small files: cheap enough to read up front.
    app.users_state.users = users::list_users();

    if app.page == SettingsPage::Audio {
        app.audio_state.loading = true;
        app.audio_worker.refresh();
    } else if app.page == SettingsPage::Power {
        app.power_state.loading = true;
        app.power_worker.refresh();
    } else if app.page == SettingsPage::DateTime {
        app.time_state.loading = true;
        app.time_worker.refresh(true);
    } else if app.page == SettingsPage::Apps {
        app.tools_worker.refresh_apps();
    } else if app.page == SettingsPage::Disks {
        app.tools_state.disks_loading = true;
        app.tools_worker.refresh_disks();
    } else if app.page == SettingsPage::Backup {
        app.backup_worker.refresh();
    }

    info!("vexel-settings started (page={:?})", app.page);

    let mut last_clock_sec: i64 = unsafe { libc::time(std::ptr::null_mut()) };
    let mut loop_turns: u64 = 0;
    let mut loop_turns_since = Instant::now();

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }
        if app.exit {
            break;
        }
        // Before the worker channels below are drained, so a result sent meanwhile
        // leaves the eventfd readable for the next poll().
        waker::drain();
        loop_turns += 1;
        if loop_turns_since.elapsed() >= Duration::from_secs(60) {
            let secs = loop_turns_since.elapsed().as_secs();
            debug!("event loop: {loop_turns} turns in {secs} s");
            loop_turns = 0;
            loop_turns_since = Instant::now();
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.repeat_key(sym, utf8.as_deref());
        }

        if let Ok(picked) = app.wallpaper_rx.try_recv() {
            app.wallpaper_picking = false;
            if let Some(path) = picked {
                app.config.wallpaper = Some(path.clone());
                app.save_and_apply();
                app.set_status(vexel_i18n::tf(
                    "settings.status.wallpaper_set",
                    &[("path", &path)],
                ));
            } else {
                app.set_status(vexel_i18n::t("settings.status.wallpaper_none"));
            }
        }

        if let Some(ref listener) = ctl_listener {
            while let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                let mut line = String::new();
                let mut reader = BufReader::new(&stream);
                if reader.read_line(&mut line).is_ok() {
                    let trimmed = line.trim();
                    if let Some(page_name) = trimmed.strip_prefix("page ") {
                        let target = SettingsPage::from_arg(page_name);
                        app.handle_click(SettingsHit::Nav(target), 0.0);
                        if let Some(uuid) = pages_vpn::profile_in_page_arg(page_name) {
                            app.connect_vpn(uuid.to_string());
                        }
                    }
                    let _ = stream.write_all(b"ok\n");
                }
            }
        }

        if let Some(an) = app.sys_worker.poll_latest() {
            app.audio_net = an;
            app.mark_dirty();
        }
        while let Some(ev) = app.net_worker.poll_event() {
            match ev {
                NetEvent::Snapshot(snap, msg) => {
                    app.audio_net.wifi_enabled = snap.wifi_enabled;
                    app.net_state.snapshot = snap;
                    app.net_state.loading = false;
                    app.net_state.loaded_once = true;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                NetEvent::ConnectionIp4(uuid, ip4) => {
                    if let Err(err) = app.net_state.fill_ip4_editor(&uuid, ip4) {
                        app.set_status_for(err, Duration::from_secs(8));
                    }
                    app.mark_dirty();
                }
                NetEvent::WifiFailed { ssid, error } => {
                    app.net_state.loading = false;
                    app.net_state.loaded_once = true;
                    if app.net_state.ask_password_after_failure(&ssid) && app.network_page_is_idle()
                    {
                        app.focus_field(TextField::WifiPassword);
                    }
                    app.set_status_for(error, Duration::from_secs(8));
                }
                NetEvent::Error(err) => {
                    app.net_state.loading = false;
                    app.net_state.loaded_once = true;
                    app.set_status(err);
                }
            }
        }
        while let Some(ev) = app.vpn_worker.poll_event() {
            app.handle_vpn_event(ev);
        }
        while let Some(ev) = app.bt_worker.poll_event() {
            match ev {
                BtEvent::Snapshot(snap, msg) => {
                    app.bt_state.snapshot = snap;
                    app.bt_state.loading = false;
                    app.bt_state.loaded_once = true;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                BtEvent::Error(err) => {
                    app.bt_state.loading = false;
                    app.bt_state.loaded_once = true;
                    app.set_status(err);
                }
                BtEvent::PairPrompt(prompt) => {
                    if let Some(dialog) = app.bt_state.pairing.as_mut() {
                        dialog.on_prompt(prompt);
                        // The question needs an answer within BlueZ's timeout: show it.
                        if app.page != SettingsPage::Bluetooth {
                            app.select_page(SettingsPage::Bluetooth);
                        }
                        app.page_scroll = 0.0;
                        app.mark_dirty();
                    }
                }
                BtEvent::PairPromptWithdrawn => {
                    if let Some(dialog) = app.bt_state.pairing.as_mut() {
                        dialog.on_prompt_withdrawn();
                        app.mark_dirty();
                    }
                }
                BtEvent::PairEnded => {
                    app.bt_state.pairing = None;
                    app.mark_dirty();
                }
            }
        }
        if let Some(snap) = app.audio_worker.poll_snapshot() {
            if let Some(sink) = snap.default_sink() {
                app.audio_net.volume_pct = sink.volume_pct;
                app.audio_net.muted = sink.muted;
            }
            app.audio_state.snapshot = snap;
            app.audio_state.loading = false;
            app.mark_dirty();
        }
        while let Some(ev) = app.power_worker.poll_event() {
            match ev {
                PowerEvent::Snapshot(snap, msg) => {
                    app.power_state.snapshot = snap;
                    app.power_state.loading = false;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                PowerEvent::Error(err) => {
                    app.power_state.loading = false;
                    app.set_status(err);
                }
            }
        }
        while let Some(ev) = app.backup_worker.poll_event() {
            match ev {
                BackupEvent::Snapshot(snap) => app.backup_state.snap = *snap,
                BackupEvent::SetUp(result) => app.backup_state.set_up_done(result),
                BackupEvent::Error(err) => app.set_status(err),
            }
            app.mark_dirty();
        }
        while let Some(ev) = app.time_worker.poll_event() {
            match ev {
                TimeEvent::Snapshot(snap, msg) => {
                    if app.time_state.manual_input.is_empty()
                        && app.focused_field() != Some(TextField::ManualTime)
                        && snap.local_time_str.len() >= 16
                    {
                        app.time_state.manual_input.set(&snap.local_time_str[..16]);
                    }
                    if !app.time_state.ntp_input_synced && !snap.custom_ntp_servers.is_empty() {
                        app.time_state
                            .ntp_server_input
                            .set(&snap.custom_ntp_servers);
                        app.time_state.ntp_input_synced = true;
                    }
                    app.time_state.snapshot = snap;
                    app.time_state.loading = false;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                TimeEvent::Error(err) => {
                    app.time_state.loading = false;
                    app.set_status(err);
                }
            }
        }
        while let Some(ev) = app.tools_worker.poll_event() {
            match ev {
                ToolsEvent::DefaultApps(slots, msg) => {
                    app.tools_state.default_apps = slots;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                ToolsEvent::Printers(snap, msg) => {
                    app.tools_state.printers = snap;
                    app.tools_state.printers_loading = false;
                    app.tools_state.printers_loaded_once = true;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                ToolsEvent::Disks(snap, msg) => {
                    app.tools_state.disks = snap;
                    // The drive of the open form was unplugged: drop the form (and its
                    // confirmation dialog) instead of leaving them invisible.
                    let dlg = &mut app.tools_state.disk_dlg;
                    if !dlg.busy()
                        && dlg.form != DiskForm::None
                        && dlg.device(&app.tools_state.disks).is_none()
                    {
                        dlg.close();
                    }
                    app.tools_state.disks_loading = false;
                    if let Some(m) = msg {
                        app.set_status(m);
                    }
                    app.mark_dirty();
                }
                ToolsEvent::FsSupport(list) => {
                    app.tools_state.fs_support = list;
                    app.mark_dirty();
                }
                ToolsEvent::Error(err) => {
                    app.tools_state.printers_loading = false;
                    app.tools_state.printers_loaded_once = true;
                    app.tools_state.disks_loading = false;
                    app.set_status(err);
                }
            }
        }
        if let Some(ref rx) = app.disk_pick_rx {
            match rx.try_recv() {
                Ok(res) => {
                    app.disk_pick_rx = None;
                    let dlg = &mut app.tools_state.disk_dlg;
                    dlg.picking = false;
                    match res {
                        Ok(Some(path)) => match std::fs::metadata(&path) {
                            Ok(meta) if meta.is_file() => {
                                let size = meta.len();
                                dlg.error = dlg.device(&app.tools_state.disks).and_then(|d| {
                                    disks::check_image_size(size, d.size_bytes).err()
                                });
                                dlg.image = Some((path, size));
                            }
                            Ok(_) => {
                                dlg.error = Some(vexel_i18n::t("settings.disks.err_image_not_file"))
                            }
                            Err(e) => {
                                dlg.error = Some(vexel_i18n::tf(
                                    "settings.disks.err_io",
                                    &[("detail", &e.to_string())],
                                ))
                            }
                        },
                        Ok(None) => {}
                        Err(err) => dlg.error = Some(err),
                    }
                    app.mark_dirty();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    app.disk_pick_rx = None;
                    app.tools_state.disk_dlg.picking = false;
                    app.mark_dirty();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if app.disk_job_rx.is_some() {
            let mut finished: Option<Result<String, String>> = None;
            let mut changed = false;
            if let Some(ref rx) = app.disk_job_rx {
                loop {
                    let ev = rx.try_recv();
                    changed |= ev.is_ok();
                    match ev {
                        Ok(disks::DiskJobEvent::Phase(phase)) => {
                            if let Some(job) = app.tools_state.disk_dlg.job.as_mut() {
                                job.phase = phase;
                            }
                        }
                        Ok(disks::DiskJobEvent::Progress {
                            done,
                            total,
                            cancellable,
                        }) => {
                            if let Some(job) = app.tools_state.disk_dlg.job.as_mut() {
                                job.done = done;
                                job.total = total;
                                job.cancellable = cancellable;
                            }
                        }
                        Ok(disks::DiskJobEvent::Done(res)) => {
                            finished = Some(res);
                            break;
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            finished = Some(Err(vexel_i18n::tf(
                                "settings.disks.err_failed",
                                &[("detail", "worker stopped")],
                            )));
                            break;
                        }
                    }
                }
            }
            if let Some(res) = finished {
                app.disk_job_rx = None;
                app.tools_state.disk_dlg.job = None;
                match res {
                    Ok(msg) => {
                        app.tools_state.disk_dlg.close();
                        app.set_status(msg);
                    }
                    // Keep the form so the user sees why and can retry.
                    Err(err) => app.tools_state.disk_dlg.error = Some(err),
                }
                app.tools_state.disks_loading = true;
                app.tools_worker.refresh_disks();
                app.disk_rescan_at = Some(Instant::now() + Duration::from_millis(2500));
                changed = true;
            }
            if changed {
                app.mark_dirty();
            }
        }
        if let Some(ref rx) = app.users_rx {
            // A worker that died without a result must not leave the page busy forever.
            let res = match rx.try_recv() {
                Ok(res) => Some(res),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(vexel_i18n::t("common.error")))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            };
            if let Some(res) = res {
                app.users_rx = None;
                app.users_state.busy = false;
                app.users_state.users = users::list_users();
                match res {
                    Ok(msg) => {
                        app.users_state.close();
                        app.set_status(msg);
                    }
                    // Keep the form (and what was typed) so the user can retry.
                    Err(err) if app.users_state.form != UserForm::None => {
                        app.users_state.error = Some(err);
                    }
                    Err(err) => app.set_status(err),
                }
                app.mark_dirty();
            }
        }
        if let Some(ref rx) = app.managed_nix_rx {
            // Same for the rebuild: `managed_nix_busy` also blocks closing the window.
            let res = match rx.try_recv() {
                Ok(res) => Some(res),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err(vexel_i18n::t("common.error").into()))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            };
            if let Some(res) = res {
                app.managed_nix_busy = false;
                app.managed_nix_rx = None;
                match res {
                    Ok((msg, applied)) => {
                        // Switches flipped while it ran are not part of it: they stay as
                        // they are and Apply stays highlighted.
                        app.managed_nix = app
                            .managed_nix
                            .merged_onto(&app.managed_nix_requested, &applied);
                        app.managed_nix_dirty = app.managed_nix != applied;
                        app.managed_nix_base = applied;
                        // May name services that did not start: leave time to read it.
                        app.set_status_for(msg, Duration::from_secs(20));
                    }
                    // A failed rebuild or a declined password prompt: the switches keep the
                    // user's edits and Apply stays highlighted, so say why for a while. What
                    // a rebuild printed stays under the button until it is dismissed.
                    Err(failure) => {
                        app.set_status_for(failure.summary.clone(), Duration::from_secs(20));
                        if !failure.excerpt.is_empty() {
                            app.managed_nix_failure = Some(failure);
                        }
                    }
                }
                app.mark_dirty();
            }
        }

        // Sidebar WM summary (PSS, window count): refresh while the window is shown. A
        // hidden window gets no frame callbacks, so `frame_pending` stays set and this
        // (and the clock below) pause until it is shown again.
        if !app.frame_pending && app.last_poll.elapsed() >= STATS_POLL {
            app.last_poll = Instant::now();
            if let Some(stats) = ipc_get_stats() {
                let changed = app.stats.as_ref().is_none_or(|prev| {
                    prev.window_count != stats.window_count
                        || (prev.wm_pss_kib / 1024) != (stats.wm_pss_kib / 1024)
                        || (prev.ui_scale - stats.ui_scale).abs() > 0.01
                        || prev.active_theme != stats.active_theme
                });
                app.stats = Some(stats);
                if changed {
                    app.mark_dirty();
                }
            }
        }

        // Theme / locale: only re-query when the WM rewrote its appearance stamp.
        if app.appearance.changed() {
            if let Some(t) = ipc_get_theme() {
                if t.meta.id != app.theme.meta.id
                    || t.typography.ui_font != app.theme.typography.ui_font
                    || t.typography.mono_font != app.theme.typography.mono_font
                    || (t.typography.ui_scale - app.theme.typography.ui_scale).abs() > 0.01
                {
                    if !app.unsaved && app.config.output_scales.is_empty() {
                        app.config.ui_scale = Some(t.typography.ui_scale);
                        app.saved.ui_scale = app.config.ui_scale;
                    }
                    app.show_live_theme(t);
                    app.mark_dirty();
                }
            }
            if let Some(locale_info) = query_wm_locale() {
                if locale_info.active != vexel_i18n::current_locale() {
                    vexel_i18n::set_locale(&locale_info.active);
                    app.window.set_title(vexel_i18n::t("settings.window_title"));
                    app.mark_dirty();
                }
            }
        }

        // Live clock: tick only once the previous frame callback came back (a hidden or
        // minimised window gets none, so it stops ticking) and damage just the clock strip.
        if app.page == SettingsPage::DateTime && !app.frame_pending {
            let now_sec = unsafe { libc::time(std::ptr::null_mut()) };
            if now_sec != last_clock_sec {
                last_clock_sec = now_sec;
                if let Some(rect) = app.renderer.clock_rect {
                    app.mark_hover_dirty(Some(rect));
                }
            }
        }

        if let Some(problem) = app.save_problem.take() {
            app.set_status_for(problem, Duration::from_secs(12));
        }
        if let Some(until) = app.status_until {
            if Instant::now() >= until {
                app.status_until = None;
                app.status_msg.clear();
                app.mark_dirty();
            }
        }
        if app.disk_rescan_at.is_some_and(|at| Instant::now() >= at) {
            app.disk_rescan_at = None;
            app.tools_state.disks_loading = true;
            app.tools_worker.refresh_disks();
        }

        if app.capturing_row.is_some() != app.capture_announced {
            app.capture_announced = app.capturing_row.is_some();
            if let Err(err) = ipc_capture_shortcuts(app.capture_announced) {
                warn!(%err, "shortcuts in use cannot be recorded");
            }
        }

        let can_present = !app.frame_pending || app.last_commit.elapsed() >= FRAME_FALLBACK;
        if app.dirty && app.configured && can_present {
            app.render(&qh);
            app.accept_drawn_dropdown();
        }

        let _ = conn.flush();
        if app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfds = [
                libc::pollfd {
                    fd: guard.connection_fd().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: ctl_listener.as_ref().map(|l| l.as_raw_fd()).unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: app.appearance.fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: waker::fd().unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            let nfds = pfds.len() as libc::nfds_t;
            let poll_ms = app.poll_timeout_ms();
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, poll_ms) };
            if ret > 0 {
                if (pfds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (pfds[0].revents & libc::POLLIN) != 0 {
                    if guard.read().is_err() {
                        break;
                    }
                } else {
                    drop(guard);
                }
            } else {
                drop(guard);
            }
        }
    }
    if ctl_listener.is_some() {
        let _ = std::fs::remove_file(settings_socket_path());
    }
}

/// What "Copy log" puts on the clipboard: the complete output of the failed rebuild, or the
/// excerpt when the log file is gone.
fn rebuild_log_text(failure: &vexel_protocol::ManagedApplyFailure) -> String {
    failure
        .log_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .filter(|log| !log.trim().is_empty())
        .unwrap_or_else(|| failure.excerpt.join("\n"))
}

/// The terminal command for "TPM2-Schlüssel einrichten" (desktop `Exec` syntax, as the
/// compositor's spawn parses it). vexel-term closes when its command exits, which took the
/// recovery key that `systemd-cryptenroll` prints, and any error, off the screen at once:
/// the shell now waits for Enter afterwards.
fn tpm2_enroll_command(close_label: &str) -> String {
    // The label sits inside single and double quotes: keep only what needs no escaping.
    let label: String = close_label
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == ' ')
        .collect();
    format!(
        "vexel-term -e sh -c 'sudo vexel-tpm2-enroll --with-recovery-key; \
         printf \"\\n[Enter] %s \" \"{label}\"; read -r _'"
    )
}

/// Removes every other binding on the key combination of `bind` (`keep`: the row that holds
/// `bind` itself, when it is already in the list) and returns them. A combination can only
/// trigger one action: with two rows for it, the later one in the file won after the next
/// reload, not the one the user had just set.
fn take_conflicting_binds(
    binds: &mut Vec<Keybind>,
    bind: &Keybind,
    keep: Option<usize>,
) -> Vec<Keybind> {
    let mut removed = Vec::new();
    let mut idx = 0;
    binds.retain(|b| {
        let conflict = Some(idx) != keep && b.same_combo(bind.mods, &bind.key);
        idx += 1;
        if conflict {
            removed.push(b.clone());
        }
        !conflict
    });
    removed
}

/// Status-line suffix naming the actions that lost their key combination.
fn replaced_binds_note(replaced: &[Keybind]) -> String {
    replaced
        .iter()
        .map(|b| format!("  ·  ✕ {}", ui::describe_action(&b.action)))
        .collect()
}

fn union_damage_rects(
    a: Option<(i32, i32, i32, i32)>,
    b: Option<(i32, i32, i32, i32)>,
) -> Option<(i32, i32, i32, i32)> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some((ax, ay, aw, ah)), Some((bx, by, bw, bh))) => {
            let x0 = ax.min(bx);
            let y0 = ay.min(by);
            let x1 = (ax + aw).max(bx + bw);
            let y1 = (ay + ah).max(by + bh);
            Some((x0, y0, (x1 - x0).max(1), (y1 - y0).max(1)))
        }
    }
}

fn pick_wallpaper_dialog(title: &str, filter_label: &str) -> Option<String> {
    let z_title = format!("--title={title}");
    let z_filter = format!("--file-filter={filter_label} | *.png *.jpg *.jpeg *.webp *.bmp");
    if let Ok(out) = std::process::Command::new("zenity")
        .args(["--file-selection", &z_title, &z_filter])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
        return None;
    }
    let k_filter = format!("*.png *.jpg *.jpeg *.webp *.bmp | {filter_label}");
    if let Ok(out) = std::process::Command::new("kdialog")
        .args(["--getopenfilename", ".", &k_filter])
        .output()
    {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_combination_keeps_only_its_newest_binding() {
        let bind = |key: &str, cmd: &str| Keybind {
            mods: VexelMods {
                super_key: true,
                ..Default::default()
            },
            key: key.into(),
            action: BindAction::Spawn(cmd.into()),
        };
        // New binding on a taken combination: the old row goes.
        let mut binds = vec![bind("e", "files"), bind("t", "term"), bind("b", "browser")];
        let new = bind("E", "editor");
        let gone = take_conflicting_binds(&mut binds, &new, None);
        assert_eq!(gone, vec![bind("e", "files")]);
        assert_eq!(binds, vec![bind("t", "term"), bind("b", "browser")]);

        // Re-captured row 0 now sits on row 2's combination: row 0 stays, row 2 goes.
        let mut binds = vec![bind("b", "term"), bind("x", "other"), bind("b", "browser")];
        let kept = binds[0].clone();
        let gone = take_conflicting_binds(&mut binds, &kept, Some(0));
        assert_eq!(gone, vec![bind("b", "browser")]);
        assert_eq!(binds, vec![bind("b", "term"), bind("x", "other")]);
        assert!(take_conflicting_binds(&mut binds, &kept, Some(0)).is_empty());
        assert_eq!(replaced_binds_note(&[]), "");
    }

    #[test]
    fn tpm2_enroll_waits_for_enter_before_the_terminal_closes() {
        let cmd = tpm2_enroll_command("Schließen\'\"; rm -rf ~");
        assert!(cmd.starts_with("vexel-term -e sh -c '"), "{cmd}");
        assert!(cmd.ends_with("read -r _'"), "{cmd}");
        // One single-quoted script: no quote from the label may end it early.
        assert_eq!(cmd.matches('\'').count(), 2, "{cmd}");
        assert!(
            cmd.contains(r#"printf "\n[Enter] %s " "Schließen rm rf ""#),
            "{cmd}"
        );
        assert!(cmd.contains("sudo vexel-tpm2-enroll --with-recovery-key; "));
    }
}
