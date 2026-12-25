//! Writing images back to disk: over the original, as a copy next to it, or as PNG for the
//! clipboard. Everything the viewer does not show (EXIF data, colour profile, further
//! frames or pages) is either carried over or the original is left alone.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use image::codecs::{bmp, gif, ico, jpeg, png, tiff, webp};
use image::{
    AnimationDecoder, ExtendedColorType, ImageEncoder, ImageFormat, ImageReader, ImageResult,
};

use vexel_protocol::sys::transfer::{name_max, rename_exclusive};

use crate::loader::{open_image_file, DecodedImage, FileStamp};

/// Visually lossless; the image crate's own default (75) shows blocks after one save.
const JPEG_QUALITY: u8 = 95;
/// One JPEG segment holds 65 533 bytes, six of them are the `Exif\0\0` header.
const MAX_JPEG_EXIF: usize = 65_527;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    /// The file is an animation or has several pages; writing the one image on screen over
    /// it would delete the others.
    ManyImages,
    /// Another program has changed the file since it was loaded.
    Changed,
    Failed(String),
}

impl From<io::Error> for SaveError {
    fn from(err: io::Error) -> Self {
        SaveError::Failed(vexel_i18n::tf(
            "view.err_save",
            &[("error", &err.to_string())],
        ))
    }
}

impl From<image::ImageError> for SaveError {
    fn from(err: image::ImageError) -> Self {
        SaveError::Failed(vexel_i18n::tf(
            "view.err_save",
            &[("error", &err.to_string())],
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveJob {
    /// Replace the file the image was loaded from; with `force` also when another program
    /// has changed it in the meantime.
    Overwrite { force: bool },
    /// New file next to it.
    Copy { edited: bool },
    /// PNG in this runtime directory, handed to the clipboard.
    Clipboard(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    Original(FileStamp),
    Copy(PathBuf),
    Clipboard,
}

pub struct SaveDone {
    pub img: Arc<DecodedImage>,
    pub result: Result<Saved, SaveError>,
}

/// Runs one save at a time on its own thread: encoding a large photo takes a second or
/// more. `wake` is called when a result is ready.
pub struct Saver {
    tx: Sender<SaveDone>,
    rx: Receiver<SaveDone>,
    wake: Arc<dyn Fn() + Send + Sync>,
    running: Option<(SaveJob, Option<JoinHandle<()>>)>,
}

impl Saver {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            wake: Arc::new(wake),
            running: None,
        }
    }

    pub fn running(&self) -> Option<&SaveJob> {
        self.running.as_ref().map(|(job, _)| job)
    }

    /// Returns `false` if another save has not finished yet.
    pub fn start(&mut self, img: Arc<DecodedImage>, job: SaveJob) -> bool {
        if self.running.is_some() {
            return false;
        }
        let (tx, wake) = (self.tx.clone(), Arc::clone(&self.wake));
        let (thread_img, thread_job) = (Arc::clone(&img), job.clone());
        let thread = thread::Builder::new()
            .name("vexel-img-save".into())
            .spawn(move || {
                // A bug in an encoder must not leave the window waiting forever.
                let result = catch_unwind(AssertUnwindSafe(|| run(&thread_img, &thread_job)))
                    .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::Other).into()));
                let img = thread_img;
                if tx.send(SaveDone { img, result }).is_ok() {
                    wake();
                }
            });
        let handle = match thread {
            Ok(handle) => Some(handle),
            Err(err) => {
                let result = Err(err.into());
                let _ = self.tx.send(SaveDone { img, result });
                (self.wake)();
                None
            }
        };
        self.running = Some((job, handle));
        true
    }

    pub fn poll(&mut self) -> Option<SaveDone> {
        let done = self.rx.try_recv().ok()?;
        self.running = None;
        Some(done)
    }

    /// Waits for a running save, so that ending the program does not cut it off.
    pub fn finish(&mut self) {
        if let Some((_, Some(handle))) = self.running.take() {
            let _ = handle.join();
        }
    }
}

