use std::sync::Mutex;

use smithay::{
    reexports::{
        wayland_protocols::{
            wp::tearing_control::v1::server::{
                wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
                wp_tearing_control_v1::{self, PresentationHint, WpTearingControlV1},
            },
            xdg::{
                shell::server::xdg_toplevel::XdgToplevel,
                toplevel_drag::v1::server::{
                    xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
                    xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
                },
            },
        },
        wayland_server::{
            backend::ObjectId,
            protocol::{wl_data_source::WlDataSource, wl_surface::WlSurface},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
        },
    },
    utils::{Logical, Point},
};
use tracing::{debug, warn};

use crate::state::{VexelState, WindowKey};

pub struct TearingControlData {
    pub surface_key: WindowKey,
}

#[derive(Debug, Clone)]
pub struct ActiveToplevelDrag {
    pub data_source_id: ObjectId,
    pub surface_key: Option<WindowKey>,
    pub x_offset: i32,
    pub y_offset: i32,
    pub ended: bool,
}

pub struct ToplevelDragData {
    pub data_source_id: ObjectId,
    pub attached_surface: Mutex<Option<Weak<WlSurface>>>,
}

pub fn register_extra_protocols(dh: &DisplayHandle) {
    dh.create_global::<VexelState, WpTearingControlManagerV1, _>(1, ());
    dh.create_global::<VexelState, XdgToplevelDragManagerV1, _>(1, ());
}

// --- wp-tearing-control-v1 ---

impl GlobalDispatch<WpTearingControlManagerV1, ()> for VexelState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpTearingControlManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpTearingControlManagerV1, ()> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpTearingControlManagerV1,
        request: wp_tearing_control_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_manager_v1::Request::GetTearingControl { id, surface } => {
                let key = VexelState::surface_key(&surface);
                if !state.tearing_control_bound.insert(key.clone()) {
                    resource.post_error(
                        wp_tearing_control_manager_v1::Error::TearingControlExists,
                        "surface already has a wp_tearing_control_v1 object",
                    );
                    return;
                }
                data_init.init(id, TearingControlData { surface_key: key });
            }
            wp_tearing_control_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpTearingControlV1, TearingControlData> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpTearingControlV1,
        request: wp_tearing_control_v1::Request,
        data: &TearingControlData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_tearing_control_v1::Request::SetPresentationHint { hint } => match hint {
                smithay::reexports::wayland_server::WEnum::Value(PresentationHint::Async) => {
                    state.tearing_surfaces.insert(data.surface_key.clone());
                    debug!("surface requested async tearing presentation hint");
                }
                smithay::reexports::wayland_server::WEnum::Value(PresentationHint::Vsync) => {
                    state.tearing_surfaces.remove(&data.surface_key);
                }
                _ => {}
            },
            wp_tearing_control_v1::Request::Destroy => {
                state.tearing_surfaces.remove(&data.surface_key);
                state.tearing_control_bound.remove(&data.surface_key);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &WpTearingControlV1,
        data: &TearingControlData,
    ) {
        state.tearing_surfaces.remove(&data.surface_key);
        state.tearing_control_bound.remove(&data.surface_key);
    }
}

// --- xdg-toplevel-drag-v1 ---

impl GlobalDispatch<XdgToplevelDragManagerV1, ()> for VexelState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgToplevelDragManagerV1, ()> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } => {
                let ds_id = data_source.id();
                if state.toplevel_drags.contains_key(&ds_id) {
                    resource.post_error(
                        xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                        "data_source is already used for an xdg_toplevel_drag",
                    );
                    return;
                }
                // Only registered here; it becomes active once a DnD grab actually
                // starts with this data source (ClientDndGrabHandler::started).
                state.toplevel_drags.insert(
                    ds_id.clone(),
                    ActiveToplevelDrag {
                        data_source_id: ds_id.clone(),
                        surface_key: None,
                        x_offset: 0,
                        y_offset: 0,
                        ended: false,
                    },
                );
                data_init.init(
                    id,
                    ToplevelDragData {
                        data_source_id: ds_id,
                        attached_surface: Mutex::new(None),
                    },
                );
                let _ = data_source as WlDataSource;
            }
            xdg_toplevel_drag_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevelDragV1, ToplevelDragData> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        data: &ToplevelDragData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_v1::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                if let Some(surface) = find_surface_for_toplevel(state, &toplevel) {
                    let key = VexelState::surface_key(&surface);
                    {
                        let mut guard = data.attached_surface.lock().unwrap();
                        if let Some(prev) = guard.as_ref().and_then(|w| w.upgrade().ok()) {
                            if prev.is_alive() && prev != surface {
                                resource.post_error(
                                    xdg_toplevel_drag_v1::Error::ToplevelAttached,
                                    "a valid toplevel is already attached to this drag",
                                );
                                return;
                            }
                        }
                        *guard = Some(surface.downgrade());
                    }
                    if let Some(entry) = state.toplevel_drags.get_mut(&data.data_source_id) {
                        entry.surface_key = Some(key.clone());
                        entry.x_offset = x_offset;
                        entry.y_offset = y_offset;
                    }
                    if let Some(ref mut drag) = state.active_toplevel_drag {
                        if drag.data_source_id == data.data_source_id {
                            drag.surface_key = Some(key);
                            drag.x_offset = x_offset;
                            drag.y_offset = y_offset;
                            state.position_dragged_toplevel(state.pointer_location);
                        }
                    }
                } else {
                    warn!("xdg_toplevel_drag.attach called for unknown xdg_toplevel");
                }
            }
            xdg_toplevel_drag_v1::Request::Destroy => {
                if let Some(ref drag) = state.active_toplevel_drag {
                    if drag.data_source_id == data.data_source_id && !drag.ended {
                        // Allow cleanup if pointer grab is already gone (defensive against buggy clients)
                        if state
                            .seat
                            .get_pointer()
                            .is_some_and(|p| p.is_grabbed())
                        {
                            resource.post_error(
                                xdg_toplevel_drag_v1::Error::OngoingDrag,
                                "cannot destroy xdg_toplevel_drag while drag is ongoing",
                            );
                            return;
                        }
                    }
                }
                state.forget_toplevel_drag(&data.data_source_id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &XdgToplevelDragV1,
        data: &ToplevelDragData,
    ) {
        state.forget_toplevel_drag(&data.data_source_id);
    }
}

