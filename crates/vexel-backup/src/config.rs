use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Name of the folder made in the target.
const REPO_DIR: &str = "vexel-backup";

/// The files of this program.
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    /// The password of the backup, readable only by the user.
    pub key: PathBuf,
    pub state: PathBuf,
    pub lock: PathBuf,
    pub progress: PathBuf,
    pub mount: PathBuf,
}

impl Paths {
    pub fn from_env() -> Option<Self> {
        let dir = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let home = dir("HOME")?;
        let config = dir("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let state = dir("XDG_STATE_HOME").unwrap_or_else(|| home.join(".local/state"));
        let runtime = dir("XDG_RUNTIME_DIR").unwrap_or_else(|| state.join("vexel"));
        Some(Self {
            config: config.join("vexel/backup.toml"),
            key: config.join("vexel/backup.key"),
            state: state.join("vexel/backup.json"),
            lock: runtime.join("vexel-backup.lock"),
            progress: runtime.join("vexel-backup.progress"),
            mount: runtime.join("vexel-backup"),
            home,
        })
    }
}

/// Writes a file only the user can read, in one step.
pub(crate) fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(fail)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    let _ = fs::remove_file(&tmp);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(fail)?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .map_err(fail)
}

/// Keep the old inode alongside a file replaced by rename, until the other setup
/// files have also been saved. Rolling back must work even when the drive is full.
pub(crate) fn with_rollback(
    path: &Path,
    change: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let old = path.with_added_extension(format!("previous-{}", std::process::id()));
    let existed = match fs::hard_link(path, &old) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let result = change();
    if let Err(error) = &result {
        let restore = if existed {
            fs::rename(&old, path)
        } else {
            fs::remove_file(path)
        };
        if let Err(e) = restore {
            if existed || e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("{error}\n{}: {e}", old.display()));
            }
        }
    }
    if existed {
        // Also after a no-op rename when the original was never replaced.
        let _ = fs::remove_file(old);
    }
    result
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interval {
    Hourly,
    #[default]
    Daily,
    Weekly,
}

impl Interval {
    pub const ALL: [Self; 3] = [Self::Hourly, Self::Daily, Self::Weekly];

    pub fn seconds(self) -> u64 {
        match self {
            Self::Hourly => 60 * 60,
            Self::Daily => 24 * 60 * 60,
            Self::Weekly => 7 * 24 * 60 * 60,
        }
    }
}

/// Where the backups go.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Target {
    /// A folder on another drive or a mounted network share.
    Folder(PathBuf),
    /// `[user@]host:path` through SSH.
    Ssh { host: String, path: String },
}

impl Target {
    /// A link (including the repository directory itself) may start pointing below HOME
    /// after setup. Restic would then back up its own growing data on every run.
    pub(crate) fn check_location(&self, home: &Path) -> Result<(), String> {
        let Self::Folder(folder) = self else {
            return Ok(());
        };
        let resolve = |p: &Path| fs::canonicalize(p).map_err(|e| format!("{}: {e}", p.display()));
        let home = resolve(home)?;
        let folder = resolve(folder)?;
        let repo = folder.join(REPO_DIR);
        if folder.starts_with(&home) || (repo.is_symlink() && resolve(&repo)?.starts_with(&home)) {
            return Err(vexel_i18n::t("backup.err_inside_home"));
        }
        Ok(())
    }

    /// Understands an absolute path and `[user@]host:path`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.starts_with('/') {
            return Ok(Self::Folder(PathBuf::from(text)));
        }
        let (host, path) = text
            .split_once(':')
            .ok_or_else(|| vexel_i18n::t("backup.err_target"))?;
        // Handed to ssh: a host that starts with a dash would be an option there.
        let host_ok = !host.is_empty()
            && !host.starts_with('-')
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "@.-_".contains(c));
        if !host_ok || path.contains(char::is_control) {
            return Err(vexel_i18n::t("backup.err_target"));
        }
        // SSH distinguishes the root folder (host:/) from the user home (host:).
        let trimmed = path.trim_end_matches('/');
        let path = if trimmed.is_empty() && path.starts_with('/') {
            "/"
        } else {
            trimmed
        };
        Ok(Self::Ssh {
            host: host.to_string(),
            path: path.to_string(),
        })
    }

    /// The repository as restic wants it.
    pub(crate) fn repository(&self) -> String {
        match self {
            Self::Folder(folder) => folder.join(REPO_DIR).display().to_string(),
            Self::Ssh { host, path } if path.is_empty() => format!("sftp:{host}:{REPO_DIR}"),
            Self::Ssh { host, path } if path == "/" => format!("sftp:{host}:/{REPO_DIR}"),
            Self::Ssh { host, path } => format!("sftp:{host}:{path}/{REPO_DIR}"),
        }
    }
}

impl TryFrom<String> for Target {
    type Error = String;

    fn try_from(text: String) -> Result<Self, String> {
        Self::parse(&text)
    }
}

impl From<Target> for String {
    fn from(target: Target) -> Self {
        target.to_string()
    }
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Folder(folder) => write!(f, "{}", folder.display()),
            Self::Ssh { host, path } => write!(f, "{host}:{path}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub enabled: bool,
    pub interval: Interval,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    /// Patterns left out besides [`DEFAULT_EXCLUDES`], as restic's `--exclude` takes them.
    pub exclude: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: Interval::default(),
            target: None,
            exclude: Vec::new(),
        }
    }
}

/// Left out, relative to the home folder: what programs make again by themselves.
pub(crate) const DEFAULT_EXCLUDES: &[&str] = &[
    ".cache",
    ".local/share/Trash",
    ".local/share/containers",
    ".local/share/flatpak",
    ".local/share/Steam/steamapps",
    ".var/app/*/cache",
    ".cargo/registry",
    ".rustup",
    ".npm",
    "go/pkg",
    "**/node_modules",
];

impl Config {
    /// The defaults if there is no file yet. A file that cannot be read is an error, so that
    /// it is not overwritten and nobody believes the backups were running.
    pub fn load(paths: &Paths) -> Result<Self, String> {
        match fs::read_to_string(&paths.config) {
            Ok(text) => toml::from_str(&text).map_err(|e| {
                vexel_i18n::tf(
                    "backup.err_config",
                    &[
                        ("path", &paths.config.display().to_string()),
                        ("error", e.message()),
                    ],
                )
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", paths.config.display())),
        }
    }

    pub fn save(&self, paths: &Paths) -> Result<(), String> {
        let text = toml::to_string(self).map_err(|e| e.to_string())?;
        write_private(&paths.config, &text)
    }
}
