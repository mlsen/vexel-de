//! `ext-image-copy-capture-v1`: monitors and single windows as a picture for other programs.
//! This is what screen sharing uses (xdg-desktop-portal-wlr), older tools go through
//! [`crate::screencopy`].
//!
//! A client opens a session for a monitor or a window, hears the size its buffers need, and
//! asks for one frame after the other. A frame is only answered once there is something new
//! to see, so sharing a page nobody scrolls costs nothing.

use std::sync::Mutex;
use std::time::Duration;

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            element::AsRenderElements,
            gles::{GlesRenderbuffer, GlesRenderer},
            Bind, ExportMem, Offscreen,
        },
    },
    desktop::{PopupManager, Window},
    output::Output,
    reexports::{
        wayland_protocols::ext::{
            foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1,
            image_capture_source::v1::server::{
                ext_foreign_toplevel_image_capture_source_manager_v1::{
                    self, ExtForeignToplevelImageCaptureSourceManagerV1,
                },
                ext_image_capture_source_v1::{self, ExtImageCaptureSourceV1},
                ext_output_image_capture_source_manager_v1::{
                    self, ExtOutputImageCaptureSourceManagerV1,
                },
            },
            image_copy_capture::v1::server::{
                ext_image_copy_capture_cursor_session_v1::{
                    self, ExtImageCopyCaptureCursorSessionV1,
                },
                ext_image_copy_capture_frame_v1::{
                    self, ExtImageCopyCaptureFrameV1, FailureReason,
                },
                ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1, Options},
                ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
            },
        },
        wayland_server::{
            backend::ClientId,
            protocol::{wl_buffer::WlBuffer, wl_output, wl_shm, wl_surface::WlSurface},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
        },
    },
    utils::{Clock, Logical, Monotonic, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::{foreign_toplevel_list::ForeignToplevelHandle, shm::with_buffer_contents},
};
use tracing::{debug, warn};

use crate::cursors::CursorAtlas;
use crate::decorations::VexelRenderElement;
use crate::screencopy::write_rgba_to_shm;
use crate::state::{client_is_trusted, VexelState};

/// What a session shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// A monitor, by name.
    Output(String),
    /// A window, by the id the compositor gave it.
    Window(u64),
    /// Was already gone when the client asked for it.
    Gone,
}

struct PendingFrame {
    frame: ExtImageCopyCaptureFrameV1,
    buffer: WlBuffer,
}

/// What a picture of the target depends on, apart from the commits of a window.
#[derive(Debug, Clone, PartialEq, Default)]
struct Seen {
    /// Damage generation of the monitor.
    generation: u64,
    /// Open menus of the window: closing one is no commit of the window.
    popups: usize,
    /// Pointer inside the picture, if the client wants to see it.
    cursor: Option<Point<f64, Logical>>,
}

pub struct CaptureSession {
    resource: ExtImageCopyCaptureSessionV1,
    target: CaptureTarget,
    paint_cursors: bool,
    /// Buffer size the client was told last.
    size: Option<Size<i32, Physical>>,
    pending: Option<PendingFrame>,
    /// The window drew something since the last frame.
    dirty: bool,
    /// `None` until the first frame, which is never held back.
    seen: Option<Seen>,
    renderbuffer: Option<GlesRenderbuffer>,
}

impl CaptureSession {
    /// The target is gone: tell the client, once.
    fn stop(self) {
        if let Some(pending) = self.pending {
            pending.frame.failed(FailureReason::Stopped);
        }
        self.resource.stopped();
    }
}

#[derive(Default)]
struct FrameState {
    buffer: Option<WlBuffer>,
    captured: bool,
}

pub struct FrameData {
    session: ExtImageCopyCaptureSessionV1,
    state: Mutex<FrameState>,
}

/// Whether a session has a frame object (at most one is allowed at a time).
#[derive(Default)]
pub struct SessionData {
    has_frame: Mutex<bool>,
}

pub fn register_image_capture_globals(dh: &DisplayHandle) {
    dh.create_global::<VexelState, ExtOutputImageCaptureSourceManagerV1, _>(1, ());
    dh.create_global::<VexelState, ExtForeignToplevelImageCaptureSourceManagerV1, _>(1, ());
    dh.create_global::<VexelState, ExtImageCopyCaptureManagerV1, _>(1, ());
}

