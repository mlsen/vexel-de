use std::sync::Arc;

use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_cursor_shape, delegate_data_control, delegate_data_device,
    delegate_dmabuf, delegate_drm_syncobj, delegate_foreign_toplevel_list,
    delegate_fractional_scale, delegate_idle_inhibit, delegate_idle_notify,
    delegate_input_method_manager, delegate_layer_shell, delegate_output,
    delegate_pointer_constraints, delegate_presentation, delegate_primary_selection,
    delegate_relative_pointer, delegate_seat, delegate_security_context, delegate_session_lock,
    delegate_shm, delegate_text_input_manager, delegate_viewporter, delegate_xdg_activation,
    delegate_xdg_decoration, delegate_xdg_foreign, delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, layer_map_for_output, LayerSurface as DesktopLayerSurface,
        PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy,
    },
    input::{
        pointer::{Focus, GrabStartData as PointerGrabStartData},
        Seat, SeatHandler, SeatState,
    },
    output::Output,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1, shell::server::xdg_toplevel,
        },
        wayland_server::{
            protocol::{wl_buffer, wl_output, wl_seat, wl_surface::WlSurface},
            Client, Resource,
        },
    },
    utils::Serial,
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface, with_states,
            CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes,
        },
        dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{DrmSyncobjCachedState, DrmSyncobjHandler, DrmSyncobjState},
        foreign_toplevel_list::{ForeignToplevelListHandler, ForeignToplevelListState},
        fractional_scale::{with_fractional_scale, FractionalScaleHandler},
        idle_inhibit::IdleInhibitHandler,
        idle_notify::{IdleNotifierHandler, IdleNotifierState},
        input_method::{InputMethodHandler, PopupSurface as ImPopupSurface},
        output::OutputHandler,
        pointer_constraints::{
            with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
        },
        security_context::{
            SecurityContext, SecurityContextHandler, SecurityContextListenerSource,
        },
        selection::{
            data_device::{
                request_data_device_client_selection, set_data_device_focus, ClientDndGrabHandler,
                DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
            },
            primary_selection::{
                set_primary_focus, PrimarySelectionHandler, PrimarySelectionState,
            },
            wlr_data_control::{DataControlHandler, DataControlState},
            SelectionHandler, SelectionSource, SelectionTarget,
        },
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
        shell::{
            wlr_layer::{
                KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData,
                WlrLayerShellHandler, WlrLayerShellState,
            },
            xdg::{
                decoration::XdgDecorationHandler, Configure, PopupSurface, PositionerState,
                ToplevelSurface, XdgShellHandler, XdgShellState,
            },
        },
        shm::{ShmHandler, ShmState},
        tablet_manager::TabletSeatHandler,
        text_input::TextInputSeat,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xdg_foreign::{XdgForeignHandler, XdgForeignState},
    },
};
use tracing::{info, warn};
use vexel_protocol::SnapZone;

use crate::grabs::MoveSurfaceGrab;
use crate::state::{ActiveSessionLock, ClientState, DndIcon, VexelState};

impl SecurityContextHandler for VexelState {
    /// A sandbox (e.g. Flatpak) created a restricted listening socket: every client
    /// connecting through it is tagged with the context and filtered from privileged globals.
    fn context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext) {
        let res = self
            .loop_handle
            .insert_source(source, move |client_stream, _, state| {
                let client_state = Arc::new(ClientState {
                    security_context: Some(context.clone()),
                    ..ClientState::default()
                });
                if let Err(err) = state
                    .display_handle
                    .insert_client(client_stream, client_state)
                {
                    warn!(error = %err, "failed to insert sandboxed Wayland client");
                }
            });
        if let Err(err) = res {
            warn!(error = %err, "failed to register security-context listener");
        }
    }
}

