//! Backup of the home folder with restic: encrypted, and only what changed is stored again.
//!
//! Everything runs as the user. `vexel-backup run --if-due` is called by a systemd user timer
//! and does nothing until a target is set up (Settings → Backup, or `vexel-backup setup`).
//!
//! The target is never created on the way: a drive that is not plugged in must not lead to a
//! new, empty backup in the folder it is usually mounted on.

mod config;
mod restic;

use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub use config::{Config, Interval, Paths, Target};
use restic::{Failure, Restic};

const DAY: u64 = 24 * 60 * 60;
/// How long the target may be missing before the user hears about it.
const MISSING_DAYS: u64 = 7;
/// How long to wait after a backup that failed halfway: the next one costs as much again.
const RETRY: u64 = 60 * 60;
/// How often old data is thrown away and the backup is checked.
const TIDY_DAYS: u64 = 7;

/// What is known about the backups so far. Times are Unix seconds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub last_success: Option<u64>,
    /// Bytes the last backup added.
    pub last_added: u64,
    /// Bytes of all files in the last backup.
    pub last_total: u64,
    /// Some files could not be read during the last backup.
    pub incomplete: bool,
    /// Why the last attempt failed, in the user's language. Empty after a success.
    pub error: String,
    /// When an attempt last failed for another reason than a missing target.
    pub last_failure: Option<u64>,
    /// The target was not there at the last attempt.
    pub missing: bool,
    pub set_up: Option<u64>,
    pub last_tidy: Option<u64>,
    pub last_notice: Option<u64>,
}

/// Where a running backup is, for the settings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub percent: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Done,
    /// No target is set up, or the backups are switched off.
    Off,
    NotDue,
    /// Another backup is running.
    Busy,
    /// Drive not plugged in, server out of reach.
    Missing,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl State {
    pub fn load(paths: &Paths) -> Self {
        fs::read_to_string(&paths.state)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn save(&self, paths: &Paths) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        config::write_private(&paths.state, &text)
    }

    /// Whether it is time for the next backup.
    pub fn due(&self, interval: Interval, now: u64) -> bool {
        // The timer does not hit the minute: without the slack, a daily backup would move on
        // by a quarter of an hour every day.
        const SLACK: u64 = 10 * 60;
        if self
            .last_failure
            .is_some_and(|last| last <= now && now - last < RETRY)
        {
            return false;
        }
        match self.last_success {
            // A clock that was set back must not stop the backups.
            Some(last) if last <= now => now - last + SLACK >= interval.seconds(),
            _ => true,
        }
    }

    /// Whether the user has to hear that there was no backup for long. At most once a day.
    fn missing_notice_due(&self, interval: Interval, now: u64) -> bool {
        let limit = (MISSING_DAYS * DAY).max(2 * interval.seconds());
        let since = self.last_success.or(self.set_up).unwrap_or(now);
        now.saturating_sub(since) >= limit && self.notice_allowed(now)
    }

    fn notice_allowed(&self, now: u64) -> bool {
        self.last_notice
            .is_none_or(|last| last > now || now - last >= DAY)
    }
}

/// Progress of the running backup, `None` if none is running.
pub fn progress(paths: &Paths) -> Option<Progress> {
    // Only the lock tells: a file left behind by a crash does not count.
    if !matches!(try_lock(paths), Ok(None)) {
        return None;
    }
    let text = fs::read_to_string(&paths.progress).unwrap_or_default();
    Some(serde_json::from_str(&text).unwrap_or_default())
}

/// Like [`try_lock`], but does not stumble over [`progress`], which takes the lock for a moment.
fn lock(paths: &Paths) -> Result<Option<File>, String> {
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(lock) = try_lock(paths)? {
            return Ok(Some(lock));
        }
    }
    Ok(None)
}

fn open_lock(path: &Path) -> Result<File, String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(fail)?;
    }
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(fail)
}

/// Only a busy lock means another backup is running. A full drive or a broken runtime
/// directory must reach the caller as an error instead of silently disabling the timer.
fn try_lock(paths: &Paths) -> Result<Option<File>, String> {
    let file = open_lock(&paths.lock)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(format!("{}: {e}", paths.lock.display())),
    }
}

