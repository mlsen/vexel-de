use std::env;
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::fs_ops::{exit_text, home_dir};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkProtocol {
    Smb,
    Nfs,
}

impl NetworkProtocol {
    pub fn badge(self) -> &'static str {
        match self {
            NetworkProtocol::Smb => "SMB",
            NetworkProtocol::Nfs => "NFS",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            NetworkProtocol::Smb => "SMB / CIFS",
            NetworkProtocol::Nfs => "NFS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountBackend {
    Kernel,
    Gvfs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkMount {
    pub protocol: NetworkProtocol,
    pub source: String,
    pub mount_point: PathBuf,
    pub label: String,
    pub host: String,
    pub share: String,
    pub backend: MountBackend,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkBookmark {
    pub label: String,
    pub protocol: NetworkProtocol,
    pub host: String,
    pub share: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub domain: String,
}

impl NetworkBookmark {
    pub fn display_uri(&self) -> String {
        match self.protocol {
            NetworkProtocol::Smb => {
                if self.username.is_empty() {
                    format!("smb://{}/{}", self.host, self.share.trim_start_matches('/'))
                } else {
                    format!(
                        "smb://{}@{}/{}",
                        self.username,
                        self.host,
                        self.share.trim_start_matches('/')
                    )
                }
            }
            NetworkProtocol::Nfs => {
                let exp = normalize_nfs_export(&self.share);
                format!("nfs://{}{exp}", self.host)
            }
        }
    }

    pub fn matches_mount(&self, m: &NetworkMount) -> bool {
        if self.protocol != m.protocol || !self.host.eq_ignore_ascii_case(&m.host) {
            return false;
        }
        match self.protocol {
            NetworkProtocol::Smb => self
                .share
                .trim_matches('/')
                .eq_ignore_ascii_case(m.share.trim_matches('/')),
            NetworkProtocol::Nfs => {
                normalize_nfs_export(&self.share) == normalize_nfs_export(&m.share)
            }
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct BookmarksFile {
    #[serde(default)]
    shares: Vec<NetworkBookmark>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedNetworkUri {
    pub protocol: NetworkProtocol,
    pub host: String,
    pub share: String,
    pub subpath: String,
    pub username: String,
    pub domain: String,
}

#[derive(Debug, Clone)]
pub struct ConnectRequest {
    pub protocol: NetworkProtocol,
    pub host: String,
    pub share: String,
    pub subpath: String,
    pub username: String,
    pub domain: String,
    pub password: String,
    pub save_bookmark: bool,
}

#[derive(Debug)]
pub enum NetworkEvent {
    Mounted {
        target_path: PathBuf,
        label: String,
        bookmark: Option<NetworkBookmark>,
    },
    MountError(String),
    Unmounted {
        mount_point: PathBuf,
        label: String,
    },
    UnmountError(String),
    SharesDiscovered {
        protocol: NetworkProtocol,
        host: String,
        shares: Vec<String>,
    },
    DiscoverError(String),
}

pub fn normalize_nfs_export(export: &str) -> String {
    let trimmed = export.trim();
    if trimmed.is_empty() {
        "/".to_string()
    } else if trimmed.starts_with('/') {
        trimmed.trim_end_matches('/').to_string().if_empty_then("/")
    } else {
        format!("/{}", trimmed.trim_end_matches('/'))
    }
}

trait StrExt {
    fn if_empty_then(self, fallback: &str) -> String;
}

impl StrExt for String {
    fn if_empty_then(self, fallback: &str) -> String {
        if self.is_empty() {
            fallback.to_string()
        } else {
            self
        }
    }
}

/// Parses SMB (`smb://...`, `\\host\share`) and NFS (`nfs://host/export`, `host:/export`) URIs.
pub fn parse_network_uri(raw: &str) -> Option<ParsedNetworkUri> {
    let input = raw.trim();
    if input.is_empty() {
        return None;
    }

    // Windows UNC syntax: \\server\share\optional\subpath
    if let Some(rest) = input.strip_prefix("\\\\") {
        let normalized = rest.replace('\\', "/");
        let mut parts = normalized.split('/').filter(|s| !s.is_empty());
        let host = parts.next()?.to_string();
        let share = parts.next().unwrap_or("").to_string();
        let subpath = parts.collect::<Vec<_>>().join("/");
        return Some(ParsedNetworkUri {
            protocol: NetworkProtocol::Smb,
            host,
            share,
            subpath,
            username: String::new(),
            domain: String::new(),
        });
    }

    let lower = input.to_ascii_lowercase();
    if lower.starts_with("smb://") || lower.starts_with("cifs://") {
        let idx = input.find("://")? + 3;
        let rest = &input[idx..];
        let (auth_host, path_part) = match rest.find('/') {
            Some(pos) => (&rest[..pos], &rest[pos + 1..]),
            None => (rest, ""),
        };
        let (domain, username, host) = split_auth_host(auth_host);
        if host.is_empty() {
            return None;
        }
        let mut parts = path_part.split('/').filter(|s| !s.is_empty());
        let share = parts.next().unwrap_or("").to_string();
        let subpath = parts.collect::<Vec<_>>().join("/");
        return Some(ParsedNetworkUri {
            protocol: NetworkProtocol::Smb,
            host,
            share,
            subpath,
            username,
            domain,
        });
    }

    if lower.starts_with("nfs://") {
        let rest = &input[6..];
        let (host_part, path_part) = match rest.find('/') {
            Some(pos) => (&rest[..pos], &rest[pos..]),
            None => (rest, ""),
        };
        let host = host_part.trim().to_string();
        if host.is_empty() {
            return None;
        }
        let share = if path_part.is_empty() {
            String::new()
        } else {
            normalize_nfs_export(path_part)
        };
        return Some(ParsedNetworkUri {
            protocol: NetworkProtocol::Nfs,
            host,
            share,
            subpath: String::new(),
            username: String::new(),
            domain: String::new(),
        });
    }

    // Classic NFS syntax: host:/export/path (avoid matching local paths or schemes)
    if !input.starts_with('/') && !input.contains("://") {
        if let Some((host, export)) = input.split_once(":/") {
            let host = host.trim();
            if !host.is_empty() && !host.contains('/') && !host.contains(' ') {
                return Some(ParsedNetworkUri {
                    protocol: NetworkProtocol::Nfs,
                    host: host.to_string(),
                    share: normalize_nfs_export(&format!("/{export}")),
                    subpath: String::new(),
                    username: String::new(),
                    domain: String::new(),
                });
            }
        }
    }

    None
}

fn split_auth_host(auth_host: &str) -> (String, String, String) {
    if let Some((auth, host)) = auth_host.rsplit_once('@') {
        if let Some((dom, user)) = auth.split_once(';') {
            (
                dom.trim().to_string(),
                user.trim().to_string(),
                host.trim().to_string(),
            )
        } else {
            (
                String::new(),
                auth.trim().to_string(),
                host.trim().to_string(),
            )
        }
    } else {
        (String::new(), String::new(), auth_host.trim().to_string())
    }
}

fn unescape_proc_mounts(s: &str) -> String {
    s.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

fn percent_decode(s: &str) -> String {
    String::from_utf8_lossy(&crate::dnd::percent_decode_bytes(s.as_bytes())).into_owned()
}

pub fn parse_proc_mounts(content: &str) -> Vec<NetworkMount> {
    let mut mounts = Vec::new();
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(dev) = parts.next() else { continue };
        let Some(target) = parts.next() else { continue };
        let Some(fstype) = parts.next() else { continue };

        let target_path = PathBuf::from(unescape_proc_mounts(target));
        let source = unescape_proc_mounts(dev);

        match fstype {
            "cifs" | "smb3" => {
                let trimmed = source.trim_start_matches('/');
                let mut segs = trimmed.splitn(2, '/');
                let host = segs.next().unwrap_or("").to_string();
                let share = segs.next().unwrap_or("").trim_matches('/').to_string();
                let label = if !share.is_empty() && !host.is_empty() {
                    format!("{share} ({host})")
                } else {
                    source.clone()
                };
                mounts.push(NetworkMount {
                    protocol: NetworkProtocol::Smb,
                    source,
                    mount_point: target_path,
                    label,
                    host,
                    share,
                    backend: MountBackend::Kernel,
                });
            }
            "nfs" | "nfs4" => {
                let (host, export) = source
                    .split_once(':')
                    .map(|(h, e)| (h.to_string(), normalize_nfs_export(e)))
                    .unwrap_or_else(|| (source.clone(), "/".to_string()));
                let short_exp = export
                    .rsplit('/')
                    .find(|s| !s.is_empty())
                    .unwrap_or(&export);
                let label = if !host.is_empty() {
                    format!("{short_exp} ({host})")
                } else {
                    source.clone()
                };
                mounts.push(NetworkMount {
                    protocol: NetworkProtocol::Nfs,
                    source,
                    mount_point: target_path,
                    label,
                    host,
                    share: export,
                    backend: MountBackend::Kernel,
                });
            }
            _ => {}
        }
    }
    mounts
}

pub fn parse_gvfs_entry_name(name: &str, full_path: PathBuf) -> Option<NetworkMount> {
    if let Some(params) = name.strip_prefix("smb-share:") {
        let mut host = String::new();
        let mut share = String::new();
        for kv in params.split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                match k {
                    "server" => host = percent_decode(v),
                    "share" => share = percent_decode(v),
                    _ => {}
                }
            }
        }
        if !host.is_empty() && !share.is_empty() {
            let source = format!("smb://{host}/{share}");
            return Some(NetworkMount {
                protocol: NetworkProtocol::Smb,
                source,
                mount_point: full_path,
                label: format!("{share} ({host})"),
                host,
                share,
                backend: MountBackend::Gvfs,
            });
        }
    } else if let Some(params) = name.strip_prefix("nfs:") {
        let mut host = String::new();
        let mut prefix = String::from("/");
        for kv in params.split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                match k {
                    "host" => host = percent_decode(v),
                    "prefix" => prefix = normalize_nfs_export(&percent_decode(v)),
                    _ => {}
                }
            }
        }
        if !host.is_empty() {
            let short_exp = prefix
                .rsplit('/')
                .find(|s| !s.is_empty())
                .unwrap_or(&prefix);
            return Some(NetworkMount {
                protocol: NetworkProtocol::Nfs,
                source: format!("nfs://{host}{prefix}"),
                mount_point: full_path,
                label: format!("{short_exp} ({host})"),
                host,
                share: prefix,
                backend: MountBackend::Gvfs,
            });
        }
    }
    None
}

pub(crate) fn gvfs_runtime_dir() -> PathBuf {
    if let Ok(rt) = env::var("XDG_RUNTIME_DIR") {
        if !rt.is_empty() {
            return PathBuf::from(rt).join("gvfs");
        }
    }
    let uid = unsafe { libc::getuid() };
    PathBuf::from(format!("/run/user/{uid}/gvfs"))
}

/// Discovers all currently mounted SMB/CIFS and NFS shares from `/proc/mounts` and GVFS FUSE.
pub fn discover_network_mounts() -> Vec<NetworkMount> {
    let mut mounts = fs::read_to_string("/proc/mounts")
        .map(|s| parse_proc_mounts(&s))
        .unwrap_or_default();

    let gvfs_dir = gvfs_runtime_dir();
    if let Ok(rd) = fs::read_dir(&gvfs_dir) {
        for item in rd.flatten() {
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            if let Some(m) = parse_gvfs_entry_name(&name, path) {
                if !mounts
                    .iter()
                    .any(|existing| existing.mount_point == m.mount_point)
                {
                    mounts.push(m);
                }
            }
        }
    }

    mounts
}

/// Returns the matching `NetworkMount` if `path` resides on a mounted SMB or NFS filesystem.
pub fn find_network_mount_for_path<'a>(
    path: &Path,
    mounts: &'a [NetworkMount],
) -> Option<&'a NetworkMount> {
    mounts
        .iter()
        .filter(|m| path.starts_with(&m.mount_point))
        .max_by_key(|m| m.mount_point.as_os_str().len())
}

pub fn bookmarks_config_path() -> PathBuf {
    let base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".config"));
    base.join("vexel/network-shares.toml")
}

