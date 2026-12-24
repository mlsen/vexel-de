//! PDF backend: poppler-utils (`pdfinfo`, `pdftoppm`, `pdftotext`) run as subprocesses on
//! worker threads, so a slow or broken document never blocks the UI thread. Page renders go
//! through a latest-wins queue like the image decoder: every scroll or zoom step replaces
//! the pending list, so pages the user already scrolled past are never rendered.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::pdf_text::{parse_bbox_html, PageText};

/// Upper bound for one rendered page bitmap (~96 MB RGBA). Zooming further scales the
/// bitmap up instead of asking pdftoppm for a gigantic raster.
pub const MAX_RENDER_PIXELS: f64 = 24_000_000.0;
const MAX_PAGES: usize = 100_000;
const RENDER_WORKERS: usize = 2;
const INFO_TIMEOUT: Duration = Duration::from_secs(20);
const RENDER_TIMEOUT: Duration = Duration::from_secs(45);
const TEXT_TIMEOUT: Duration = Duration::from_secs(120);

/// Page size in PDF points, already in display orientation (`/Rotate` applied).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSize {
    pub w_pt: f64,
    pub h_pt: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PdfInfo {
    pub pages: Vec<PageSize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfError {
    MissingTool(String),
    Password,
    Broken(String),
    Timeout,
    Io(String),
}

impl PdfError {
    pub fn message(&self) -> String {
        match self {
            PdfError::MissingTool(tool) => {
                vexel_i18n::tf("view.pdf_err_missing_tool", &[("tool", tool)])
            }
            PdfError::Password => vexel_i18n::t("view.pdf_err_password"),
            PdfError::Broken(detail) if detail.is_empty() => vexel_i18n::t("view.pdf_err_broken"),
            PdfError::Broken(detail) => {
                vexel_i18n::tf("view.pdf_err_broken_detail", &[("detail", detail)])
            }
            PdfError::Timeout => vexel_i18n::t("view.pdf_err_timeout"),
            PdfError::Io(err) => vexel_i18n::tf("view.pdf_err_io", &[("error", err)]),
        }
    }
}

/// `true` for `*.pdf`, or for files without a known image extension that start with `%PDF-`.
pub fn is_pdf_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("pdf") {
            return true;
        }
        if crate::loader::is_supported_image_path(path) {
            return false;
        }
    }
    let mut head = [0u8; 1024];
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let n = f.read(&mut head).unwrap_or(0);
    head[..n].windows(5).any(|w| w == b"%PDF-")
}

fn parse_size(val: &str) -> Option<PageSize> {
    let mut it = val.split_whitespace();
    let w = it.next()?.parse::<f64>().ok()?;
    if it.next()? != "x" {
        return None;
    }
    let h = it.next()?.parse::<f64>().ok()?;
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some(PageSize {
        w_pt: w.clamp(1.0, 14_400.0),
        h_pt: h.clamp(1.0, 14_400.0),
    })
}

/// Parses `pdfinfo -f 1 -l N` output: the page count plus per-page `size` and `rot` lines
/// (falling back to the document-wide `Page size` / `Page rot`).
pub fn parse_pdfinfo(out: &str) -> Result<PdfInfo, PdfError> {
    use std::collections::HashMap;
    let mut count: Option<usize> = None;
    let mut default_size: Option<PageSize> = None;
    let mut default_rot = 0i64;
    let mut sizes: HashMap<usize, PageSize> = HashMap::new();
    let mut rots: HashMap<usize, i64> = HashMap::new();
    for line in out.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Pages" => count = val.parse().ok(),
            "Page size" => default_size = parse_size(val),
            "Page rot" => default_rot = val.parse().unwrap_or(0),
            _ => {
                let Some(rest) = key.strip_prefix("Page ") else {
                    continue;
                };
                let mut it = rest.split_whitespace();
                let (Some(num), Some(kind)) = (it.next(), it.next()) else {
                    continue;
                };
                let Ok(n) = num.parse::<usize>() else {
                    continue;
                };
                match kind {
                    "size" => {
                        if let Some(sz) = parse_size(val) {
                            sizes.insert(n, sz);
                        }
                    }
                    "rot" => {
                        rots.insert(n, val.parse().unwrap_or(0));
                    }
                    _ => {}
                }
            }
        }
    }
    let count = count.unwrap_or(0).min(MAX_PAGES);
    if count == 0 {
        return Err(PdfError::Broken(String::new()));
    }
    let a4 = PageSize {
        w_pt: 595.0,
        h_pt: 842.0,
    };
    let pages = (1..=count)
        .map(|n| {
            let sz = sizes.get(&n).copied().or(default_size).unwrap_or(a4);
            let rot = rots.get(&n).copied().unwrap_or(default_rot).rem_euclid(360);
            if rot == 90 || rot == 270 {
                PageSize {
                    w_pt: sz.h_pt,
                    h_pt: sz.w_pt,
                }
            } else {
                sz
            }
        })
        .collect();
    Ok(PdfInfo { pages })
}