/// Held only while changing the configuration. The schedule can change even during
/// a long backup, without a stale copy of the config switching the target back.
fn config_lock(paths: &Paths) -> Result<File, String> {
    let file = open_lock(&paths.lock.with_extension("config.lock"))?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}

pub fn schedule(paths: &Paths, enabled: bool, interval: Interval) -> Result<(), String> {
    let _changes = config_lock(paths)?;
    Config {
        enabled,
        interval,
        ..Config::load(paths)?
    }
    .save(paths)
}

/// Prepares `target` for backups with `password` and remembers both. A backup that is already
/// there is taken over if the password fits, e.g. after a new installation.
pub fn set_up(paths: &Paths, target: Target, password: &str) -> Result<(), String> {
    if password.chars().count() < 8 {
        return Err(vexel_i18n::t("backup.err_password_short"));
    }
    let _lock = lock(paths)?.ok_or_else(|| vexel_i18n::t("backup.err_busy"))?;
    if let Target::Folder(folder) = &target {
        if !folder.is_dir() {
            return Err(vexel_i18n::tf(
                "backup.err_no_folder",
                &[("path", &folder.display().to_string())],
            ));
        }
    }
    target.check_location(&paths.home)?;
    Config::load(paths)?;
    // Kept beside the current one until everything worked.
    let key = paths.key.with_extension("key.new");
    config::write_private(&key, password)?;
    let result = Restic::new(paths, &target, &key)
        .open_or_create()
        .map_err(|failure| failure.message(&target))
        .and_then(|()| remember_target(paths, target, &key));
    if result.is_err() {
        let _ = fs::remove_file(&key);
    }
    result
}

fn remember_target(paths: &Paths, target: Target, key: &Path) -> Result<(), String> {
    let _changes = config_lock(paths)?;
    let config = Config {
        enabled: true,
        target: Some(target),
        ..Config::load(paths)?
    };
    config::with_rollback(&paths.key, || {
        fs::rename(key, &paths.key).map_err(|e| e.to_string())?;
        config::with_rollback(&paths.config, || {
            config.save(paths)?;
            State {
                set_up: Some(now()),
                ..State::default()
            }
            .save(paths)
        })
    })
}

/// Makes a backup; with `if_due` only when the chosen time has passed.
pub fn run(paths: &Paths, if_due: bool) -> Result<Outcome, String> {
    // Load the target only after setup has also published its matching password.
    let Some(_lock) = lock(paths)? else {
        return Ok(Outcome::Busy);
    };
    let config = Config::load(paths)?;
    let Some(target) = config.target.clone() else {
        return Ok(Outcome::Off);
    };
    if if_due && !config.enabled {
        return Ok(Outcome::Off);
    }
    let mut state = State::load(paths);
    if if_due && !state.due(config.interval, now()) {
        return Ok(Outcome::NotDue);
    }

    let _ = fs::remove_file(&paths.progress);
    let restic = Restic::new(paths, &target, &paths.key);
    let result = back_up(paths, &config, &restic, &mut state);
    let _ = fs::remove_file(&paths.progress);

    let now = now();
    let outcome = match result {
        Ok(()) => {
            state.error.clear();
            state.missing = false;
            state.last_failure = None;
            if state.incomplete {
                let warning = vexel_i18n::t("backup.err_incomplete");
                if if_due && state.notice_allowed(now) {
                    state.last_notice = Some(now);
                    notify("backup.notice_incomplete", &warning);
                }
                Err(warning)
            } else {
                state.last_notice = None;
                Ok(Outcome::Done)
            }
        }
        Err(Failure::Missing) => {
            state.error = Failure::Missing.message(&target);
            state.missing = true;
            if if_due && state.missing_notice_due(config.interval, now) {
                state.last_notice = Some(now);
                notify("backup.notice_missing", &state.error);
            }
            Ok(Outcome::Missing)
        }
        Err(failure) => {
            if failure == Failure::NoSpace {
                // What this attempt has written is of no use and only takes up space.
                let _ = restic.prune_full_target();
            }
            state.error = failure.message(&target);
            state.missing = false;
            state.last_failure = Some(now);
            if if_due && state.notice_allowed(now) {
                state.last_notice = Some(now);
                notify("backup.notice_failed", &state.error);
            }
            Err(state.error.clone())
        }
    };
    state.save(paths)?;
    outcome
}

