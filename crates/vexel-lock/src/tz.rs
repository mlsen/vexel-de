//! Follows system timezone changes for the lock-screen clock (mirrors
//! `vexel-shell/src/time.rs`).
//!
//! A session-wide `$TZ` (e.g. `TZ=Europe/Berlin`) would pin the clock to the zone of login
//! time: glibc's `tzset()` returns early while the `TZ` string is unchanged. vexel-lock is a
//! fresh process per lock, spawned by the WM with the session environment, so it handles
//! two cases:
//!
//! * At startup, an inherited `$TZ` is dropped if `/etc/localtime` changed after the WM
//!   (our parent, started at login) was started: then the zone was picked in Settings
//!   during this session, and the shell follows it too. Otherwise `$TZ` is respected.
//! * While locked, `/etc/localtime` is re-checked at most every [`CHECK_INTERVAL`] on
//!   wakeups the loop has anyway; on a change `$TZ` is dropped and `tzset()` rereads it.

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CHECK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
struct ZoneStamp {
    link: Option<PathBuf>,
    mtime: Option<SystemTime>,
}

fn system_zone_stamp() -> ZoneStamp {
    ZoneStamp {
        link: std::fs::read_link("/etc/localtime").ok(),
        mtime: std::fs::symlink_metadata("/etc/localtime")
            .ok()
            .and_then(|m| m.modified().ok()),
    }
}

extern "C" {
    fn tzset();
}

/// Drops `$TZ` so the next `tzset()` reads `/etc/localtime`.
fn drop_tz_env() {
    // Care for the env mutation: the lock's own clock code is the only `$TZ` reader we
    // control (all calls run on the main thread); std's env and `Command` access are
    // synchronized with `remove_var`, and glibc's `unsetenv` never frees the strings a
    // concurrent C `getenv` (e.g. in a PAM module) could still be reading.
    std::env::remove_var("TZ");
}

/// Whether an inherited `$TZ` is stale at startup: set, and the system zone was changed
/// after the session (the WM) started.
fn inherited_tz_is_stale(
    tz_set: bool,
    zone_mtime: Option<u64>,
    session_start: Option<u64>,
) -> bool {
    match (tz_set, zone_mtime, session_start) {
        (true, Some(m), Some(s)) => m > s,
        _ => false,
    }
}

/// Start of the parent process (the WM) in Unix seconds, from `/proc`.
fn parent_start_unix() -> Option<u64> {
    let ppid = unsafe { libc::getppid() };
    let stat = std::fs::read_to_string(format!("/proc/{ppid}/stat")).ok()?;
    // Fields after "pid (comm) ": state is field 3, starttime field 22.
    let rest = stat.get(stat.rfind(')')? + 1..)?;
    let start_ticks: u64 = rest.split_whitespace().nth(19)?.parse().ok()?;
    let btime: u64 = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: plain libc query.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    (hz > 0).then(|| btime + start_ticks / hz as u64)
}

pub struct TzWatch {
    stamp: ZoneStamp,
    last_check: Instant,
}

impl TzWatch {
    /// Call once at startup, before the first clock string is formatted.
    pub fn new() -> Self {
        let stamp = system_zone_stamp();
        let zone_mtime = stamp
            .mtime
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        if inherited_tz_is_stale(
            std::env::var_os("TZ").is_some(),
            zone_mtime,
            parent_start_unix(),
        ) {
            drop_tz_env();
        }
        // SAFETY: plain libc call; only this (main) thread formats local time.
        unsafe { tzset() };
        Self {
            stamp,
            last_check: Instant::now(),
        }
    }

    /// Rate-limited check (call on loop wakeups while the clock is shown). Returns `true`
    /// if the system zone changed; glibc then already uses the new zone.
    pub fn check(&mut self) -> bool {
        if self.last_check.elapsed() < CHECK_INTERVAL {
            return false;
        }
        self.last_check = Instant::now();
        let now = system_zone_stamp();
        if now == self.stamp {
            return false;
        }
        self.stamp = now;
        if std::env::var_os("TZ").is_some() {
            drop_tz_env();
        }
        // SAFETY: plain libc call; only this (main) thread formats local time.
        unsafe { tzset() };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_tz_dropped_only_after_a_zone_change_in_this_session() {
        // Zone changed after login: the session's $TZ is stale.
        assert!(inherited_tz_is_stale(true, Some(200), Some(100)));
        // Zone set before login (e.g. at boot): respect $TZ.
        assert!(!inherited_tz_is_stale(true, Some(50), Some(100)));
        // No $TZ: tzset() already reads /etc/localtime.
        assert!(!inherited_tz_is_stale(false, Some(200), Some(100)));
        // Unknown times: keep $TZ.
        assert!(!inherited_tz_is_stale(true, None, Some(100)));
        assert!(!inherited_tz_is_stale(true, Some(200), None));
    }

    #[test]
    fn parent_start_is_in_the_past() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let start = parent_start_unix().expect("/proc available");
        assert!(start <= now + 1);
        assert!(start > 1_000_000_000);
    }
}