pub fn load_bookmarks() -> Vec<NetworkBookmark> {
    let path = bookmarks_config_path();
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    toml::from_str::<BookmarksFile>(&content)
        .map(|f| f.shares)
        .unwrap_or_default()
}

pub fn save_bookmarks(bookmarks: &[NetworkBookmark]) {
    let path = bookmarks_config_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let data = BookmarksFile {
        shares: bookmarks.to_vec(),
    };
    if let Ok(serialized) = toml::to_string_pretty(&data) {
        let _ = fs::write(&path, serialized);
    }
}

pub fn managed_mounts_root() -> PathBuf {
    let data_home = env::var("XDG_DATA_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"));
    data_home.join("vexel-files/mounts")
}

fn sanitize_name(s: &str) -> String {
    let out: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    out.trim_matches('_').to_string().if_empty_then("share")
}

fn managed_mount_point(proto: NetworkProtocol, host: &str, share: &str) -> PathBuf {
    let tag = format!(
        "{}_{}_{}",
        proto.badge().to_ascii_lowercase(),
        sanitize_name(host),
        sanitize_name(share)
    );
    managed_mounts_root().join(tag)
}

struct TempCredFile {
    path: PathBuf,
}

impl TempCredFile {
    fn create(username: &str, password: &str, domain: &str) -> Result<Self, String> {
        if username.contains(['\r', '\n', '\0'])
            || password.contains(['\r', '\n', '\0'])
            || domain.contains(['\r', '\n', '\0'])
        {
            return Err(vexel_i18n::t("files.err.net_bad_chars"));
        }
        let dir = env::var("XDG_RUNTIME_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(env::temp_dir);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("vexel-smb-cred-{}-{nonce}", std::process::id()));
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| {
                vexel_i18n::tf("files.err.net_credentials", &[("error", &e.to_string())])
            })?;
        let write_res = writeln!(f, "username={username}")
            .and_then(|_| writeln!(f, "password={password}"))
            .and_then(|_| {
                if !domain.is_empty() {
                    writeln!(f, "domain={domain}")
                } else {
                    Ok(())
                }
            });
        if let Err(e) = write_res {
            drop(f);
            let _ = fs::remove_file(&path);
            return Err(vexel_i18n::tf(
                "files.err.net_credentials",
                &[("error", &e.to_string())],
            ));
        }
        Ok(Self { path })
    }
}