impl CompositorHandler for VexelState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, move |state, dh, surface| {
            let acquire = with_states(surface, |states| {
                states
                    .cached_state
                    .get::<DrmSyncobjCachedState>()
                    .pending()
                    .acquire_point
                    .clone()
            });
            if let Some(acquire_point) = acquire {
                if let Ok((blocker, source)) = acquire_point.generate_blocker() {
                    let surface_weak = surface.downgrade();
                    let dh_clone = dh.clone();
                    let res = state.loop_handle.insert_source(source, move |_, _, state| {
                        if let Ok(surf) = surface_weak.upgrade() {
                            if let Ok(client) = dh_clone.get_client(surf.id()) {
                                if let Some(data) = client.get_data::<ClientState>() {
                                    data.compositor_state.blocker_cleared(state, &dh_clone);
                                }
                            }
                        }
                        Ok(())
                    });
                    // Without a registered source nobody would ever clear the blocker
                    // and the surface would stay frozen forever.
                    match res {
                        Ok(_) => add_blocker(surface, blocker),
                        Err(err) => {
                            warn!(error = %err, "failed to watch explicit-sync acquire point")
                        }
                    }
                }
            }
        });
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if let Some(icon) = self.dnd_icon.as_mut().filter(|i| &i.surface == surface) {
            let moved = with_states(surface, |states| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                attributes.current().buffer_delta.take()
            });
            icon.offset += moved.unwrap_or_default();
        }
        let mut dirty_outputs: Vec<String> = Vec::new();
        // Commits of minimized / other-desktop windows must not trigger output redraws,
        // otherwise a hidden video or browser keeps the compositor rendering every vblank.
        let mut hidden_window_commit = false;
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            // Resolve xdg-popups to their parent toplevel so popup commits only damage
            // the outputs the owning window is on (instead of every output).
            if let Some(popup) = self.popups.find_popup(&root) {
                if let Ok(mut popup_root) = find_popup_root_surface(&popup) {
                    while let Some(parent) = get_parent(&popup_root) {
                        popup_root = parent;
                    }
                    root = popup_root;
                }
            }
            if let Some(window) = self
                .space
                .elements()
                .find(|w| {
                    w.toplevel()
                        .map(|t| t.wl_surface() == &root)
                        .unwrap_or(false)
                })
                .cloned()
            {
                window.on_commit();
                // Under the session lock only the lock surface is drawn, so a window that
                // keeps committing (video, game) must not keep the outputs repainting.
                if !self.window_is_visible(&window) || self.session_lock.is_some() {
                    hidden_window_commit = true;
                } else if let Some(wloc) = self.space.element_location(&window) {
                    let wgeo = smithay::utils::Rectangle::new(wloc, window.geometry().size);
                    for out in &self.outputs {
                        if let Some(og) = self.space.output_geometry(out) {
                            if og.overlaps(wgeo) {
                                dirty_outputs.push(out.name());
                            }
                        }
                    }
                }
            }
        }

        // Handle wlr-layer-shell commits, exclusive zones & keyboard interactivity across all outputs
        let mut exclusive_layer_candidate: Option<(WlSurface, String)> = None;
        let mut resized_work_area: Option<Output> = None;
        for out_idx in 0..self.outputs.len() {
            let output = self.outputs[out_idx].clone();
            let mut map = layer_map_for_output(&output);
            let found = map.layers().find(|l| l.wl_surface() == surface).cloned();
            if let Some(layer) = found {
                dirty_outputs.push(output.name());
                let initial_configure_sent = with_states(surface, |states| {
                    states
                        .data_map
                        .get::<LayerSurfaceData>()
                        .map(|d| d.lock().unwrap().initial_configure_sent)
                        .unwrap_or(false)
                });
                let zone_before = map.non_exclusive_zone();
                map.arrange();
                if map.non_exclusive_zone() != zone_before {
                    resized_work_area = Some(output.clone());
                }
                if !initial_configure_sent {
                    layer.layer_surface().send_configure();
                    if matches!(layer.layer(), Layer::Overlay | Layer::Top)
                        && matches!(
                            layer.cached_state().keyboard_interactivity,
                            KeyboardInteractivity::Exclusive
                        )
                    {
                        exclusive_layer_candidate =
                            Some((surface.clone(), layer.namespace().to_string()));
                    }
                } else {
                    layer.layer_surface().send_pending_configure();
                }
                break;
            }
        }
        // Needs the layer map again, so only now that its guard is dropped.
        if let Some(output) = resized_work_area {
            self.refit_snapped_windows(&output);
        }
        // Check lock state AFTER the per-output LayerMap MutexGuard is dropped (is_screen_locked
        // locks layer_map_for_output on every output and would deadlock if called while `map` is held).
        if let Some((layer_wl, namespace)) = exclusive_layer_candidate {
            if !self.is_screen_locked()
                || (self.session_lock.is_none() && namespace == "vexel-lock")
            {
                if let Some(kb) = self.seat.get_keyboard() {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    kb.set_focus(self, Some(layer_wl), serial);
                    self.refresh_toplevel_activation();
                }
            }
        }

        self.popups.commit(surface);
        self.handle_xdg_commit(surface);
        if dirty_outputs.is_empty() {
            if !hidden_window_commit {
                self.mark_dirty();
            }
        } else {
            for name in dirty_outputs {
                self.mark_output_dirty(&name);
            }
        }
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

    fn cursor_image(
        &mut self,
        _seat: &Seat<Self>,
        image: smithay::input::pointer::CursorImageStatus,
    ) {
        self.cursor_status = image;
        self.mark_dirty();
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        if focused != self.shortcut_capture.as_ref() {
            self.shortcut_capture = None;
        }
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        set_primary_focus(dh, seat, client);
        seat.text_input().set_focus(focused.cloned());
    }
}

#[derive(Debug, Clone)]
pub struct ServerClipboardData {
    pub bytes: Vec<u8>,
}

impl SelectionHandler for VexelState {
    type SelectionUserData = ServerClipboardData;

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        let Some(src) = source else {
            return;
        };
        let mimes = src.mime_types();
        // Respect password-manager secret hints (KeePassXC, Bitwarden, 1Password, KDE/Wayland convention)
        if mimes.iter().any(|m| {
            m.eq_ignore_ascii_case("x-kde-passwordManagerHint")
                || m.eq_ignore_ascii_case("application/x-keepassxc-secret")
        }) {
            return;
        }
        let has_png = mimes.iter().any(|m| m == "image/png");
        let text_mime = mimes
            .iter()
            .find(|m| {
                m.as_str() == "text/plain;charset=utf-8"
                    || m.as_str() == "UTF8_STRING"
                    || m.as_str() == "text/plain"
            })
            .cloned();