fn run(img: &DecodedImage, job: &SaveJob) -> Result<Saved, SaveError> {
    match job {
        SaveJob::Overwrite { force } => overwrite(img, *force).map(Saved::Original),
        SaveJob::Copy { edited } => save_copy(img, *edited).map(Saved::Copy),
        SaveJob::Clipboard(dir) => copy_to_clipboard(img, dir, offer_png),
    }
}

/// The compositor must have accepted the PNG before its file can go away.
/// Large images can exceed its limit and still be handed to wl-copy.
fn offer_png(path: &Path) -> bool {
    vexel_ui::widgets::set_wm_clipboard(None, Some(path))
        || fs::read(path).is_ok_and(|bytes| vexel_protocol::sys::wl_copy(&bytes, Some("image/png")))
}

/// Recreate a deleted file, but never replace a dangling link or a special file.
fn destination(path: &Path) -> io::Result<(PathBuf, Option<fs::Metadata>)> {
    let dst = match fs::canonicalize(path) {
        Ok(dst) => dst,
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && fs::symlink_metadata(path)
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok((path.to_owned(), None));
        }
        Err(e) => return Err(e),
    };
    let meta = fs::symlink_metadata(&dst)?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok((dst, Some(meta)))
}

/// Replaces the file the image was loaded from.
fn overwrite(img: &DecodedImage, force: bool) -> Result<FileStamp, SaveError> {
    let (dst, meta) = destination(&img.path)?;
    let initial = meta.as_ref().map(FileStamp::from_meta);
    if !force && initial.is_some_and(|now| now != img.file) {
        return Err(SaveError::Changed);
    }
    if initial.is_some() && has_many_images(&dst)? {
        return Err(SaveError::ManyImages);
    }
    let mut tmp = TempFile::beside(&dst)?;
    encode(img, &tmp.file, img.source.format)?;
    if let Some(meta) = meta {
        tmp.file.set_permissions(meta.permissions())?;
    }
    // On disk before the rename makes it the only copy.
    tmp.file.sync_all()?;
    // Confirmation covers the version we saw before encoding. Another program
    // can still save a newer one or redirect the link while we are encoding.
    let (current, meta) = destination(&img.path)?;
    if current != dst || meta.as_ref().map(FileStamp::from_meta) != initial {
        return Err(SaveError::Changed);
    }
    tmp.publish(&dst, initial.is_some())?;
    Ok(FileStamp::from_meta(&tmp.file.metadata()?))
}

