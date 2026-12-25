use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::{Config, Paths, Target, DEFAULT_EXCLUDES};

/// Marks our snapshots: others in the same repository are never thrown away.
const TAG: &str = "vexel";

#[derive(Debug, PartialEq)]
pub enum Failure {
    /// Drive not plugged in, server out of reach.
    Missing,
    WrongPassword,
    /// The target is full.
    NoSpace,
    /// restic is not installed.
    NoRestic,
    Other(String),
}

impl Failure {
    pub fn message(&self, target: &Target) -> String {
        let target = target.to_string();
        match self {
            Self::Missing => vexel_i18n::tf("backup.err_missing", &[("target", &target)]),
            Self::WrongPassword => vexel_i18n::t("backup.err_wrong_password"),
            Self::NoSpace => vexel_i18n::tf("backup.err_no_space", &[("target", &target)]),
            Self::NoRestic => vexel_i18n::t("backup.err_no_restic"),
            Self::Other(text) => text.clone(),
        }
    }
}

pub struct Summary {
    pub added: u64,
    pub total: u64,
    pub incomplete: bool,
}

pub struct Restic<'a> {
    paths: &'a Paths,
    target: &'a Target,
    key: &'a Path,
}

/// restic's exit codes.
const INCOMPLETE: i32 = 3;
const NO_REPOSITORY: i32 = 10;
const WRONG_PASSWORD: i32 = 12;

impl<'a> Restic<'a> {
    pub fn new(paths: &'a Paths, target: &'a Target, key: &'a Path) -> Self {
        Self { paths, target, key }
    }

    fn command(&self) -> Command {
        // Keeps the machine awake while it runs, where logind lets us.
        let mut cmd = if can_inhibit() {
            let mut cmd = Command::new("systemd-inhibit");
            cmd.args([
                "--what=idle",
                "--who=VEXEL Backup",
                "--why=Backup",
                "restic",
            ]);
            cmd
        } else {
            Command::new("restic")
        };
        cmd.arg("--repo")
            .arg(self.target.repository())
            .arg("--password-file")
            .arg(self.key)
            .env("LC_ALL", "C.UTF-8")
            .stdin(Stdio::null());
        if matches!(self.target, Target::Ssh { .. }) {
            // Nobody is there to answer questions. A new server is taken as it is, a known
            // one that suddenly has another key is refused.
            cmd.arg("--option").arg(
                "sftp.args=-o BatchMode=yes -o ConnectTimeout=15 -o ServerAliveInterval=30 \
                 -o StrictHostKeyChecking=accept-new",
            );
        }
        cmd
    }

    fn run(&self, args: &[&str]) -> Result<(), Failure> {
        let out = self
            .command()
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(start_failed)?;
        if out.status.success() {
            return Ok(());
        }
        Err(classify(
            out.status.code(),
            &String::from_utf8_lossy(&out.stderr),
        ))
    }

    /// The folder of the repository, if it is on a file system of ours.
    fn local(&self) -> Option<PathBuf> {
        matches!(self.target, Target::Folder(_)).then(|| PathBuf::from(self.target.repository()))
    }

    pub fn open_or_create(&self) -> Result<(), Failure> {
        match self.run(&["cat", "config"]) {
            Err(Failure::Missing) => {}
            other => return other,
        }
        self.run(&["init"])
    }

    /// Whether the backup is there and the password fits.
    pub fn check_reachable(&self) -> Result<(), Failure> {
        // An empty mount point looks like this too.
        if self
            .local()
            .is_some_and(|dir| !dir.join("config").is_file())
        {
            return Err(Failure::Missing);
        }
        self.run(&["cat", "config"])
    }

    pub fn unlock_stale(&self) -> Result<(), Failure> {
        self.run(&["unlock"])
    }