        let (chosen_mime, ingest_flag) = if let Some(tm) = text_mime {
            (tm, "--ingest-text")
        } else if has_png {
            ("image/png".to_string(), "--ingest-png")
        } else {
            return;
        };

        // smithay calls new_selection *before* it stores the new source on the seat, so
        // requesting the seat's selection here would read the previous one (history lagged
        // one copy behind). Ingest once the request has been handled.
        self.loop_handle.insert_idle(move |_| {
            ingest_clipboard_selection(&seat, chosen_mime, ingest_flag);
        });
    }

    fn send_selection(
        &mut self,
        _ty: SelectionTarget,
        _mime_type: String,
        fd: std::os::fd::OwnedFd,
        _seat: Seat<Self>,
        user_data: &Self::SelectionUserData,
    ) {
        let bytes = user_data.bytes.clone();
        let _ = std::thread::Builder::new()
            .name("vexel-clip-send".into())
            .spawn(move || {
                use std::io::Write;
                let mut writer = std::fs::File::from(fd);
                let _ = writer.write_all(&bytes);
            });
    }
}

/// The most `vexel-clip` takes (its `MAX_PNG_BYTES`).
const MAX_INGEST_BYTES: usize = 16 * 1024 * 1024;

/// Reads what a client sends for its selection up to the end. `None` if there is nothing, if
/// it is more than `max` bytes, or if the client stops in the middle for longer than
/// `stall` (or takes over a minute in all): half a text or picture must not get into the
/// clipboard history as a whole one.
fn read_whole_selection(
    mut reader: std::fs::File,
    max: usize,
    stall: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::io::{ErrorKind, Read};
    use std::os::fd::AsRawFd;
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(60) {
        let mut pfd = libc::pollfd {
            fd: reader.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        match unsafe { libc::poll(&mut pfd, 1, stall.as_millis() as i32) } {
            0 => return None,
            rc if rc < 0 && std::io::Error::last_os_error().kind() != ErrorKind::Interrupted => {
                return None
            }
            rc if rc < 0 => continue,
            _ => {}
        }
        // There is data or the end of it now, so this does not block.
        match reader.read(&mut chunk) {
            Ok(0) => return (!buf.is_empty()).then_some(buf),
            Ok(n) if buf.len() + n > max => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    None
}

/// Read the seat's current clipboard selection as `mime` and hand it to `vexel-clip`
/// (`--ingest-text` / `--ingest-png`) on a worker thread.
fn ingest_clipboard_selection(
    seat: &Seat<VexelState>,
    chosen_mime: String,
    ingest_flag: &'static str,
) {
    // Open OS pipe with O_CLOEXEC so concurrently spawned children never inherit the write end.
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return;
    }
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ACTIVE_CLIP_INGESTS: AtomicUsize = AtomicUsize::new(0);
    if ACTIVE_CLIP_INGESTS.load(Ordering::Acquire) >= 4 {
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        return;
    }
    let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

    if request_data_device_client_selection(seat, chosen_mime, write_fd).is_err() {
        return;
    }

    let clip_bin = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vexel-clip")))
        .filter(|p| p.exists())
        .unwrap_or_else(|| std::path::PathBuf::from("vexel-clip"));

    ACTIVE_CLIP_INGESTS.fetch_add(1, Ordering::AcqRel);
    if std::thread::Builder::new()
        .name("vexel-clip-ingest".into())
        .spawn(move || {
            struct IngestGuard;
            impl Drop for IngestGuard {
                fn drop(&mut self) {
                    ACTIVE_CLIP_INGESTS.fetch_sub(1, Ordering::AcqRel);
                }
            }
            let _guard = IngestGuard;
            use std::io::Write;
            let selection = read_whole_selection(
                std::fs::File::from(read_fd),
                MAX_INGEST_BYTES,
                std::time::Duration::from_secs(3),
            );
            if let Some(buf) = selection {
                if let Ok(mut child) = std::process::Command::new(&clip_bin)
                    .arg(ingest_flag)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    if let Some(mut stdin) = child.stdin.take() {
                        let _ = stdin.write_all(&buf);
                    }
                    let _ = child.wait();
                }
            }
        })
        .is_err()
    {
        ACTIVE_CLIP_INGESTS.fetch_sub(1, Ordering::AcqRel);
    }
}

impl DataDeviceHandler for VexelState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl PrimarySelectionHandler for VexelState {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}

impl DataControlHandler for VexelState {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}

impl PointerConstraintsHandler for VexelState {
    fn new_constraint(
        &mut self,
        surface: &WlSurface,
        pointer: &smithay::input::pointer::PointerHandle<Self>,
    ) {
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(c) = constraint {
                    c.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &smithay::input::pointer::PointerHandle<Self>,
        location: smithay::utils::Point<f64, smithay::utils::Logical>,
    ) {
        let is_locked = with_pointer_constraint(surface, pointer, |constraint| {
            matches!(
                constraint,
                Some(ref c) if c.is_active() && matches!(&**c, PointerConstraint::Locked(_))
            )
        });
        if is_locked {
            if let Some(origin) = self.surface_origin(surface) {
                let target = origin.to_f64() + location;
                self.pointer_location =
                    self.clamp_pointer_to_outputs(self.pointer_location, target);
                self.mark_dirty();
            }
        }
    }
}

impl ClientDndGrabHandler for VexelState {
    fn started(
        &mut self,
        source: Option<smithay::reexports::wayland_server::protocol::wl_data_source::WlDataSource>,
        icon: Option<WlSurface>,
        _seat: Seat<Self>,
    ) {
        self.dnd_icon = icon.map(|surface| DndIcon {
            surface,
            offset: (0, 0).into(),
        });
        self.mark_dirty();
        self.start_toplevel_drag(source.as_ref());
    }

    fn dropped(&mut self, _target: Option<WlSurface>, _validated: bool, _seat: Seat<Self>) {
        self.dnd_icon = None;
        self.mark_dirty();
        self.finish_toplevel_drag();
    }
}
impl ServerDndGrabHandler for VexelState {
    fn dropped(&mut self, _seat: Seat<Self>) {
        self.finish_toplevel_drag();
    }
}

impl OutputHandler for VexelState {}

impl FractionalScaleHandler for VexelState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let scale = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| t.wl_surface() == &root)
                    .unwrap_or(false)
            })
            .and_then(|w| self.output_for_window(w))
            .map(|o| o.current_scale().fractional_scale())
            .unwrap_or_else(|| self.output_scale_f64());
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
        });
    }
}

