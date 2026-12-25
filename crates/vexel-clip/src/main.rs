mod store;
mod thumb;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{
    app_config_display_path, ClipAppConfig, IpcMethod, IpcRequest, IpcResponse, Theme,
};
use vexel_ui::{
    send_desktop_notification, ui_layout_scale, Canvas, Color, IconPixmap, InputKey, KeyRepeater,
    ScrollbarMetrics, SettingRow, SettingsModalHit, SettingsModalState, TextAlign, TextEngine,
    TextInput, TextInputEvent, TextStyle, UiRect,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::store::{restore_to_clipboard, ClipContent, ClipEntry, ClipStore};

const BTN_LEFT: u32 = 0x110;
const POPUP_W: u32 = 538;
const POPUP_H: u32 = 608;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/catppuccin-frappe.toml");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipHit {
    ClearUnpinned,
    SelectRow(u64),
    PinRow(u64),
    DeleteRow(u64),
}

struct HitRect {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    hit: ClipHit,
}

struct ClipApp {
    registry_state: RegistryState,
    #[allow(dead_code)]
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    layer_shell: LayerShell,

    layer: LayerSurface,
    pool: SlotPool,
    scale: vexel_ui::SurfaceScale,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    app_cfg: ClipAppConfig,
    settings_modal: SettingsModalState,
    store: ClipStore,
    matches: Vec<usize>,
    previews: HashMap<u64, (String, String)>,
    search_input: TextInput,
    search_clear_rect: Option<UiRect>,
    thumb_cache: HashMap<u64, Option<(IconPixmap, u32, u32)>>,
    confirm_clear_at: Option<Instant>,
    last_deleted: Option<ClipEntry>,
    error_banner: Option<String>,
    selected: usize,
    scroll: usize,
    scroll_accum: f64,
    visible_rows: usize,
    hovered: Option<ClipHit>,
    hits: Vec<HitRect>,

    text_engine: TextEngine,
    canvas: Option<Canvas>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

impl ClipApp {
    fn build_settings_rows(app_cfg: &ClipAppConfig) -> Vec<SettingRow> {
        vec![
            SettingRow::Section {
                title: vexel_i18n::t("ux.app_set_sec_behavior"),
            },
            SettingRow::Choice {
                id: 1,
                label: vexel_i18n::t("ux.clip_set_max_history"),
                desc: None,
                options: vec![
                    ("40".into(), "40".into()),
                    ("80".into(), "80".into()),
                    ("150".into(), "150".into()),
                    ("300".into(), "300".into()),
                ],
                selected: app_cfg.max_history.to_string(),
            },
            SettingRow::Toggle {
                id: 2,
                label: vexel_i18n::t("ux.clip_set_persist"),
                desc: Some(vexel_i18n::t("ux.clip_set_persist_desc")),
                value: app_cfg.persist_history,
            },
        ]
    }

