//! xdg-foreign import: in file picker mode the portal passes the calling
//! app's exported window handle (`--parent-window wayland:HANDLE`); making
//! our window its child lets the compositor center the picker over the app
//! and keep it above it.

use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_imported_v2::{self, ZxdgImportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_importer_v2::ZxdgImporterV2;

use crate::FilesApp;

/// The Wayland handle in a portal `parent_window` string; X11 parents
/// (`x11:XID`) cannot be imported.
pub fn wayland_handle(parent_window: &str) -> Option<&str> {
    parent_window
        .strip_prefix("wayland:")
        .map(str::trim)
        .filter(|h| !h.is_empty())
}

/// Makes `surface` a child of the exported toplevel `handle`. Keep the
/// returned object alive as long as the relationship should last.
pub fn set_parent(
    globals: &GlobalList,
    qh: &QueueHandle<FilesApp>,
    surface: &WlSurface,
    handle: &str,
) -> Option<ZxdgImportedV2> {
    let importer: ZxdgImporterV2 = globals.bind(qh, 1..=1, ()).ok()?;
    let imported = importer.import_toplevel(handle.to_string(), qh, ());
    imported.set_parent_of(surface);
    importer.destroy();
    Some(imported)
}

impl Dispatch<ZxdgImporterV2, ()> for FilesApp {
    fn event(
        _: &mut Self,
        _: &ZxdgImporterV2,
        _: <ZxdgImporterV2 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgImportedV2, ()> for FilesApp {
    fn event(
        _: &mut Self,
        imported: &ZxdgImportedV2,
        event: zxdg_imported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The app's window is gone (or the handle was bad): stay a normal window.
        if let zxdg_imported_v2::Event::Destroyed = event {
            imported.destroy();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_parent_window() {
        assert_eq!(wayland_handle("wayland:abc123"), Some("abc123"));
        assert_eq!(wayland_handle("wayland:"), None);
        assert_eq!(wayland_handle("x11:1a2b"), None);
        assert_eq!(wayland_handle(""), None);
    }
}