impl WlrLayerShellHandler for VexelState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<wl_output::WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        let target_output = output
            .as_ref()
            .and_then(Output::from_resource)
            // The client may not know yet that this monitor is gone.
            .filter(|o| self.outputs.contains(o))
            .or_else(|| self.active_output());

        let Some(output) = target_output else {
            warn!(namespace = %namespace, "no output available for new layer surface");
            return;
        };

        let wl_surface = surface.wl_surface().clone();
        let out_scale = output.current_scale().fractional_scale();
        with_states(&wl_surface, |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(out_scale));
        });
        let desktop_layer = DesktopLayerSurface::new(surface, namespace.clone());
        let wants_kb_exclusive = matches!(layer, Layer::Overlay | Layer::Top)
            && matches!(
                desktop_layer.cached_state().keyboard_interactivity,
                KeyboardInteractivity::Exclusive
            );
        {
            let mut map = layer_map_for_output(&output);
            if let Err(err) = map.map_layer(&desktop_layer) {
                warn!(namespace = %namespace, error = ?err, "failed to map layer surface");
                return;
            }
            map.arrange();
        }

        info!(namespace = %namespace, layer = ?layer, "mapped wlr-layer-shell surface");

        if wants_kb_exclusive
            && (!self.is_screen_locked()
                || (self.session_lock.is_none() && namespace == "vexel-lock"))
        {
            if let Some(kb) = self.seat.get_keyboard() {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                kb.set_focus(self, Some(wl_surface), serial);
            }
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        self.mark_dirty();
        let destroyed_wl = surface.wl_surface().clone();
        for output in self.outputs.clone() {
            let mut map = layer_map_for_output(&output);
            let found = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned();
            if let Some(layer) = found {
                let zone_before = map.non_exclusive_zone();
                map.unmap_layer(&layer);
                map.arrange();
                let work_area_changed = map.non_exclusive_zone() != zone_before;
                drop(map);
                if work_area_changed {
                    self.refit_snapped_windows(&output);
                }
                break;
            }
        }
        // Restore keyboard focus to topmost visible window when an Overlay/Launcher closes!
        let had_focus = self
            .seat
            .get_keyboard()
            .and_then(|kb| kb.current_focus())
            .map(|f| f == destroyed_wl)
            .unwrap_or(false);
        if had_focus && !self.is_screen_locked() {
            self.focus_top_window();
        }
    }
}