macro_rules! trusted_global {
    ($($manager:ty),*) => {$(
        impl GlobalDispatch<$manager, ()> for VexelState {
            fn can_view(client: Client, _global_data: &()) -> bool {
                client_is_trusted(&client)
            }

            fn bind(
                _state: &mut Self,
                _handle: &DisplayHandle,
                _client: &Client,
                resource: New<$manager>,
                _global_data: &(),
                data_init: &mut DataInit<'_, Self>,
            ) {
                data_init.init(resource, ());
            }
        }
    )*};
}

trusted_global!(
    ExtOutputImageCaptureSourceManagerV1,
    ExtForeignToplevelImageCaptureSourceManagerV1,
    ExtImageCopyCaptureManagerV1
);

// --- What can be captured ---

impl Dispatch<ExtOutputImageCaptureSourceManagerV1, ()> for VexelState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtOutputImageCaptureSourceManagerV1,
        request: ext_output_image_capture_source_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_output_image_capture_source_manager_v1::Request::CreateSource {
            source,
            output,
        } = request
        {
            let target = Output::from_resource(&output)
                .map_or(CaptureTarget::Gone, |o| CaptureTarget::Output(o.name()));
            data_init.init(source, target);
        }
    }
}

impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ExtForeignToplevelImageCaptureSourceManagerV1,
        request: ext_foreign_toplevel_image_capture_source_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_foreign_toplevel_image_capture_source_manager_v1::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let target = state
                .window_id_of_handle(&toplevel_handle)
                .map_or(CaptureTarget::Gone, CaptureTarget::Window);
            data_init.init(source, target);
        }
    }
}

impl Dispatch<ExtImageCaptureSourceV1, CaptureTarget> for VexelState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCaptureSourceV1,
        _request: ext_image_capture_source_v1::Request,
        _data: &CaptureTarget,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

// --- Sessions and frames ---

impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureManagerV1,
        request: ext_image_copy_capture_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_image_copy_capture_manager_v1::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let session = data_init.init(session, SessionData::default());
                let WEnum::Value(options) = options else {
                    resource.post_error(
                        ext_image_copy_capture_manager_v1::Error::InvalidOption,
                        "unknown capture option",
                    );
                    return;
                };
                let target = source
                    .data::<CaptureTarget>()
                    .cloned()
                    .unwrap_or(CaptureTarget::Gone);
                debug!(?target, "new capture session");
                state.captures.push(CaptureSession {
                    resource: session,
                    target,
                    paint_cursors: options.contains(Options::PaintCursors),
                    size: None,
                    pending: None,
                    dirty: true,
                    seen: None,
                    renderbuffer: None,
                });
                // Announces the size, or that the target is gone.
                state.refresh_captures();
            }
            ext_image_copy_capture_manager_v1::Request::CreatePointerCursorSession {
                session,
                ..
            } => {
                data_init.init(session, ());
            }
            _ => {}
        }
    }
}

/// The pointer as a picture of its own is not offered: the session it asks for ends at once,
/// and clients paint the pointer into the frames instead.
impl Dispatch<ExtImageCopyCaptureCursorSessionV1, ()> for VexelState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ExtImageCopyCaptureCursorSessionV1,
        request: ext_image_copy_capture_cursor_session_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_cursor_session_v1::Request::GetCaptureSession { session } =
            request
        {
            data_init.init(session, SessionData::default()).stopped();
        }
    }
}