fn privileged_command(program: &str) -> Option<Command> {
    vexel_protocol::privilege::privileged_command(program)
}

impl Drop for TempCredFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn has_command(bin: &str) -> bool {
    if let Ok(paths) = env::var("PATH") {
        for dir in paths.split(':') {
            let cand = Path::new(dir).join(bin);
            if cand.is_file() {
                return true;
            }
        }
    }
    Path::new("/usr/bin").join(bin).is_file()
        || Path::new("/usr/sbin").join(bin).is_file()
        || Path::new("/run/current-system/sw/bin").join(bin).is_file()
}

fn find_gvfs_mount_for(proto: NetworkProtocol, host: &str, share: &str) -> Option<PathBuf> {
    let mounts = discover_network_mounts();
    mounts
        .into_iter()
        .find(|m| {
            m.backend == MountBackend::Gvfs
                && m.protocol == proto
                && m.host.eq_ignore_ascii_case(host)
                && match proto {
                    NetworkProtocol::Smb => m
                        .share
                        .trim_matches('/')
                        .eq_ignore_ascii_case(share.trim_matches('/')),
                    NetworkProtocol::Nfs => {
                        normalize_nfs_export(&m.share) == normalize_nfs_export(share)
                    }
                }
        })
        .map(|m| m.mount_point)
}

