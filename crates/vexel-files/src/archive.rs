//! Creating archives: zip (own writer, zip64 where needed, no external tool),
//! tar.gz / tar.xz / tar.zst (tar piped through the compressor, so progress and
//! cancel work) and 7z (when a 7-Zip binary is installed).

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::fileops::TaskCtx;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Zip,
    TarGz,
    TarXz,
    TarZst,
    SevenZ,
}

impl Format {
    pub const ALL: [Format; 5] = [
        Format::Zip,
        Format::TarGz,
        Format::TarXz,
        Format::TarZst,
        Format::SevenZ,
    ];

    pub fn ext(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::TarGz => "tar.gz",
            Format::TarXz => "tar.xz",
            Format::TarZst => "tar.zst",
            Format::SevenZ => "7z",
        }
    }

    pub fn available(self) -> bool {
        let has = |p: &str| crate::mime::find_program(p).is_some();
        match self {
            Format::Zip => true,
            Format::TarGz => has("tar") && (has("pigz") || has("gzip")),
            Format::TarXz => has("tar") && has("xz"),
            Format::TarZst => has("tar") && has("zstd"),
            Format::SevenZ => seven_zip().is_some(),
        }
    }
}

fn seven_zip() -> Option<PathBuf> {
    ["7zz", "7z", "7za"]
        .iter()
        .find_map(|p| crate::mime::find_program(p))
}

fn cancelled_err() -> String {
    vexel_i18n::t("files.compress.cancelled")
}

/// Writes `sources` into the new archive `out`, which the caller has reserved with
/// [`reserve`] (an empty file of ours). Progress goes to `ctx` (`total_bytes` must be
/// set); on error or cancel `out` is removed.
pub fn create(
    sources: &[PathBuf],
    out: &Path,
    format: Format,
    ctx: &mut TaskCtx,
) -> Result<(), String> {
    let r = match format {
        Format::Zip => write_zip(sources, out, ctx),
        Format::TarGz | Format::TarXz | Format::TarZst => write_tar(sources, out, format, ctx),
        Format::SevenZ => write_7z(sources, out, ctx),
    };
    if r.is_err() {
        let _ = fs::remove_file(out);
    }
    r
}

/// Creates `name` (or `name (n)`) in `dir` exclusively and returns its path, so two
/// archives started at the same moment never write into the same file.
pub fn reserve(dir: &Path, name: &str) -> io::Result<PathBuf> {
    for _ in 0..100 {
        let out = crate::fs_ops::unique_dest_path(dir, name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out)
        {
            Ok(_) => return Ok(out),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// Reads a child's stderr on a thread: a chatty tool (tar warning about thousands of
/// unreadable files) would otherwise block on a full pipe while we wait for its
/// stdout, and neither side would ever finish.
fn drain(stderr: Option<std::process::ChildStderr>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_end(&mut out);
        }
        out
    })
}

// ---------------------------------------------------------------------------
// tar.*
// ---------------------------------------------------------------------------

/// For sources from several folders (search hits, recent files) where two have the same
/// name, which would overwrite each other when extracted: their common folder, and each
/// source relative to it as its name in the archive. `None`: plain names will do.
fn common_base(sources: &[PathBuf]) -> Option<(PathBuf, Vec<PathBuf>)> {
    let mut names = HashSet::new();
    if sources
        .iter()
        .filter_map(|s| s.file_name())
        .all(|n| names.insert(n))
    {
        return None;
    }
    let mut base = sources.first()?.parent()?;
    while !sources
        .iter()
        .all(|s| s.parent().is_some_and(|p| p.starts_with(base)))
    {
        base = base.parent()?;
    }
    let all: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();
    let mut seen = HashSet::new();
    let rel = sources
        .iter()
        // What is inside another source comes with that one.
        .filter(|s| !s.ancestors().skip(1).any(|a| all.contains(a)) && seen.insert(*s))
        .filter_map(|s| s.strip_prefix(base).ok())
        .map(Path::to_path_buf)
        .collect();
    Some((base.to_path_buf(), rel))
}

fn tar_args(sources: &[PathBuf]) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = vec!["--force-local".into(), "-cf".into(), "-".into()];
    if let Some((base, rel)) = common_base(sources) {
        args.extend(["-C".into(), base.into()]);
        args.extend(rel.iter().map(|r| Path::new(".").join(r).into()));
        return args;
    }
    for s in sources {
        let (Some(parent), Some(name)) = (s.parent(), s.file_name()) else {
            continue;
        };
        args.push("-C".into());
        args.push(parent.into());
        // `./name` keeps names starting with '-' from being read as options.
        args.push(Path::new(".").join(name).into());
    }
    args
}

fn compressor(format: Format) -> Option<Command> {
    let find = crate::mime::find_program;
    let mut c = match format {
        Format::TarGz => {
            let mut c = Command::new(find("pigz").or_else(|| find("gzip"))?);
            c.arg("-6");
            c
        }
        Format::TarXz => {
            let mut c = Command::new(find("xz")?);
            c.args(["-T0", "-6"]);
            c
        }
        Format::TarZst => {
            let mut c = Command::new(find("zstd")?);
            c.args(["-T0", "-q", "-6"]);
            c
        }
        _ => return None,
    };
    c.arg("-c");
    Some(c)
}