impl XdgShellHandler for VexelState {
    fn title_changed(&mut self, surface: ToplevelSurface) {
        self.sync_foreign_toplevel_metadata(surface.wl_surface());
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        self.sync_foreign_toplevel_metadata(surface.wl_surface());
    }

    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.register_new_window(surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        self.unconstrain_popup(&surface);
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface.clone())) {
            warn!(error = %err, "failed to track xdg popup");
        }
        let _ = surface.send_configure();
    }

    fn grab(&mut self, surface: PopupSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        // A popup grab moves the keyboard focus to the popup. While the screen is locked
        // that would take the keyboard away from the lock screen and hand what is typed
        // there to a window underneath.
        if self.is_screen_locked() {
            surface.send_popup_done();
            return;
        }
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };
        let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) else {
            return;
        };
        if let Some(keyboard) = seat.get_keyboard() {
            if keyboard.is_grabbed()
                && !(keyboard.has_grab(serial)
                    || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            keyboard.set_focus(self, grab.current_grab(), serial);
            keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        }
        if let Some(pointer) = seat.get_pointer() {
            if pointer.is_grabbed()
                && !(pointer.has_grab(serial)
                    || pointer.has_grab(grab.previous_serial().unwrap_or(serial)))
            {
                grab.ungrab(PopupUngrabStrategy::All);
                return;
            }
            pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        }
    }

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
        self.unconstrain_popup(&surface);
        surface.send_repositioned(token);
        let _ = surface.send_configure();
    }

    fn move_request(&mut self, surface: ToplevelSurface, seat: wl_seat::WlSeat, serial: Serial) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let Some(pointer) = seat.get_pointer() else {
            return;
        };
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
            from_titlebar: true,
        };
        pointer.set_grab(self, grab, serial, Focus::Clear);
    }

    fn resize_request(
        &mut self,
        surface: ToplevelSurface,
        seat: wl_seat::WlSeat,
        serial: Serial,
        edges: xdg_toplevel::ResizeEdge,
    ) {
        let Some(seat) = Seat::from_resource(&seat) else {
            return;
        };
        let Some(pointer) = seat.get_pointer() else {
            return;
        };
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
        let resize_edges = crate::decorations::ResizeEdges {
            top: matches!(
                edges,
                xdg_toplevel::ResizeEdge::Top
                    | xdg_toplevel::ResizeEdge::TopLeft
                    | xdg_toplevel::ResizeEdge::TopRight
            ),
            bottom: matches!(
                edges,
                xdg_toplevel::ResizeEdge::Bottom
                    | xdg_toplevel::ResizeEdge::BottomLeft
                    | xdg_toplevel::ResizeEdge::BottomRight
            ),
            left: matches!(
                edges,
                xdg_toplevel::ResizeEdge::Left
                    | xdg_toplevel::ResizeEdge::TopLeft
                    | xdg_toplevel::ResizeEdge::BottomLeft
            ),
            right: matches!(
                edges,
                xdg_toplevel::ResizeEdge::Right
                    | xdg_toplevel::ResizeEdge::TopRight
                    | xdg_toplevel::ResizeEdge::BottomRight
            ),
        };
        if !resize_edges.any() || self.window_is_fullscreen(&window) {
            return;
        }
        self.clear_window_snap(&window);
        if let Some(loc) = self.space.element_location(&window) {
            let size = window.geometry().size;
            let grab = crate::grabs::ResizeSurfaceGrab {
                start_data,
                window,
                edges: resize_edges,
                initial_rect: smithay::utils::Rectangle::new(loc, size),
                last_sent_size: size,
                pending_size: size,
                last_configure: std::time::Instant::now() - std::time::Duration::from_millis(16),
                button: 0x110,
            };
            self.wm_cursor_override =
                Some(crate::cursors::cursor_icon_for_resize_edges(resize_edges));
            pointer.set_grab(self, grab, serial, Focus::Clear);
        }
    }

    fn minimize_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            self.minimize_window(&window);
        }
    }

    fn fullscreen_request(
        &mut self,
        surface: ToplevelSurface,
        output: Option<smithay::reexports::wayland_server::protocol::wl_output::WlOutput>,
    ) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            let target_out = output
                .as_ref()
                .and_then(smithay::output::Output::from_resource)
                .filter(|o| self.outputs.contains(o))
                .or_else(|| self.output_for_window(&window));
            self.set_window_fullscreen(&window, target_out.as_ref(), true);
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            self.set_window_fullscreen(&window, None, false);
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            // `snap_window(Maximize)` toggles: a client asking again for the state it
            // already has (toolkits restoring their window state do) must stay maximized.
            let maximized = self.window_snap(&window) == Some(SnapZone::Maximize);
            if maximized && !self.window_is_fullscreen(&window) {
                surface.send_configure();
            } else {
                self.snap_window(&window, SnapZone::Maximize);
            }
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            let key = Self::surface_key(surface.wl_surface());
            if self.window_is_fullscreen(&window) {
                // Stays fullscreen (its `snap` is only a marker then); it just no longer
                // returns to maximized afterwards.
                if let Some(meta) = self.window_meta.get_mut(&key) {
                    if meta.fullscreen_saved_snap == Some(SnapZone::Maximize) {
                        meta.fullscreen_saved_snap = None;
                    }
                }
                surface.send_configure();
            } else if self.window_meta.get(&key).and_then(|m| m.snap) == Some(SnapZone::Maximize) {
                self.snap_window(&window, SnapZone::Maximize);
            }
        }
    }

    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        let key = Self::surface_key(&surface);
        if let Some(meta) = self.window_meta.get_mut(&key) {
            let serial = match configure {
                Configure::Toplevel(c) => c.serial,
                Configure::Popup(c) => c.serial,
            };
            meta.last_acked_serial = Some(serial);
        }
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.mark_dirty();
        let key = Self::surface_key(surface.wl_surface());
        if let Some(meta) = self.window_meta.remove(&key) {
            if let Some(handle) = meta.foreign_handle {
                handle.send_closed();
            }
            self.window_mru.retain(|&id| id != meta.id);
            self.alt_tab_thumbs.remove(&meta.id);
            if let Some(ref mut at) = self.alt_tab {
                at.entries.retain(|e| e.id != meta.id);
                if at.entries.is_empty() {
                    self.alt_tab = None;
                    self.alt_tab_cache = None;
                } else if at.selected >= at.entries.len() {
                    at.selected = at.entries.len() - 1;
                }
            }
        }
        self.title_cache.remove(&key);
        self.chrome_cache.remove(&key);
        self.window_anims.remove(&key);
        self.tearing_surfaces.remove(&key);
        self.tearing_control_bound.remove(&key);
        for drag in self.toplevel_drags.values_mut() {
            if drag.surface_key.as_ref() == Some(&key) {
                drag.surface_key = None;
            }
        }
        if self
            .active_toplevel_drag
            .as_ref()
            .and_then(|d| d.surface_key.as_ref())
            == Some(&key)
        {
            self.active_toplevel_drag = None;
        }
        if self.pressed_titlebar_btn.as_ref().map(|(k, _)| k) == Some(&key) {
            self.pressed_titlebar_btn = None;
        }
        if self.hovered_titlebar_btn.as_ref().map(|(k, _)| k) == Some(&key) {
            self.hovered_titlebar_btn = None;
        }
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().map(|t| t == &surface).unwrap_or(false))
            .cloned();
        if let Some(window) = window {
            self.space.unmap_elem(&window);
        }
        // Only a window that had the focus passes it on. Closing a background window must
        // not pull the keyboard away from the launcher / start menu or raise another window.
        if !self.is_screen_locked() && !self.focus_survives_closing(surface.wl_surface()) {
            let top = self
                .space
                .elements()
                .rev()
                .find(|w| self.window_is_visible(w))
                .cloned();
            if let Some(top) = top {
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                self.focus_window(&top, serial);
            } else {
                if let Some(kb) = self.seat.get_keyboard() {
                    let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                    kb.set_focus(self, None, serial);
                }
                self.notify_shell("windows_changed");
            }
        } else {
            self.notify_shell("windows_changed");
        }
    }
}