fn run_cmd_err(out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !stderr.is_empty() {
        stderr
    } else if !stdout.is_empty() {
        stdout
    } else {
        exit_text(out.status)
    }
}

/// Mounts an SMB/CIFS or NFS share using a hybrid strategy:
/// - Reuses an already-mounted share if present
/// - For guest SMB, tries userspace GVFS (`gio mount --anonymous`) first (no root needed),
///   then falls back to kernel CIFS via `pkexec mount -t cifs`
/// - For authenticated SMB, uses `pkexec mount -t cifs` with a temporary `0600` credentials file
/// - For NFS, uses `pkexec mount -t nfs -o soft,timeo=50,retrans=2` (with `gio` fallback)
pub fn mount_network_share(req: &ConnectRequest) -> Result<PathBuf, String> {
    let host = req.host.trim();
    if host.is_empty() {
        return Err(vexel_i18n::t("files.err.net_host"));
    }

    let share = match req.protocol {
        NetworkProtocol::Smb => req.share.trim().trim_matches('/').to_string(),
        NetworkProtocol::Nfs => normalize_nfs_export(&req.share),
    };
    if req.protocol == NetworkProtocol::Smb && share.is_empty() {
        return Err(vexel_i18n::t("files.err.smb_share_required"));
    }

    // 1. Check if already mounted anywhere
    let existing = discover_network_mounts();
    if let Some(found) = existing.iter().find(|m| {
        m.protocol == req.protocol
            && m.host.eq_ignore_ascii_case(host)
            && match req.protocol {
                NetworkProtocol::Smb => m.share.trim_matches('/').eq_ignore_ascii_case(&share),
                NetworkProtocol::Nfs => normalize_nfs_export(&m.share) == share,
            }
    }) {
        let mut target = found.mount_point.clone();
        if !req.subpath.is_empty() {
            let sub = target.join(&req.subpath);
            if sub.is_dir() {
                target = sub;
            }
        }
        return Ok(target);
    }

    let mounted_root = match req.protocol {
        NetworkProtocol::Smb => mount_smb(host, &share, &req.username, &req.domain, &req.password)?,
        NetworkProtocol::Nfs => mount_nfs(host, &share)?,
    };

    if !req.subpath.is_empty() {
        let sub = mounted_root.join(&req.subpath);
        if sub.is_dir() {
            return Ok(sub);
        }
    }
    Ok(mounted_root)
}

