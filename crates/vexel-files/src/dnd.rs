//! Drag-and-drop and file copy/paste with other applications (wl_data_device).
//!
//! * Dragging files out starts a real Wayland drag offering `text/uri-list`, so files
//!   can be dropped into browsers, mail clients, terminals or other file managers.
//!   Drops back onto our own window are handled internally (move, Ctrl = copy).
//! * Files dragged in from other apps are copied (Shift = move) into the folder under
//!   the pointer.
//! * Ctrl+C / Ctrl+X also publish the files on the Wayland clipboard
//!   (`x-special/gnome-copied-files`, `text/uri-list`, plain paths); Ctrl+V pastes
//!   files copied in other file managers once our own clipboard is empty.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use smithay_client_toolkit::{
    data_device_manager::{
        data_device::DataDeviceHandler,
        data_offer::{DataOfferHandler, DragOffer},
        data_source::DataSourceHandler,
        WritePipe,
    },
    reexports::client::{
        protocol::{
            wl_data_device::WlDataDevice, wl_data_device_manager::DndAction,
            wl_data_source::WlDataSource, wl_surface::WlSurface,
        },
        Connection, QueueHandle,
    },
};

use smithay_client_toolkit::shell::WaylandSurface;

use crate::FilesApp;

pub const URI_LIST: &str = "text/uri-list";
pub const GNOME_COPIED: &str = "x-special/gnome-copied-files";
pub const TEXT_UTF8: &str = "text/plain;charset=utf-8";

/// Data that arrived from another application.
pub enum DndEvent {
    /// Files dropped onto `dst_dir`.
    Dropped {
        dst_dir: PathBuf,
        paths: Vec<PathBuf>,
        is_move: bool,
    },
    /// Files read from the Wayland clipboard for a paste into `dst_dir`.
    Pasted {
        dst_dir: PathBuf,
        paths: Vec<PathBuf>,
        is_cut: bool,
    },
}

/// State of a drag that is currently over our window.
#[derive(Debug, Clone)]
pub struct DndIn {
    pub own: bool,
    pub accepts: bool,
}