/// Saves `img` next to its original under a free name. Without edits the file itself is
/// copied, with all its frames and in its full quality.
fn save_copy(img: &DecodedImage, edited: bool) -> Result<PathBuf, SaveError> {
    let format = match img.source.format {
        // An icon file holds small sizes only.
        ImageFormat::Ico if edited => ImageFormat::Png,
        other => other,
    };
    let mut tmp = TempFile::beside(&img.path)?;
    if edited {
        encode(img, &tmp.file, format)?;
    } else {
        let source = open_image_file(&img.path)?;
        let meta = source.metadata()?;
        // A copy error must not trigger the overwrite confirmation for the original.
        if FileStamp::from_meta(&meta) != img.file
            || io::copy(&mut (&source).take(img.file.len), &mut &tmp.file)? != img.file.len
            || FileStamp::from_meta(&source.metadata()?) != img.file
        {
            return Err(SaveError::Failed(vexel_i18n::t("view.changed_title")));
        }
        tmp.file.set_permissions(meta.permissions())?;
    }
    tmp.file.sync_all()?;
    let max = name_max(img.path.parent().unwrap_or_else(|| Path::new(".")));
    for n in 1usize.. {
        let dst = edited_copy_path(&img.path, format != img.source.format, max, n);
        match tmp.publish(&dst, false) {
            Ok(()) => return Ok(dst),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!()
}

fn copy_to_clipboard(
    img: &DecodedImage,
    dir: &Path,
    offer: impl FnOnce(&Path) -> bool,
) -> Result<Saved, SaveError> {
    let tmp = TempFile::create_in(dir)?;
    encode(img, &tmp.file, ImageFormat::Png)?;
    if offer(&tmp.path) {
        Ok(Saved::Clipboard)
    } else {
        Err(SaveError::Failed(vexel_i18n::t("ux.copy_failed")))
    }
}

/// Candidate name for an edited copy. `as_png` when the copy cannot have the original's type.
fn edited_copy_path(original: &Path, as_png: bool, max: usize, n: usize) -> PathBuf {
    let parent = original.parent().unwrap_or_else(|| Path::new("."));
    let stem = original
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    let ext = original
        .extension()
        .filter(|_| !as_png)
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_else(|| if as_png { ".png".into() } else { String::new() });
    let suffix = if n == 1 {
        "_edited".to_owned()
    } else {
        format!("_edited_{n}")
    };
    let (stem, ext) = if suffix.len() + ext.len() + 4 > max {
        (format!("{stem}{ext}"), String::new())
    } else {
        (stem, ext)
    };
    let end = stem.floor_char_boundary(max.saturating_sub(suffix.len() + ext.len()));
    parent.join(format!("{}{suffix}{ext}", &stem[..end]))
}

/// Scratch file in the directory of the destination; removed unless it was renamed away.
struct TempFile {
    path: PathBuf,
    file: File,
}

impl TempFile {
    fn beside(dst: &Path) -> io::Result<Self> {
        Self::create_in(dst.parent().unwrap_or_else(|| Path::new(".")))
    }

    fn still_ours(&self) -> bool {
        !self.path.as_os_str().is_empty()
            && matches!((self.file.metadata(), self.path.symlink_metadata()),
                (Ok(a), Ok(b)) if a.dev() == b.dev() && a.ino() == b.ino())
    }

    /// Publish the complete file in one operation. An empty placeholder could
    /// be replaced between claiming a name and renaming the scratch file.
    fn publish(&mut self, dst: &Path, replace: bool) -> io::Result<()> {
        if !self.still_ours() {
            return Err(io::ErrorKind::NotFound.into());
        }
        if replace {
            fs::rename(&self.path, dst)?;
        } else if let Err(e) = rename_exclusive(&self.path, dst) {
            if !matches!(
                e.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
            ) {
                return Err(e);
            }
            fs::hard_link(&self.path, dst)?;
            fs::remove_file(&self.path)?;
        }
        self.path.clear();
        Ok(())
    }

    fn create_in(dir: &Path) -> io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!(".vexel-view-{}-{n}.tmp", std::process::id()));
            match File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => return Ok(Self { path, file }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.still_ours() {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn encode(img: &DecodedImage, dst: &File, format: ImageFormat) -> Result<(), SaveError> {
    let mut out = BufWriter::new(dst);
    encode_to(img, &mut out, format)?;
    out.flush()?;
    Ok(())
}

fn encode_to<W: Write + Seek>(
    img: &DecodedImage,
    out: &mut W,
    format: ImageFormat,
) -> ImageResult<()> {
    match format {
        ImageFormat::Jpeg => {
            // JPEG has no transparency.
            let rgb: Vec<u8> = img
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|px| [px[0], px[1], px[2]])
                .collect();
            let enc = jpeg::JpegEncoder::new_with_quality(out, JPEG_QUALITY);
            write_with_metadata(enc, img, format, &rgb, ExtendedColorType::Rgb8)
        }
        ImageFormat::WebP => write_rgba(webp::WebPEncoder::new_lossless(out), img, format),
        ImageFormat::Tiff => write_rgba(tiff::TiffEncoder::new(out), img, format),
        ImageFormat::Bmp => write_rgba(bmp::BmpEncoder::new(out), img, format),
        ImageFormat::Ico => write_rgba(ico::IcoEncoder::new(out), img, format),
        ImageFormat::Gif => {
            let mut enc = gif::GifEncoder::new(out);
            enc.encode(&img.rgba, img.width, img.height, ExtendedColorType::Rgba8)
        }
        _ => write_rgba(png::PngEncoder::new(out), img, format),
    }
}

fn write_rgba(enc: impl ImageEncoder, img: &DecodedImage, format: ImageFormat) -> ImageResult<()> {
    write_with_metadata(enc, img, format, &img.rgba, ExtendedColorType::Rgba8)
}

fn write_with_metadata(
    mut enc: impl ImageEncoder,
    img: &DecodedImage,
    format: ImageFormat,
    pixels: &[u8],
    color: ExtendedColorType,
) -> ImageResult<()> {
    // Encoders without support for one of them say so; the image matters more.
    if let Some(exif) = img.source.exif.as_deref().and_then(exif_for_edited) {
        if format != ImageFormat::Jpeg || exif.len() <= MAX_JPEG_EXIF {
            let _ = enc.set_exif_metadata(exif);
        }
    }
    if let Some(icc) = &img.source.icc {
        // A grey or CMYK profile does not fit the RGB pixels written here.
        if icc.get(16..20) == Some(b"RGB ") {
            let _ = enc.set_icc_profile(icc.clone());
        }
    }
    enc.write_image(pixels, img.width, img.height, color)
}

/// The original's EXIF block adjusted to edited pixels: they are stored upright, so the
/// orientation becomes "normal", and the embedded preview (which still shows the image
/// before rotating or cropping) is erased. Everything else keeps its place.
fn exif_for_edited(exif: &[u8]) -> Option<Vec<u8>> {
    let mut out = exif.strip_prefix(b"Exif\0\0").unwrap_or(exif).to_vec();
    let le = match out.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let ifd0 = uint(&out, 4, 4, le)?;
    let count = uint(&out, ifd0, 2, le)?;
    for i in 0..count {
        let entry = ifd0 + 2 + i * 12;
        if uint(&out, entry, 2, le)? == 0x0112 {
            let normal: [u8; 4] = if le { [1, 0, 0, 0] } else { [0, 1, 0, 0] };
            out.get_mut(entry + 8..entry + 12)?.copy_from_slice(&normal);
        }
    }
    let next = ifd0 + 2 + count * 12;
    let preview_ifd = uint(&out, next, 4, le).unwrap_or(0);
    if preview_ifd != 0 {
        let field = |tag: usize| {
            (0..uint(&out, preview_ifd, 2, le)?)
                .map(|i| preview_ifd + 2 + i * 12)
                .find(|&entry| uint(&out, entry, 2, le) == Some(tag))
                .and_then(|entry| uint(&out, entry + 8, 4, le))
        };
        let (start, len) = (field(0x0201).unwrap_or(0), field(0x0202).unwrap_or(0));
        if let Some(preview) = out.get_mut(start..start.saturating_add(len)) {
            preview.fill(0);
        }
        out.get_mut(next..next + 4)?.fill(0);
    }
    Some(out)
}

/// Reads an unsigned number of `len` bytes.
fn uint(data: &[u8], off: usize, len: usize, le: bool) -> Option<usize> {
    let bytes = data.get(off..off.checked_add(len)?)?;
    let fold = |acc: u64, b: &u8| (acc << 8) | u64::from(*b);
    let val = if le {
        bytes.iter().rev().fold(0, fold)
    } else {
        bytes.iter().fold(0, fold)
    };
    usize::try_from(val).ok()
}

/// Whether the file holds more than the one image the viewer shows: an animation, pages of
/// a TIFF, or the sizes of an icon.
fn has_many_images(path: &Path) -> ImageResult<bool> {
    let reader =
        ImageReader::new(io::BufReader::new(open_image_file(path)?)).with_guessed_format()?;
    let format = reader
        .format()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
    let mut file = reader.into_inner();
    file.rewind()?;
    Ok(match format {
        ImageFormat::Gif => {
            let mut frames = gif::GifDecoder::new(file)?.into_frames();
            frames
                .next()
                .transpose()?
                .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
            // A damaged second frame is still data we must not discard.
            frames.next().is_some()
        }
        ImageFormat::WebP => webp::WebPDecoder::new(file)?.has_animation(),
        ImageFormat::Png => png::PngDecoder::new(file)?.is_apng()?,
        ImageFormat::Ico => {
            let mut head = [0u8; 6];
            file.read_exact(&mut head)?;
            uint(&head, 4, 2, true).is_some_and(|n| n > 1)
        }
        ImageFormat::Tiff => tiff_has_many_pages(&mut file)?,
        _ => false,
    })
}

/// Follows the first directory of a TIFF (or BigTIFF) to the offset of the next one.
fn tiff_has_many_pages(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    let mut head = [0u8; 16];
    file.read_exact(&mut head)?;
    let le = &head[..2] == b"II";
    let big = uint(&head, 2, 2, le) == Some(43);
    let (first_at, offset_len, count_len, entry_len) = if big {
        (8, 8, 8, 20u64)
    } else {
        (4, 4, 2, 12u64)
    };
    let mut number_at = |pos: u64, len: usize| -> io::Result<u64> {
        let mut buf = [0u8; 8];
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut buf[..len])?;
        Ok(uint(&buf[..len], 0, len, le).unwrap_or(0) as u64)
    };
    let first = number_at(first_at, offset_len)?;
    let entries = number_at(first, count_len)?;
    let next = entries
        .checked_mul(entry_len)
        .and_then(|n| n.checked_add(first)?.checked_add(count_len as u64))
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(number_at(next, offset_len)? != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::{decode_image_file, test_dir};
    use image::ImageDecoder;
    use std::time::Duration;

    #[test]
    fn clipboard_copies_keep_private_files_until_accepted_or_rejected() {
        let dir = test_dir("clipboard-copies");
        let photo = dir.join("photo.jpg");
        write_photo(&photo);
        let img = decode_image_file(&photo).unwrap();
        let result = copy_to_clipboard(&img, &dir, |first| {
            assert_eq!(fs::metadata(first).unwrap().mode() & 0o777, 0o600);
            let data = fs::read(first).unwrap();
            assert_eq!(image::guess_format(&data).unwrap(), ImageFormat::Png);
            let rejected = copy_to_clipboard(&img, &dir, |second| {
                assert_ne!(first, second);
                assert_eq!(fs::read(second).unwrap(), data);
                false
            });
            assert!(matches!(rejected, Err(SaveError::Failed(_))));
            assert_eq!(fs::read(first).unwrap(), data);
            true
        });
        assert_eq!(result, Ok(Saved::Clipboard));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    /// EXIF block with maker "VEXEL", orientation 6 and an embedded preview "PREVIEW!".
    fn exif() -> Vec<u8> {
        let mut t = b"MM\0*\0\0\0\x08\0\x02".to_vec();
        t.extend_from_slice(&[0x01, 0x0F, 0, 2, 0, 0, 0, 6, 0, 0, 0, 68]);
        t.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0]);
        t.extend_from_slice(&38u32.to_be_bytes());
        assert_eq!(t.len(), 38);
        t.extend_from_slice(&[0, 2]);
        t.extend_from_slice(&[0x02, 0x01, 0, 4, 0, 0, 0, 1, 0, 0, 0, 74]);
        t.extend_from_slice(&[0x02, 0x02, 0, 4, 0, 0, 0, 1, 0, 0, 0, 8]);
        t.extend_from_slice(&[0, 0, 0, 0]);
        assert_eq!(t.len(), 68);
        t.extend_from_slice(b"VEXEL\0PREVIEW!");
        t
    }

    fn icc() -> Vec<u8> {
        let mut p = vec![7u8; 300];
        p[16..20].copy_from_slice(b"RGB ");
        p
    }

    fn write_photo(path: &Path) {
        // Fine colour noise: the kind of content low JPEG quality ruins.
        let rgb: Vec<u8> = (0..96 * 64 * 3u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 25) as u8 + 60)
            .collect();
        let mut enc = jpeg::JpegEncoder::new_with_quality(File::create(path).unwrap(), 98);
        enc.set_exif_metadata(exif()).unwrap();
        enc.set_icc_profile(icc()).unwrap();
        enc.write_image(&rgb, 96, 64, ExtendedColorType::Rgb8)
            .unwrap();
    }

    fn mean_diff(a: &DecodedImage, b: &DecodedImage) -> f64 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let sum: u64 = a
            .rgba
            .iter()
            .zip(b.rgba.iter())
            .map(|(x, y)| u64::from(x.abs_diff(*y)))
            .sum();
        sum as f64 / a.rgba.len() as f64
    }

    #[test]
    fn png_orientation_and_info_use_metadata_from_the_decoder() {
        use crate::loader::{parse_basic_exif, ExifTag};
        let dir = test_dir("png-info");
        let path = dir.join("portrait.png");
        let mut enc = png::PngEncoder::new(File::create(&path).unwrap());
        enc.set_exif_metadata(exif()).unwrap();
        enc.write_image(&[255; 8], 2, 1, ExtendedColorType::Rgba8)
            .unwrap();
        let img = decode_image_file(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!((img.width, img.height), (1, 2));
        let tags = parse_basic_exif(img.source.exif.as_deref().unwrap());
        assert!(tags.contains(&(ExifTag::Make, "VEXEL".into())));
        assert!(tags.contains(&(ExifTag::Orientation, "6".into())));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_photo_keeps_metadata_and_quality() {
        let dir = test_dir("save-jpeg");
        let path = dir.join("photo.jpg");
        write_photo(&path);
        let mut img = decode_image_file(&path).unwrap();
        assert_eq!((img.width, img.height), (64, 96), "shown upright");
        img.rotate_90_cw();
        let file = overwrite(&img, false).unwrap();
        assert_eq!(Some(file), FileStamp::of(&path));

        let again = decode_image_file(&path).unwrap();
        let diff = mean_diff(&img, &again);
        assert!(diff < 5.0, "average difference {diff}");
        assert_eq!(again.source.icc.as_deref(), Some(icc().as_slice()));
        let kept = again.source.exif.clone().unwrap();
        assert_eq!(kept.len(), exif().len());
        assert!(kept.windows(5).any(|w| w == b"VEXEL"));
        assert_eq!(uint(&kept, 30, 2, false), Some(1), "orientation is normal");
        assert!(
            !kept.windows(8).any(|w| w == b"PREVIEW!"),
            "preview of the image before the edit is gone"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_of_other_colour_space_is_left_out() {
        let dir = test_dir("save-icc");
        let path = dir.join("photo.jpg");
        write_photo(&path);
        let mut img = decode_image_file(&path).unwrap();
        let mut cmyk = icc();
        cmyk[16..20].copy_from_slice(b"CMYK");
        std::sync::Arc::make_mut(&mut img.source).icc = Some(cmyk);
        overwrite(&img, false).unwrap();
        assert_eq!(decode_image_file(&path).unwrap().source.icc, None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_exif_never_panics() {
        assert_eq!(exif_for_edited(b""), None);
        assert_eq!(exif_for_edited(b"garbage"), None);
        let full = exif();
        for n in 0..full.len() {
            let _ = exif_for_edited(&full[..n]);
        }
        let mut wild = full.clone();
        wild[4..8].fill(0xFF);
        let _ = exif_for_edited(&wild);
        let with_header = [b"Exif\0\0".as_slice(), &full].concat();
        assert_eq!(exif_for_edited(&with_header), exif_for_edited(&full));
    }

    fn write_gif(path: &Path, frames: u32) {
        let mut enc = gif::GifEncoder::new(File::create(path).unwrap());
        for i in 0..frames {
            let px = [40 * i as u8, 90, 10, 255].repeat(8 * 4);
            enc.encode(&px, 8, 4, ExtendedColorType::Rgba8).unwrap();
        }
    }

    #[test]
    fn animation_is_never_overwritten_with_one_frame() {
        let dir = test_dir("save-gif");
        let path = dir.join("anim.gif");
        write_gif(&path, 3);
        let before = fs::read(&path).unwrap();
        let mut img = decode_image_file(&path).unwrap();
        img.flip_horizontal();
        assert_eq!(overwrite(&img, false), Err(SaveError::ManyImages));
        assert_eq!(fs::read(&path).unwrap(), before);

        // The edited frame goes into a copy; without edits the copy is the whole animation.
        let edited = save_copy(&img, true).unwrap();
        assert_eq!(edited, dir.join("anim_edited.gif"));
        assert!(!has_many_images(&edited).unwrap());
        let plain = save_copy(&img, false).unwrap();
        assert_eq!(plain, dir.join("anim_edited_2.gif"));
        assert_eq!(fs::read(&plain).unwrap(), before);

        let single = dir.join("still.gif");
        write_gif(&single, 1);
        overwrite(&decode_image_file(&single).unwrap(), false).unwrap();
        // Nothing but the images is left behind.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn copies_keep_full_length_unicode_names_within_the_limit() {
        let dir = test_dir("save-long-name");
        let path = dir.join(format!("{}a.png", "ä".repeat(125)));
        image::RgbaImage::new(1, 1).save(&path).unwrap();
        let img = decode_image_file(&path).unwrap();
        let first = save_copy(&img, false).unwrap();
        let next = save_copy(&img, true).unwrap();
        assert_eq!(first, dir.join(format!("{}_edited.png", "ä".repeat(122))));
        assert_eq!(next, dir.join(format!("{}_edited_2.png", "ä".repeat(121))));
        assert_eq!(fs::read(&path).unwrap(), fs::read(&first).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_does_not_replace_a_competing_entry_or_delete_a_reused_scratch_name() {
        let dir = test_dir("save-competition");
        let mut tmp = TempFile::create_in(&dir).unwrap();
        let scratch = tmp.path.clone();
        let dst = dir.join("x_edited.jpg");
        std::os::unix::fs::symlink("missing", &dst).unwrap();
        assert_eq!(
            tmp.publish(&dst, false).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(dst.is_symlink());
        fs::remove_file(&scratch).unwrap();
        fs::write(&scratch, b"unrelated").unwrap();
        assert!(tmp.publish(&dir.join("other.jpg"), false).is_err());
        drop(tmp);
        assert_eq!(fs::read(&scratch).unwrap(), b"unrelated");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn damaged_animation_is_not_flattened() {
        let dir = test_dir("save-damaged-gif");
        let path = dir.join("anim.gif");
        write_gif(&path, 2);
        let mut bytes = fs::read(&path).unwrap();
        bytes.truncate(bytes.len() - 6);
        fs::write(&path, &bytes).unwrap();
        let img = decode_image_file(&path).unwrap();
        assert_eq!(overwrite(&img, true), Err(SaveError::ManyImages));
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saving_does_not_replace_a_dangling_link_or_copy_unrelated_data() {
        let dir = test_dir("save-missing");
        let link = dir.join("a.png");
        let original = dir.join("target.png");
        image::RgbaImage::new(1, 1).save(&original).unwrap();
        std::os::unix::fs::symlink(&original, &link).unwrap();
        let img = decode_image_file(&link).unwrap();
        fs::remove_file(&original).unwrap();
        assert!(overwrite(&img, true).is_err());
        assert_eq!(fs::read_link(&link).unwrap(), original);
        fs::write(&original, b"unrelated data").unwrap();
        assert!(matches!(save_copy(&img, false), Err(SaveError::Failed(_))));
        assert!(overwrite(&img, true).is_err());
        assert_eq!(fs::read(&original).unwrap(), b"unrelated data");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn change_by_another_program_is_not_overwritten() {
        let dir = test_dir("save-changed");
        let path = dir.join("a.png");
        image::RgbaImage::new(6, 6).save(&path).unwrap();
        let mut img = decode_image_file(&path).unwrap();
        img.rotate_90_cw();
        image::RgbaImage::new(90, 6).save(&path).unwrap();
        let theirs = fs::read(&path).unwrap();
        assert_eq!(overwrite(&img, false), Err(SaveError::Changed));
        assert_eq!(fs::read(&path).unwrap(), theirs);

        // Once confirmed it is replaced, and the next save needs no question again.
        img.file = overwrite(&img, true).unwrap();
        assert_eq!(decode_image_file(&path).unwrap().width, 6);
        overwrite(&img, false).unwrap();

        // Deleted: nothing to lose, the image is written again.
        fs::remove_file(&path).unwrap();
        overwrite(&img, false).unwrap();
        assert!(path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn counts_tiff_pages_and_icon_sizes() {
        let tiff = |second: u32, le: bool| {
            let n16 = |v: u16| if le { v.to_le_bytes() } else { v.to_be_bytes() };
            let n32 = |v: u32| if le { v.to_le_bytes() } else { v.to_be_bytes() };
            let mut t = if le { b"II".to_vec() } else { b"MM".to_vec() };
            t.extend_from_slice(&n16(42));
            t.extend_from_slice(&n32(8));
            t.extend_from_slice(&n16(1));
            t.extend_from_slice(&[0; 12]);
            t.extend_from_slice(&n32(second));
            io::Cursor::new(t)
        };
        for le in [true, false] {
            assert!(!tiff_has_many_pages(&mut tiff(0, le)).unwrap());
            assert!(tiff_has_many_pages(&mut tiff(26, le)).unwrap());
        }
        let mut big = b"II\x2B\0\x08\0\0\0".to_vec();
        big.extend_from_slice(&16u64.to_le_bytes());
        big.extend_from_slice(&1u64.to_le_bytes());
        big.extend_from_slice(&[0; 20]);
        big.extend_from_slice(&99u64.to_le_bytes());
        assert!(tiff_has_many_pages(&mut io::Cursor::new(big)).unwrap());

        let dir = test_dir("save-ico");
        let path = dir.join("app.ico");
        let px = [9u8; 16 * 16 * 4];
        let frame = || ico::IcoFrame::as_png(&px, 16, 16, ExtendedColorType::Rgba8).unwrap();
        ico::IcoEncoder::new(File::create(&path).unwrap())
            .encode_images(&[frame(), frame()])
            .unwrap();
        let img = decode_image_file(&path).unwrap();
        assert_eq!(overwrite(&img, false), Err(SaveError::ManyImages));
        assert_eq!(save_copy(&img, true).unwrap(), dir.join("app_edited.png"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_the_format_the_file_really_has() {
        let dir = test_dir("save-format");
        // A PNG with transparency, misnamed as so often.
        let path = dir.join("logo.jpg");
        image::RgbaImage::from_pixel(5, 5, image::Rgba([1, 2, 3, 40]))
            .save_with_format(&path, ImageFormat::Png)
            .unwrap();
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let link = dir.join("link.jpg");
        std::os::unix::fs::symlink(&path, &link).unwrap();

        let mut img = decode_image_file(&link).unwrap();
        img.rotate_90_cw();
        overwrite(&img, false).unwrap();
        let reader = ImageReader::open(&path)
            .unwrap()
            .with_guessed_format()
            .unwrap();
        assert_eq!(reader.format(), Some(ImageFormat::Png));
        assert!(reader.into_decoder().unwrap().color_type().has_alpha());
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        let mode =
            std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&path).unwrap().permissions());
        assert_eq!(mode & 0o777, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn saver_runs_one_job_at_a_time_and_finishes_it_on_exit() {
        let dir = test_dir("saver");
        let path = dir.join("photo.jpg");
        write_photo(&path);
        let mut img = decode_image_file(&path).unwrap();
        img.rotate_90_cw();
        let img = Arc::new(img);

        let (woken_tx, woken) = mpsc::channel();
        let mut saver = Saver::new(move || woken_tx.send(()).unwrap());
        assert!(saver.start(Arc::clone(&img), SaveJob::Overwrite { force: false }));
        assert_eq!(saver.running(), Some(&SaveJob::Overwrite { force: false }));
        assert!(!saver.start(Arc::clone(&img), SaveJob::Overwrite { force: false }));
        woken.recv_timeout(Duration::from_secs(20)).unwrap();
        let done = saver.poll().unwrap();
        assert!(matches!(done.result, Ok(Saved::Original(_))));
        assert!(saver.running().is_none());

        assert!(saver.start(img, SaveJob::Copy { edited: true }));
        saver.finish();
        assert!(dir.join("photo_edited.jpg").metadata().unwrap().len() > 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
