//! Small pre-scaled thumbnails stored next to clipboard images (`clip-<id>.thumb`), so
//! opening the popup does not have to decode full-size (e.g. 4K) PNGs on the UI thread.
//!
//! File format (little endian): `VXTH`, thumb width, thumb height, original width,
//! original height (all `u32`), then `width * height` straight-alpha RGBA pixels.

use crate::store::{read_image_file, MAX_PNG_BYTES};
use std::path::{Path, PathBuf};

use vexel_ui::IconPixmap;

const MAGIC: &[u8; 4] = b"VXTH";
const HEADER_LEN: usize = 20;
/// Longest edge of the stored thumbnail: covers the 52 px row thumbnail up to ~3x scale.
pub const STORED_MAX_DIM: u32 = 160;

/// Path of the cached thumbnail belonging to a stored clipboard image.
pub fn thumb_path(image_path: &Path) -> PathBuf {
    image_path.with_extension("thumb")
}

/// Thumbnail + original image size, as used by the popup.
pub type Thumb = (IconPixmap, u32, u32);

pub fn encode(thumb: &Thumb) -> Vec<u8> {
    let (pix, ow, oh) = thumb;
    let mut out = Vec::with_capacity(HEADER_LEN + pix.rgba.len());
    out.extend_from_slice(MAGIC);
    for v in [pix.width, pix.height, *ow, *oh] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&pix.rgba);
    out
}

pub fn decode(bytes: &[u8]) -> Option<Thumb> {
    if bytes.len() < HEADER_LEN || &bytes[..4] != MAGIC {
        return None;
    }
    let field = |i: usize| {
        let o = 4 + i * 4;
        u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]])
    };
    let (w, h, ow, oh) = (field(0), field(1), field(2), field(3));
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    let len = (w as usize) * (h as usize) * 4;
    let rgba = bytes.get(HEADER_LEN..HEADER_LEN + len)?.to_vec();
    Some((
        IconPixmap {
            width: w,
            height: h,
            rgba,
        },
        ow,
        oh,
    ))
}

/// Creates the stored thumbnail from the full PNG (called when the entry is saved).
pub fn make_from_png(png_bytes: &[u8]) -> Option<Thumb> {
    vexel_ui::decode_png_thumbnail(png_bytes, STORED_MAX_DIM)
}

pub(crate) fn read_cached(path: &Path) -> std::io::Result<Vec<u8>> {
    read_image_file(path, HEADER_LEN + 4 * (STORED_MAX_DIM as usize).pow(2))
}

/// Loads the thumbnail for `image_path`, scaled to at most `max_dim` on its longest edge.
/// Entries saved before thumbnails existed are decoded once from the PNG and the thumbnail
/// is written for next time.
pub fn load(image_path: &Path, max_dim: u32) -> Option<Thumb> {
    let tpath = thumb_path(image_path);
    let stored = match read_cached(&tpath).ok().and_then(|b| decode(&b)) {
        Some(t) => t,
        None => {
            let t = make_from_png(&read_image_file(image_path, MAX_PNG_BYTES).ok()?)?;
            let _ = crate::store::write_private_file(&tpath, &encode(&t));
            t
        }
    };
    let (pix, ow, oh) = stored;
    Some((downscale(pix, max_dim.max(8)), ow, oh))
}

/// Box-filter downscale (premultiplied average) so the longest edge is at most `max_dim`.
fn downscale(pix: IconPixmap, max_dim: u32) -> IconPixmap {
    let (w, h) = (pix.width, pix.height);
    if w <= max_dim && h <= max_dim {
        return pix;
    }
    let scale = (max_dim as f32 / w as f32).min(max_dim as f32 / h as f32);
    let dst_w = ((w as f32 * scale).round() as u32).max(1);
    let dst_h = ((h as f32 * scale).round() as u32).max(1);
    let src = &pix.rgba;
    let mut out = vec![0u8; (dst_w * dst_h * 4) as usize];
    for dy in 0..dst_h {
        let sy0 = dy * h / dst_h;
        let sy1 = ((dy + 1) * h).div_ceil(dst_h).min(h).max(sy0 + 1);
        for dx in 0..dst_w {
            let sx0 = dx * w / dst_w;
            let sx1 = ((dx + 1) * w).div_ceil(dst_w).min(w).max(sx0 + 1);
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in sy0..sy1 {
                for sx in sx0..sx1 {
                    let o = ((sy * w + sx) * 4) as usize;
                    let pa = src[o + 3] as u64;
                    r += src[o] as u64 * pa;
                    g += src[o + 1] as u64 * pa;
                    b += src[o + 2] as u64 * pa;
                    a += pa;
                    n += 1;
                }
            }
            let d = ((dy * dst_w + dx) * 4) as usize;
            if let Some(rv) = r.checked_div(a) {
                out[d] = rv.min(255) as u8;
                out[d + 1] = (g / a).min(255) as u8;
                out[d + 2] = (b / a).min(255) as u8;
            }
            out[d + 3] = (a / n.max(1)) as u8;
        }
    }
    IconPixmap {
        width: dst_w,
        height: dst_h,
        rgba: out,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_downscale() {
        let pix = IconPixmap {
            width: 4,
            height: 2,
            rgba: (0..32)
                .map(|i| if i % 4 == 3 { 255 } else { i as u8 })
                .collect(),
        };
        let t = (pix, 3840, 1920);
        let back = decode(&encode(&t)).expect("decodes");
        assert_eq!(
            (back.0.width, back.0.height, back.1, back.2),
            (4, 2, 3840, 1920)
        );
        assert_eq!(back.0.rgba, t.0.rgba);
        let small = downscale(back.0, 2);
        assert_eq!((small.width, small.height), (2, 1));
        assert_eq!(small.rgba[3], 255);
        assert!(decode(b"VXTH").is_none());
    }
}