/// Decodes `%XX` escapes byte-wise; anything that is not a valid escape stays as is.
pub fn percent_decode_bytes(input: &[u8]) -> Vec<u8> {
    fn hex(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' && i + 2 < input.len() {
            if let (Some(h), Some(l)) = (hex(input[i + 1]), hex(input[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

pub fn decode_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri.trim().strip_prefix("file://")?;
    // Skip an optional host part (file://hostname/path).
    let path = &rest[rest.find('/')?..];
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(std::ffi::OsString::from_vec(
        percent_decode_bytes(path.as_bytes()),
    )))
}

/// Parses `text/uri-list` (or the URI lines of `x-special/gnome-copied-files`).
pub fn parse_uri_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(decode_uri)
        .collect()
}

/// Parses `x-special/gnome-copied-files`: `copy|cut` followed by URIs.
pub fn parse_gnome_copied(text: &str) -> (bool, Vec<PathBuf>) {
    let mut lines = text.lines();
    let is_cut = lines.next().map(str::trim) == Some("cut");
    (
        is_cut,
        parse_uri_list(&lines.collect::<Vec<_>>().join("\n")),
    )
}

pub fn encode_for(mime: &str, paths: &[PathBuf], is_cut: bool) -> String {
    let uris: Vec<String> = paths.iter().map(|p| crate::mime::file_uri(p)).collect();
    match mime {
        URI_LIST => {
            let mut s = uris.join("\r\n");
            s.push_str("\r\n");
            s
        }
        GNOME_COPIED => format!(
            "{}\n{}",
            if is_cut { "cut" } else { "copy" },
            uris.join("\n")
        ),
        _ => paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn write_async(mut pipe: WritePipe, data: String) {
    let _ = std::thread::Builder::new()
        .name("vexel-dnd-send".into())
        .spawn(move || {
            let _ = pipe.write_all(data.as_bytes());
        });
}

/// Reads a whole pipe on a helper thread (with a timeout so a stuck source cannot pin
/// a thread forever) and hands the text to `done`.
fn read_async(mut pipe: impl Read + Send + 'static, done: impl FnOnce(String) + Send + 'static) {
    let _ = std::thread::Builder::new()
        .name("vexel-dnd-recv".into())
        .spawn(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                let _ = tx.send(buf);
            });
            if let Ok(buf) = rx.recv_timeout(Duration::from_secs(10)) {
                done(String::from_utf8_lossy(&buf).into_owned());
            }
        });
}

impl FilesApp {
    /// Starts a Wayland drag for `paths` (called once the pointer moved far enough).
    pub(crate) fn start_wayland_drag(&mut self, qh: &QueueHandle<Self>) -> bool {
        let (Some(mgr), Some(device)) =
            (self.data_device_manager.as_ref(), self.data_device.as_ref())
        else {
            return false;
        };
        let Some((_, paths, _)) = self.drag_source.as_ref() else {
            return false;
        };
        if paths.is_empty() {
            return false;
        }
        let source = mgr.create_drag_and_drop_source(
            qh,
            [URI_LIST, TEXT_UTF8],
            DndAction::Copy | DndAction::Move,
        );
        source.start_drag(
            device,
            self.window.wl_surface(),
            None,
            self.last_pointer_serial,
        );
        self.drag_out = Some(source);
        true
    }

    /// Publishes `paths` on the Wayland clipboard (after Ctrl+C / Ctrl+X).
    pub(crate) fn publish_clipboard(
        &mut self,
        qh: &QueueHandle<Self>,
        paths: Vec<PathBuf>,
        is_cut: bool,
    ) {
        let (Some(mgr), Some(device)) =
            (self.data_device_manager.as_ref(), self.data_device.as_ref())
        else {
            return;
        };
        let source = mgr.create_copy_paste_source(qh, [GNOME_COPIED, URI_LIST, TEXT_UTF8]);
        source.set_selection(device, self.last_key_serial);
        self.copy_source = Some((source, paths, is_cut));
    }

    /// Takes a cut that was just pasted off the Wayland clipboard: the files are no
    /// longer where it says.
    pub(crate) fn drop_cut_selection(&mut self) {
        if !self.copy_source.as_ref().is_some_and(|(_, _, cut)| *cut) {
            return;
        }
        if let Some(device) = self.data_device.as_ref() {
            device.unset_selection(self.last_key_serial);
        }
        self.copy_source = None;
    }

    /// Reads files from another app's clipboard selection into `dst_dir`.
    /// Returns `false` when the selection has no files.
    pub(crate) fn paste_from_wayland(&mut self, dst_dir: PathBuf) -> bool {
        let Some(offer) = self
            .data_device
            .as_ref()
            .and_then(|d| d.data().selection_offer())
        else {
            return false;
        };
        let mime = offer.with_mime_types(|m| {
            if m.iter().any(|t| t == GNOME_COPIED) {
                Some(GNOME_COPIED)
            } else if m.iter().any(|t| t == URI_LIST) {
                Some(URI_LIST)
            } else {
                None
            }
        });
        let Some(mime) = mime else { return false };
        let Ok(pipe) = offer.receive(mime.to_string()) else {
            return false;
        };
        let tx: Sender<DndEvent> = self.dnd_tx.clone();
        read_async(pipe, move |text| {
            let (is_cut, paths) = if mime == GNOME_COPIED {
                parse_gnome_copied(&text)
            } else {
                (false, parse_uri_list(&text))
            };
            if !paths.is_empty() {
                let _ = tx.send(DndEvent::Pasted {
                    dst_dir,
                    paths,
                    is_cut,
                });
                crate::waker::wake();
            }
        });
        true
    }

    pub(crate) fn wayland_clipboard_has_files(&self) -> bool {
        self.copy_source.is_none()
            && self
                .data_device
                .as_ref()
                .and_then(|d| d.data().selection_offer())
                .is_some_and(|o| {
                    o.with_mime_types(|m| m.iter().any(|t| t == GNOME_COPIED || t == URI_LIST))
                })
    }

    fn update_drag_offer(&mut self, offer: &DragOffer) {
        let own = self.drag_out.is_some();
        let accepts = offer.with_mime_types(|m| m.iter().any(|t| t == URI_LIST));
        if accepts {
            offer.accept_mime_type(offer.serial, Some(URI_LIST.to_string()));
            // Inside our window a drag moves (Ctrl copies); from other apps it copies
            // (Shift moves), like the common desktop convention.
            let preferred = if own {
                if self.modifiers.ctrl {
                    DndAction::Copy
                } else {
                    DndAction::Move
                }
            } else if self.modifiers.shift {
                DndAction::Move
            } else {
                DndAction::Copy
            };
            offer.set_actions(DndAction::Copy | DndAction::Move, preferred);
        } else {
            offer.accept_mime_type(offer.serial, None);
        }
        self.dnd_in = Some(DndIn { own, accepts });
    }

    fn drag_motion(&mut self, x: f64, y: f64) {
        self.last_pointer_pos = (x, y);
        let next = self.renderer.hit_test(x, y);
        if next != self.renderer.hovered || self.dnd_in.is_some() {
            self.renderer.hovered = next;
        }
        self.dirty = true;
    }

    pub(crate) fn drain_dnd_events(&mut self) {
        while let Ok(ev) = self.dnd_rx.try_recv() {
            match ev {
                DndEvent::Dropped {
                    dst_dir,
                    paths,
                    is_move,
                } => {
                    if let Some(offer) = self.pending_drop_offer.take() {
                        offer.finish();
                        offer.destroy();
                    }
                    let verb = if is_move {
                        vexel_i18n::t("files.status.moved")
                    } else {
                        vexel_i18n::t("files.status.copied_verb")
                    };
                    self.spawn_file_batch(paths, dst_dir, is_move, verb);
                }
                DndEvent::Pasted {
                    dst_dir,
                    paths,
                    is_cut,
                } => {
                    let verb = if is_cut {
                        vexel_i18n::t("files.status.moved")
                    } else {
                        vexel_i18n::t("files.status.pasted_verb")
                    };
                    self.spawn_file_batch(paths, dst_dir, is_cut, verb);
                }
            }
        }
    }
}

impl DataDeviceHandler for FilesApp {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        device: &WlDataDevice,
        x: f64,
        y: f64,
        _: &WlSurface,
    ) {
        let offer = self
            .data_device
            .as_ref()
            .filter(|d| d.inner() == device)
            .and_then(|d| d.data().drag_offer());
        if let Some(offer) = offer {
            self.update_drag_offer(&offer);
        }
        self.drag_motion(x, y);
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.dnd_in = None;
        self.renderer.hovered = None;
        self.dirty = true;
    }

    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64) {
        if let Some(offer) = self
            .data_device
            .as_ref()
            .and_then(|d| d.data().drag_offer())
        {
            self.update_drag_offer(&offer);
        }
        self.drag_motion(x, y);
    }

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let Some(offer) = self
            .data_device
            .as_ref()
            .and_then(|d| d.data().drag_offer())
        else {
            return;
        };
        let (x, y) = (offer.x, offer.y);
        self.dnd_in = None;
        self.dirty = true;

        if self.drag_out.is_some() {
            // Our own drag ended over our window: no data transfer needed.
            if let Some((src_pane, src_paths, press_pos)) = self.drag_source.take() {
                let dist = (x - press_pos.0).hypot(y - press_pos.1);
                if dist >= 10.0 {
                    if let Some(dst) = self.drop_target_dir(x, y, Some(src_pane)) {
                        let is_copy = self.modifiers.ctrl;
                        self.complete_drag_drop(src_pane, src_paths, dst, is_copy);
                    }
                }
            }
            offer.finish();
            offer.destroy();
            return;
        }

        let Some(dst_dir) = self.drop_target_dir(x, y, None) else {
            offer.destroy();
            return;
        };
        let is_move = offer.selected_action == DndAction::Move;
        let Ok(pipe) = offer.receive(URI_LIST.to_string()) else {
            offer.destroy();
            return;
        };
        self.pending_drop_offer = Some(offer);
        let tx = self.dnd_tx.clone();
        read_async(pipe, move |text| {
            let paths = parse_uri_list(&text);
            if !paths.is_empty() {
                let _ = tx.send(DndEvent::Dropped {
                    dst_dir,
                    paths,
                    is_move,
                });
                crate::waker::wake();
            }
        });
    }
}