impl Dispatch<ExtImageCopyCaptureSessionV1, SessionData> for VexelState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureSessionV1,
        request: ext_image_copy_capture_session_v1::Request,
        data: &SessionData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let ext_image_copy_capture_session_v1::Request::CreateFrame { frame } = request {
            data_init.init(
                frame,
                FrameData {
                    session: resource.clone(),
                    state: Mutex::default(),
                },
            );
            if std::mem::replace(&mut *data.has_frame.lock().unwrap(), true) {
                resource.post_error(
                    ext_image_copy_capture_session_v1::Error::DuplicateFrame,
                    "the previous frame still exists",
                );
            }
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureSessionV1,
        _data: &SessionData,
    ) {
        if let Some(at) = state.captures.iter().position(|c| &c.resource == resource) {
            if let Some(pending) = state.captures.remove(at).pending {
                pending.frame.failed(FailureReason::Stopped);
            }
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, FrameData> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ExtImageCopyCaptureFrameV1,
        request: ext_image_copy_capture_frame_v1::Request,
        data: &FrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        use ext_image_copy_capture_frame_v1::{Error, Request};
        if matches!(request, Request::Destroy) {
            return;
        }
        let mut frame = data.state.lock().unwrap();
        if frame.captured {
            resource.post_error(Error::AlreadyCaptured, "the frame was already captured");
            return;
        }
        match request {
            Request::AttachBuffer { buffer } => frame.buffer = Some(buffer),
            // Every frame is painted in full, so what the buffer lacks does not matter.
            Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if x < 0 || y < 0 || width <= 0 || height <= 0 {
                    resource.post_error(Error::InvalidBufferDamage, "invalid buffer damage");
                }
            }
            Request::Capture => {
                let Some(buffer) = frame.buffer.take() else {
                    resource.post_error(Error::NoBuffer, "capture without a buffer");
                    return;
                };
                frame.captured = true;
                match state
                    .captures
                    .iter_mut()
                    .find(|c| c.resource == data.session)
                {
                    Some(session) => {
                        session.pending = Some(PendingFrame {
                            frame: resource.clone(),
                            buffer,
                        });
                    }
                    None => resource.failed(FailureReason::Stopped),
                }
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ExtImageCopyCaptureFrameV1,
        data: &FrameData,
    ) {
        if let Some(session) = data.session.data::<SessionData>() {
            *session.has_frame.lock().unwrap() = false;
        }
        for session in &mut state.captures {
            if session
                .pending
                .as_ref()
                .is_some_and(|p| &p.frame == resource)
            {
                session.pending = None;
            }
        }
    }
}

impl VexelState {
    fn window_id_of_handle(&self, handle: &ExtForeignToplevelHandleV1) -> Option<u64> {
        let wanted = ForeignToplevelHandle::from_resource(handle)?.identifier();
        self.window_meta
            .values()
            .find(|m| {
                m.foreign_handle
                    .as_ref()
                    .is_some_and(|h| h.identifier() == wanted)
            })
            .map(|m| m.id)
    }

    /// The window with this root surface drew something.
    pub fn window_changed_for_captures(&mut self, root: &WlSurface) {
        if self.captures.is_empty() {
            return;
        }
        let Some(id) = self.window_meta.get(&Self::surface_key(root)).map(|m| m.id) else {
            return;
        };
        for session in &mut self.captures {
            session.dirty |= session.target == CaptureTarget::Window(id);
        }
    }

    /// The pointer changed its look.
    pub fn cursor_changed_for_captures(&mut self) {
        for session in &mut self.captures {
            session.dirty |= session.paint_cursors;
        }
    }

    /// Size and scale of the picture of `target`; `None` once it is gone.
    fn capture_size(&self, target: &CaptureTarget) -> Option<(Size<i32, Physical>, f64)> {
        let (size, scale) = match target {
            CaptureTarget::Output(name) => {
                let output = self.output_by_name(name)?;
                let mode = output.current_mode()?;
                // Upright, as the user sees it.
                (
                    output.current_transform().transform_size(mode.size),
                    output.current_scale().fractional_scale(),
                )
            }
            CaptureTarget::Window(id) => {
                let window = self.find_window_by_id(*id)?;
                let scale = self
                    .output_for_window(&window)
                    .map_or(1.0, |o| o.current_scale().fractional_scale());
                let size = window.geometry().size.to_physical_precise_round(scale);
                (size, scale)
            }
            CaptureTarget::Gone => return None,
        };
        Some((Size::from((size.w.max(1), size.h.max(1))), scale))
    }

    /// Ends the sessions whose monitor or window is gone and announces new sizes.
    pub fn refresh_captures(&mut self) {
        if self.captures.is_empty() {
            return;
        }
        for mut session in std::mem::take(&mut self.captures) {
            let Some((size, _)) = self.capture_size(&session.target) else {
                session.stop();
                continue;
            };
            if session.size != Some(size) {
                session.size = Some(size);
                session.dirty = true;
                session.renderbuffer = None;
                let resource = &session.resource;
                resource.buffer_size(size.w as u32, size.h as u32);
                resource.shm_format(wl_shm::Format::Xrgb8888);
                resource.shm_format(wl_shm::Format::Argb8888);
                resource.done();
            }
            self.captures.push(session);
        }
    }

    /// Where the pointer is in the picture of `target`.
    fn cursor_in_capture(&self, target: &CaptureTarget) -> Option<Point<f64, Logical>> {
        let pos = self.pointer_location;
        match target {
            CaptureTarget::Output(name) => {
                let output = self.output_by_name(name)?;
                let geo = self.output_geometry_or_default(Some(&output)).to_f64();
                geo.contains(pos).then(|| pos - geo.loc)
            }
            CaptureTarget::Window(id) => {
                let window = self.find_window_by_id(*id)?;
                if !self.window_is_visible(&window) {
                    return None;
                }
                let geo = Rectangle::new(
                    self.space.element_location(&window)?,
                    window.geometry().size,
                )
                .to_f64();
                if !geo.contains(pos) {
                    return None;
                }
                // Not while another window lies over it there.
                let (surface, _) = self.surface_under(pos)?;
                let root = self.toplevel_root(&surface);
                let own = window.toplevel()?.wl_surface() == &root;
                own.then(|| pos - geo.loc)
            }
            CaptureTarget::Gone => None,
        }
    }

    fn what_a_capture_shows(&self, session: &CaptureSession) -> Seen {
        let (generation, popups) = match &session.target {
            CaptureTarget::Output(name) => (self.output_damage_generation(name), 0),
            CaptureTarget::Window(id) => {
                let popups = self
                    .find_window_by_id(*id)
                    .and_then(|w| {
                        let toplevel = w.toplevel()?;
                        Some(PopupManager::popups_for_surface(toplevel.wl_surface()).count())
                    })
                    .unwrap_or(0);
                (0, popups)
            }
            CaptureTarget::Gone => (0, 0),
        };
        Seen {
            generation,
            popups,
            cursor: session
                .paint_cursors
                .then(|| self.cursor_in_capture(&session.target))
                .flatten(),
        }
    }

    /// Whether the waiting frame of `session` is to be painted now, and what it will show.
    fn capture_due(&self, session: &CaptureSession, animating: bool) -> Option<Seen> {
        session.pending.as_ref()?;
        let on_window = matches!(session.target, CaptureTarget::Window(_));
        // Behind the lock screen a shared window stands still. A shared monitor shows the
        // lock screen itself.
        if on_window && self.is_screen_locked() {
            return None;
        }
        let seen = self.what_a_capture_shows(session);
        (session.seen.as_ref() != Some(&seen) || session.dirty || (animating && !on_window))
            .then_some(seen)
    }
}

/// Paints the frames clients are waiting for, as far as there is something new to see.
/// Called once per turn of the event loop, before the monitors are painted.
pub fn fulfill_image_captures(
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    cursors: &mut CursorAtlas,
    animating: bool,
) {
    if state.captures.is_empty() {
        return;
    }
    state.refresh_captures();
    for mut session in std::mem::take(&mut state.captures) {
        let window = match session.target {
            CaptureTarget::Window(id) => state.find_window_by_id(id),
            _ => None,
        };
        let mut painted = false;
        if let Some(seen) = state.capture_due(&session, animating) {
            if let (Some(pending), Some(size)) = (session.pending.take(), session.size) {
                painted = true;
                session.dirty = false;
                match paint_capture(
                    renderer,
                    state,
                    cursors,
                    &mut session,
                    &seen,
                    size,
                    &pending,
                ) {
                    Ok(()) => {
                        session.seen = Some(seen);
                        send_ready(&pending.frame, size);
                    }
                    Err(reason) => {
                        session.renderbuffer = None;
                        pending.frame.failed(reason);
                    }
                }
            }
        }
        if let Some(window) = window.filter(|w| !state.window_is_visible(w)) {
            keep_hidden_window_drawing(state, &window, painted);
        }
        state.captures.push(session);
    }
}

/// A minimized window, or one on another desktop, only gets about one frame callback per
/// second. While somebody watches it, it goes on at the pace of the captures.
fn keep_hidden_window_drawing(state: &VexelState, window: &Window, painted: bool) {
    if state.is_screen_locked() {
        return;
    }
    if let Some(output) = state.output_for_window(window) {
        let throttle = Duration::from_millis(if painted { 0 } else { 16 });
        let elapsed = state.start_time.elapsed();
        window.send_frame(&output, elapsed, Some(throttle), |_, _| None);
    }
}

fn send_ready(frame: &ExtImageCopyCaptureFrameV1, size: Size<i32, Physical>) {
    let now = Duration::from(Clock::<Monotonic>::new().now());
    frame.transform(wl_output::Transform::Normal);
    frame.damage(0, 0, size.w, size.h);
    frame.presentation_time(
        (now.as_secs() >> 32) as u32,
        (now.as_secs() & 0xFFFF_FFFF) as u32,
        now.subsec_nanos(),
    );
    frame.ready();
}

fn paint_capture(
    renderer: &mut GlesRenderer,
    state: &mut VexelState,
    cursors: &mut CursorAtlas,
    session: &mut CaptureSession,
    seen: &Seen,
    size: Size<i32, Physical>,
    pending: &PendingFrame,
) -> Result<(), FailureReason> {
    let fits = with_buffer_contents(&pending.buffer, |_, _, spec| {
        (spec.width, spec.height) == (size.w, size.h)
            && matches!(
                spec.format,
                wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888
            )
    });
    // The window was resized while the frame was under way.
    if !fits.unwrap_or(false) {
        return Err(FailureReason::BufferConstraints);
    }
    let (_, scale) = state
        .capture_size(&session.target)
        .ok_or(FailureReason::Stopped)?;
    let scale = Scale::from(scale);

    let mut elements: Vec<VexelRenderElement> = Vec::new();
    if let Some(at) = seen.cursor {
        cursors.push_active_cursor(
            &mut elements,
            renderer,
            &state.cursor_status,
            state.wm_cursor_override,
            at,
            scale,
            false,
        );
    }
    match &session.target {
        CaptureTarget::Output(name) => {
            let output = state.output_by_name(name).ok_or(FailureReason::Stopped)?;
            elements.extend(crate::winit::collect_output_elements(
                renderer, state, &output,
            ));
        }
        CaptureTarget::Window(id) => {
            let window = state.find_window_by_id(*id).ok_or(FailureReason::Stopped)?;
            // Only what belongs to the window: no shadow of its own, no panel over it.
            let geo = window.geometry();
            let loc = Point::<i32, Logical>::from((-geo.loc.x, -geo.loc.y))
                .to_physical_precise_round(scale);
            elements
                .extend(window.render_elements::<VexelRenderElement>(renderer, loc, scale, 1.0));
        }
        CaptureTarget::Gone => return Err(FailureReason::Stopped),
    }

    let clear_color = state.bg_clear_color();
    let failed = |what: &str| {
        warn!(target = ?session.target, "capture failed: {what}");
        FailureReason::Unknown
    };
    let mut buffer = match session.renderbuffer.take() {
        Some(buffer) => buffer,
        None => Offscreen::<GlesRenderbuffer>::create_buffer(
            renderer,
            Fourcc::Abgr8888,
            (size.w, size.h).into(),
        )
        .map_err(|_| failed("no render buffer"))?,
    };
    {
        let mut fb = renderer.bind(&mut buffer).map_err(|_| failed("bind"))?;
        OutputDamageTracker::new(size, scale, Transform::Normal)
            .render_output(renderer, &mut fb, 0, &elements, clear_color)
            .map_err(|_| failed("render"))?;
        let mapping = renderer
            .copy_framebuffer(
                &fb,
                Rectangle::from_size((size.w, size.h).into()),
                Fourcc::Abgr8888,
            )
            .map_err(|_| failed("read back"))?;
        let pixels = renderer.map_texture(&mapping).map_err(|_| failed("map"))?;
        if !write_rgba_to_shm(&pending.buffer, pixels, size, false) {
            return Err(failed("write"));
        }
    }
    session.renderbuffer = Some(buffer);
    Ok(())
}