fn mount_smb(
    host: &str,
    share: &str,
    username: &str,
    domain: &str,
    password: &str,
) -> Result<PathBuf, String> {
    // Try userspace GVFS first for anonymous/guest SMB mounts (zero polkit prompt!)
    if username.is_empty()
        && password.is_empty()
        && has_command("gio")
        && gvfs_runtime_dir().is_dir()
    {
        let uri = format!("smb://{host}/{share}");
        if let Ok(out) = Command::new("gio")
            .args(["mount", "--anonymous", &uri])
            .stdin(Stdio::null())
            .output()
        {
            if out.status.success() {
                if let Some(mp) = find_gvfs_mount_for(NetworkProtocol::Smb, host, share) {
                    return Ok(mp);
                }
            }
        }
    }

    // Kernel CIFS mount via Polkit (`pkexec mount -t cifs`)
    let Some(mut cmd) = privileged_command("mount") else {
        return Err(vexel_i18n::t("files.err.smb_tools_missing"));
    };

    let mp = managed_mount_point(NetworkProtocol::Smb, host, share);
    fs::create_dir_all(&mp)
        .map_err(|e| vexel_i18n::tf("files.err.net_folder", &[("error", &e.to_string())]))?;

    let uid = unsafe { libc::getuid() };
    let gid = unsafe { libc::getgid() };
    let unc = format!("//{host}/{share}");

    let _cred_guard;
    let opts = if !username.is_empty() {
        let cred = TempCredFile::create(username, password, domain)?;
        let o = format!(
            "credentials={},uid={uid},gid={gid},iocharset=utf8,file_mode=0644,dir_mode=0755",
            cred.path.display()
        );
        _cred_guard = Some(cred);
        o
    } else {
        _cred_guard = None;
        format!("guest,uid={uid},gid={gid},iocharset=utf8,file_mode=0644,dir_mode=0755")
    };

    let out = cmd
        .args(["-t", "cifs", &unc])
        .arg(&mp)
        .args(["-o", &opts])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            vexel_i18n::tf(
                "files.err.net_mount",
                &[("proto", "SMB"), ("error", &e.to_string())],
            )
        })?;

    if out.status.success() {
        Ok(mp)
    } else {
        let _ = fs::remove_dir(&mp);
        let msg = run_cmd_err(&out);
        if msg.contains("mount.cifs") || msg.contains("unknown filesystem type 'cifs'") {
            Err(vexel_i18n::tf(
                "files.err.net_mount",
                &[
                    ("proto", "SMB"),
                    (
                        "error",
                        &vexel_i18n::tf("files.err.tool_missing", &[("tool", "cifs-utils")]),
                    ),
                ],
            ))
        } else {
            Err(vexel_i18n::tf(
                "files.err.net_mount",
                &[("proto", "SMB"), ("error", &msg)],
            ))
        }
    }
}

