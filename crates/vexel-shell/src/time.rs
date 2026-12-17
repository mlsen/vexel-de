/// Lightweight local time & date formatting via `libc::localtime_r` + `vexel-i18n`.
///
/// Tracks `/etc/localtime` (symlink target + mtime) and `$TZ` and invokes `libc::tzset()`
/// whenever the system timezone changes, because glibc's `localtime_r` does not reload
/// timezone data automatically after startup.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, PartialEq, Eq)]
struct TzStamp {
    tz_env: Option<String>,
    link: Option<PathBuf>,
    mtime: Option<SystemTime>,
}

static TZ_LOCK: Mutex<Option<TzStamp>> = Mutex::new(None);
static TIME_DIRTY: AtomicBool = AtomicBool::new(false);
/// Last time [`take_time_or_tz_changed`] stat'ed `/etc/localtime` (rate limit, see below).
static LAST_FS_CHECK: Mutex<Option<Instant>> = Mutex::new(None);
/// The main loop wakes on every input event; the on-disk timezone check (readlink + lstat +
/// env lookup) only needs to run occasionally — `timedate1` signals stay immediate.
const FS_CHECK_INTERVAL: Duration = Duration::from_secs(5);

fn current_tz_stamp() -> TzStamp {
    let tz_env = std::env::var("TZ").ok();
    let link = std::fs::read_link("/etc/localtime").ok();
    let mtime = std::fs::symlink_metadata("/etc/localtime")
        .ok()
        .and_then(|m| m.modified().ok());
    TzStamp {
        tz_env,
        link,
        mtime,
    }
}

/// Marks local wall-clock / timezone state as changed (called from the `timedate1` D-Bus watcher).
pub fn mark_time_changed() {
    TIME_DIRTY.store(true, Ordering::Release);
}

/// Returns `true` if `timedate1` signaled a change or `/etc/localtime` / `$TZ` changed on disk.
pub fn take_time_or_tz_changed() -> bool {
    let signaled = TIME_DIRTY.swap(false, Ordering::AcqRel);
    if signaled {
        return true;
    }
    {
        let mut last = LAST_FS_CHECK.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < FS_CHECK_INTERVAL) {
            return false;
        }
        *last = Some(Instant::now());
    }
    let stamp = current_tz_stamp();
    let guard = TZ_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref() != Some(&stamp)
}

extern "C" {
    fn tzset();
}

/// Returns the current local broken-down time, refreshing glibc's timezone cache when needed.
pub fn local_now_tm() -> libc::tm {
    let stamp = current_tz_stamp();
    let mut guard = TZ_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    unsafe {
        if guard.as_ref() != Some(&stamp) {
            tzset();
            *guard = Some(stamp);
        }
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut tm);
        tm
    }
}

pub fn local_clock_strings() -> (String, String) {
    let tm = local_now_tm();
    let time_str = vexel_i18n::format_time(tm.tm_hour.max(0) as u32, tm.tm_min.max(0) as u32);
    let date_str = vexel_i18n::format_date(
        tm.tm_year + 1900,
        (tm.tm_mon + 1).max(1) as u32,
        tm.tm_mday.max(1) as u32,
    );
    (time_str, date_str)
}
