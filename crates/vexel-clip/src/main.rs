mod store;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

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
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme};
use vexel_ui::{Canvas, Color, KeyRepeater, TextAlign, TextEngine, TextStyle};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::store::{
    read_live_clipboard, restore_to_clipboard, ClipContent, ClipEntry, ClipStore, LiveClipboard,
};

const BTN_LEFT: u32 = 0x110;
const BUF_SCALE: u32 = 2;
const POPUP_W: u32 = 468;
const POPUP_H: u32 = 528;
const FALLBACK_THEME_TOML: &str = include_str!("../../../themes/slate-carbon.toml");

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
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    store: ClipStore,
    query: String,
    selected: usize,
    scroll: usize,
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
    fn filtered_entries(&self) -> Vec<ClipEntry> {
        self.store
            .entries
            .iter()
            .filter(|e| e.matches_query(&self.query))
            .cloned()
            .collect()
    }

    fn move_sel(&mut self, delta: isize) {
        let total = self.filtered_entries().len();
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

    fn activate_selected(&mut self) {
        let list = self.filtered_entries();
        if let Some(entry) = list.get(self.selected) {
            restore_to_clipboard(entry);
            info!(id = entry.id, "restored clipboard history entry");
        }
        self.exit = true;
    }

    fn apply_repeatable_key(&mut self, sym: Keysym, utf8: Option<&str>) -> bool {
        match sym {
            Keysym::Up => {
                self.move_sel(-1);
                true
            }
            Keysym::Down => {
                self.move_sel(1);
                true
            }
            Keysym::BackSpace => {
                if self.query.pop().is_some() {
                    self.selected = 0;
                    self.scroll = 0;
                    self.dirty = true;
                }
                true
            }
            _ => {
                if let Some(txt) = utf8 {
                    let clean: String = txt.chars().filter(|c| !c.is_control()).collect();
                    if !clean.is_empty() {
                        self.query.push_str(&clean);
                        self.selected = 0;
                        self.scroll = 0;
                        self.dirty = true;
                        return true;
                    }
                }
                false
            }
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

        let phys_w = POPUP_W * BUF_SCALE;
        let phys_h = POPUP_H * BUF_SCALE;
        let s = BUF_SCALE as f32;
        let w = phys_w as f32;
        let h = phys_h as f32;

        let list = self.filtered_entries();
        if self.canvas.is_none() {
            self.canvas = Canvas::new(phys_w, phys_h);
        }
        let Some(canvas) = self.canvas.as_mut() else {
            return;
        };

        let is_fluent = self.theme.effects.blur_radius > 0;
        let c_bg_raw = Color::from_hex_or(&self.theme.colors.bg, Color::rgba(19, 22, 30, 255));
        let c_bg = if is_fluent { c_bg_raw.with_alpha(232) } else { c_bg_raw.with_alpha(250) };
        let c_surf = Color::from_hex_or(&self.theme.colors.surface, Color::rgba(28, 33, 44, 255));
        let c_border = if is_fluent {
            Color::rgba(158, 184, 236, 72)
        } else {
            Color::from_hex_or(&self.theme.colors.border, Color::rgba(46, 52, 68, 255))
        };
        let c_accent = Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
        let c_text = Color::from_hex_or(&self.theme.colors.text_primary, Color::WHITE);
        let c_sec = Color::from_hex_or(&self.theme.colors.text_secondary, Color::rgba(160, 170, 190, 255));
        let c_muted = Color::from_hex_or(&self.theme.colors.text_muted, Color::rgba(108, 118, 138, 255));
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
        self.text_engine.draw_text(
            canvas,
            "Zwischenablage",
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

        let clr_w = 78.0 * s;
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
            if clr_hov { c_err.with_alpha(180) } else { c_surf },
        );
        canvas.stroke_rounded_rect(clr_x, clr_y, clr_w, clr_h, 6.0 * s, 1.0, if clr_hov { c_err } else { c_border });
        self.text_engine.draw_text(
            canvas,
            "Leeren",
            clr_x as i32,
            clr_y as i32,
            clr_w as i32,
            clr_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 11.0 * s,
                bold: clr_hov,
                color: if clr_hov { Color::WHITE } else { c_sec },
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

        // Live Search Input
        let srch_y = hdr_h + 4.0 * s;
        let srch_h = 32.0 * s;
        canvas.fill_rounded_rect(pad, srch_y, w - pad * 2.0, srch_h, 7.0 * s, c_surf);
        canvas.stroke_rounded_rect(pad, srch_y, w - pad * 2.0, srch_h, 7.0 * s, 1.0, c_accent);
        let q_txt = if self.query.is_empty() {
            "Verlauf durchsuchen..."
        } else {
            self.query.as_str()
        };
        self.text_engine.draw_text(
            canvas,
            q_txt,
            (pad + 10.0 * s) as i32,
            srch_y as i32,
            (w - pad * 2.0 - 20.0 * s) as i32,
            srch_h as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.0 * s,
                color: if self.query.is_empty() { c_muted } else { c_text },
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        // Filtered History Cards
        let list_y = srch_y + srch_h + 10.0 * s;
        let foot_h = 28.0 * s;
        let list_h = (h - list_y - foot_h - 6.0 * s).max(60.0);
        let row_h = 62.0 * s;
        let row_gap = 6.0 * s;
        let vis = ((list_h / (row_h + row_gap)).floor() as usize).max(1);
        self.visible_rows = vis;

        if list.is_empty() {
            self.text_engine.draw_text(
                canvas,
                "Noch keine Einträge — kopiere Text oder einen Screenshot!",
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
                let entry = &list[abs_idx];
                let ry = list_y + slot as f32 * (row_h + row_gap);
                let rw = w - pad * 2.0;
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

                // Badge (TXT / IMG / PIN)
                let is_img = matches!(entry.content, ClipContent::Image { .. });
                let badge_w = 34.0 * s;
                let badge_h = 22.0 * s;
                let bx = pad + 10.0 * s;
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

                // Action buttons on right (Pin + Delete)
                let del_w = 24.0 * s;
                let pin_w = 36.0 * s;
                let btn_h = 22.0 * s;
                let btn_y = ry + 8.0 * s;
                let del_x = pad + rw - del_w - 8.0 * s;
                let pin_x = del_x - pin_w - 4.0 * s;

                let (l1, l2) = entry.preview_lines();
                let txt_x = bx + badge_w + 10.0 * s;
                let txt_w = (pin_x - txt_x - 8.0 * s).max(40.0);

                self.text_engine.draw_text(
                    canvas,
                    &l1,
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
                self.text_engine.draw_text(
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
                    if pin_hov || entry.pinned { c_accent.with_alpha(64) } else { Color::rgba(0, 0, 0, 38) },
                );
                self.text_engine.draw_text(
                    canvas,
                    "Pin",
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
                    if del_hov { c_err } else { Color::rgba(0, 0, 0, 38) },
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
        }

        // Footer hint
        self.text_engine.draw_text(
            canvas,
            "Enter Kopieren · Ctrl+P Anpinnen · Del Löschen · Esc Schließen",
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

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Argb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let wl_surf = self.layer.wl_surface();
            wl_surf.set_buffer_scale(BUF_SCALE as i32);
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

fn run_daemon() {
    info!("vexel-clip daemon running (watching Wayland clipboard)");
    let mut last_hash: u64 = 0;
    loop {
        if let Some(live) = read_live_clipboard() {
            let mut store = ClipStore::load();
            let changed = match live {
                LiveClipboard::Text(t) => {
                    use std::collections::hash_map::DefaultHasher;
                    use std::hash::{Hash, Hasher};
                    let mut h = DefaultHasher::new();
                    t.hash(&mut h);
                    let cur = h.finish();
                    if cur != last_hash {
                        last_hash = cur;
                        store.push_text(t)
                    } else {
                        false
                    }
                }
                LiveClipboard::Png(bytes) => {
                    use std::collections::hash_map::DefaultHasher;
                    use std::hash::{Hash, Hasher};
                    let mut h = DefaultHasher::new();
                    bytes.hash(&mut h);
                    let cur = h.finish();
                    if cur != last_hash {
                        last_hash = cur;
                        store.push_png(&bytes)
                    } else {
                        false
                    }
                }
            };
            if changed {
                store.save();
            }
        }
        thread::sleep(Duration::from_millis(450));
    }
}

impl CompositorHandler for ClipApp {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {
        self.dirty = true;
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for ClipApp {
    fn output_state(&mut self) -> &mut OutputState { &mut self.output_state }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for ClipApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) { self.exit = true; }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface, _: LayerSurfaceConfigure, _: u32) {
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for ClipApp {
    fn seat_state(&mut self) -> &mut SeatState { &mut self.seat_state }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) { self.keyboard = Some(kb); }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) { self.pointer = Some(ptr); }
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard { if let Some(kb) = self.keyboard.take() { kb.release(); } }
        if capability == Capability::Pointer { if let Some(ptr) = self.pointer.take() { ptr.release(); } }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for ClipApp {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.key_repeater.clear();
        self.exit = true;
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        let ctrl = self.modifiers.ctrl;
        let shift = self.modifiers.shift;
        match event.keysym {
            Keysym::Escape => {
                self.exit = true;
                return;
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.activate_selected();
                return;
            }
            Keysym::p | Keysym::P if ctrl => {
                let list = self.filtered_entries();
                if let Some(e) = list.get(self.selected) {
                    self.store.toggle_pin(e.id);
                    self.dirty = true;
                }
                return;
            }
            Keysym::Delete => {
                if ctrl && shift {
                    self.store.clear_unpinned();
                    self.selected = 0;
                    self.scroll = 0;
                    self.dirty = true;
                } else {
                    let list = self.filtered_entries();
                    if let Some(e) = list.get(self.selected) {
                        self.store.delete(e.id);
                        let new_len = self.filtered_entries().len();
                        self.selected = self.selected.min(new_len.saturating_sub(1));
                        self.dirty = true;
                    }
                }
                return;
            }
            _ => {}
        }
        if self.apply_repeatable_key(event.keysym, event.utf8.as_deref()) {
            self.key_repeater.on_press((event.raw_code, event.keysym, event.utf8));
        }
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key_repeater.on_release_if(|(code, _, _)| *code == event.raw_code);
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: u32) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for ClipApp {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for ev in events {
            let px = (ev.position.0 * BUF_SCALE as f64) as f32;
            let py = (ev.position.1 * BUF_SCALE as f64) as f32;
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let h = self.hit_test(px, py);
                    if h != self.hovered {
                        self.hovered = h;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    match self.hit_test(px, py) {
                        Some(ClipHit::ClearUnpinned) => {
                            self.store.clear_unpinned();
                            self.selected = 0;
                            self.scroll = 0;
                            self.dirty = true;
                        }
                        Some(ClipHit::PinRow(id)) => {
                            self.store.toggle_pin(id);
                            self.dirty = true;
                        }
                        Some(ClipHit::DeleteRow(id)) => {
                            self.store.delete(id);
                            let new_len = self.filtered_entries().len();
                            self.selected = self.selected.min(new_len.saturating_sub(1));
                            self.dirty = true;
                        }
                        Some(ClipHit::SelectRow(id)) => {
                            if let Some(e) = self.store.entries.iter().find(|e| e.id == id) {
                                restore_to_clipboard(e);
                            }
                            self.exit = true;
                        }
                        None => {}
                    }
                }
                PointerEventKind::Axis { vertical, .. } => {
                    let delta = if vertical.discrete != 0 {
                        vertical.discrete
                    } else if vertical.absolute.abs() > 0.1 {
                        if vertical.absolute > 0.0 { 1 } else { -1 }
                    } else {
                        0
                    };
                    if delta != 0 {
                        let total = self.filtered_entries().len();
                        let max_scroll = total.saturating_sub(self.visible_rows.max(1));
                        self.scroll = (self.scroll as isize + delta as isize)
                            .clamp(0, max_scroll as isize) as usize;
                        self.dirty = true;
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for ClipApp {
    fn shm_state(&mut self) -> &mut Shm { &mut self.shm }
}

delegate_compositor!(ClipApp);
delegate_output!(ClipApp);
delegate_shm!(ClipApp);
delegate_seat!(ClipApp);
delegate_keyboard!(ClipApp);
delegate_pointer!(ClipApp);
delegate_layer!(ClipApp);
delegate_registry!(ClipApp);

impl ProvidesRegistryState for ClipApp {
    fn registry(&mut self) -> &mut RegistryState { &mut self.registry_state }
    registry_handlers![OutputState, SeatState];
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    if std::env::args().any(|a| a == "--daemon") {
        run_daemon();
        return;
    }

    // Snapshot live clipboard immediately on open so even brand-new copies appear right away
    let mut store = ClipStore::load();
    if let Some(live) = read_live_clipboard() {
        let changed = match live {
            LiveClipboard::Text(t) => store.push_text(t),
            LiveClipboard::Png(b) => store.push_png(&b),
        };
        if changed {
            store.save();
        }
    }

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
    let layer = layer_shell.create_layer_surface(
        &qh,
        wl_surface,
        Layer::Overlay,
        Some("vexel-clip"),
        None,
    );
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
        configured: false,
        dirty: true,
        exit: false,
        theme,
        store,
        query: String::new(),
        selected: 0,
        scroll: 0,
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
        if event_queue.dispatch_pending(&mut app).is_err() {
            break;
        }
        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            app.apply_repeatable_key(sym, utf8.as_deref());
        }
        if app.dirty && app.configured {
            app.render();
        }
        let _ = conn.flush();

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(100);
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 && (pfd.revents & libc::POLLIN) != 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}