    fn handle_settings_action(&mut self, action: SettingsModalHit) {
        match action {
            SettingsModalHit::Close => {
                self.settings_modal.close();
                self.dirty = true;
            }
            SettingsModalHit::Reset => {
                self.app_cfg = ClipAppConfig::default();
                let _ = self.app_cfg.save();
                let max = self.app_cfg.max_history;
                self.mutate_store(|store| store.apply_history_limit(max));
                self.dirty = true;
            }
            SettingsModalHit::Choice(1, val) => {
                if let Ok(n) = val.parse::<usize>() {
                    self.app_cfg.max_history = n.clamp(10, 500);
                    let _ = self.app_cfg.save();
                    let max = self.app_cfg.max_history;
                    self.mutate_store(|store| store.apply_history_limit(max));
                    self.dirty = true;
                }
            }
            SettingsModalHit::Toggle(2) => {
                self.app_cfg.persist_history = !self.app_cfg.persist_history;
                if self.app_cfg.save().is_err() {
                    self.app_cfg.persist_history = !self.app_cfg.persist_history;
                }
                // Saving moves the history to where the setting wants it.
                self.mutate_store(|_| {});
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// Runs a history change against the history as it is on disk now, under the store
    /// lock. The popup's copy is from when it opened: saving it as-is would drop every
    /// entry a `--ingest-*` process added since then (or race with one that is running).
    fn mutate_store(&mut self, op: impl FnOnce(&mut ClipStore)) -> bool {
        match ClipStore::update(|store| {
            op(store);
            true
        }) {
            Ok(store) => {
                self.store = store;
                self.previews.clear();
                self.refresh_matches();
                self.error_banner = None;
                true
            }
            Err(error) => {
                error!(%error, "cannot update clipboard history");
                self.error_banner = Some(vexel_i18n::t("clip.history_failed"));
                self.dirty = true;
                false
            }
        }
    }

    fn refresh_matches(&mut self) {
        self.matches = self.store.matching_indices(self.search_input.text());
        self.selected = self.selected.min(self.matches.len().saturating_sub(1));
        self.scroll = self
            .scroll
            .min(self.matches.len().saturating_sub(self.visible_rows));
        self.dirty = true;
    }

    fn search_changed(&mut self) {
        self.selected = 0;
        self.scroll = 0;
        self.refresh_matches();
    }

    fn toggle_pin_preserving_selection(&mut self, id: u64) {
        self.mutate_store(|store| store.toggle_pin(id));
        let indices = &self.matches;
        if let Some(pos) = indices.iter().position(|&i| self.store.entries[i].id == id) {
            self.selected = pos;
            let vis = self.visible_rows.max(1);
            if self.selected < self.scroll {
                self.scroll = self.selected;
            } else if self.selected >= self.scroll + vis {
                self.scroll = self.selected + 1 - vis;
            }
        }
        self.dirty = true;
    }

    fn delete_entry_with_undo(&mut self, id: u64) {
        let mut removed = None;
        if !self.mutate_store(|store| {
            removed = store
                .entries
                .iter()
                .find(|e| e.id == id && matches!(e.content, ClipContent::Text { .. }))
                .cloned();
            store.delete(id);
        }) {
            return;
        }
        self.last_deleted = removed;
        self.dirty = true;
    }

    fn undo_last_delete(&mut self) {
        if let Some(entry) = self.last_deleted.take() {
            if let ClipContent::Text { text } = &entry.content {
                if !self.mutate_store(|store| {
                    store.push_text(text.clone());
                }) {
                    self.last_deleted = Some(entry);
                }
                self.dirty = true;
            }
        }
    }

    fn clear_unpinned_confirmed(&mut self) {
        let unpinned = self.store.entries.iter().filter(|e| !e.pinned).count();
        if unpinned == 0 {
            self.confirm_clear_at = None;
            return;
        }
        if let Some(at) = self.confirm_clear_at {
            if at.elapsed() <= Duration::from_secs(4) {
                self.confirm_clear_at = None;
                if !self.mutate_store(ClipStore::clear_unpinned) {
                    return;
                }
                self.last_deleted = None;
                self.selected = 0;
                self.scroll = 0;
                self.dirty = true;
                return;
            }
        }
        self.confirm_clear_at = Some(Instant::now());
        self.dirty = true;
    }

    fn move_sel(&mut self, delta: isize) {
        let total = self.matches.len();
        if total == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        self.selected = (self.selected as isize + delta).clamp(0, total as isize - 1) as usize;
        let vis = self.visible_rows.max(1);
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + vis {
            self.scroll = self.selected + 1 - vis;
        }
        self.dirty = true;
    }

    fn activate_entry(&mut self, entry: &ClipEntry) {
        if restore_to_clipboard(entry) {
            info!(id = entry.id, "restored clipboard history entry");
            send_desktop_notification(
                "VEXEL Clipboard",
                &vexel_i18n::t("ux.copied_toast"),
                &entry.preview_lines().0,
            );
            self.exit = true;
        } else {
            self.error_banner = Some(vexel_i18n::t("ux.copy_failed"));
            self.dirty = true;
        }
    }

    fn activate_selected(&mut self) {
        let indices = &self.matches;
        if let Some(&idx) = indices.get(self.selected) {
            let entry = self.store.entries[idx].clone();
            self.activate_entry(&entry);
        }
    }

    fn apply_repeatable_key(&mut self, sym: Keysym, utf8: Option<&str>) -> bool {
        match sym {
            Keysym::Up => {
                self.move_sel(-1);
                return true;
            }
            Keysym::Down => {
                self.move_sel(1);
                return true;
            }
            Keysym::Page_Up => {
                self.move_sel(-(self.visible_rows.max(1) as isize));
                return true;
            }
            Keysym::Page_Down => {
                self.move_sel(self.visible_rows.max(1) as isize);
                return true;
            }
            _ => {}
        }
        let key = match sym {
            Keysym::Left => InputKey::Left,
            Keysym::Right => InputKey::Right,
            Keysym::Home => InputKey::Home,
            Keysym::End => InputKey::End,
            Keysym::BackSpace => InputKey::BackSpace,
            Keysym::Delete => InputKey::Delete,
            _ => sym
                .key_char()
                .map(InputKey::Char)
                .unwrap_or(InputKey::Other),
        };
        match self.search_input.handle_key(
            key,
            utf8,
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        ) {
            TextInputEvent::Changed => {
                self.search_changed();
                true
            }
            TextInputEvent::Moved => {
                self.dirty = true;
                false
            }
            _ => false,
        }
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<ClipHit> {
        for h in self.hits.iter().rev() {
            if px >= h.x && px <= h.x + h.w && py >= h.y && py <= h.y + h.h {
                return Some(h.hit);
            }
        }
        None
    }

    fn render(&mut self) {
        if !self.configured {
            return;
        }
        self.hits.clear();

        let (phys_w, phys_h) = self.scale.buffer_size(POPUP_W, POPUP_H);
        let factor = self.scale.factor() as f32;
        let s = vexel_ui::ui_layout_scale(factor);
        let w = phys_w as f32;
        let h = phys_h as f32;

        let list = &self.matches;
        let need_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.canvas = Canvas::new(phys_w, phys_h);
        }
        let Some(canvas) = self.canvas.as_mut() else {
            return;
        };

        let is_fluent = self.theme.effects.blur_radius > 0;
        let c_bg_raw = Color::from_hex_or(&self.theme.colors.bg, Color::rgba(19, 22, 30, 255));
        let c_bg = if is_fluent {
            c_bg_raw.with_alpha(232)
        } else {
            // Opaque without blur: a translucent panel lets the text of the
            // window underneath shine through.
            c_bg_raw
        };
        let c_surf = Color::from_hex_or(&self.theme.colors.surface, Color::rgba(28, 33, 44, 255));
        let c_border = if is_fluent {
            Color::rgba(158, 184, 236, 72)
        } else {
            Color::from_hex_or(&self.theme.colors.border, Color::rgba(46, 52, 68, 255))
        };
        let c_accent =
            Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
        let c_text = Color::from_hex_or(&self.theme.colors.text_primary, Color::WHITE);
        let c_sec = Color::from_hex_or(
            &self.theme.colors.text_secondary,
            Color::rgba(160, 170, 190, 255),
        );
        let c_muted = Color::from_hex_or(
            &self.theme.colors.text_muted,
            Color::rgba(108, 118, 138, 255),
        );
        let c_ok = Color::from_hex_or(&self.theme.colors.ok, Color::rgba(82, 206, 142, 255));
        let c_err = Color::from_hex_or(&self.theme.colors.err, Color::rgba(235, 92, 102, 255));

        let ui_font = Some(self.theme.typography.ui_font.as_str());
        let mono_font = Some(self.theme.typography.mono_font.as_str());
        let radius = (self.theme.geometry.popover_radius as f32 * s).max(10.0);

        canvas.clear(Color::TRANSPARENT);
        canvas.fill_rounded_rect(0.0, 0.0, w, h, radius, c_bg);
        canvas.stroke_rounded_rect(0.0, 0.0, w, h, radius, (1.5 * s).max(2.0), c_border);

        // Header
        let pad = 14.0 * s;
        let hdr_h = 38.0 * s;
        let clip_title = vexel_i18n::t("clip.title");
        self.text_engine.draw_text(
            canvas,
            &clip_title,
            pad as i32,
            (8.0 * s) as i32,
            (w - 130.0 * s) as i32,
            (26.0 * s) as i32,
            TextStyle {
                font_family: ui_font,
                size: 15.0 * s,
                bold: true,
                color: c_text,
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        let unpinned_count = self.store.entries.iter().filter(|e| !e.pinned).count();
        let clear_armed = self
            .confirm_clear_at
            .map(|at| at.elapsed() <= Duration::from_secs(4))
            .unwrap_or(false);
        let clear_lbl = if clear_armed {
            vexel_i18n::tf(
                "ux.confirm_clear_clip",
                &[("count", &unpinned_count.to_string())],
            )
        } else {
            vexel_i18n::t("clip.clear")
        };
        let clr_w = if clear_armed { 148.0 * s } else { 78.0 * s };
        let clr_h = 24.0 * s;
        let clr_x = w - pad - clr_w;
        let clr_y = 9.0 * s;
        let clr_hov = self.hovered == Some(ClipHit::ClearUnpinned);
        canvas.fill_rounded_rect(
            clr_x,
            clr_y,
            clr_w,
            clr_h,
            6.0 * s,
            if clear_armed {
                c_err
            } else if clr_hov {
                c_err.with_alpha(180)
            } else {
                c_surf
            },
        );
        canvas.stroke_rounded_rect(
            clr_x,
            clr_y,
            clr_w,
            clr_h,
            6.0 * s,
            1.0,
            if clear_armed || clr_hov {
                c_err
            } else {
                c_border
            },
        );
        self.text_engine.draw_text(
            canvas,
            &clear_lbl,
            clr_x as i32,
            clr_y as i32,
            clr_w as i32,
            clr_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.5 * s,
                bold: clr_hov || clear_armed,
                color: if clr_hov || clear_armed {
                    Color::WHITE
                } else {
                    c_sec
                },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        self.hits.push(HitRect {
            x: clr_x,
            y: clr_y,
            w: clr_w,
            h: clr_h,
            hit: ClipHit::ClearUnpinned,
        });

        // Live Search Input (shared TextInput with caret, selection, Ctrl+V, clear ×)
        let srch_y = hdr_h + 4.0 * s;
        let srch_h = 32.0 * s;
        let search_ph = vexel_i18n::t("clip.search_placeholder");
        let draw_res = self.search_input.render(
            canvas,
            &mut self.text_engine,
            pad,
            srch_y,
            w - pad * 2.0,
            srch_h,
            s,
            &self.theme,
            &search_ph,
            12.0 * s,
            None,
        );
        self.search_clear_rect = draw_res.action_rect;

        // Optional error banner if clipboard restore failed
        let mut list_y = srch_y + srch_h + 10.0 * s;
        if let Some(ref err_txt) = self.error_banner {
            let err_h = 22.0 * s;
            canvas.fill_rounded_rect(
                pad,
                list_y - 4.0 * s,
                w - pad * 2.0,
                err_h,
                5.0 * s,
                c_err.with_alpha(40),
            );
            self.text_engine.draw_text_ellipsized(
                canvas,
                err_txt,
                (pad + 8.0 * s) as i32,
                (list_y - 4.0 * s) as i32,
                (w - pad * 2.0 - 16.0 * s) as i32,
                err_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 10.5 * s,
                    bold: true,
                    color: c_err,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            list_y += err_h + 4.0 * s;
        }

        // Filtered History Cards
        let foot_h = 28.0 * s;
        let list_h = (h - list_y - foot_h - 6.0 * s).max(60.0);
        let row_h = 62.0 * s;
        let row_gap = 6.0 * s;
        let vis = ((list_h / (row_h + row_gap)).floor() as usize).max(1);
        self.visible_rows = vis;
        let has_sb = list.len() > vis;
        let sb_pad = if has_sb { 10.0 * s } else { 0.0 };

        if list.is_empty() {
            let empty_lbl = vexel_i18n::t(if self.store.entries.is_empty() {
                "clip.empty"
            } else {
                "clip.no_matches"
            });
            self.text_engine.draw_text(
                canvas,
                &empty_lbl,
                pad as i32,
                list_y as i32,
                (w - pad * 2.0) as i32,
                list_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * s,
                    color: c_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        } else {
            let start = self.scroll.min(list.len().saturating_sub(vis));
            let end = (start + vis).min(list.len());
            for (slot, abs_idx) in (start..end).enumerate() {
                let entry = &self.store.entries[list[abs_idx]];
                let ry = list_y + slot as f32 * (row_h + row_gap);
                let rw = w - pad * 2.0 - sb_pad;
                let is_sel = abs_idx == self.selected;
                let is_hov = self.hovered == Some(ClipHit::SelectRow(entry.id));

                let card_bg = if is_sel {
                    c_accent.with_alpha(48)
                } else if is_hov {
                    c_surf
                } else {
                    c_surf.with_alpha(205)
                };
                canvas.fill_rounded_rect(pad, ry, rw, row_h, 8.0 * s, card_bg);
                canvas.stroke_rounded_rect(
                    pad,
                    ry,
                    rw,
                    row_h,
                    8.0 * s,
                    if is_sel { 1.5 * s } else { 1.0 },
                    if is_sel { c_accent } else { c_border },
                );

                // Thumbnail preview for Image entries, or badge (TXT / PIN) for Text entries!
                let bx = pad + 10.0 * s;
                let mut left_used_w = 34.0 * s;
                let mut img_dims: Option<(u32, u32)> = None;
                if let ClipContent::Image { ref path, .. } = entry.content {
                    let cached = self
                        .thumb_cache
                        .entry(entry.id)
                        .or_insert_with(|| thumb::load(path, (52.0 * s) as u32));
                    if let Some((pix, ow, oh)) = cached {
                        img_dims = Some((*ow, *oh));
                        let thumb_h = (row_h - 14.0 * s).max(24.0);
                        let thumb_w = (thumb_h * 1.15).min(56.0 * s);
                        let ty = ry + (row_h - thumb_h) * 0.5;
                        canvas.draw_rgba_rounded(
                            &pix.rgba,
                            pix.width,
                            pix.height,
                            bx.round() as i32,
                            ty.round() as i32,
                            thumb_w.round() as i32,
                            thumb_h.round() as i32,
                            5.0 * s,
                        );
                        canvas.stroke_rounded_rect(
                            bx,
                            ty,
                            thumb_w,
                            thumb_h,
                            5.0 * s,
                            1.0,
                            c_border,
                        );
                        left_used_w = thumb_w;
                    }
                }
                if img_dims.is_none() {
                    let is_img = matches!(entry.content, ClipContent::Image { .. });
                    let badge_w = 34.0 * s;
                    let badge_h = 22.0 * s;
                    let by = ry + 10.0 * s;
                    let badge_col = if entry.pinned {
                        c_accent
                    } else if is_img {
                        c_ok.with_alpha(55)
                    } else {
                        c_accent.with_alpha(38)
                    };
                    canvas.fill_rounded_rect(bx, by, badge_w, badge_h, 5.0 * s, badge_col);
                    self.text_engine.draw_text(
                        canvas,
                        if entry.pinned {
                            "PIN"
                        } else if is_img {
                            "IMG"
                        } else {
                            "TXT"
                        },
                        bx as i32,
                        by as i32,
                        badge_w as i32,
                        badge_h as i32,
                        TextStyle {
                            font_family: mono_font,
                            monospace: true,
                            size: 9.5 * s,
                            bold: true,
                            color: if entry.pinned {
                                c_accent_txt
                            } else if is_img {
                                c_ok
                            } else {
                                c_accent
                            },
                            align: TextAlign::Center,
                        },
                    );
                }

                // Action buttons on right (Pin/Unpin + Delete)
                let del_w = 24.0 * s;
                let pin_w = 46.0 * s;
                let btn_h = 22.0 * s;
                let btn_y = ry + 8.0 * s;
                let del_x = pad + rw - del_w - 8.0 * s;
                let pin_x = del_x - pin_w - 4.0 * s;

                let (l1, l2_raw) = self
                    .previews
                    .entry(entry.id)
                    .or_insert_with(|| entry.preview_lines());
                let l2 = if let Some((ow, oh)) = img_dims {
                    format!("{ow}×{oh} px · {l2_raw}")
                } else {
                    l2_raw.clone()
                };
                let txt_x = bx + left_used_w + 10.0 * s;
                let txt_w = (pin_x - txt_x - 8.0 * s).max(40.0);

                self.text_engine.draw_text_ellipsized(
                    canvas,
                    l1,
                    txt_x as i32,
                    (ry + 8.0 * s) as i32,
                    txt_w as i32,
                    (22.0 * s) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * s,
                        bold: is_sel,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                self.text_engine.draw_text_ellipsized(
                    canvas,
                    &format!("{}  ·  {}", entry.age_label(), l2),
                    txt_x as i32,
                    (ry + 33.0 * s) as i32,
                    (rw - (txt_x - pad) - 10.0 * s) as i32,
                    (20.0 * s) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 10.5 * s,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );

                // Register card hit BEFORE pin/delete so buttons take priority
                self.hits.push(HitRect {
                    x: pad,
                    y: ry,
                    w: rw,
                    h: row_h,
                    hit: ClipHit::SelectRow(entry.id),
                });

                let pin_hov = self.hovered == Some(ClipHit::PinRow(entry.id));
                canvas.fill_rounded_rect(
                    pin_x,
                    btn_y,
                    pin_w,
                    btn_h,
                    5.0 * s,
                    if pin_hov || entry.pinned {
                        c_accent.with_alpha(64)
                    } else {
                        Color::rgba(0, 0, 0, 38)
                    },
                );
                let pin_lbl = if entry.pinned {
                    vexel_i18n::t("ux.btn_unpin")
                } else {
                    vexel_i18n::t("clip.pin")
                };
                self.text_engine.draw_text(
                    canvas,
                    &pin_lbl,
                    pin_x as i32,
                    btn_y as i32,
                    pin_w as i32,
                    btn_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.0 * s,
                        bold: entry.pinned,
                        color: if entry.pinned { c_accent } else { c_sec },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                self.hits.push(HitRect {
                    x: pin_x,
                    y: btn_y,
                    w: pin_w,
                    h: btn_h,
                    hit: ClipHit::PinRow(entry.id),
                });

                let del_hov = self.hovered == Some(ClipHit::DeleteRow(entry.id));
                canvas.fill_rounded_rect(
                    del_x,
                    btn_y,
                    del_w,
                    btn_h,
                    5.0 * s,
                    if del_hov {
                        c_err
                    } else {
                        Color::rgba(0, 0, 0, 38)
                    },
                );
                self.text_engine.draw_text(
                    canvas,
                    "×",
                    del_x as i32,
                    btn_y as i32,
                    del_w as i32,
                    btn_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * s,
                        color: if del_hov { Color::WHITE } else { c_muted },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                self.hits.push(HitRect {
                    x: del_x,
                    y: btn_y,
                    w: del_w,
                    h: btn_h,
                    hit: ClipHit::DeleteRow(entry.id),
                });
            }

            if let Some(sb) = ScrollbarMetrics::compute(
                w - pad - 5.0 * s,
                list_y,
                (4.0 * s).max(3.0),
                list_h,
                list.len(),
                vis,
                start,
                24.0 * s,
            ) {
                sb.render(canvas, false, false, &self.theme);
            }
        }

        // Footer hint + item count (`3 / 42`)
        let footer_hint = if list.is_empty() {
            vexel_i18n::t("clip.footer_hint")
        } else {
            format!(
                "{}/{}  ·  {}",
                (self.selected + 1).min(list.len()),
                list.len(),
                vexel_i18n::t("clip.footer_hint")
            )
        };
        self.text_engine.draw_text(
            canvas,
            &footer_hint,
            pad as i32,
            (h - foot_h) as i32,
            (w - pad * 2.0) as i32,
            foot_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 10.5 * s,
                color: c_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        if self.settings_modal.open {
            let modal_rows = Self::build_settings_rows(&self.app_cfg);
            let title = vexel_i18n::t("ux.clip_set_title");
            let subtitle = app_config_display_path("clip");
            let reset_lbl = vexel_i18n::t("ux.app_set_reset");
            let done_lbl = vexel_i18n::t("ux.app_set_done");
            self.settings_modal.render(
                canvas,
                &mut self.text_engine,
                phys_w as f32,
                phys_h as f32,
                ui_layout_scale(factor),
                &self.theme,
                &title,
                &subtitle,
                &reset_lbl,
                &done_lbl,
                &modal_rows,
            );
        }

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let wl_surf = self.layer.wl_surface();
            self.scale.apply(wl_surf, POPUP_W, POPUP_H);
            let _ = buffer.attach_to(wl_surf);
            wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            wl_surf.commit();
        }
        self.dirty = false;
    }
}

fn query_wm_theme() -> Option<Theme> {
    let sock = default_socket_path();
    let mut stream = UnixStream::connect(sock).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(1, IpcMethod::GetTheme);
    let line = serde_json::to_string(&req).ok()?;
    writeln!(stream, "{line}").ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    resp.result.and_then(|v| serde_json::from_value(v).ok())
}

fn ingest_from_stdin(is_png: bool) {
    // Read one byte past the limit at most: a huge selection (a whole log file, a raw
    // photo) is rejected by the store anyway and must not be buffered in full first.
    let limit = if is_png {
        store::MAX_PNG_BYTES
    } else {
        store::MAX_TEXT_BYTES
    };
    let mut buf = Vec::new();
    let read = std::io::stdin()
        .take(limit as u64 + 1)
        .read_to_end(&mut buf);
    if read.is_err() || buf.is_empty() || buf.len() > limit {
        return;
    }
    if let Err(error) = ClipStore::update(|store| {
        if is_png {
            store.push_png(&buf)
        } else {
            store.push_text(String::from_utf8_lossy(&buf).into_owned())
        }
    }) {
        error!(%error, "cannot update clipboard history");
    }
}

impl CompositorHandler for ClipApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if self.scale.set_integer_scale(new_factor) {
            self.dirty = true;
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
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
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

impl OutputHandler for ClipApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for ClipApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.exit = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &LayerSurface,
        _: LayerSurfaceConfigure,
        _: u32,
    ) {
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for ClipApp {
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

impl KeyboardHandler for ClipApp {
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
        self.exit = true;
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        if ctrl && !self.modifiers.alt && !shift && event.keysym == Keysym::comma {
            self.settings_modal.toggle();
            self.dirty = true;
            return;
        }
        if self.settings_modal.open {
            if event.keysym == Keysym::Escape {
                self.settings_modal.close();
                self.dirty = true;
            }
            return;
        }
        match event.keysym {
            Keysym::Escape => {
                if !self.search_input.is_empty() {
                    self.search_input.clear();
                    self.search_changed();
                } else {
                    self.exit = true;
                }
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.activate_selected();
                return;
            }
            Keysym::z | Keysym::Z if ctrl => {
                self.undo_last_delete();
                return;
            }
            Keysym::p | Keysym::P if ctrl => {
                let list = &self.matches;
                if let Some(&idx) = list.get(self.selected) {
                    let id = self.store.entries[idx].id;
                    self.toggle_pin_preserving_selection(id);
                }
                return;
            }
            Keysym::Delete if ctrl && shift => {
                self.clear_unpinned_confirmed();
                return;
            }
            Keysym::Delete if self.search_input.is_empty() => {
                let list = &self.matches;
                if let Some(&idx) = list.get(self.selected) {
                    let id = self.store.entries[idx].id;
                    self.delete_entry_with_undo(id);
                }
                return;
            }
            _ => {
                // Quick-pick Ctrl+1..9
                if ctrl {
                    if let Some(ch) = event.keysym.key_char() {
                        if let Some(d) = ch.to_digit(10) {
                            if d >= 1 {
                                let idx = (d - 1) as usize;
                                let list = &self.matches;
                                if let Some(&entry_idx) = list.get(idx) {
                                    let entry = self.store.entries[entry_idx].clone();
                                    self.activate_entry(&entry);
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
        if self.apply_repeatable_key(event.keysym, event.utf8.as_deref()) {
            self.key_repeater
                .on_press((event.raw_code, event.keysym, event.utf8));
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

impl PointerHandler for ClipApp {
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
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        if self.settings_modal.on_pointer_motion(px, py, ui_s) {
                            self.dirty = true;
                        }
                        continue;
                    }
                    let h = self.hit_test(px, py);
                    if h != self.hovered {
                        self.hovered = h;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.settings_modal.open && self.settings_modal.clear_hover() {
                        self.dirty = true;
                    }
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    if self.settings_modal.open {
                        let ui_s = ui_layout_scale(bs as f32);
                        let (redraw, action) = self.settings_modal.on_pointer_press(px, py, ui_s);
                        if let Some(act) = action {
                            self.handle_settings_action(act);
                        } else if redraw {
                            self.dirty = true;
                        }
                        continue;
                    }
                    if let Some(clr) = self.search_clear_rect {
                        if clr.contains(px, py) {
                            self.search_input.clear();
                            self.search_changed();
                            continue;
                        }
                    }
                    match self.hit_test(px, py) {
                        Some(ClipHit::ClearUnpinned) => {
                            self.clear_unpinned_confirmed();
                        }
                        Some(ClipHit::PinRow(id)) => {
                            self.toggle_pin_preserving_selection(id);
                        }
                        Some(ClipHit::DeleteRow(id)) => {
                            self.delete_entry_with_undo(id);
                        }
                        Some(ClipHit::SelectRow(id)) => {
                            if let Some(e) = self.store.entries.iter().find(|e| e.id == id).cloned()
                            {
                                self.activate_entry(&e);
                            } else {
                                self.exit = true;
                            }
                        }
                        None => {}
                    }
                }
                PointerEventKind::Release { button, .. } if button == BTN_LEFT => {
                    if self.settings_modal.on_pointer_release() {
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    if self.settings_modal.open {
                        let px_delta = if vertical.discrete != 0 {
                            (vertical.discrete as f32) * 36.0 * bs as f32
                        } else {
                            (vertical.absolute as f32) * 2.5 * bs as f32
                        };
                        if self.settings_modal.scroll_by(px_delta) {
                            self.dirty = true;
                        }
                        continue;
                    }
                    let delta = if vertical.discrete != 0 {
                        self.scroll_accum = 0.0;
                        vertical.discrete
                    } else if vertical.absolute.abs() > 0.001 {
                        // Accumulate fine touchpad pixel deltas (~18px per row) so ThinkPad touchpad scrolling feels smooth
                        self.scroll_accum += vertical.absolute;
                        let steps = (self.scroll_accum / 18.0).trunc() as i32;
                        if steps != 0 {
                            self.scroll_accum -= (steps as f64) * 18.0;
                        }
                        steps
                    } else {
                        0
                    };
                    if delta != 0 {
                        let total = self.matches.len();
                        let max_scroll = total.saturating_sub(self.visible_rows.max(1));
                        self.scroll = (self.scroll as isize + delta as isize)
                            .clamp(0, max_scroll as isize)
                            as usize;
                        self.dirty = true;
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for ClipApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(ClipApp);
vexel_ui::delegate_fractional_scale!(ClipApp);

impl vexel_ui::FractionalScaleHandler for ClipApp {
    fn fractional_scale_changed(&mut self, _surface: &wl_surface::WlSurface, _factor: f64) {
        self.dirty = true;
    }
}
delegate_output!(ClipApp);
delegate_shm!(ClipApp);
delegate_seat!(ClipApp);
delegate_keyboard!(ClipApp);
delegate_pointer!(ClipApp);
delegate_layer!(ClipApp);
delegate_registry!(ClipApp);

impl ProvidesRegistryState for ClipApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    vexel_i18n::init();

    if std::env::args().any(|a| a == "--ingest-text") {
        ingest_from_stdin(false);
        return;
    }
    if std::env::args().any(|a| a == "--ingest-png") {
        ingest_from_stdin(true);
        return;
    }

    let (store, error_banner) = match ClipStore::load() {
        Ok(store) => (store, None),
        Err(error) => {
            error!(%error, "cannot load clipboard history");
            (
                ClipStore::default(),
                Some(vexel_i18n::t("clip.history_failed")),
            )
        }
    };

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

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let layer_shell = LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1 unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");
    let pool = SlotPool::new((POPUP_W * POPUP_H * 4 * 4) as usize, &shm).expect("shm pool");

    let wl_surface = compositor_state.create_surface(&qh);
    let scale = vexel_ui::FractionalScaling::bind(&globals, &qh).surface(&wl_surface, &qh);
    let layer =
        layer_shell.create_layer_surface(&qh, wl_surface, Layer::Overlay, Some("vexel-clip"), None);
    layer.set_size(POPUP_W, POPUP_H);
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    layer.commit();

    let theme = query_wm_theme().unwrap_or_else(|| {
        Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
    });

    let mut app = ClipApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        layer_shell,
        layer,
        pool,
        scale,
        configured: false,
        dirty: true,
        exit: false,
        theme,
        app_cfg: ClipAppConfig::load(),
        settings_modal: SettingsModalState::new(),
        matches: store.matching_indices(""),
        previews: HashMap::new(),
        store,
        search_input: TextInput::new(),
        search_clear_rect: None,
        thumb_cache: HashMap::new(),
        confirm_clear_at: None,
        last_deleted: None,
        error_banner,
        selected: 0,
        scroll: 0,
        scroll_accum: 0.0,
        visible_rows: 6,
        hovered: None,
        hits: Vec::with_capacity(32),
        text_engine: TextEngine::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        key_repeater: KeyRepeater::desktop_default(),
    };

    while !app.exit {
        if event_queue.dispatch_pending(&mut app).is_err() || app.exit {
            break;
        }
        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.apply_repeatable_key(sym, utf8.as_deref());
        }
        if let Some(at) = app.confirm_clear_at {
            if at.elapsed() > Duration::from_secs(4) {
                app.confirm_clear_at = None;
                app.dirty = true;
            }
        }
        if app.dirty && app.configured {
            app.render();
        }
        let _ = conn.flush();
        if app.exit {
            break;
        }

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Only the "confirm clear" timeout is timer-driven; everything else arrives over
            // the Wayland fd, so block until then.
            let idle = match app.confirm_clear_at {
                Some(at) => {
                    (Duration::from_secs(4)
                        .saturating_sub(at.elapsed())
                        .as_millis() as i32)
                        + 2
                }
                None => 60_000,
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(idle);
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 {
                if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (pfd.revents & libc::POLLIN) != 0 {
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
}