fn mount_nfs(host: &str, export: &str) -> Result<PathBuf, String> {
    let source = format!("{host}:{export}");

    if let Some(mut cmd) = privileged_command("mount") {
        let mp = managed_mount_point(NetworkProtocol::Nfs, host, export);
        fs::create_dir_all(&mp)
            .map_err(|e| vexel_i18n::tf("files.err.net_folder", &[("error", &e.to_string())]))?;

        let out = cmd
            .args(["-t", "nfs", "-o", "soft,timeo=50,retrans=2", &source])
            .arg(&mp)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                vexel_i18n::tf(
                    "files.err.net_mount",
                    &[("proto", "NFS"), ("error", &e.to_string())],
                )
            })?;

        if out.status.success() {
            return Ok(mp);
        }
        let _ = fs::remove_dir(&mp);
        let err = run_cmd_err(&out);

        // If mount.nfs isn't installed, fall through to GVFS attempt if available
        if !has_command("gio") || !gvfs_runtime_dir().is_dir() {
            if err.contains("mount.nfs") || err.contains("bad option") {
                return Err(vexel_i18n::tf(
                    "files.err.net_mount",
                    &[
                        ("proto", "NFS"),
                        (
                            "error",
                            &vexel_i18n::tf("files.err.tool_missing", &[("tool", "nfs-utils")]),
                        ),
                    ],
                ));
            }
            return Err(vexel_i18n::tf(
                "files.err.net_mount",
                &[("proto", "NFS"), ("error", &err)],
            ));
        }
    }

    if has_command("gio") && gvfs_runtime_dir().is_dir() {
        let uri = format!("nfs://{host}{export}");
        let out = Command::new("gio")
            .args(["mount", &uri])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| {
                vexel_i18n::tf(
                    "files.err.net_mount",
                    &[("proto", "NFS"), ("error", &e.to_string())],
                )
            })?;
        if out.status.success() {
            if let Some(mp) = find_gvfs_mount_for(NetworkProtocol::Nfs, host, export) {
                return Ok(mp);
            }
        }
        return Err(vexel_i18n::tf(
            "files.err.net_mount",
            &[("proto", "NFS"), ("error", &run_cmd_err(&out))],
        ));
    }

    Err(vexel_i18n::t("files.err.nfs_tools_missing"))
}

pub fn unmount_network_share(mount: &NetworkMount) -> Result<(), String> {
    match mount.backend {
        MountBackend::Gvfs => {
            let out = Command::new("gio")
                .args(["mount", "-u"])
                .arg(&mount.mount_point)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| {
                    vexel_i18n::tf("files.err.unmount_failed", &[("error", &e.to_string())])
                })?;
            if out.status.success() {
                Ok(())
            } else {
                Err(vexel_i18n::tf(
                    "files.err.unmount_failed",
                    &[("error", &run_cmd_err(&out))],
                ))
            }
        }
        MountBackend::Kernel => {
            // Try user-level umount first (works for fstab `user` mounts)
            if let Ok(out) = Command::new("umount")
                .arg(&mount.mount_point)
                .stdin(Stdio::null())
                .output()
            {
                if out.status.success() {
                    cleanup_managed_mount_dir(&mount.mount_point);
                    return Ok(());
                }
            }

            let mut cmd = privileged_command("umount").ok_or_else(|| {
                vexel_i18n::tf(
                    "files.err.unmount_failed",
                    &[("error", &vexel_i18n::t("files.err.no_admin"))],
                )
            })?;
            let out = cmd
                .arg("--")
                .arg(&mount.mount_point)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| {
                    vexel_i18n::tf("files.err.unmount_failed", &[("error", &e.to_string())])
                })?;
            if out.status.success() {
                cleanup_managed_mount_dir(&mount.mount_point);
                Ok(())
            } else {
                Err(vexel_i18n::tf(
                    "files.err.unmount_failed",
                    &[("error", &run_cmd_err(&out))],
                ))
            }
        }
    }
}

fn cleanup_managed_mount_dir(mp: &Path) {
    let root = managed_mounts_root();
    if mp.starts_with(&root) {
        let _ = fs::remove_dir(mp);
    }
}