fn find_surface_for_toplevel(state: &VexelState, toplevel: &XdgToplevel) -> Option<WlSurface> {
    let target_id = toplevel.id();
    state
        .space
        .elements()
        .find_map(|win| {
            let t = win.toplevel()?;
            if t.xdg_toplevel().id() == target_id {
                Some(t.wl_surface().clone())
            } else {
                None
            }
        })
        .or_else(|| {
            state
                .xdg_shell_state
                .toplevel_surfaces()
                .iter()
                .find(|t| t.xdg_toplevel().id() == target_id)
                .map(|t| t.wl_surface().clone())
        })
}

impl VexelState {
    /// A DnD grab started: activate the toplevel drag registered for its data source, if any.
    pub fn start_toplevel_drag(&mut self, source: Option<&WlDataSource>) {
        let Some(source) = source else {
            return;
        };
        if let Some(entry) = self.toplevel_drags.get(&source.id()) {
            let mut drag = entry.clone();
            drag.ended = false;
            self.active_toplevel_drag = Some(drag);
            self.position_dragged_toplevel(self.pointer_location);
        }
    }

    /// Drop all state of the toplevel drag bound to `data_source_id`.
    pub fn forget_toplevel_drag(&mut self, data_source_id: &ObjectId) {
        self.toplevel_drags.remove(data_source_id);
        if self
            .active_toplevel_drag
            .as_ref()
            .is_some_and(|d| &d.data_source_id == data_source_id)
        {
            self.active_toplevel_drag = None;
        }
    }

    /// Surface key of the window that is currently being dragged (excluded from hit-testing).
    pub fn dragged_toplevel_key(&self) -> Option<&WindowKey> {
        self.active_toplevel_drag
            .as_ref()
            .filter(|d| !d.ended)
            .and_then(|d| d.surface_key.as_ref())
    }

    /// Move any window currently attached to an active `xdg-toplevel-drag-v1` to follow `pointer`.
    pub fn position_dragged_toplevel(&mut self, pointer: Point<f64, Logical>) {
        let Some(drag) = self.active_toplevel_drag.as_ref() else {
            return;
        };
        if drag.ended {
            return;
        }
        let Some(ref key) = drag.surface_key else {
            return;
        };
        let target_x = pointer.x.round() as i32 - drag.x_offset;
        let target_y = pointer.y.round() as i32 - drag.y_offset;
        let win = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| Self::surface_key(t.wl_surface()) == *key)
                    .unwrap_or(false)
            })
            .cloned();
        if let Some(win) = win {
            self.clear_window_snap(&win);
            self.space.map_element(win, (target_x, target_y), true);
            self.mark_dirty();
        }
    }

    /// End the active `xdg-toplevel-drag-v1` (on drop / cancel / button release).
    pub fn finish_toplevel_drag(&mut self) {
        if let Some(drag) = self.active_toplevel_drag.take() {
            self.toplevel_drags.remove(&drag.data_source_id);
            if let Some(ref key) = drag.surface_key {
                let win = self
                    .space
                    .elements()
                    .find(|w| {
                        w.toplevel()
                            .map(|t| Self::surface_key(t.wl_surface()) == *key)
                            .unwrap_or(false)
                    })
                    .cloned();
                if let Some(win) = win {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    self.focus_window(&win, serial);
                }
            }
        }
    }
}