impl XdgDecorationHandler for VexelState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        self.set_window_ssd(&toplevel, true);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        let initial_sent = with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(false)
        });
        if initial_sent {
            toplevel.send_configure();
        }
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: zxdg_toplevel_decoration_v1::Mode) {
        let use_ssd = mode != zxdg_toplevel_decoration_v1::Mode::ClientSide;
        self.set_window_ssd(&toplevel, use_ssd);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(if use_ssd {
                zxdg_toplevel_decoration_v1::Mode::ServerSide
            } else {
                zxdg_toplevel_decoration_v1::Mode::ClientSide
            });
        });
        let initial_sent = with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(false)
        });
        if initial_sent {
            toplevel.send_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.set_window_ssd(&toplevel, true);
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(zxdg_toplevel_decoration_v1::Mode::ServerSide);
        });
        let initial_sent = with_states(toplevel.wl_surface(), |states| {
            states
                .data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .map(|d| d.lock().unwrap().initial_configure_sent)
                .unwrap_or(false)
        });
        if initial_sent {
            toplevel.send_configure();
        }
    }
}

impl SessionLockHandler for VexelState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if let Some(active) = self.session_lock.as_ref() {
            if active.locker_alive() {
                // Already locked; dropping confirmation sends `finished` to reject duplicate locker
                return;
            }
            // The lock screen died while the session was locked. The session stays locked,
            // and (as the protocol allows) a new lock client takes over unlocking it.
            warn!("previous lock client is gone — a new locker takes over the locked session");
        } else {
            info!("activating ext-session-lock-v1 session lock");
        }
        self.session_lock = Some(ActiveSessionLock {
            surfaces: Default::default(),
            locker: Some(confirmation.ext_session_lock().clone()),
        });
        self.alt_tab = None;
        self.alt_tab_cache = None;
        self.snap_preview = None;
        self.pressed_titlebar_btn = None;
        self.hovered_titlebar_btn = None;
        self.snap_divider_hovered = None;
        self.wm_cursor_override = None;
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        let time = self.start_time.elapsed().as_millis() as u32;
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.unset_grab(self, serial, time);
            let loc = pointer.current_location();
            pointer.motion(
                self,
                None,
                &smithay::input::pointer::MotionEvent {
                    location: loc,
                    serial,
                    time,
                },
            );
            pointer.frame(self);
        }
        if let Some(kb) = self.seat.get_keyboard() {
            kb.unset_grab(self);
            kb.set_focus(self, None, serial);
        }
        confirmation.lock();
        self.mark_dirty();
    }

    fn unlock(&mut self) {
        info!("releasing ext-session-lock-v1 session lock");
        self.session_lock = None;
        let top = self
            .space
            .elements()
            .rev()
            .find(|w| self.window_is_visible(w))
            .cloned();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(top) = top {
            self.focus_window(&top, serial);
        } else if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, None, serial);
        }
        self.mark_dirty();
    }

    fn new_surface(&mut self, surface: LockSurface, output: wl_output::WlOutput) {
        // Only the client holding the lock may put up lock surfaces. A locker that was
        // rejected (`finished`) can still send get_lock_surface before it notices; such a
        // surface must never replace the real lock screen or get the keyboard.
        let owner = self
            .session_lock
            .as_ref()
            .and_then(|l| l.locker.as_ref())
            .and_then(|l| l.client())
            .map(|c| c.id());
        let requester = surface.wl_surface().client().map(|c| c.id());
        if owner.is_none() || owner != requester {
            return;
        }
        let Some(out) = Output::from_resource(&output).or_else(|| self.primary_output()) else {
            return;
        };
        let geo = self.output_geometry_or_default(Some(&out));
        let scale_f64 = out.current_scale().fractional_scale();
        with_states(surface.wl_surface(), |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale_f64));
        });
        surface.with_pending_state(|state| {
            state.size = Some((geo.size.w.max(1) as u32, geo.size.h.max(1) as u32).into());
        });
        surface.send_configure();

        let wl_surf = surface.wl_surface().clone();
        if let Some(ref mut lock) = self.session_lock {
            lock.surfaces.insert(out.name(), surface);
        }
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, Some(wl_surf), serial);
        }
        self.mark_dirty();
    }
}

