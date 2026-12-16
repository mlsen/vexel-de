//! Background work for the properties dialog: recursive size measurement, SHA-256,
//! owner / group names and permission helpers.

use std::ffi::CStr;
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirStats {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    /// Entries that could not be read (permission denied, vanished).
    pub errors: u64,
    pub done: bool,
}

/// Recursive size of a set of paths, measured on a background thread.
pub struct Measure {
    stats: Arc<Mutex<DirStats>>,
    cancel: Arc<AtomicBool>,
}

impl Measure {
    pub fn spawn(paths: Vec<PathBuf>) -> Self {
        let stats = Arc::new(Mutex::new(DirStats::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (s, c) = (stats.clone(), cancel.clone());
        let _ = std::thread::Builder::new()
            .name("vexel-props-size".into())
            .spawn(move || {
                let mut local = DirStats::default();
                let mut since_flush = 0u32;
                let mut stack: Vec<(PathBuf, bool)> =
                    paths.into_iter().map(|p| (p, true)).collect();
                while let Some((p, top)) = stack.pop() {
                    if c.load(Ordering::Relaxed) {
                        return;
                    }
                    let Ok(meta) = fs::symlink_metadata(&p) else {
                        local.errors += 1;
                        continue;
                    };
                    if meta.is_dir() {
                        if !top {
                            local.dirs += 1;
                        }
                        match fs::read_dir(&p) {
                            Ok(rd) => stack.extend(rd.flatten().map(|e| (e.path(), false))),
                            Err(_) => local.errors += 1,
                        }
                    } else {
                        local.files += 1;
                        local.bytes += meta.len();
                    }
                    since_flush += 1;
                    if since_flush >= 512 {
                        since_flush = 0;
                        if let Ok(mut g) = s.lock() {
                            *g = local;
                        }
                    }
                }
                local.done = true;
                if let Ok(mut g) = s.lock() {
                    *g = local;
                }
            });
        Self { stats, cancel }
    }

    pub fn snapshot(&self) -> DirStats {
        self.stats.lock().map(|g| *g).unwrap_or_default()
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// SHA-256 of a file on a background thread.
pub struct HashJob {
    pub total: u64,
    done: Arc<AtomicU64>,
    result: Arc<Mutex<Option<Result<String, String>>>>,
    cancel: Arc<AtomicBool>,
}

impl HashJob {
    pub fn spawn(path: PathBuf) -> Self {
        let total = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let done = Arc::new(AtomicU64::new(0));
        let result = Arc::new(Mutex::new(None));
        let cancel = Arc::new(AtomicBool::new(false));
        let (d, r, c) = (done.clone(), result.clone(), cancel.clone());
        let _ = std::thread::Builder::new()
            .name("vexel-props-hash".into())
            .spawn(move || {
                let res = (|| {
                    let mut f = fs::File::open(&path).map_err(|e| e.to_string())?;
                    let mut h = Sha256::new();
                    let mut buf = vec![0u8; 1 << 20];
                    loop {
                        if c.load(Ordering::Relaxed) {
                            return Err("cancelled".to_string());
                        }
                        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
                        if n == 0 {
                            break;
                        }
                        h.update(&buf[..n]);
                        d.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
                })();
                if let Ok(mut g) = r.lock() {
                    *g = Some(res);
                }
            });
        Self {
            total,
            done,
            result,
            cancel,
        }
    }

    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.done.load(Ordering::Relaxed) as f64 / self.total as f64).clamp(0.0, 1.0) as f32
    }

    pub fn result(&self) -> Option<Result<String, String>> {
        self.result.lock().ok().and_then(|g| g.clone())
    }
}

impl Drop for HashJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn user_name(uid: u32) -> String {
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe { libc::getpwuid_r(uid, &mut pw, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc == 0 && !out.is_null() && !pw.pw_name.is_null() {
        unsafe { CStr::from_ptr(pw.pw_name) }
            .to_string_lossy()
            .into_owned()
    } else {
        uid.to_string()
    }
}

pub fn group_name(gid: u32) -> String {
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut gr: libc::group = unsafe { std::mem::zeroed() };
    let mut out: *mut libc::group = std::ptr::null_mut();
    let rc = unsafe { libc::getgrgid_r(gid, &mut gr, buf.as_mut_ptr(), buf.len(), &mut out) };
    if rc == 0 && !out.is_null() && !gr.gr_name.is_null() {
        unsafe { CStr::from_ptr(gr.gr_name) }
            .to_string_lossy()
            .into_owned()
    } else {
        gid.to_string()
    }
}

/// `0o100644` -> `rw-r--r--`, with setuid/setgid/sticky shown like `ls`.
pub fn mode_string(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];
    for (i, (bit, ch)) in bits.iter().enumerate() {
        let set = mode & bit != 0;
        let special = match i {
            2 => mode & 0o4000 != 0,
            5 => mode & 0o2000 != 0,
            8 => mode & 0o1000 != 0,
            _ => false,
        };
        s.push(match (set, special, i) {
            (true, true, 8) => 't',
            (false, true, 8) => 'T',
            (true, true, _) => 's',
            (false, true, _) => 'S',
            (true, false, _) => *ch,
            (false, false, _) => '-',
        });
    }
    s
}

pub fn is_executable(mode: u32) -> bool {
    mode & 0o111 != 0
}

/// Sets or clears the execute bits wherever the read bit is set (like
/// `chmod +x` with a typical umask).
pub fn set_executable(path: &Path, exec: bool) -> std::io::Result<u32> {
    let meta = fs::metadata(path)?;
    let mode = meta.permissions().mode();
    let x = (mode & 0o444) >> 2;
    let next = if exec {
        mode | x | 0o100
    } else {
        mode & !0o111
    };
    fs::set_permissions(path, fs::Permissions::from_mode(next))?;
    Ok(next)
}

pub fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes() {
        assert_eq!(mode_string(0o100644), "rw-r--r--");
        assert_eq!(mode_string(0o40755), "rwxr-xr-x");
        assert_eq!(mode_string(0o41777), "rwxrwxrwt");
        assert_eq!(mode_string(0o104755), "rwsr-xr-x");
        assert_eq!(mode_string(0o2640), "rw-r-S---");
        assert!(is_executable(0o100755));
        assert!(!is_executable(0o100644));
    }

    #[test]
    fn measure_hash_and_exec() {
        let base = std::env::temp_dir().join(format!("vexel-props-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("a/b")).unwrap();
        fs::write(base.join("a/x"), b"hello").unwrap();
        fs::write(base.join("a/b/y"), b"world!").unwrap();
        let m = Measure::spawn(vec![base.join("a")]);
        let mut st = m.snapshot();
        for _ in 0..200 {
            if st.done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
            st = m.snapshot();
        }
        assert_eq!((st.files, st.dirs, st.bytes, st.done), (2, 1, 11, true));

        let h = HashJob::spawn(base.join("a/x"));
        let mut r = None;
        for _ in 0..200 {
            r = h.result();
            if r.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(
            r.unwrap().unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );

        let f = base.join("a/x");
        fs::set_permissions(&f, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(set_executable(&f, true).unwrap() & 0o777, 0o755);
        assert_eq!(set_executable(&f, false).unwrap() & 0o777, 0o644);
        let _ = fs::remove_dir_all(&base);
    }
}