/// Probes available shares/exports on a host via `smbclient -g -L` (SMB) or `showmount -e` (NFS).
pub fn discover_remote_shares(
    protocol: NetworkProtocol,
    host: &str,
    username: &str,
    domain: &str,
    password: &str,
) -> Result<Vec<String>, String> {
    let host = host.trim();
    if host.is_empty() || host.starts_with('-') || host.chars().any(char::is_whitespace) {
        return Err(vexel_i18n::t("files.err.net_host"));
    }

    match protocol {
        NetworkProtocol::Smb => {
            if !has_command("smbclient") {
                return Err(vexel_i18n::tf(
                    "files.err.net_probe_tool",
                    &[("tool", "smbclient")],
                ));
            }
            let _cred_guard;
            let mut cmd = Command::new("smbclient");
            cmd.args(["-g", "-L", host]);
            if !username.is_empty() {
                let cred = TempCredFile::create(username, password, domain)?;
                cmd.arg("-A").arg(&cred.path);
                _cred_guard = Some(cred);
            } else {
                cmd.arg("-N");
                _cred_guard = None;
            }
            let out = cmd
                .stdin(Stdio::null())
                .output()
                .map_err(|e| vexel_i18n::tf("files.err.net_probe", &[("error", &e.to_string())]))?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let shares = parse_smbclient_shares(&stdout);
            if !shares.is_empty() {
                Ok(shares)
            } else if !out.status.success() {
                Err(vexel_i18n::tf(
                    "files.err.net_probe",
                    &[("error", &run_cmd_err(&out))],
                ))
            } else {
                Err(vexel_i18n::tf("files.err.net_no_shares", &[("host", host)]))
            }
        }
        NetworkProtocol::Nfs => {
            if !has_command("showmount") {
                return Err(vexel_i18n::tf(
                    "files.err.net_probe_tool",
                    &[("tool", "showmount")],
                ));
            }
            let out = Command::new("showmount")
                .args(["-e", "--no-headers", host])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| vexel_i18n::tf("files.err.net_probe", &[("error", &e.to_string())]))?;
            if !out.status.success() {
                return Err(vexel_i18n::tf(
                    "files.err.net_probe",
                    &[("error", &run_cmd_err(&out))],
                ));
            }
            let stdout = String::from_utf8_lossy(&out.stdout);
            let exports = parse_showmount_exports(&stdout);
            if exports.is_empty() {
                Err(vexel_i18n::tf("files.err.net_no_shares", &[("host", host)]))
            } else {
                Ok(exports)
            }
        }
    }
}

pub fn parse_smbclient_shares(stdout: &str) -> Vec<String> {
    let mut shares = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split('|');
        let kind = parts.next().unwrap_or("").trim();
        let name = parts.next().unwrap_or("").trim();
        if kind.eq_ignore_ascii_case("Disk")
            && !name.is_empty()
            && !name.ends_with('$')
            && !shares.iter().any(|s: &String| s == name)
        {
            shares.push(name.to_string());
        }
    }
    shares
}

pub fn parse_showmount_exports(stdout: &str) -> Vec<String> {
    let mut exports = Vec::new();
    for line in stdout.lines() {
        if let Some(path) = line.split_whitespace().next() {
            if path.starts_with('/') && !exports.iter().any(|e: &String| e == path) {
                exports.push(path.to_string());
            }
        }
    }
    exports
}

pub fn spawn_mount_task(req: ConnectRequest, tx: Sender<NetworkEvent>) {
    let _ = thread::Builder::new()
        .name("vexel-net-mount".into())
        .spawn(move || {
            let label = match req.protocol {
                NetworkProtocol::Smb => format!("{} ({})", req.share.trim_matches('/'), req.host),
                NetworkProtocol::Nfs => {
                    let exp = normalize_nfs_export(&req.share);
                    let short = exp.rsplit('/').find(|s| !s.is_empty()).unwrap_or(&exp);
                    format!("{short} ({})", req.host)
                }
            };
            match mount_network_share(&req) {
                Ok(target_path) => {
                    let bookmark = if req.save_bookmark {
                        Some(NetworkBookmark {
                            label: label.clone(),
                            protocol: req.protocol,
                            host: req.host.trim().to_string(),
                            share: match req.protocol {
                                NetworkProtocol::Smb => {
                                    req.share.trim().trim_matches('/').to_string()
                                }
                                NetworkProtocol::Nfs => normalize_nfs_export(&req.share),
                            },
                            username: req.username.trim().to_string(),
                            domain: req.domain.trim().to_string(),
                        })
                    } else {
                        None
                    };
                    let _ = tx.send(NetworkEvent::Mounted {
                        target_path,
                        label,
                        bookmark,
                    });
                    crate::waker::wake();
                }
                Err(e) => {
                    let _ = tx.send(NetworkEvent::MountError(e));
                    crate::waker::wake();
                }
            }
        });
}

pub fn spawn_unmount_task(mount: NetworkMount, tx: Sender<NetworkEvent>) {
    let _ = thread::Builder::new()
        .name("vexel-net-umount".into())
        .spawn(move || match unmount_network_share(&mount) {
            Ok(()) => {
                let _ = tx.send(NetworkEvent::Unmounted {
                    mount_point: mount.mount_point,
                    label: mount.label,
                });
                crate::waker::wake();
            }
            Err(e) => {
                let _ = tx.send(NetworkEvent::UnmountError(e));
                crate::waker::wake();
            }
        });
}