fn write_tar(
    sources: &[PathBuf],
    out: &Path,
    format: Format,
    ctx: &mut TaskCtx,
) -> Result<(), String> {
    let file = File::create(out).map_err(|e| e.to_string())?;
    let mut comp = compressor(format)
        .ok_or_else(|| vexel_i18n::t("files.compress.tool_missing"))?
        .stdin(Stdio::piped())
        .stdout(Stdio::from(file))
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut tar = match Command::new("tar")
        .args(tar_args(sources))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(t) => t,
        Err(e) => {
            let _ = comp.kill();
            let _ = comp.wait();
            return Err(e.to_string());
        }
    };
    let tar_err = drain(tar.stderr.take());
    let comp_err = drain(comp.stderr.take());
    let mut copy_err = None;
    if let (Some(mut from), Some(mut to)) = (tar.stdout.take(), comp.stdin.take()) {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if ctx.cancelled() {
                copy_err = Some(cancelled_err());
                break;
            }
            let n = match from.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    copy_err = Some(e.to_string());
                    break;
                }
            };
            if let Err(e) = to.write_all(&buf[..n]) {
                copy_err = Some(e.to_string());
                break;
            }
            // The tar stream is the data plus 512 byte headers: close enough.
            ctx.progress.done_bytes =
                (ctx.progress.done_bytes + n as u64).min(ctx.progress.total_bytes);
            ctx.report(false);
        }
        // Dropping `to` closes the compressor's input.
    }
    if copy_err.is_some() {
        let _ = tar.kill();
        let _ = comp.kill();
    }
    let tar_st = tar.wait().map_err(|e| e.to_string())?;
    let comp_st = comp.wait().map_err(|e| e.to_string())?;
    let tar_err = tar_err.join().unwrap_or_default();
    let comp_err = comp_err.join().unwrap_or_default();
    let first_line = |b: &[u8]| {
        String::from_utf8_lossy(b)
            .lines()
            .next()
            .unwrap_or("")
            .to_string()
    };
    // A dead compressor (disk full) shows as a broken pipe here: its own message
    // says more.
    if !comp_st.success() && !comp_err.is_empty() && !ctx.cancelled() {
        return Err(first_line(&comp_err));
    }
    if let Some(e) = copy_err {
        return Err(e);
    }
    if !tar_st.success() {
        // tar prefixes its messages with "tar: " itself.
        return Err(first_line(&tar_err));
    }
    if !comp_st.success() {
        return Err(first_line(&comp_err));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 7z
// ---------------------------------------------------------------------------

fn write_7z(sources: &[PathBuf], out: &Path, ctx: &mut TaskCtx) -> Result<(), String> {
    // 7z `a` adds to an existing archive and cannot use the reserved (empty) file:
    // write next to it and move it into place at the end.
    let tmp = out.with_file_name(format!(
        ".{}.vexel-{}.7z",
        out.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    let r = write_7z_to(sources, &tmp, ctx)
        .and_then(|()| fs::rename(&tmp, out).map_err(|e| e.to_string()));
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

fn write_7z_to(sources: &[PathBuf], out: &Path, ctx: &mut TaskCtx) -> Result<(), String> {
    let bin = seven_zip().ok_or_else(|| vexel_i18n::t("files.compress.tool_missing"))?;
    // -snl: store symlinks as links (not their targets, which may be whole trees or
    // loops); -spd: names are literal, `*` and `?` in file names are no wildcards.
    let mut cmd = Command::new(bin);
    let sources = match common_base(sources) {
        Some((base, rel)) => {
            cmd.current_dir(base);
            rel
        }
        None => sources.to_vec(),
    };
    let mut child = cmd
        .args([
            "a", "-t7z", "-y", "-snl", "-spd", "-bso0", "-bse1", "-bsp1", "-mmt=on",
        ])
        .arg(out)
        .arg("--")
        .args(sources)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut last_err = String::new();
    if let Some(mut so) = child.stdout.take() {
        // Progress comes as "  42% 3 + name" redrawn with backspaces.
        let mut buf = [0u8; 4096];
        let mut digits = String::new();
        loop {
            if ctx.cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(cancelled_err());
            }
            let n = match so.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            for &b in &buf[..n] {
                match b {
                    b'0'..=b'9' => digits.push(b as char),
                    b'%' => {
                        if let Ok(pct) = digits.parse::<u64>() {
                            ctx.progress.done_bytes = ctx.progress.total_bytes * pct.min(100) / 100;
                            ctx.report(false);
                        }
                        digits.clear();
                    }
                    b'\n' => digits.clear(),
                    _ => digits.clear(),
                }
            }
            let text = String::from_utf8_lossy(&buf[..n]);
            if let Some(l) = text.lines().find(|l| l.contains("ERROR")) {
                last_err = l.trim().to_string();
            }
        }
    }
    let st = child.wait().map_err(|e| e.to_string())?;
    if st.success() {
        Ok(())
    } else if last_err.is_empty() {
        Err(format!("7z: exit {:?}", st.code()))
    } else {
        Err(last_err)
    }
}

// ---------------------------------------------------------------------------
// zip
// ---------------------------------------------------------------------------

const ZIP64_LIMIT: u64 = 0xFFFF_FFFF;
/// Files from this size get a zip64 extra in their local header up front.
/// Deflate can grow incompressible data by ~0.02 % (≈ 1 MiB at 4 GiB), so the
/// margin below the limit must be larger than that.
const ZIP64_LOCAL_FROM: u64 = ZIP64_LIMIT - 16 * 1024 * 1024;

/// Already compressed types are stored instead of deflated.
fn store_only(name: &str) -> bool {
    let ext = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "zip"
            | "gz"
            | "tgz"
            | "xz"
            | "zst"
            | "bz2"
            | "7z"
            | "rar"
            | "jpg"
            | "jpeg"
            | "png"
            | "gif"
            | "webp"
            | "avif"
            | "heic"
            | "jxl"
            | "mp3"
            | "ogg"
            | "opus"
            | "flac"
            | "m4a"
            | "mp4"
            | "mkv"
            | "webm"
            | "mov"
            | "avi"
            | "docx"
            | "xlsx"
            | "pptx"
            | "odt"
            | "ods"
            | "odp"
            | "epub"
            | "jar"
            | "apk"
    )
}

struct CdEntry {
    name: Vec<u8>,
    method: u16,
    dos_time: u16,
    dos_date: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    offset: u64,
    external: u32,
}

fn dos_datetime(secs: i64) -> (u16, u16) {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let t = secs as libc::time_t;
    unsafe { libc::localtime_r(&t, &mut tm) };
    let year = (tm.tm_year + 1900).clamp(1980, 2107) as u16;
    let date = ((year - 1980) << 9) | (((tm.tm_mon + 1) as u16) << 5) | tm.tm_mday as u16;
    let time = ((tm.tm_hour as u16) << 11) | ((tm.tm_min as u16) << 5) | (tm.tm_sec as u16 / 2);
    (time, date)
}

struct ZipWriter<'a> {
    w: BufWriter<File>,
    pos: u64,
    entries: Vec<CdEntry>,
    ctx: &'a mut TaskCtx,
}

/// Where file data goes: through deflate or straight into the archive.
enum Sink<'w> {
    Deflate(flate2::write::DeflateEncoder<CountingWriter<&'w mut BufWriter<File>>>),
    Store(CountingWriter<&'w mut BufWriter<File>>),
}

impl Sink<'_> {
    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        match self {
            Sink::Deflate(e) => e.write_all(b),
            Sink::Store(w) => w.write_all(b),
        }
    }

    /// Bytes written to the archive.
    fn finish(self) -> io::Result<u64> {
        match self {
            Sink::Deflate(e) => Ok(e.finish()?.count),
            Sink::Store(w) => Ok(w.count),
        }
    }
}

