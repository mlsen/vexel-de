use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            damage::OutputDamageTracker,
            gles::{GlesRenderbuffer, GlesRenderer, GlesTarget},
            Bind, ExportMem, Offscreen,
        },
    },
    output::Output,
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, Flags as ScreencopyFlags, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            protocol::{wl_buffer::WlBuffer, wl_shm},
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    utils::{Logical, Physical, Rectangle, Scale, Size, Transform},
    wayland::shm::with_buffer_contents_mut,
};
use tracing::{debug, warn};

use crate::decorations::VexelRenderElement;
use crate::state::VexelState;

pub struct ScreencopyFrameData {
    pub output_name: String,
    pub region_phys: Rectangle<i32, Physical>,
    pub overlay_cursor: bool,
    pub copied: Mutex<bool>,
}

pub struct PendingScreencopy {
    pub frame: ZwlrScreencopyFrameV1,
    pub buffer: WlBuffer,
    pub output_name: String,
    pub region_phys: Rectangle<i32, Physical>,
    pub overlay_cursor: bool,
    pub send_damage: bool,
}

pub fn register_screencopy_global(dh: &DisplayHandle) {
    dh.create_global::<VexelState, ZwlrScreencopyManagerV1, _>(3, ());
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for VexelState {
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::state::client_is_trusted(&client)
    }

    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => {
                let target = Output::from_resource(&output).or_else(|| state.primary_output());
                let (output_name, phys_size) = match target {
                    Some(o) => {
                        let sz = o
                            .current_mode()
                            .map(|m| m.size)
                            .unwrap_or_else(|| Size::from((1280, 720)));
                        (o.name(), sz)
                    }
                    None => ("unknown".to_string(), Size::from((1, 1))),
                };
                let region_phys = Rectangle::from_size(phys_size);
                let frame_res = data_init.init(
                    frame,
                    ScreencopyFrameData {
                        output_name,
                        region_phys,
                        overlay_cursor: overlay_cursor != 0,
                        copied: Mutex::new(false),
                    },
                );
                announce_frame_buffer(&frame_res, region_phys.size);
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let target = Output::from_resource(&output).or_else(|| state.primary_output());
                let (output_name, region_phys) = match target {
                    Some(o) => {
                        let mode_size = o
                            .current_mode()
                            .map(|m| m.size)
                            .unwrap_or_else(|| Size::from((1280, 720)));
                        let region = region_in_buffer(
                            Rectangle::new((x, y).into(), (width, height).into()),
                            mode_size,
                            o.current_scale().fractional_scale(),
                            buffer_transform(&o),
                        );
                        (o.name(), region)
                    }
                    None => ("unknown".to_string(), Rectangle::from_size((1, 1).into())),
                };

                let frame_res = data_init.init(
                    frame,
                    ScreencopyFrameData {
                        output_name,
                        region_phys,
                        overlay_cursor: overlay_cursor != 0,
                        copied: Mutex::new(false),
                    },
                );
                announce_frame_buffer(&frame_res, region_phys.size);
            }
            zwlr_screencopy_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

/// How the picture lies in the buffers of `output`. Screencopy clients get them as the
/// monitor does, unrotated and in its mode size, and turn them upright themselves with the
/// transform `wl_output` announces.
pub fn buffer_transform(output: &Output) -> Transform {
    match output.current_transform() {
        tr @ (Transform::_90 | Transform::_180 | Transform::_270) => tr,
        // The nested backend only flips; its captures are flipped back when they are read.
        _ => Transform::Normal,
    }
}

/// `region` of the desktop on an output (logical, as the user sees it) in the buffer.
fn region_in_buffer(
    region: Rectangle<i32, Logical>,
    mode_size: Size<i32, Physical>,
    scale: f64,
    transform: Transform,
) -> Rectangle<i32, Physical> {
    let upright = transform.transform_size(mode_size);
    let px = |v: i32, min: f64| (v as f64 * scale).round().max(min) as i32;
    let x = px(region.loc.x, 0.0).min((upright.w - 1).max(0));
    let y = px(region.loc.y, 0.0).min((upright.h - 1).max(0));
    let w = px(region.size.w, 1.0).min((upright.w - x).max(1));
    let h = px(region.size.h, 1.0).min((upright.h - y).max(1));
    transform
        .invert()
        .transform_rect_in(Rectangle::new((x, y).into(), (w, h).into()), &upright)
}

fn announce_frame_buffer(frame: &ZwlrScreencopyFrameV1, size: Size<i32, Physical>) {
    let w = size.w.max(1) as u32;
    let h = size.h.max(1) as u32;
    let stride = w * 4;
    frame.buffer(wl_shm::Format::Argb8888, w, h, stride);
    if frame.version() >= 3 {
        frame.buffer_done();
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyFrameData> for VexelState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        data: &ScreencopyFrameData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => {
                queue_screencopy(state, resource, data, buffer, false);
            }
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                queue_screencopy(state, resource, data, buffer, true);
            }
            zwlr_screencopy_frame_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

fn queue_screencopy(
    state: &mut VexelState,
    resource: &ZwlrScreencopyFrameV1,
    data: &ScreencopyFrameData,
    buffer: WlBuffer,
    send_damage: bool,
) {
    let mut copied = data.copied.lock().unwrap();
    if *copied {
        resource.failed();
        return;
    }
    *copied = true;
    drop(copied);
    // Unplugged, or the built-in panel behind a closed lid: it is not painted any more, so
    // the client would wait for its picture for good.
    if data.output_name != "unknown" && state.output_by_name(&data.output_name).is_none() {
        resource.failed();
        return;
    }

    state.pending_screencopies.push(PendingScreencopy {
        frame: resource.clone(),
        buffer,
        output_name: data.output_name.clone(),
        region_phys: data.region_phys,
        overlay_cursor: data.overlay_cursor,
        send_damage,
    });
    if !send_damage {
        state.mark_dirty();
    }
}

/// Copies a tight RGBA8 source buffer (`w * h * 4`) into a strided BGRA8 (`wl_shm::Format::Argb8888`) destination buffer,
/// optionally flipping vertically (for flipped nested framebuffers).
pub(crate) fn copy_rgba_to_bgra(
    src_rgba: &[u8],
    dst_bgra: &mut [u8],
    w: usize,
    h: usize,
    dst_stride: usize,
    flip_y: bool,
) -> bool {
    let Some(src_stride) = w.checked_mul(4) else {
        return false;
    };
    let Some(src_need) = src_stride.checked_mul(h) else {
        return false;
    };
    let Some(dst_need) = dst_stride.checked_mul(h) else {
        return false;
    };
    if dst_stride < src_stride || src_rgba.len() < src_need || dst_bgra.len() < dst_need {
        return false;
    }
    for y in 0..h {
        let src_y = if flip_y { h - 1 - y } else { y };
        let s_off = src_y * src_stride;
        let d_off = y * dst_stride;
        for (s, d) in src_rgba[s_off..s_off + src_stride]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(
                dst_bgra[d_off..d_off + src_stride]
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut(),
            )
        {
            let px = u32::from_le_bytes(*s);
            let bgra = (px & 0xFF00_FF00) | ((px & 0x00FF_0000) >> 16) | ((px & 0x0000_00FF) << 16);
            *d = bgra.to_le_bytes();
        }
    }
    true
}

/// Writes a tight RGBA8 picture into a client's `wl_shm` buffer of at least that size.
pub(crate) fn write_rgba_to_shm(
    buffer: &WlBuffer,
    pixels: &[u8],
    size: Size<i32, Physical>,
    flip_y: bool,
) -> bool {
    with_buffer_contents_mut(buffer, |ptr, len, spec| {
        if !matches!(
            spec.format,
            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888
        ) {
            return false;
        }
        if spec.offset < 0
            || spec.stride < 0
            || spec.width < size.w
            || spec.height < size.h
            || size.w <= 0
            || size.h <= 0
        {
            return false;
        }
        let w = size.w as usize;
        let h = size.h as usize;
        let offset = spec.offset as usize;
        let dst_stride = spec.stride as usize;
        let Some(need) = dst_stride.checked_mul(h) else {
            return false;
        };
        let Some(end) = offset.checked_add(need) else {
            return false;
        };
        if end > len {
            return false;
        }
        let pool = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
        copy_rgba_to_bgra(pixels, &mut pool[offset..end], w, h, dst_stride, flip_y)
    })
    .unwrap_or(false)
}

/// Copies a rendered GLES framebuffer into any pending `zwlr-screencopy-v1` client `wl_shm` buffers.
pub fn fulfill_screencopies_from_framebuffer(
    renderer: &mut GlesRenderer,
    framebuffer: &GlesTarget<'_>,
    fb_size: Size<i32, Physical>,
    flip_y: bool,
    requests: Vec<PendingScreencopy>,
) {
    if requests.is_empty() {
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xFFFF_FFFF) as u32;
    let tv_nsec = now.subsec_nanos();

    for req in requests {
        let rx = req
            .region_phys
            .loc
            .x
            .clamp(0, fb_size.w.saturating_sub(1).max(0));
        let ry = req
            .region_phys
            .loc
            .y
            .clamp(0, fb_size.h.saturating_sub(1).max(0));
        let rw = req.region_phys.size.w.min((fb_size.w - rx).max(1)).max(1);
        let rh = req.region_phys.size.h.min((fb_size.h - ry).max(1)).max(1);
        let read_y = if flip_y {
            (fb_size.h - ry - rh).max(0)
        } else {
            ry
        };
        let copy_rect = Rectangle::new((rx, read_y).into(), (rw, rh).into());

        // Copy as Abgr8888 (RGBA8) and swizzle cleanly into client's Argb8888 (BGRA8) wl_shm buffer
        let Ok(mapping) = renderer.copy_framebuffer(framebuffer, copy_rect, Fourcc::Abgr8888)
        else {
            warn!(output = %req.output_name, "screencopy copy_framebuffer failed");
            req.frame.failed();
            continue;
        };
        let Ok(pixels) = renderer.map_texture(&mapping) else {
            warn!(output = %req.output_name, "screencopy map_texture failed");
            req.frame.failed();
            continue;
        };

        let write_ok = write_rgba_to_shm(&req.buffer, pixels, (rw, rh).into(), flip_y);

        if write_ok {
            req.frame.flags(ScreencopyFlags::empty());
            if req.send_damage && req.frame.version() >= 2 {
                req.frame.damage(0, 0, rw as u32, rh as u32);
            }
            req.frame.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
            debug!(output = %req.output_name, w = rw, h = rh, "fulfilled zwlr-screencopy-v1 frame");
        } else {
            req.frame.failed();
        }
    }
}

/// Renders output elements to an offscreen GLES renderbuffer and fulfills pending DRM screencopies.
/// `size` is the mode size and `transform` the [`buffer_transform`] of the output.
pub fn fulfill_screencopies_offscreen(
    renderer: &mut GlesRenderer,
    size: Size<i32, Physical>,
    scale: Scale<f64>,
    transform: Transform,
    elements: &[VexelRenderElement],
    clear_color: [f32; 4],
    requests: Vec<PendingScreencopy>,
) {
    if requests.is_empty() {
        return;
    }
    let Ok(mut rbuf): Result<GlesRenderbuffer, _> = Offscreen::<GlesRenderbuffer>::create_buffer(
        renderer,
        Fourcc::Abgr8888,
        (size.w, size.h).into(),
    ) else {
        for r in requests {
            r.frame.failed();
        }
        return;
    };
    let Ok(mut fb) = renderer.bind(&mut rbuf) else {
        for r in requests {
            r.frame.failed();
        }
        return;
    };
    let mut tracker = OutputDamageTracker::new(size, scale, transform);
    if tracker
        .render_output(renderer, &mut fb, 0, elements, clear_color)
        .is_err()
    {
        for r in requests {
            r.frame.failed();
        }
        return;
    }
    fulfill_screencopies_from_framebuffer(renderer, &fb, size, false, requests);
}

#[cfg(test)]
mod tests {
    use super::{copy_rgba_to_bgra, region_in_buffer};
    use smithay::utils::{Physical, Rectangle, Size, Transform};

    #[test]
    fn a_region_of_a_rotated_monitor_is_found_in_its_buffer() {
        // A 1920x1080 monitor at 150 %; the strip at its upper edge as the user sees it.
        let find = |transform: Transform| {
            let upright = transform.transform_size(Size::<i32, Physical>::from((1920, 1080)));
            let strip = Rectangle::new((0, 0).into(), (upright.w * 2 / 3, 100).into());
            let r = region_in_buffer(strip, (1920, 1080).into(), 1.5, transform);
            (r.loc.x, r.loc.y, r.size.w, r.size.h)
        };
        assert_eq!(find(Transform::Normal), (0, 0, 1920, 150));
        assert_eq!(find(Transform::_180), (0, 930, 1920, 150));
        // The monitor stands upright: the strip is a column at one end of the buffer.
        assert_eq!(find(Transform::_90), (0, 0, 150, 1080));
        assert_eq!(find(Transform::_270), (1770, 0, 150, 1080));
        // Reaching beyond the monitor (the lower part of an upright one is not cut off).
        let r = region_in_buffer(
            Rectangle::new((100, 1000).into(), (5000, 5000).into()),
            (1920, 1080).into(),
            1.0,
            Transform::_90,
        );
        assert_eq!(r, Rectangle::new((1000, 0).into(), (920, 980).into()));
    }

    #[test]
    fn screencopy_swizzles_rgba_to_bgra_and_flips_y() {
        // 2x2 RGBA image: row 0 = [Red, Green], row 1 = [Blue, White]
        let src = [
            255, 0, 0, 255, 0, 255, 0, 200, // row 0
            0, 0, 255, 180, 250, 240, 230, 255, // row 1
        ];
        // Stride = 12 (4 bytes padding per row)
        let mut dst = vec![0u8; 24];
        assert!(copy_rgba_to_bgra(&src, &mut dst, 2, 2, 12, false));
        // Row 0 in BGRA: Red -> [0,0,255,255], Green -> [0,255,0,200]
        assert_eq!(&dst[0..8], &[0, 0, 255, 255, 0, 255, 0, 200]);
        // Row 1 in BGRA: Blue -> [255,0,0,180], White -> [230,240,250,255]
        assert_eq!(&dst[12..20], &[255, 0, 0, 180, 230, 240, 250, 255]);

        let mut dst_flipped = vec![0u8; 16];
        assert!(copy_rgba_to_bgra(&src, &mut dst_flipped, 2, 2, 8, true));
        // Flipped: row 0 is original row 1 (Blue, White)
        assert_eq!(&dst_flipped[0..8], &[255, 0, 0, 180, 230, 240, 250, 255]);
        assert_eq!(&dst_flipped[8..16], &[0, 0, 255, 255, 0, 255, 0, 200]);
    }
}