pub fn spawn_discover_shares_task(
    protocol: NetworkProtocol,
    host: String,
    username: String,
    domain: String,
    password: String,
    tx: Sender<NetworkEvent>,
) {
    let _ = thread::Builder::new()
        .name("vexel-net-probe".into())
        .spawn(move || {
            match discover_remote_shares(protocol, &host, &username, &domain, &password) {
                Ok(shares) => {
                    let _ = tx.send(NetworkEvent::SharesDiscovered {
                        protocol,
                        host,
                        shares,
                    });
                    crate::waker::wake();
                }
                Err(e) => {
                    let _ = tx.send(NetworkEvent::DiscoverError(e));
                    crate::waker::wake();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_smb_unc_and_nfs_uris() {
        let smb = parse_network_uri("smb://WORKGROUP;alice@nas.local/media/photos").unwrap();
        assert_eq!(smb.protocol, NetworkProtocol::Smb);
        assert_eq!(smb.domain, "WORKGROUP");
        assert_eq!(smb.username, "alice");
        assert_eq!(smb.host, "nas.local");
        assert_eq!(smb.share, "media");
        assert_eq!(smb.subpath, "photos");

        let unc = parse_network_uri(r"\\192.168.1.20\backups\2026").unwrap();
        assert_eq!(unc.protocol, NetworkProtocol::Smb);
        assert_eq!(unc.host, "192.168.1.20");
        assert_eq!(unc.share, "backups");
        assert_eq!(unc.subpath, "2026");

        let nfs = parse_network_uri("nfs://truenas.local/mnt/pool/data").unwrap();
        assert_eq!(nfs.protocol, NetworkProtocol::Nfs);
        assert_eq!(nfs.host, "truenas.local");
        assert_eq!(nfs.share, "/mnt/pool/data");

        let nfs_short = parse_network_uri("10.0.0.5:/srv/nfs/share").unwrap();
        assert_eq!(nfs_short.protocol, NetworkProtocol::Nfs);
        assert_eq!(nfs_short.host, "10.0.0.5");
        assert_eq!(nfs_short.share, "/srv/nfs/share");

        assert!(parse_network_uri("/home/ml/Code").is_none());
    }

    #[test]
    fn parses_proc_mounts_and_gvfs_entries() {
        let proc = "\
/dev/nvme0n1p2 / ext4 rw 0 0
//192.168.1.10/Media\\040Files /mnt/media cifs rw,vers=3.0 0 0
nas.local:/export/videos /mnt/videos nfs4 rw 0 0
";
        let mounts = parse_proc_mounts(proc);
        assert_eq!(mounts.len(), 2);
        assert_eq!(mounts[0].protocol, NetworkProtocol::Smb);
        assert_eq!(mounts[0].host, "192.168.1.10");
        assert_eq!(mounts[0].share, "Media Files");
        assert_eq!(mounts[0].mount_point, PathBuf::from("/mnt/media"));

        assert_eq!(mounts[1].protocol, NetworkProtocol::Nfs);
        assert_eq!(mounts[1].host, "nas.local");
        assert_eq!(mounts[1].share, "/export/videos");
        assert_eq!(mounts[1].label, "videos (nas.local)");

        let gvfs = parse_gvfs_entry_name(
            "smb-share:server=synology.local,share=bilder",
            PathBuf::from("/run/user/1000/gvfs/smb-share:server=synology.local,share=bilder"),
        )
        .unwrap();
        assert_eq!(gvfs.protocol, NetworkProtocol::Smb);
        assert_eq!(gvfs.backend, MountBackend::Gvfs);
        assert_eq!(gvfs.label, "bilder (synology.local)");

        let matched = find_network_mount_for_path(Path::new("/mnt/videos/2026/clip.mp4"), &mounts);
        assert_eq!(matched.unwrap().protocol, NetworkProtocol::Nfs);
    }

    #[test]
    fn parses_smbclient_and_showmount_outputs() {
        let smb_out = "\
Disk|Media|Movies & TV
Disk|IPC$|IPC Service
Disk|Backups|
Printer|HP|
";
        assert_eq!(parse_smbclient_shares(smb_out), vec!["Media", "Backups"]);

        let nfs_out = "\
/export/media 192.168.1.0/24
/srv/shared   *
";
        assert_eq!(
            parse_showmount_exports(nfs_out),
            vec!["/export/media", "/srv/shared"]
        );
    }
}