impl ZipWriter<'_> {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.w.write_all(b)?;
        self.pos += b.len() as u64;
        Ok(())
    }

    fn local_header(
        &mut self,
        name: &[u8],
        method: u16,
        (time, date): (u16, u16),
        zip64: bool,
    ) -> io::Result<u64> {
        let offset = self.pos;
        let mut h = Vec::with_capacity(30 + name.len() + 20);
        h.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        h.extend_from_slice(&(if zip64 { 45u16 } else { 20u16 }).to_le_bytes());
        h.extend_from_slice(&0x0800u16.to_le_bytes()); // UTF-8 names
        h.extend_from_slice(&method.to_le_bytes());
        h.extend_from_slice(&time.to_le_bytes());
        h.extend_from_slice(&date.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes()); // crc, patched later
        let size32 = if zip64 { u32::MAX } else { 0 };
        h.extend_from_slice(&size32.to_le_bytes());
        h.extend_from_slice(&size32.to_le_bytes());
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&(if zip64 { 20u16 } else { 0u16 }).to_le_bytes());
        h.extend_from_slice(name);
        if zip64 {
            h.extend_from_slice(&1u16.to_le_bytes());
            h.extend_from_slice(&16u16.to_le_bytes());
            h.extend_from_slice(&[0u8; 16]);
        }
        self.put(&h)?;
        Ok(offset)
    }

    /// Patches crc and sizes into the local header at `offset`.
    fn patch(
        &mut self,
        offset: u64,
        name_len: usize,
        zip64: bool,
        crc: u32,
        csize: u64,
        usize: u64,
    ) -> io::Result<()> {
        let end = self.pos;
        self.w.seek(SeekFrom::Start(offset + 14))?;
        self.w.write_all(&crc.to_le_bytes())?;
        if zip64 {
            self.w
                .seek(SeekFrom::Start(offset + 30 + name_len as u64 + 4))?;
            self.w.write_all(&usize.to_le_bytes())?;
            self.w.write_all(&csize.to_le_bytes())?;
        } else {
            self.w.write_all(&(csize as u32).to_le_bytes())?;
            self.w.write_all(&(usize as u32).to_le_bytes())?;
        }
        self.w.seek(SeekFrom::Start(end))?;
        Ok(())
    }

    fn add_dir(&mut self, name: &str, meta: &fs::Metadata) -> io::Result<()> {
        let name = format!("{}/", name.trim_end_matches('/')).into_bytes();
        let dt = dos_datetime(meta.mtime());
        let offset = self.local_header(&name, 0, dt, false)?;
        self.entries.push(CdEntry {
            name,
            method: 0,
            dos_time: dt.0,
            dos_date: dt.1,
            crc: 0,
            csize: 0,
            usize: 0,
            offset,
            external: ((0o040000 | (meta.permissions().mode() & 0o7777)) << 16) | 0x10,
        });
        Ok(())
    }

    fn add_symlink(&mut self, name: &str, path: &Path, meta: &fs::Metadata) -> io::Result<()> {
        let target = fs::read_link(path)?;
        let data = target.as_os_str().as_encoded_bytes().to_vec();
        let name = name.as_bytes().to_vec();
        let dt = dos_datetime(meta.mtime());
        let offset = self.local_header(&name, 0, dt, false)?;
        self.put(&data)?;
        let crc = crc32fast::hash(&data);
        self.patch(
            offset,
            name.len(),
            false,
            crc,
            data.len() as u64,
            data.len() as u64,
        )?;
        self.entries.push(CdEntry {
            name,
            method: 0,
            dos_time: dt.0,
            dos_date: dt.1,
            crc,
            csize: data.len() as u64,
            usize: data.len() as u64,
            offset,
            external: (0o120777) << 16,
        });
        Ok(())
    }

    fn add_file(&mut self, name: &str, path: &Path, meta: &fs::Metadata) -> Result<(), String> {
        // Never more than the size we measured: a file that keeps growing (or the
        // archive itself) cannot make the archive grow without end.
        let mut src = File::open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .take(meta.len());
        let name_b = name.as_bytes().to_vec();
        let method = if store_only(name) { 0 } else { 8 };
        let zip64 = meta.len() >= ZIP64_LOCAL_FROM;
        let dt = dos_datetime(meta.mtime());
        let offset = self
            .local_header(&name_b, method, dt, zip64)
            .map_err(|e| e.to_string())?;
        let mut hasher = crc32fast::Hasher::new();
        let mut usize = 0u64;
        let mut buf = vec![0u8; 256 * 1024];
        let cw = CountingWriter {
            inner: &mut self.w,
            count: 0,
        };
        let mut sink = if method == 8 {
            Sink::Deflate(flate2::write::DeflateEncoder::new(
                cw,
                flate2::Compression::new(6),
            ))
        } else {
            Sink::Store(cw)
        };
        loop {
            if self.ctx.cancelled() {
                return Err(cancelled_err());
            }
            let n = match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            hasher.update(&buf[..n]);
            usize += n as u64;
            sink.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            self.ctx.progress.done_bytes += n as u64;
            self.ctx.report(false);
        }
        let csize = sink.finish().map_err(|e| e.to_string())?;
        self.pos += csize;
        if !zip64 && (csize > ZIP64_LIMIT || usize > ZIP64_LIMIT) {
            // Grew past 4 GiB while reading (file changed): cannot patch in place.
            return Err(vexel_i18n::tf(
                "files.err.archive_changed",
                &[("name", &path.display().to_string())],
            ));
        }
        let crc = hasher.finalize();
        self.patch(offset, name_b.len(), zip64, crc, csize, usize)
            .map_err(|e| e.to_string())?;
        self.entries.push(CdEntry {
            name: name_b,
            method,
            dos_time: dt.0,
            dos_date: dt.1,
            crc,
            csize,
            usize,
            offset,
            external: (0o100000 | (meta.permissions().mode() & 0o7777)) << 16,
        });
        Ok(())
    }

    fn add_tree(&mut self, path: &Path, name: &str) -> Result<(), String> {
        let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        self.ctx.progress.current = name.to_string();
        if meta.file_type().is_symlink() {
            self.add_symlink(name, path, &meta)
                .map_err(|e| e.to_string())?;
        } else if meta.is_dir() {
            self.add_dir(name, &meta).map_err(|e| e.to_string())?;
            let mut children: Vec<_> = fs::read_dir(path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .flatten()
                .map(|e| e.file_name())
                .collect();
            children.sort();
            for c in children {
                let child_name = format!("{name}/{}", zip_name(&c));
                self.add_tree(&path.join(&c), &child_name)?;
            }
        } else if meta.is_file() {
            self.add_file(name, path, &meta)?;
        }
        self.ctx.progress.done_items += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        let cd_start = self.pos;
        let entries = std::mem::take(&mut self.entries);
        for e in &entries {
            let need_u = e.usize >= ZIP64_LIMIT;
            let need_c = e.csize >= ZIP64_LIMIT;
            let need_o = e.offset >= ZIP64_LIMIT;
            let mut extra = Vec::new();
            if need_u || need_c || need_o {
                let mut body = Vec::new();
                if need_u {
                    body.extend_from_slice(&e.usize.to_le_bytes());
                }
                if need_c {
                    body.extend_from_slice(&e.csize.to_le_bytes());
                }
                if need_o {
                    body.extend_from_slice(&e.offset.to_le_bytes());
                }
                extra.extend_from_slice(&1u16.to_le_bytes());
                extra.extend_from_slice(&(body.len() as u16).to_le_bytes());
                extra.extend_from_slice(&body);
            }
            let v_needed: u16 = if extra.is_empty() { 20 } else { 45 };
            let mut h = Vec::with_capacity(46 + e.name.len() + extra.len());
            h.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            h.extend_from_slice(&((3u16 << 8) | 45).to_le_bytes()); // made by: Unix
            h.extend_from_slice(&v_needed.to_le_bytes());
            h.extend_from_slice(&0x0800u16.to_le_bytes());
            h.extend_from_slice(&e.method.to_le_bytes());
            h.extend_from_slice(&e.dos_time.to_le_bytes());
            h.extend_from_slice(&e.dos_date.to_le_bytes());
            h.extend_from_slice(&e.crc.to_le_bytes());
            let clip = |v: u64, need: bool| if need { u32::MAX } else { v as u32 };
            h.extend_from_slice(&clip(e.csize, need_c).to_le_bytes());
            h.extend_from_slice(&clip(e.usize, need_u).to_le_bytes());
            h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            h.extend_from_slice(&0u16.to_le_bytes()); // comment
            h.extend_from_slice(&0u16.to_le_bytes()); // disk
            h.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            h.extend_from_slice(&e.external.to_le_bytes());
            h.extend_from_slice(&clip(e.offset, need_o).to_le_bytes());
            h.extend_from_slice(&e.name);
            h.extend_from_slice(&extra);
            self.put(&h)?;
        }
        let cd_size = self.pos - cd_start;
        let n = entries.len() as u64;
        let zip64 = n >= 0xFFFF || cd_start >= ZIP64_LIMIT || cd_size >= ZIP64_LIMIT;
        if zip64 {
            let rec_start = self.pos;
            let mut r = Vec::new();
            r.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
            r.extend_from_slice(&44u64.to_le_bytes());
            r.extend_from_slice(&((3u16 << 8) | 45).to_le_bytes());
            r.extend_from_slice(&45u16.to_le_bytes());
            r.extend_from_slice(&0u32.to_le_bytes());
            r.extend_from_slice(&0u32.to_le_bytes());
            r.extend_from_slice(&n.to_le_bytes());
            r.extend_from_slice(&n.to_le_bytes());
            r.extend_from_slice(&cd_size.to_le_bytes());
            r.extend_from_slice(&cd_start.to_le_bytes());
            r.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
            r.extend_from_slice(&0u32.to_le_bytes());
            r.extend_from_slice(&rec_start.to_le_bytes());
            r.extend_from_slice(&1u32.to_le_bytes());
            self.put(&r)?;
        }
        let mut eocd = Vec::new();
        eocd.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        let n16 = if zip64 { u16::MAX } else { n as u16 };
        eocd.extend_from_slice(&n16.to_le_bytes());
        eocd.extend_from_slice(&n16.to_le_bytes());
        let c32 = |v: u64| if zip64 { u32::MAX } else { v as u32 };
        eocd.extend_from_slice(&c32(cd_size).to_le_bytes());
        eocd.extend_from_slice(&c32(cd_start).to_le_bytes());
        eocd.extend_from_slice(&0u16.to_le_bytes());
        self.put(&eocd)?;
        self.w.flush()
    }
}