/// Maps poppler's stderr to an error. Poppler prints `Command Line Error: Incorrect password`
/// for encrypted files and `Syntax Error: …` lines for damaged ones.
pub fn classify_stderr(stderr: &str) -> PdfError {
    if stderr.contains("Incorrect password") {
        return PdfError::Password;
    }
    let detail = stderr
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .trim_start_matches("Syntax Error:")
        .trim_start_matches("Syntax Warning:")
        .trim_start_matches("Command Line Error:")
        .trim_start_matches("Internal Error:")
        .trim();
    let detail: String = detail.chars().take(160).collect();
    PdfError::Broken(detail)
}

/// Decodes a binary PPM (`P6`, maxval 255) as written by `pdftoppm` into RGBA.
pub fn parse_ppm(data: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    fn token<'a>(data: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
        loop {
            while *pos < data.len() && data[*pos].is_ascii_whitespace() {
                *pos += 1;
            }
            if *pos < data.len() && data[*pos] == b'#' {
                while *pos < data.len() && data[*pos] != b'\n' {
                    *pos += 1;
                }
                continue;
            }
            break;
        }
        let start = *pos;
        while *pos < data.len() && !data[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        (*pos > start).then(|| &data[start..*pos])
    }
    fn num(tok: &[u8]) -> Option<u32> {
        std::str::from_utf8(tok).ok()?.parse().ok()
    }
    let mut pos = 0;
    if token(data, &mut pos)? != b"P6" {
        return None;
    }
    let w = num(token(data, &mut pos)?)?;
    let h = num(token(data, &mut pos)?)?;
    let maxval = num(token(data, &mut pos)?)?;
    if w == 0 || h == 0 || maxval == 0 || maxval > 255 {
        return None;
    }
    if (w as f64) * (h as f64) > MAX_RENDER_PIXELS * 2.0 {
        return None;
    }
    // Exactly one whitespace byte separates the header from the raster.
    pos += 1;
    let n = (w as usize) * (h as usize) * 3;
    let raster = data.get(pos..pos.checked_add(n)?)?;
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in raster.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    Some((w, h, rgba))
}

struct ToolOutput {
    success: bool,
    stdout: Vec<u8>,
    stderr: String,
}

/// Runs a poppler tool with a hard timeout. stdout and stderr are drained on helper threads
/// (so neither pipe can fill up and stall the child); the caller blocks on a channel, not
/// in a polling loop.
fn run_tool(program: &str, args: &[OsString], timeout: Duration) -> Result<ToolOutput, PdfError> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                PdfError::MissingTool(program.to_string())
            } else {
                PdfError::Io(e.to_string())
            }
        })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let _ = thread::Builder::new()
        .name("vexel-pdf-out".into())
        .spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut out) = stdout {
                let _ = out.read_to_end(&mut buf);
            }
            let _ = tx.send(buf);
        });
    let err_thread = thread::Builder::new()
        .name("vexel-pdf-err".into())
        .spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut err) = stderr {
                let _ = err.read_to_end(&mut buf);
            }
            buf.truncate(64 * 1024);
            String::from_utf8_lossy(&buf).into_owned()
        })
        .ok();
    let stdout = match rx.recv_timeout(timeout) {
        Ok(buf) => buf,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(PdfError::Timeout);
        }
    };
    let status = child.wait().map_err(|e| PdfError::Io(e.to_string()))?;
    let stderr = err_thread.and_then(|t| t.join().ok()).unwrap_or_default();
    Ok(ToolOutput {
        success: status.success(),
        stdout,
        stderr,
    })
}