impl IdleInhibitHandler for VexelState {
    fn inhibit(&mut self, surface: WlSurface) {
        if !self.idle_inhibitors.iter().any(|s| s == &surface) {
            self.idle_inhibitors.push(surface);
        }
        self.has_active_idle_inhibitor();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_inhibitors.retain(|s| s != &surface);
        self.has_active_idle_inhibitor();
    }
}

impl IdleNotifierHandler for VexelState {
    fn idle_notifier_state(&mut self) -> &mut IdleNotifierState<Self> {
        &mut self.idle_notifier_state
    }
}

/// How long an xdg-activation token stays usable after it was issued.
pub(crate) const ACTIVATION_TOKEN_TTL: std::time::Duration = std::time::Duration::from_secs(10);

/// A token's input serial must not predate the moment the requesting client gained
/// focus: older serials belong to an earlier focus period (or are forged).
pub(crate) fn activation_serial_valid(serial: Serial, last_enter: Option<Serial>) -> bool {
    last_enter.is_some_and(|enter| serial.is_no_older_than(&enter))
}

impl XdgActivationHandler for VexelState {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    /// Only tokens requested in response to a recent input event of the client that
    /// currently has keyboard or pointer focus are kept; others can never activate.
    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        self.xdg_activation_state
            .retain_tokens(|_, d| d.timestamp.elapsed() < ACTIVATION_TOKEN_TTL);
        let Some((serial, wl_seat)) = data.serial.as_ref() else {
            return false;
        };
        let Some(seat) = Seat::<Self>::from_resource(wl_seat) else {
            return false;
        };
        let Some(requester) = data.client_id.as_ref() else {
            return false;
        };
        let owns = |focus: Option<WlSurface>| {
            focus
                .and_then(|s| s.client())
                .is_some_and(|c| &c.id() == requester)
        };
        let keyboard_ok = seat.get_keyboard().is_some_and(|kb| {
            owns(kb.current_focus()) && activation_serial_valid(*serial, kb.last_enter())
        });
        let pointer_ok = seat.get_pointer().is_some_and(|ptr| {
            owns(ptr.current_focus()) && activation_serial_valid(*serial, ptr.last_enter())
        });
        keyboard_ok || pointer_ok
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        token_data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Single use: a token can never steal focus twice.
        self.xdg_activation_state.remove_token(&token);
        if self.is_screen_locked() || token_data.timestamp.elapsed() >= ACTIVATION_TOKEN_TTL {
            return;
        }
        let target = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| t.wl_surface() == &surface)
                    .unwrap_or(false)
            })
            .cloned();
        if let Some(window) = target {
            let key = Self::surface_key(&surface);
            if let Some(meta) = self.window_meta.get_mut(&key) {
                meta.minimized = false;
                if !meta.sticky && meta.desktop != self.active_desktop {
                    let target_desktop = meta.desktop;
                    self.switch_desktop(target_desktop);
                }
            }
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            self.focus_window(&window, serial);
            self.mark_dirty();
        }
    }
}

impl DrmSyncobjHandler for VexelState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.drm_syncobj_state.as_mut()
    }
}

impl XdgForeignHandler for VexelState {
    fn xdg_foreign_state(&mut self) -> &mut XdgForeignState {
        &mut self.xdg_foreign
    }
}

impl ForeignToplevelListHandler for VexelState {
    fn foreign_toplevel_list_state(&mut self) -> &mut ForeignToplevelListState {
        &mut self.foreign_toplevel_list
    }
}

impl InputMethodHandler for VexelState {
    fn new_popup(&mut self, surface: ImPopupSurface) {
        // Tracked in the PopupManager so the candidate window is rendered with its parent
        // toplevel (smithay's Window::render_elements draws tracked popups, positioned at the
        // text-input cursor rectangle).
        if let Err(err) = self.popups.track_popup(PopupKind::from(surface)) {
            warn!(?err, "failed to track input-method popup");
        }
        self.mark_dirty();
    }

    fn dismiss_popup(&mut self, surface: ImPopupSurface) {
        if let Some(parent) = surface.get_parent().map(|p| p.surface.clone()) {
            let _ = PopupManager::dismiss_popup(&parent, &PopupKind::from(surface));
        }
        self.mark_dirty();
    }

    fn popup_repositioned(&mut self, _: ImPopupSurface) {
        self.mark_dirty();
    }