impl DataOfferHandler for FilesApp {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        offer: &mut DragOffer,
        _: DndAction,
    ) {
        self.update_drag_offer(offer);
    }

    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl DataSourceHandler for FilesApp {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        mime: String,
        fd: WritePipe,
    ) {
        if let Some((cp, paths, is_cut)) = &self.copy_source {
            if cp.inner() == source {
                write_async(fd, encode_for(&mime, paths, *is_cut));
                return;
            }
        }
        if self.drag_out.as_ref().is_some_and(|d| d.inner() == source) {
            if let Some((_, paths, _)) = &self.drag_source {
                write_async(fd, encode_for(&mime, paths, false));
            }
        }
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self
            .copy_source
            .as_ref()
            .is_some_and(|(cp, _, _)| cp.inner() == source)
        {
            // Another app owns the clipboard now: Ctrl+V should paste its content.
            self.copy_source = None;
            self.clipboard = None;
            self.dirty = true;
        }
        if self.drag_out.as_ref().is_some_and(|d| d.inner() == source) {
            self.drag_out = None;
            self.drag_source = None;
            self.dnd_in = None;
            self.dirty = true;
        }
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        if self.drag_out.as_ref().is_some_and(|d| d.inner() == source) {
            self.drag_out = None;
            self.drag_source = None;
            self.dirty = true;
        }
    }

    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding_is_byte_wise_and_never_panics() {
        assert_eq!(percent_decode_bytes(b"a%20b%C3%BC"), "a bü".as_bytes());
        // `%` before a multi-byte character used to panic (str slicing).
        assert_eq!(percent_decode_bytes("%äx".as_bytes()), "%äx".as_bytes());
        assert_eq!(decode_uri("file:///tmp/%ä"), Some(PathBuf::from("/tmp/%ä")));
        // from_str_radix accepted a sign.
        assert_eq!(percent_decode_bytes(b"%+1"), b"%+1");
        assert_eq!(percent_decode_bytes(b"100%"), b"100%");
        assert_eq!(percent_decode_bytes(b"%4"), b"%4");
    }

    #[test]
    fn uri_roundtrip_and_parsing() {
        let paths = vec![PathBuf::from("/tmp/a b/ü.txt"), PathBuf::from("/x")];
        let list = encode_for(URI_LIST, &paths, false);
        assert_eq!(list, "file:///tmp/a%20b/%C3%BC.txt\r\nfile:///x\r\n");
        assert_eq!(parse_uri_list(&format!("# comment\n{list}")), paths);
        assert_eq!(
            decode_uri("file://localhost/etc/hosts"),
            Some(PathBuf::from("/etc/hosts"))
        );
        assert_eq!(decode_uri("https://example.org/x"), None);

        let g = encode_for(GNOME_COPIED, &paths, true);
        assert!(g.starts_with("cut\n"));
        assert_eq!(parse_gnome_copied(&g), (true, paths.clone()));
        assert_eq!(encode_for(TEXT_UTF8, &paths, false), "/tmp/a b/ü.txt\n/x");
    }
}