    pub fn backup(&self, config: &Config, progress: impl Fn(u8)) -> Result<Summary, Failure> {
        self.target
            .check_location(&self.paths.home)
            .map_err(Failure::Other)?;
        let mut cmd = self.command();
        cmd.args(["backup", "--json", "--tag", TAG])
            // Mounted shares and drives below the home folder are not part of it.
            .args(["--one-file-system", "--exclude-caches"]);
        for pattern in DEFAULT_EXCLUDES {
            cmd.arg("--exclude").arg(self.paths.home.join(pattern));
        }
        for pattern in &config.exclude {
            cmd.arg("--exclude").arg(pattern);
        }
        let mut child = cmd
            .arg("--")
            .arg(&self.paths.home)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(start_failed)?;

        // Read beside stdout: with many unreadable files the pipe would fill up.
        let errors = child.stderr.take().map(|mut stderr| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = stderr.read_to_string(&mut text);
                text
            })
        });
        let mut summary = None;
        let mut shown = None;
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                match parse_line(&line) {
                    Some(Line::Percent(percent)) if shown != Some(percent) => {
                        shown = Some(percent);
                        progress(percent);
                    }
                    Some(Line::Summary { added, total }) => summary = Some((added, total)),
                    _ => {}
                }
            }
        }
        let status = child.wait().map_err(|e| Failure::Other(e.to_string()))?;
        let errors = errors.and_then(|t| t.join().ok()).unwrap_or_default();
        let incomplete = status.code() == Some(INCOMPLETE);
        match summary {
            Some((added, total)) if status.success() || incomplete => Ok(Summary {
                added,
                total,
                incomplete,
            }),
            _ => Err(classify(status.code(), &errors)),
        }
    }

    /// Throws old backups away: all of the last day stay, then one per day, week and month.
    /// The space is only freed by [`Self::prune`].
    pub fn forget_old(&self) -> Result<(), Failure> {
        self.run(&[
            "forget",
            "--tag",
            TAG,
            "--keep-within",
            "1d",
            "--keep-daily",
            "14",
            "--keep-weekly",
            "8",
            "--keep-monthly",
            "12",
        ])
    }

    /// Frees the space nothing uses any more. (`forget --prune` does so only if it throws
    /// something away itself.)
    pub fn prune(&self) -> Result<(), Failure> {
        self.run(&["prune"])
    }

    /// Like [`Self::prune`], but does not need free space: only deletes.
    pub fn prune_full_target(&self) -> Result<(), Failure> {
        self.run(&["prune", "--max-repack-size", "0"])
    }

    pub fn check(&self) -> Result<(), Failure> {
        self.run(&["check"])
    }

    /// Mounts all backups at `dir` until the result is dropped.
    pub fn mount(&self, dir: &Path) -> Result<Mount, Failure> {
        let other = |e: std::io::Error| Failure::Other(format!("{}: {e}", dir.display()));
        // Left over from a crash.
        unmount(dir);
        fs::create_dir_all(dir).map_err(other)?;
        let child = self
            .command()
            .arg("mount")
            .arg(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(start_failed)?;
        let mut mount = Mount {
            child,
            dir: dir.to_path_buf(),
        };
        let deadline = Instant::now() + Duration::from_secs(60);
        while !dir.join("snapshots").is_dir() {
            if let Ok(Some(status)) = mount.child.try_wait() {
                let mut text = String::new();
                if let Some(mut stderr) = mount.child.stderr.take() {
                    let _ = stderr.read_to_string(&mut text);
                }
                return Err(classify(status.code(), &text));
            }
            if Instant::now() > deadline {
                return Err(Failure::Missing);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(mount)
    }
}

pub struct Mount {
    child: Child,
    dir: PathBuf,
}

impl Drop for Mount {
    fn drop(&mut self) {
        unmount(&self.dir);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                let _ = fs::remove_dir(&self.dir);
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Also while a program still has a file open there ("lazy").
fn unmount(dir: &Path) {
    let _ = Command::new("fusermount3")
        .args(["-u", "-z", "--"])
        .arg(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn can_inhibit() -> bool {
    Command::new("systemd-inhibit")
        .args(["--what=idle", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn start_failed(e: std::io::Error) -> Failure {
    if e.kind() == std::io::ErrorKind::NotFound {
        Failure::NoRestic
    } else {
        Failure::Other(format!("restic: {e}"))
    }
}

fn classify(code: Option<i32>, stderr: &str) -> Failure {
    match code {
        Some(NO_REPOSITORY) => return Failure::Missing,
        Some(WRONG_PASSWORD) => return Failure::WrongPassword,
        // systemd-inhibit could not start it.
        Some(127) => return Failure::NoRestic,
        _ => {}
    }
    let lower = stderr.to_lowercase();
    let unreachable = [
        "no route to host",
        "could not resolve hostname",
        "connection refused",
        "connection timed out",
        "network is unreachable",
    ];
    if unreachable.iter().any(|t| lower.contains(t)) {
        return Failure::Missing;
    }
    if lower.contains("no space left on device") || lower.contains("disk quota exceeded") {
        return Failure::NoSpace;
    }
    if lower.contains("permission denied (") {
        return Failure::Other(vexel_i18n::t("backup.err_ssh_key"));
    }
    // The last line says what went wrong, the ones before how it got there.
    let last = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("restic");
    // With `--json` it is wrapped.
    let unwrapped = serde_json::from_str::<Value>(last)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_string));
    let last = unwrapped.as_deref().unwrap_or(last);
    Failure::Other(last.trim_start_matches("Fatal: ").to_string())
}

#[derive(Debug, PartialEq)]
enum Line {
    Percent(u8),
    Summary { added: u64, total: u64 },
}

fn parse_line(line: &str) -> Option<Line> {
    let value: Value = serde_json::from_str(line).ok()?;
    match value["message_type"].as_str()? {
        "status" => {
            let done = value["percent_done"].as_f64()?.clamp(0.0, 1.0);
            Some(Line::Percent((done * 100.0) as u8))
        }
        "summary" => Some(Line::Summary {
            added: value["data_added"].as_u64().unwrap_or(0),
            total: value["total_bytes_processed"].as_u64().unwrap_or(0),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_of_restic_is_understood() {
        let status = r#"{"message_type":"status","percent_done":0.426,"total_files":9}"#;
        assert_eq!(parse_line(status), Some(Line::Percent(42)));
        let summary = r#"{"message_type":"summary","files_new":3,"data_added":1200,"total_bytes_processed":5000,"snapshot_id":"ab"}"#;
        assert_eq!(
            parse_line(summary),
            Some(Line::Summary {
                added: 1200,
                total: 5000
            })
        );
        assert_eq!(parse_line("open repository"), None);
    }

    #[test]
    fn failures_tell_a_missing_target_from_a_real_problem() {
        assert_eq!(classify(Some(10), ""), Failure::Missing);
        assert_eq!(classify(Some(12), ""), Failure::WrongPassword);
        let ssh = "subprocess ssh: ssh: connect to host nas port 22: No route to host\nFatal: unable to open repository";
        assert_eq!(classify(Some(1), ssh), Failure::Missing);
        let full = r#"{"message_type":"exit_error","code":1,"message":"Fatal: unable to save snapshot: write /x: no space left on device"}"#;
        assert_eq!(classify(Some(1), full), Failure::NoSpace);
        let other = r#"{"message_type":"exit_error","code":1,"message":"Fatal: ungewöhnlich"}"#;
        for text in [other, "vorher\nFatal: ungewöhnlich\n\n"] {
            assert_eq!(
                classify(Some(1), text),
                Failure::Other("ungewöhnlich".into())
            );
        }
    }
}