    fn parent_geometry(
        &self,
        parent: &WlSurface,
    ) -> smithay::utils::Rectangle<i32, smithay::utils::Logical> {
        let loc = self.surface_origin(parent).unwrap_or_default();
        let size = self
            .space
            .elements()
            .find(|w| {
                w.toplevel()
                    .map(|t| t.wl_surface() == parent)
                    .unwrap_or(false)
            })
            .map(|w| w.geometry().size)
            .unwrap_or_else(|| (800, 600).into());
        smithay::utils::Rectangle::new(loc, size)
    }
}

impl DmabufHandler for VexelState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(
        &mut self,
        _global: &DmabufGlobal,
        dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
        notifier: ImportNotifier,
    ) {
        use smithay::backend::allocator::Buffer as AllocBuffer;
        let size = dmabuf.size();
        let fmt = dmabuf.format();
        let valid_meta = size.w > 0 && size.h > 0 && dmabuf.num_planes() > 0;
        let fmt_ok = self.supported_dmabuf_formats.is_empty()
            || self.supported_dmabuf_formats.contains(&fmt);
        if valid_meta && fmt_ok {
            let _ = notifier.successful::<VexelState>();
        } else {
            warn!(
                width = size.w,
                height = size.h,
                format = ?fmt,
                planes = dmabuf.num_planes(),
                "rejected unsupported client DMA-BUF format"
            );
            notifier.failed();
        }
    }
}

impl TabletSeatHandler for VexelState {}

delegate_compositor!(VexelState);
delegate_shm!(VexelState);
delegate_dmabuf!(VexelState);
delegate_drm_syncobj!(VexelState);
delegate_seat!(VexelState);
delegate_cursor_shape!(VexelState);
delegate_session_lock!(VexelState);
delegate_security_context!(VexelState);
delegate_idle_inhibit!(VexelState);
delegate_idle_notify!(VexelState);
delegate_foreign_toplevel_list!(VexelState);
delegate_xdg_foreign!(VexelState);
delegate_xdg_activation!(VexelState);
delegate_text_input_manager!(VexelState);
delegate_input_method_manager!(VexelState);
delegate_data_device!(VexelState);
delegate_primary_selection!(VexelState);
delegate_data_control!(VexelState);
delegate_relative_pointer!(VexelState);
delegate_pointer_constraints!(VexelState);
delegate_presentation!(VexelState);
delegate_output!(VexelState);
delegate_fractional_scale!(VexelState);
delegate_viewporter!(VexelState);
delegate_layer_shell!(VexelState);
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
        from_titlebar: true,
    }
}

#[cfg(test)]
mod activation_tests {
    use super::activation_serial_valid;
    use smithay::utils::Serial;

    #[test]
    fn serial_must_be_from_current_focus_period() {
        let enter = Serial::from(100);
        assert!(activation_serial_valid(Serial::from(100), Some(enter)));
        assert!(activation_serial_valid(Serial::from(150), Some(enter)));
        assert!(!activation_serial_valid(Serial::from(99), Some(enter)));
        assert!(!activation_serial_valid(Serial::from(150), None));
        // Serial wrap-around: a serial just after u32::MAX is newer than one before it.
        assert!(activation_serial_valid(
            Serial::from(5),
            Some(Serial::from(u32::MAX - 5))
        ));
    }
}

#[cfg(test)]
mod clipboard_tests {
    use super::read_whole_selection;
    use std::io::Write;
    use std::time::Duration;

    /// What is read of `parts` when the client pauses for `pause` before each further one
    /// and closes the pipe at the end only if it `finishes`.
    fn read(parts: &[&[u8]], pause: Duration, finishes: bool) -> Option<Vec<u8>> {
        let (reader, mut writer) = std::io::pipe().unwrap();
        std::thread::scope(|scope| {
            let (done, wait) = std::sync::mpsc::channel::<()>();
            scope.spawn(move || {
                for (i, part) in parts.iter().enumerate() {
                    if i > 0 {
                        std::thread::sleep(pause);
                    }
                    // Fails once the reader has given up.
                    if writer.write_all(part).is_err() {
                        return;
                    }
                }
                if !finishes {
                    let _ = wait.recv();
                }
            });
            let reader = std::fs::File::from(std::os::fd::OwnedFd::from(reader));
            let got = read_whole_selection(reader, 100_000, Duration::from_millis(300));
            drop(done);
            got
        })
    }

    #[test]
    fn only_complete_selections_get_into_the_history() {
        let short = Duration::from_millis(5);
        // Slow, but it keeps coming (300 ms and more in all): complete.
        let parts: Vec<&[u8]> = vec![b"abc"; 70];
        assert_eq!(read(&parts, short, true), Some(b"abc".repeat(70)));
        // It stops in the middle.
        assert_eq!(read(&[b"half a te"], short, false), None);
        // Larger than the history takes, just as large, and nothing at all.
        let large = vec![7u8; 100_000];
        assert_eq!(read(&[&large, b"!"], short, true), None);
        assert_eq!(read(&[&large], short, true), Some(large.clone()));
        assert_eq!(read(&[], short, true), None);
    }
}
