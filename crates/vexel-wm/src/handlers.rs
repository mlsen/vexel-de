use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_data_device, delegate_output, delegate_seat, delegate_shm,
    delegate_xdg_decoration, delegate_xdg_shell,
    desktop::PopupKind,
    input::{
        pointer::{Focus, GrabStartData as PointerGrabStartData},
        Seat, SeatHandler, SeatState,
    },
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1,
        wayland_server::{
            protocol::{wl_buffer, wl_seat, wl_surface::WlSurface},
            Client, Resource,
        },
    },
    utils::Serial,
    wayland::{
        buffer::BufferHandler,
        compositor::{get_parent, is_sync_subsurface, CompositorClientState, CompositorHandler, CompositorState},
        output::OutputHandler,
        selection::{
            data_device::{
                set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                ServerDndGrabHandler,
            },
            SelectionHandler,
        },
        shell::xdg::{
            decoration::XdgDecorationHandler, PopupSurface, PositionerState, ToplevelSurface,
            XdgShellHandler, XdgShellState,
        },
        shm::{ShmHandler, ShmState},
    },
};
use tracing::warn;
use vexel_protocol::SnapZone;

use crate::grabs::MoveSurfaceGrab;
use crate::state::{ClientState, VexelState};

impl CompositorHandler for VexelState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self
                .space
                .elements()
                .find(|w| w.toplevel().map(|t| t.wl_surface() == &root).unwrap_or(false))
            {
                window.on_commit();
            }
        }

        self.popups.commit(surface);
        self.handle_xdg_commit(surface);
    }
}

impl BufferHandler for VexelState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for VexelState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl SeatHandler for VexelState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, _image: smithay::input::pointer::CursorImageStatus) {}

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client);
    }
}

impl SelectionHandler for VexelState {
    type SelectionUserData = ();
}

impl DataDeviceHandler for VexelState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for VexelState {}
impl ServerDndGrabHandler for VexelState {}

impl OutputHandler for VexelState {}

impl XdgShellHandler for VexelState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.register_new_window(surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface.clone())) {
            warn!(error = %err, "failed to track xdg popup");
        }
        let _ = surface.send_configure();
    }

    fn grab(&mut self, _surface: PopupSurface, _seat: wl_seat::WlSeat, _serial: Serial) {}

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let seat = Seat::from_resource(&seat).unwrap();
        let Some(pointer) = seat.get_pointer() else {
            return;
        };
        if !pointer.has_grab(serial) {
            // Allow interactive move when triggered from a valid pointer click
        }
        let Some(start_data) = pointer.grab_start_data() else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned()
        else {
            return;
        };
        let initial_window_location = self.space.element_location(&window).unwrap_or_default();
        let pending_unsnap = self.window_is_snapped(&window);
        let grab = MoveSurfaceGrab {
            start_data,
            window,
            initial_window_location,
            drag_started: true,
            pending_unsnap,
        };
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            self.snap_window(&window, SnapZone::Maximize);
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            let key = surface.wl_surface().id().protocol_id();
            if self.window_meta.get(&key).and_then(|m| m.snap) == Some(SnapZone::Maximize) {
                self.snap_window(&window, SnapZone::Maximize);
            }
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        let key = surface.wl_surface().id().protocol_id();
        self.window_meta.remove(&key);
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            self.space.unmap_elem(&window);
        }
        // Focus topmost remaining window
        let top = self.space.elements().last().cloned();
        if let Some(top) = top {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.focus_window(&top, serial);
        }
    }
}

impl XdgDecorationHandler for VexelState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        // VEXEL prefers Server-Side Decorations (SSD) for uniform Windows-style titlebars.
        self.set_window_ssd(&toplevel, true);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        toplevel.send_configure();
    }

    fn request_mode(
        &mut self,
        toplevel: ToplevelSurface,
        mode: zxdg_toplevel_decoration_v1::Mode,
    ) {
        let use_ssd = mode != zxdg_toplevel_decoration_v1::Mode::ClientSide;
        self.set_window_ssd(&toplevel, use_ssd);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(if use_ssd {
                zxdg_toplevel_decoration_v1::Mode::ServerSide
            } else {
                zxdg_toplevel_decoration_v1::Mode::ClientSide
            });
        });
        toplevel.send_configure();
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.set_window_ssd(&toplevel, true);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        toplevel.send_configure();
    }
}

delegate_compositor!(VexelState);
delegate_shm!(VexelState);
delegate_seat!(VexelState);
delegate_data_device!(VexelState);
delegate_output!(VexelState);
delegate_xdg_shell!(VexelState);
delegate_xdg_decoration!(VexelState);

#[allow(dead_code)]
pub fn make_move_grab(
    start_data: PointerGrabStartData<VexelState>,
    window: smithay::desktop::Window,
    initial_window_location: smithay::utils::Point<i32, smithay::utils::Logical>,
) -> MoveSurfaceGrab {
    MoveSurfaceGrab {
        start_data,
        window,
        initial_window_location,
        drag_started: false,
        pending_unsnap: false,
    }
}