/// Absolute path so a file name starting with `-` can never be read as an option.
fn path_arg(path: &Path) -> OsString {
    std::path::absolute(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .into_os_string()
}

fn load_info(path: &Path) -> Result<PdfInfo, PdfError> {
    let args = [
        OsString::from("-f"),
        OsString::from("1"),
        OsString::from("-l"),
        OsString::from(MAX_PAGES.to_string()),
        path_arg(path),
    ];
    let out = run_tool("pdfinfo", &args, INFO_TIMEOUT)?;
    if !out.success {
        return Err(classify_stderr(&out.stderr));
    }
    parse_pdfinfo(&String::from_utf8_lossy(&out.stdout))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderKind {
    Page,
    Thumb,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderJob {
    /// Zero-based page index.
    pub page: usize,
    pub kind: RenderKind,
    pub dpi: f64,
}

type JobKey = (usize, RenderKind, u64);

impl RenderJob {
    fn key(&self) -> JobKey {
        (self.page, self.kind, (self.dpi * 100.0).round() as u64)
    }
}

#[derive(Debug, Clone)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    pub dpi: f64,
    pub rgba: Vec<u8>,
}

fn render_page(path: &Path, job: RenderJob) -> Result<Bitmap, PdfError> {
    let page = (job.page + 1).to_string();
    let dpi = job.dpi.clamp(1.0, 2400.0);
    let args = [
        OsString::from("-f"),
        OsString::from(&page),
        OsString::from("-l"),
        OsString::from(&page),
        OsString::from("-r"),
        OsString::from(format!("{dpi:.3}")),
        // The visible part of the page, whose size pdfinfo reports; the default renders
        // the untrimmed sheet with bleed and crop marks.
        OsString::from("-cropbox"),
        path_arg(path),
    ];
    let out = run_tool("pdftoppm", &args, RENDER_TIMEOUT)?;
    if !out.success || out.stdout.is_empty() {
        return Err(classify_stderr(&out.stderr));
    }
    let (width, height, rgba) =
        parse_ppm(&out.stdout).ok_or_else(|| PdfError::Broken(String::new()))?;
    // The requested resolution, not the clamped one: the view compares it with what it
    // wants, and a mismatch would request the same page again and again.
    Ok(Bitmap {
        width,
        height,
        dpi: job.dpi,
        rgba,
    })
}

fn load_text(path: &Path) -> Result<Vec<PageText>, PdfError> {
    let args = [
        OsString::from("-bbox"),
        // Word positions relative to the visible part, like the rendered pages.
        OsString::from("-cropbox"),
        OsString::from("-enc"),
        OsString::from("UTF-8"),
        path_arg(path),
        OsString::from("-"),
    ];
    let out = run_tool("pdftotext", &args, TEXT_TIMEOUT)?;
    if !out.success {
        return Err(classify_stderr(&out.stderr));
    }
    Ok(parse_bbox_html(&String::from_utf8_lossy(&out.stdout)))
}

pub enum PdfEvent {
    Info(Result<PdfInfo, PdfError>),
    Rendered {
        job: RenderJob,
        result: Result<Bitmap, PdfError>,
    },
    Text(Result<Vec<PageText>, PdfError>),
}

#[derive(Default)]
struct RenderQueue {
    pending: VecDeque<RenderJob>,
    shutdown: bool,
}

type SharedQueue = Arc<(Mutex<RenderQueue>, Condvar)>;
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

pub struct PdfEngine {
    path: PathBuf,
    queue: SharedQueue,
    tx: Sender<PdfEvent>,
    rx: Receiver<PdfEvent>,
    wake: WakeFn,
    /// Jobs queued or running whose result has not been drained yet.
    in_flight: HashSet<JobKey>,
    text_requested: bool,
}

impl Drop for PdfEngine {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.queue;
        if let Ok(mut q) = lock.lock() {
            q.shutdown = true;
            q.pending.clear();
        }
        cvar.notify_all();
    }
}

impl PdfEngine {
    /// Starts `pdfinfo` right away and parks the render workers until the first schedule.
    pub fn open(path: PathBuf, wake: WakeFn) -> Self {
        let queue: SharedQueue = Arc::new((Mutex::new(RenderQueue::default()), Condvar::new()));
        let (tx, rx) = mpsc::channel::<PdfEvent>();

        {
            let (path, tx, wake) = (path.clone(), tx.clone(), Arc::clone(&wake));
            let _ = thread::Builder::new()
                .name("vexel-pdf-info".into())
                .spawn(move || {
                    let res = load_info(&path);
                    if tx.send(PdfEvent::Info(res)).is_ok() {
                        wake();
                    }
                });
        }

        for i in 0..RENDER_WORKERS {
            let (path, tx, wake) = (path.clone(), tx.clone(), Arc::clone(&wake));
            let queue = Arc::clone(&queue);
            let _ = thread::Builder::new()
                .name(format!("vexel-pdf-render-{i}"))
                .spawn(move || loop {
                    let job = {
                        let (lock, cvar) = &*queue;
                        let Ok(mut q) = lock.lock() else { return };
                        loop {
                            if q.shutdown {
                                return;
                            }
                            if let Some(job) = q.pending.pop_front() {
                                break job;
                            }
                            q = match cvar.wait(q) {
                                Ok(q) => q,
                                Err(_) => return,
                            };
                        }
                    };
                    let result = render_page(&path, job);
                    if tx.send(PdfEvent::Rendered { job, result }).is_err() {
                        return;
                    }
                    wake();
                });
        }

        Self {
            path,
            queue,
            tx,
            rx,
            wake,
            in_flight: HashSet::new(),
            text_requested: false,
        }
    }

    /// Replaces the render queue with `jobs` (in priority order). Jobs already running are
    /// not restarted; queued jobs that are no longer wanted are dropped.
    pub fn schedule(&mut self, jobs: &[RenderJob]) {
        let (lock, cvar) = &*self.queue;
        let Ok(mut q) = lock.lock() else { return };
        for stale in q.pending.drain(..) {
            self.in_flight.remove(&stale.key());
        }
        for job in jobs {
            if self.in_flight.insert(job.key()) {
                q.pending.push_back(*job);
            }
        }
        let n = q.pending.len();
        drop(q);
        if n > 1 {
            cvar.notify_all();
        } else if n == 1 {
            cvar.notify_one();
        }
    }

    /// Extracts the text layer (`pdftotext -bbox`) once, on its own thread.
    pub fn request_text(&mut self) {
        if self.text_requested {
            return;
        }
        self.text_requested = true;
        let (path, tx, wake) = (self.path.clone(), self.tx.clone(), Arc::clone(&self.wake));
        let _ = thread::Builder::new()
            .name("vexel-pdf-text".into())
            .spawn(move || {
                let res = load_text(&path);
                if tx.send(PdfEvent::Text(res)).is_ok() {
                    wake();
                }
            });
    }

    pub fn drain(&mut self) -> Vec<PdfEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            if let PdfEvent::Rendered { job, .. } = &ev {
                self.in_flight.remove(&job.key());
            }
            out.push(ev);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PDFINFO_OUT: &str = "\
Title:           Quarterly: Report
Producer:        cairo 1.18.0 (https://cairographics.org)
Pages:           3
Encrypted:       no
Page    1 size:  595 x 842 pts (A4)
Page    1 rot:   0
Page    2 size:  612.5 x 792 pts (letter)
Page    2 rot:   90
Page    3 size:  842 x 595 pts (A4)
Page    3 rot:   -180
File size:       16849 bytes
";

    #[test]
    fn parses_pdfinfo_per_page_sizes_and_rotation() {
        let info = parse_pdfinfo(PDFINFO_OUT).expect("valid");
        assert_eq!(info.pages.len(), 3);
        assert_eq!(
            info.pages[0],
            PageSize {
                w_pt: 595.0,
                h_pt: 842.0
            }
        );
        // /Rotate 90 swaps width and height.
        assert_eq!(
            info.pages[1],
            PageSize {
                w_pt: 792.0,
                h_pt: 612.5
            }
        );
        // -180 is upright again.
        assert_eq!(info.pages[2].w_pt, 842.0);
    }

    #[test]
    fn parses_pdfinfo_document_wide_size_and_rejects_empty() {
        let out = "Pages:          2\nPage size:      200 x 100 pts\nPage rot:       270\n";
        let info = parse_pdfinfo(out).expect("valid");
        assert_eq!(info.pages.len(), 2);
        assert_eq!(info.pages[1].w_pt, 100.0);
        assert_eq!(info.pages[1].h_pt, 200.0);

        assert!(matches!(
            parse_pdfinfo("Producer: x\nPages: 0\n"),
            Err(PdfError::Broken(_))
        ));
        assert!(matches!(parse_pdfinfo(""), Err(PdfError::Broken(_))));
        // Missing per-page sizes fall back to A4 instead of failing.
        let info = parse_pdfinfo("Pages: 1\n").expect("valid");
        assert_eq!(info.pages[0].h_pt, 842.0);
    }

    #[test]
    fn classifies_poppler_errors() {
        assert_eq!(
            classify_stderr("Command Line Error: Incorrect password\n"),
            PdfError::Password
        );
        assert_eq!(
            classify_stderr(
                "Syntax Error: Couldn't find trailer dictionary\nSyntax Error: Couldn't read xref table\n"
            ),
            PdfError::Broken("Couldn't read xref table".into())
        );
        assert_eq!(classify_stderr(""), PdfError::Broken(String::new()));
    }

    #[test]
    fn decodes_ppm_with_comment() {
        let mut data = b"P6\n# pdftoppm\n2 1\n255\n".to_vec();
        data.extend_from_slice(&[255, 0, 0, 0, 0, 255]);
        let (w, h, rgba) = parse_ppm(&data).expect("ppm");
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 0, 255, 255]);
        // Truncated raster or wrong magic is rejected.
        assert!(parse_ppm(&data[..data.len() - 1]).is_none());
        assert!(parse_ppm(b"P3\n1 1\n255\n0 0 0").is_none());
    }

    #[test]
    fn missing_tool_is_reported() {
        let err = run_tool("vexel-definitely-missing-tool", &[], Duration::from_secs(1));
        assert!(
            matches!(err, Err(PdfError::MissingTool(t)) if t == "vexel-definitely-missing-tool")
        );
    }

    #[test]
    fn sniffs_pdf_paths() {
        let dir = std::env::temp_dir().join(format!("vexel-view-pdf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let noext = dir.join("scan");
        std::fs::write(&noext, b"%PDF-1.7\n...").unwrap();
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, b"hello").unwrap();
        assert!(is_pdf_path(Path::new("/nonexistent/Doc.PDF")));
        assert!(!is_pdf_path(Path::new("/nonexistent/photo.png")));
        assert!(is_pdf_path(&noext));
        assert!(!is_pdf_path(&txt));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One 612x792 page trimmed to 200x200 points, with "Hallo" inside the visible part.
    fn cropped_pdf(rotate: u32) -> Vec<u8> {
        let content = "BT /F1 20 Tf 150 260 Td (Hallo) Tj ET BT /F1 20 Tf 10 700 Td (Rand) Tj ET";
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R]/Count 1>>".to_string(),
            format!(
                "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/CropBox[100 150 300 350]\
                 /Rotate {rotate}/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>"
            ),
            format!(
                "<</Length {}>>\nstream\n{content}\nendstream",
                content.len()
            ),
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_string(),
        ];
        let mut out = String::from("%PDF-1.4\n");
        let mut xref = String::from("0000000000 65535 f \n");
        for (i, obj) in objects.iter().enumerate() {
            xref.push_str(&format!("{:010} 00000 n \n", out.len()));
            out.push_str(&format!("{} 0 obj\n{obj}\nendobj\n", i + 1));
        }
        let start = out.len();
        out.push_str(&format!(
            "xref\n0 6\n{xref}trailer\n<</Size 6/Root 1 0 R>>\nstartxref\n{start}\n%%EOF\n"
        ));
        out.into_bytes()
    }

    #[test]
    fn cropped_page_shows_and_searches_only_its_visible_part() {
        // poppler-utils is a runtime dependency only.
        let probe = run_tool("pdfinfo", &["-v".into()], INFO_TIMEOUT);
        if !probe.is_ok_and(|out| out.success) {
            return;
        }
        let dir = crate::loader::test_dir("pdf-crop");
        for (rotate, x0, y0) in [(0, 50.0, 75.6), (90, 105.9, 50.0)] {
            let path = dir.join(format!("crop{rotate}.pdf"));
            std::fs::write(&path, cropped_pdf(rotate)).unwrap();
            let info = load_info(&path).unwrap();
            assert_eq!((info.pages[0].w_pt, info.pages[0].h_pt), (200.0, 200.0));
            let job = RenderJob {
                page: 0,
                kind: RenderKind::Page,
                dpi: 144.0,
            };
            let bmp = render_page(&path, job).unwrap();
            assert_eq!((bmp.width, bmp.height), (400, 400));

            let words = &load_text(&path).unwrap()[0].words;
            assert_eq!(words.len(), 1);
            assert_eq!(words[0].text, "Hallo");
            // Font metrics differ a little between poppler setups.
            assert!((words[0].x0 - x0).abs() < 4.0, "{:?}", words[0]);
            assert!((words[0].y0 - y0).abs() < 4.0, "{:?}", words[0]);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