struct CountingWriter<W: Write> {
    inner: W,
    count: u64,
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.count += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Entry name for a file name. Zip names are UTF-8 here; bytes that are not valid
/// UTF-8 become `%XX` (a lossy U+FFFD made different files collide).
fn zip_name(name: &std::ffi::OsStr) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::new();
    for chunk in name.as_bytes().utf8_chunks() {
        out.push_str(chunk.valid());
        for b in chunk.invalid() {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn write_zip(sources: &[PathBuf], out: &Path, ctx: &mut TaskCtx) -> Result<(), String> {
    let file = File::create(out).map_err(|e| e.to_string())?;
    let mut zw = ZipWriter {
        w: BufWriter::with_capacity(512 * 1024, file),
        pos: 0,
        entries: Vec::new(),
        ctx,
    };
    if let Some((base, rel)) = common_base(sources) {
        for r in rel {
            zw.add_tree(&base.join(&r), &zip_name(r.as_os_str()))?;
        }
        return zw.finish().map_err(|e| e.to_string());
    }
    for s in sources {
        let name = s
            .file_name()
            .map(zip_name)
            .ok_or_else(|| vexel_i18n::t("files.err.invalid_source"))?;
        zw.add_tree(s, &name)?;
    }
    zw.finish().map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// zip extraction (fallback when no unzip / bsdtar / 7z is installed)
// ---------------------------------------------------------------------------

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(a)
}

struct ZipEntry {
    name: String,
    method: u16,
    flags: u16,
    crc: u32,
    csize: u64,
    usize: u64,
    offset: u64,
    /// Unix mode when the archive was made on Unix.
    mode: Option<u32>,
}

/// `(entry count, central directory offset)` from the end records.
fn find_central_dir(f: &mut File) -> io::Result<(u64, u64)> {
    let len = f.metadata()?.len();
    let tail_len = len.min(66_000);
    let mut tail = vec![0u8; tail_len as usize];
    f.seek(SeekFrom::Start(len - tail_len))?;
    f.read_exact(&mut tail)?;
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            vexel_i18n::t("files.err.archive_damaged"),
        )
    };
    let eocd = (0..tail.len().saturating_sub(21))
        .rev()
        .find(|&i| le32(&tail, i) == 0x0605_4b50)
        .ok_or_else(bad)?;
    let mut count = le16(&tail, eocd + 10) as u64;
    let mut cd_off = le32(&tail, eocd + 16) as u64;
    // zip64 locator right before the end record.
    if eocd >= 20 && le32(&tail, eocd - 20) == 0x0706_4b50 {
        let rec = le64(&tail, eocd - 20 + 8);
        let mut r = [0u8; 56];
        f.seek(SeekFrom::Start(rec))?;
        f.read_exact(&mut r)?;
        if le32(&r, 0) == 0x0606_4b50 {
            count = le64(&r, 32);
            cd_off = le64(&r, 48);
        }
    }
    Ok((count, cd_off))
}

fn read_entries(f: &mut File) -> io::Result<Vec<ZipEntry>> {
    let (count, cd_off) = find_central_dir(f)?;
    f.seek(SeekFrom::Start(cd_off))?;
    let mut r = io::BufReader::new(f);
    let mut out = Vec::new();
    for _ in 0..count {
        let mut h = [0u8; 46];
        r.read_exact(&mut h)?;
        if le32(&h, 0) != 0x0201_4b50 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                vexel_i18n::t("files.err.archive_damaged"),
            ));
        }
        let (nlen, xlen, clen) = (
            le16(&h, 28) as usize,
            le16(&h, 30) as usize,
            le16(&h, 32) as usize,
        );
        let mut var = vec![0u8; nlen + xlen + clen];
        r.read_exact(&mut var)?;
        let mut e = ZipEntry {
            name: String::from_utf8_lossy(&var[..nlen]).into_owned(),
            method: le16(&h, 10),
            flags: le16(&h, 8),
            crc: le32(&h, 16),
            csize: le32(&h, 20) as u64,
            usize: le32(&h, 24) as u64,
            offset: le32(&h, 42) as u64,
            mode: (h[5] == 3).then(|| le32(&h, 38) >> 16).filter(|m| *m != 0),
        };
        // zip64 extra: only the fields that are 0xFFFFFFFF, in this order.
        let extra = &var[nlen..nlen + xlen];
        let mut i = 0;
        while i + 4 <= extra.len() {
            let (id, sz) = (le16(extra, i), le16(extra, i + 2) as usize);
            let body = &extra[(i + 4).min(extra.len())..(i + 4 + sz).min(extra.len())];
            if id == 1 {
                let mut j = 0;
                let mut next = |v: &mut u64| {
                    if *v == ZIP64_LIMIT && j + 8 <= body.len() {
                        *v = le64(body, j);
                        j += 8;
                    }
                };
                next(&mut e.usize);
                next(&mut e.csize);
                next(&mut e.offset);
            }
            i += 4 + sz;
        }
        out.push(e);
    }
    Ok(out)
}