fn back_up(
    paths: &Paths,
    config: &Config,
    restic: &Restic<'_>,
    state: &mut State,
) -> Result<(), Failure> {
    restic.check_reachable()?;
    // Locks of a backup that was cut off (power loss); those of a running one stay.
    restic.unlock_stale()?;
    let done = restic.backup(config, |percent| {
        let text = serde_json::to_string(&Progress { percent }).unwrap_or_default();
        let _ = config::write_private(&paths.progress, &text);
    })?;
    let now = now();
    state.last_success = Some(now);
    state.last_added = done.added;
    state.last_total = done.total;
    state.incomplete = done.incomplete;
    // Saved at once: if tidying up fails or is cut off, there still was a backup.
    let _ = state.save(paths);

    // A series of partial backups must not retire the last complete one.
    if done.incomplete {
        return Ok(());
    }

    let tidy = state
        .last_tidy
        .is_none_or(|last| last > now || now - last >= TIDY_DAYS * DAY);
    restic.forget_old()?;
    if tidy {
        restic.prune()?;
        restic.check()?;
        state.last_tidy = Some(now);
    }
    Ok(())
}

fn notify(title: &str, body: &str) {
    vexel_ui::send_desktop_notification_and_wait("VEXEL Backup", &vexel_i18n::t(title), body);
}

/// Shows the backups as folders in VEXEL Files until its window is closed.
pub fn browse(paths: &Paths) -> Result<(), String> {
    let config = Config::load(paths)?;
    let target = config
        .target
        .ok_or_else(|| vexel_i18n::t("backup.err_not_set_up"))?;
    let restic = Restic::new(paths, &target, &paths.key);
    let text = |failure: Failure| failure.message(&target);
    restic.check_reachable().map_err(text)?;
    let mount = restic.mount(&paths.mount).map_err(text)?;
    // The home folder in the newest backup.
    let latest = paths.mount.join("snapshots/latest");
    let home = latest.join(paths.home.strip_prefix("/").unwrap_or(&paths.home));
    let start: PathBuf = [home, latest, paths.mount.clone()]
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap_or_else(|| paths.mount.clone());
    let files = std::process::Command::new("vexel-files")
        .arg(start)
        .status()
        .map_err(|e| format!("vexel-files: {e}"));
    drop(mount);
    files.map(|_| ())
}

/// Whether `folder` is on the same file system as the home folder: a backup there is lost
/// together with the disk.
pub fn on_same_disk(paths: &Paths, folder: &Path) -> bool {
    let device = |p: &Path| fs::metadata(p).map(|m| m.dev());
    matches!((device(folder), device(&paths.home)), (Ok(a), Ok(b)) if a == b)
}

/// Mounted drives and network shares a backup could go to.
pub fn mounted_drives() -> Vec<PathBuf> {
    parse_mounts(&fs::read_to_string("/proc/self/mounts").unwrap_or_default())
}

fn parse_mounts(mounts: &str) -> Vec<PathBuf> {
    let mut drives: Vec<PathBuf> = mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(' ').skip(1);
            let (at, kind, options) = (fields.next()?, fields.next()?, fields.next()?);
            let removable = ["/run/media/", "/media/", "/mnt/"]
                .iter()
                .any(|root| at.starts_with(root));
            let writable = options.split(',').any(|o| o == "rw");
            (removable && writable && kind != "autofs").then(|| PathBuf::from(unescape(at)))
        })
        .collect();
    drives.sort();
    drives.dedup();
    drives
}

/// `\040` and the like in `/proc/self/mounts`.
fn unescape(field: &str) -> String {
    let mut out = Vec::with_capacity(field.len());
    let bytes = field.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let octal = bytes
            .get(i + 1..i + 4)
            .filter(|_| bytes[i] == b'\\')
            .and_then(|d| std::str::from_utf8(d).ok())
            .and_then(|d| u8::from_str_radix(d, 8).ok());
        match octal {
            Some(byte) => {
                out.push(byte);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests;