/// Relative path inside the target (empty for `./`), or `None` for names that would
/// escape it. `\\` separates only in archives from non-Unix hosts: on Linux it is a
/// valid file name character.
fn safe_rel(name: &str, unix: bool) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    let parts: Vec<&str> = if unix {
        name.split('/').collect()
    } else {
        name.split(['/', '\\']).collect()
    };
    for c in parts {
        match c {
            "" | "." => {}
            ".." => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

/// No folder on the way from `dest` to `rel` (exclusive) is a symlink, so creating
/// `rel` cannot land outside `dest` through a link extracted earlier.
fn parents_are_real(dest: &Path, rel: &Path) -> bool {
    let mut at = dest.to_path_buf();
    let mut comps: Vec<_> = rel.components().collect();
    comps.pop();
    for c in comps {
        at.push(c);
        if fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
            return false;
        }
    }
    true
}

/// Extracts a zip archive into `dest` (an empty staging directory).
pub fn extract_zip(archive: &Path, dest: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut f = File::open(archive).map_err(|e| e.to_string())?;
    let entries = read_entries(&mut f).map_err(|e| e.to_string())?;
    let mut links = Vec::new();
    for e in entries {
        let Some(rel) = safe_rel(&e.name, e.mode.is_some()) else {
            return Err(vexel_i18n::tf(
                "files.err.archive_path",
                &[("name", &e.name)],
            ));
        };
        let target = dest.join(&rel);
        let is_dir = e.name.ends_with('/') || e.mode.is_some_and(|m| m & 0o170000 == 0o040000);
        if rel.as_os_str().is_empty() {
            if is_dir {
                continue; // "./" as written by bsdtar
            }
            return Err(vexel_i18n::tf(
                "files.err.archive_path",
                &[("name", &e.name)],
            ));
        }
        if is_dir {
            fs::create_dir_all(&target).map_err(|er| er.to_string())?;
            continue;
        }
        if e.flags & 1 != 0 {
            return Err(vexel_i18n::t("files.compress.encrypted"));
        }
        let mut lh = [0u8; 30];
        f.seek(SeekFrom::Start(e.offset))
            .map_err(|er| er.to_string())?;
        f.read_exact(&mut lh).map_err(|er| er.to_string())?;
        if le32(&lh, 0) != 0x0403_4b50 {
            return Err(vexel_i18n::tf(
                "files.err.archive_damaged_at",
                &[("name", &e.name)],
            ));
        }
        let data_at = e.offset + 30 + le16(&lh, 26) as u64 + le16(&lh, 28) as u64;
        f.seek(SeekFrom::Start(data_at))
            .map_err(|er| er.to_string())?;
        let raw = (&mut f).take(e.csize);
        let mut reader: Box<dyn Read> = match e.method {
            0 => Box::new(raw),
            8 => Box::new(flate2::read::DeflateDecoder::new(raw)),
            m => {
                return Err(vexel_i18n::tf(
                    "files.err.archive_method",
                    &[("name", &e.name), ("method", &m.to_string())],
                ))
            }
        };
        if e.mode.is_some_and(|m| m & 0o170000 == 0o120000) {
            let mut t = Vec::new();
            reader.read_to_end(&mut t).map_err(|er| er.to_string())?;
            links.push((rel, String::from_utf8_lossy(&t).into_owned()));
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|er| er.to_string())?;
        }
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|er| format!("{}: {er}", e.name))?;
        let mut hasher = crc32fast::Hasher::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|er| format!("{}: {er}", e.name))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            total += n as u64;
            out.write_all(&buf[..n]).map_err(|er| er.to_string())?;
        }
        if hasher.finalize() != e.crc || total != e.usize {
            return Err(vexel_i18n::tf(
                "files.err.archive_damaged_at",
                &[("name", &e.name)],
            ));
        }
        if let Some(m) = e.mode {
            let _ = fs::set_permissions(&target, fs::Permissions::from_mode(m & 0o777));
        }
    }
    // Links last, so no file can be written through one; a link whose folders
    // include an earlier link (`a` -> /x, then `a/b` -> ...) would be created
    // outside the target and is refused.
    for (rel, to) in links {
        if !parents_are_real(dest, &rel) {
            return Err(vexel_i18n::tf(
                "files.err.archive_path",
                &[("name", &rel.display().to_string())],
            ));
        }
        let at = dest.join(&rel);
        if let Some(parent) = at.parent() {
            let _ = fs::create_dir_all(parent);
        }
        std::os::unix::fs::symlink(&to, &at).map_err(|er| er.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_names_keep_invalid_bytes_apart() {
        use std::os::unix::ffi::OsStrExt;
        let a = zip_name(std::ffi::OsStr::from_bytes(b"x\xff"));
        let b = zip_name(std::ffi::OsStr::from_bytes(b"x\xfe"));
        assert_eq!((a.as_str(), b.as_str()), ("x%FF", "x%FE"));
        assert_eq!(zip_name(std::ffi::OsStr::new("ü.txt")), "ü.txt");
    }
    use std::sync::mpsc;

    fn ctx() -> TaskCtx {
        let (tx, _rx) = mpsc::channel();
        crate::fileops::test_task_ctx(tx)
    }

    #[test]
    fn zip_links_cannot_lead_out_of_the_target() {
        let root = std::env::temp_dir().join(format!("vexel-zipslip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (src, dest, outside) = (root.join("src"), root.join("dest"), root.join("outside"));
        for d in [&src, &dest, &outside] {
            fs::create_dir_all(d).unwrap();
        }
        std::os::unix::fs::symlink(&outside, src.join("l1")).unwrap();
        std::os::unix::fs::symlink("PWNED", src.join("l2")).unwrap();
        let zip = root.join("evil.zip");
        let mut c = ctx();
        let mut zw = ZipWriter {
            w: BufWriter::new(File::create(&zip).unwrap()),
            pos: 0,
            entries: Vec::new(),
            ctx: &mut c,
        };
        let m1 = fs::symlink_metadata(src.join("l1")).unwrap();
        let m2 = fs::symlink_metadata(src.join("l2")).unwrap();
        zw.add_symlink("a", &src.join("l1"), &m1).unwrap();
        zw.add_symlink("a/newdir/planted", &src.join("l2"), &m2)
            .unwrap();
        zw.finish().unwrap();
        assert!(extract_zip(&zip, &dest).is_err());
        assert!(
            fs::read_dir(&outside).unwrap().next().is_none(),
            "nothing outside"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_structure() {
        let dir = std::env::temp_dir().join(format!("vexel-zip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src/sub")).unwrap();
        fs::write(
            dir.join("src/a.txt"),
            "hallo hallo hallo hallo\n".repeat(100),
        )
        .unwrap();
        fs::write(dir.join("src/sub/b.png"), [1u8, 2, 3]).unwrap();
        std::os::unix::fs::symlink("a.txt", dir.join("src/link")).unwrap();
        let out = dir.join("out.zip");
        let mut c = ctx();
        create(&[dir.join("src")], &out, Format::Zip, &mut c).unwrap();
        let data = fs::read(&out).unwrap();
        // Five entries: src/, src/a.txt, src/link, src/sub/, src/sub/b.png.
        let eocd = data.len() - 22;
        assert_eq!(&data[eocd..eocd + 4], &0x0605_4b50u32.to_le_bytes());
        assert_eq!(u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]), 5);
        // a.txt was deflated (much smaller than 2400 bytes).
        assert!(data.len() < 1200, "{}", data.len());
        // Round trip through the built-in extractor.
        let back = dir.join("back");
        fs::create_dir_all(&back).unwrap();
        extract_zip(&out, &back).unwrap();
        assert_eq!(
            fs::read(back.join("src/a.txt")).unwrap(),
            fs::read(dir.join("src/a.txt")).unwrap()
        );
        assert_eq!(fs::read(back.join("src/sub/b.png")).unwrap(), [1, 2, 3]);
        assert_eq!(
            fs::read_link(back.join("src/link")).unwrap(),
            PathBuf::from("a.txt")
        );
        assert!(safe_rel("../etc/passwd", true).is_none());
        assert_eq!(safe_rel("./a//b/", true), Some(PathBuf::from("a/b")));
        assert_eq!(safe_rel("./", true), Some(PathBuf::new()));
        assert_eq!(
            safe_rel("back\\slash", true),
            Some(PathBuf::from("back\\slash"))
        );
        assert_eq!(
            safe_rel("win\\dir\\f", false),
            Some(PathBuf::from("win/dir/f"))
        );
        if let Some(py) = crate::mime::find_program("python3") {
            let check = Command::new(py)
                .args([
                    "-c",
                    "import sys,zipfile; z=zipfile.ZipFile(sys.argv[1]); assert z.testzip() is None; \
                     assert z.read('src/sub/b.png')==bytes([1,2,3]); print(sorted(z.namelist()))",
                ])
                .arg(&out)
                .output()
                .unwrap();
            assert!(
                check.status.success(),
                "{}",
                String::from_utf8_lossy(&check.stderr)
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tar_variants() {
        let dir = std::env::temp_dir().join(format!("vexel-tar-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("-dash")).unwrap();
        fs::write(dir.join("-dash/x.txt"), "x").unwrap();
        for f in [Format::TarGz, Format::TarXz, Format::TarZst] {
            if !f.available() {
                continue;
            }
            let out = dir.join(format!("o.{}", f.ext()));
            let mut c = ctx();
            c.progress.total_bytes = 1;
            create(&[dir.join("-dash")], &out, f, &mut c).unwrap();
            let list = Command::new("tar").arg("-tf").arg(&out).output().unwrap();
            let names = String::from_utf8_lossy(&list.stdout);
            assert!(names.contains("-dash/x.txt"), "{f:?}: {names}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tar_with_many_warnings_does_not_hang() {
        use std::os::unix::fs::PermissionsExt;
        if !Format::TarGz.available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("vexel-tarwarn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let src = dir.join("src");
        fs::create_dir_all(&src).unwrap();
        // ~1500 warnings of ~90 bytes each: well past a 64 KiB pipe buffer.
        for i in 0..1500 {
            let p = src.join(format!("unreadable-file-with-a-long-name-{i:05}"));
            fs::write(&p, "x").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
        }
        let out = dir.join("o.tar.gz");
        let mut c = ctx();
        c.progress.total_bytes = 1;
        let (tx, rx) = std::sync::mpsc::channel();
        let (s2, o2) = (src.clone(), out.clone());
        std::thread::spawn(move || {
            let r = create(&[s2], &o2, Format::TarGz, &mut c);
            let _ = tx.send(r.is_ok());
        });
        let done = rx.recv_timeout(std::time::Duration::from_secs(60));
        let _ = fs::remove_dir_all(&dir);
        assert!(done.is_ok(), "tar.gz with many warnings hung");
    }

    #[test]
    fn reserve_keeps_double_extensions_and_never_reuses() {
        let dir = std::env::temp_dir().join(format!("vexel-reserve-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let a = reserve(&dir, "x.tar.gz").unwrap();
        let b = reserve(&dir, "x.tar.gz").unwrap();
        assert_eq!(a, dir.join("x.tar.gz"));
        assert_eq!(b, dir.join("x (1).tar.gz"));
        assert!(crate::fs_ops::is_archive_path(&b));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seven_zip_stores_links_and_literal_names() {
        if !Format::SevenZ.available() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("vexel-7z-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("d")).unwrap();
        fs::write(dir.join("a*"), "1").unwrap();
        fs::write(dir.join("abc"), "2").unwrap();
        std::os::unix::fs::symlink("/usr", dir.join("d/link")).unwrap();
        let out = dir.join("o.7z");
        let mut c = ctx();
        c.progress.total_bytes = 1;
        create(
            &[dir.join("a*"), dir.join("d")],
            &out,
            Format::SevenZ,
            &mut c,
        )
        .unwrap();
        let list = Command::new(seven_zip().unwrap())
            .args(["l", "-slt"])
            .arg(&out)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&list.stdout);
        assert!(!text.contains("Path = abc"), "{text}");
        assert!(text.contains("Path = d/link"), "{text}");
        assert!(
            !text.contains("Path = d/link/"),
            "link was followed: {text}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_of_the_same_name_all_end_up_in_the_archive() {
        let dir = std::env::temp_dir().join(format!("vexel-samename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (d, text) in [("in/a", "1"), ("in/b/c", "2"), ("in/d", "3")] {
            fs::create_dir_all(dir.join(d)).unwrap();
            fs::write(dir.join(d).join("img.jpg"), text).unwrap();
        }
        // `in/d` holds the third one, which was selected as well.
        let sources =
            ["in/a/img.jpg", "in/b/c/img.jpg", "in/d", "in/d/img.jpg"].map(|s| dir.join(s));
        for f in [
            Format::Zip,
            Format::TarGz,
            Format::TarXz,
            Format::TarZst,
            Format::SevenZ,
        ] {
            if !f.available() {
                continue;
            }
            let out = dir.join(format!("o.{}", f.ext()));
            let mut c = ctx();
            c.progress.total_bytes = 1;
            create(&sources, &out, f, &mut c).unwrap();
            let back = crate::fs_ops::extract_archive(&out, &dir).unwrap();
            for (p, text) in [("a", "1"), ("b/c", "2"), ("d", "3")] {
                let file = back.join(p).join("img.jpg");
                assert_eq!(fs::read_to_string(&file).unwrap(), text, "{f:?} {file:?}");
            }
        }
        assert_eq!(common_base(&sources[1..3]), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
