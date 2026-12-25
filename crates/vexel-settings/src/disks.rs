//! Formatting drives and writing disk images for the Disks page.
//!
//! Everything goes through UDisks2 on the system bus: `Block.Format`,
//! `PartitionTable.CreatePartitionAndFormat` and `Block.OpenDevice`. UDisks does its own
//! polkit checks, which the vexel-polkit agent answers, so this process never runs anything
//! as root and never opens a device node itself.
//!
//! Safety: the page only offers these actions for disks that `system_disk_flags` (in
//! vexel-protocol) did not mark as system, and [`check_target`] repeats that check on a
//! fresh `lsblk` right before anything is changed, so a stick that was swapped for another
//! device in the meantime is not touched.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vexel_protocol::sys::tools::{format_bytes_human, DiskDevice, DisksSnapshot};
use zbus::blocking::{Connection, Proxy};
use zbus::proxy::{CacheProperties, MethodFlags};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::waker::WakeSender;

const DEST: &str = "org.freedesktop.UDisks2";
const ROOT_PATH: &str = "/org/freedesktop/UDisks2";
const MANAGER_PATH: &str = "/org/freedesktop/UDisks2/Manager";
const MANAGER_IFACE: &str = "org.freedesktop.UDisks2.Manager";
const BLOCK_IFACE: &str = "org.freedesktop.UDisks2.Block";
const TABLE_IFACE: &str = "org.freedesktop.UDisks2.PartitionTable";
const FS_IFACE: &str = "org.freedesktop.UDisks2.Filesystem";
const CRYPT_IFACE: &str = "org.freedesktop.UDisks2.Encrypted";
const JOB_IFACE: &str = "org.freedesktop.UDisks2.Job";
const OBJMGR_IFACE: &str = "org.freedesktop.DBus.ObjectManager";

/// GPT "Microsoft basic data" (exFAT, FAT, NTFS) and "Linux filesystem" (ext4).
const GPT_BASIC_DATA: &str = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7";
const GPT_LINUX_FS: &str = "0fc63daf-8483-4772-8e79-3d69d8477de4";
/// The first partition starts at 1 MiB, like every partitioning tool does today.
const FIRST_PARTITION_OFFSET: u64 = 1024 * 1024;
const COPY_CHUNK: usize = 4 * 1024 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FsKind {
    #[default]
    Exfat,
    Fat32,
    Ext4,
    Ntfs,
}

impl FsKind {
    pub const ALL: [FsKind; 4] = [FsKind::Exfat, FsKind::Fat32, FsKind::Ext4, FsKind::Ntfs];

    /// The type name UDisks2 (`Block.Format`) expects.
    pub fn udisks_type(self) -> &'static str {
        match self {
            FsKind::Exfat => "exfat",
            FsKind::Fat32 => "vfat",
            FsKind::Ext4 => "ext4",
            FsKind::Ntfs => "ntfs",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            FsKind::Exfat => "exFAT",
            FsKind::Fat32 => "FAT32",
            FsKind::Ext4 => "ext4",
            FsKind::Ntfs => "NTFS",
        }
    }

    /// i18n key of the one-line description under the name.
    pub fn desc_key(self) -> &'static str {
        match self {
            FsKind::Exfat => "settings.disks.fs_exfat_desc",
            FsKind::Fat32 => "settings.disks.fs_fat32_desc",
            FsKind::Ext4 => "settings.disks.fs_ext4_desc",
            FsKind::Ntfs => "settings.disks.fs_ntfs_desc",
        }
    }

    fn gpt_type(self) -> &'static str {
        match self {
            FsKind::Ext4 => GPT_LINUX_FS,
            _ => GPT_BASIC_DATA,
        }
    }

    /// The tool UDisks runs for it (shown when it is missing).
    pub fn mkfs_tool(self) -> &'static str {
        match self {
            FsKind::Exfat => "mkfs.exfat",
            FsKind::Fat32 => "mkfs.vfat",
            FsKind::Ext4 => "mkfs.ext4",
            FsKind::Ntfs => "mkfs.ntfs",
        }
    }

    /// exFAT for sticks and external drives (Windows and macOS read it), ext4 otherwise.
    pub fn default_for(dev: &DiskDevice) -> FsKind {
        if dev.removable || matches!(dev.transport.as_str(), "USB" | "MMC" | "SDIO") {
            FsKind::Exfat
        } else {
            FsKind::Ext4
        }
    }

    /// Longest label the file system stores, in the unit it counts.
    pub fn max_label(self) -> usize {
        match self {
            FsKind::Exfat => 15, // UTF-16 code units
            FsKind::Fat32 => 11, // bytes, ASCII only
            FsKind::Ext4 => 16,  // bytes
            FsKind::Ntfs => 128, // UTF-16 code units
        }
    }
}

/// Checks `label` against what `fs` can store; an empty label is fine.
pub fn validate_label(fs: FsKind, label: &str) -> Result<(), String> {
    let too_long = || {
        Err(vexel_i18n::tf(
            "settings.disks.err_label_long",
            &[("fs", fs.name()), ("max", &fs.max_label().to_string())],
        ))
    };
    let bad_chars = |chars: &str| {
        Err(vexel_i18n::tf(
            "settings.disks.err_label_chars",
            &[("fs", fs.name()), ("chars", chars)],
        ))
    };
    if label.chars().any(char::is_control) {
        return bad_chars("⏎");
    }
    match fs {
        FsKind::Fat32 => {
            const FORBIDDEN: &str = "*?.,;:/\\|+=<>[]\"";
            if label
                .chars()
                .any(|c| !c.is_ascii() || FORBIDDEN.contains(c))
            {
                return bad_chars("ä ö ü * ? . , ; : / \\ | + = < > [ ] \"");
            }
            if label.len() > fs.max_label() {
                return too_long();
            }
        }
        FsKind::Exfat => {
            const FORBIDDEN: &str = "*?/\\|:<>\"";
            if label.chars().any(|c| FORBIDDEN.contains(c)) {
                return bad_chars("* ? / \\ | : < > \"");
            }
            if label.encode_utf16().count() > fs.max_label() {
                return too_long();
            }
        }
        FsKind::Ext4 => {
            if label.len() > fs.max_label() {
                return too_long();
            }
        }
        FsKind::Ntfs => {
            if label.encode_utf16().count() > fs.max_label() {
                return too_long();
            }
        }
    }
    Ok(())
}

/// The disk (and maybe partition) an operation was confirmed for, as the page showed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskTarget {
    pub disk_path: String,
    pub model: String,
    pub size_bytes: u64,
    /// `None`: the whole disk.
    pub part_path: Option<String>,
}

impl DiskTarget {
    pub fn of(dev: &DiskDevice, part_path: Option<String>) -> Self {
        Self {
            disk_path: dev.path.clone(),
            model: dev.model.clone(),
            size_bytes: dev.size_bytes,
            part_path,
        }
    }

    /// `/dev/sdb1` or `/dev/sdb`: what gets formatted.
    pub fn device(&self) -> &str {
        self.part_path.as_deref().unwrap_or(&self.disk_path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskOp {
    Format {
        target: DiskTarget,
        fs: FsKind,
        label: String,
        erase: bool,
    },
    WriteImage {
        target: DiskTarget,
        image: PathBuf,
    },
}

/// Worker → UI.
#[derive(Debug, Clone, PartialEq)]
pub enum DiskJobEvent {
    /// What is happening now (already translated).
    Phase(String),
    /// Bytes done of `total`; `cancellable` when Cancel would stop it now.
    Progress {
        done: u64,
        total: u64,
        cancellable: bool,
    },
    Done(Result<String, String>),
}

/// The target as it is right now: still there, the same drive (model and size), not
/// system, writable, and the partition still on it.
pub fn check_target<'a>(snap: &'a DisksSnapshot, t: &DiskTarget) -> Result<&'a DiskDevice, String> {
    let dev = snap
        .devices
        .iter()
        .find(|d| d.path == t.disk_path)
        .filter(|d| d.model == t.model && d.size_bytes == t.size_bytes)
        .ok_or_else(|| vexel_i18n::tf("settings.disks.err_gone", &[("dev", &t.disk_path)]))?;
    if dev.system {
        return Err(vexel_i18n::tf(
            "settings.disks.err_system",
            &[("dev", &dev.path)],
        ));
    }
    if dev.read_only {
        return Err(vexel_i18n::tf(
            "settings.disks.err_read_only",
            &[("dev", &dev.path)],
        ));
    }
    if let Some(part) = &t.part_path {
        if !dev.partitions.iter().any(|p| &p.path == part) {
            return Err(vexel_i18n::tf("settings.disks.err_gone", &[("dev", part)]));
        }
    }
    Ok(dev)
}

/// Whether `image` lives on a file system of `dev` (writing would destroy its own source).
pub fn image_on_disk(image: &Path, dev: &DiskDevice) -> bool {
    dev.partitions.iter().any(|p| {
        !p.mountpoint.is_empty() && p.mountpoint != "[SWAP]" && image.starts_with(&p.mountpoint)
    })
}

/// Size check for an image of `image_size` bytes on a disk of `disk_size` bytes.
pub fn check_image_size(image_size: u64, disk_size: u64) -> Result<(), String> {
    if image_size == 0 {
        return Err(vexel_i18n::t("settings.disks.err_image_empty"));
    }
    if image_size > disk_size {
        return Err(vexel_i18n::tf(
            "settings.disks.err_image_too_big",
            &[
                ("image", &format_bytes_human(image_size)),
                ("disk", &format_bytes_human(disk_size)),
            ],
        ));
    }
    Ok(())
}

/// UDisks2 / D-Bus error → sentence for the user. The raw text is kept as detail only for
/// errors without a specific message.
pub fn describe_error(name: &str, msg: &str) -> String {
    let short = name.rsplit('.').next().unwrap_or(name);
    let lower = msg.to_ascii_lowercase();
    match short {
        "NotAuthorized"
        | "NotAuthorizedCanObtain"
        | "NotAuthorizedDismissed"
        | "AccessDenied"
        | "PermissionDenied"
        | "AuthFailed" => vexel_i18n::t("settings.disks.err_denied"),
        "DeviceBusy" => vexel_i18n::t("settings.disks.err_busy"),
        "Cancelled" | "AlreadyCancelled" => vexel_i18n::t("settings.disks.err_cancelled"),
        "ServiceUnknown" | "NameHasNoOwner" | "Spawn.ServiceNotFound" => {
            vexel_i18n::t("settings.disks.err_no_service")
        }
        "Timedout" | "Timeout" | "NoReply" => vexel_i18n::t("settings.disks.err_timeout"),
        _ if lower.contains("busy") || lower.contains("in use") || lower.contains("is mounted") => {
            vexel_i18n::t("settings.disks.err_busy")
        }
        _ if lower.contains("not authorized") || lower.contains("not permitted") => {
            vexel_i18n::t("settings.disks.err_denied")
        }
        _ => {
            let detail = if msg.trim().is_empty() {
                name
            } else {
                msg.trim()
            };
            vexel_i18n::tf("settings.disks.err_failed", &[("detail", detail)])
        }
    }
}

fn dbus_err(e: zbus::Error) -> String {
    match &e {
        zbus::Error::MethodError(name, msg, _) => {
            describe_error(name.as_str(), msg.as_deref().unwrap_or(""))
        }
        zbus::Error::FDO(fdo) => {
            use zbus::DBusError;
            describe_error(fdo.name().as_str(), fdo.description().unwrap_or(""))
        }
        _ => vexel_i18n::tf("settings.disks.err_failed", &[("detail", &e.to_string())]),
    }
}

// -----------------------------------------------------------------------------
// File picker (vexel-files --choose)
// -----------------------------------------------------------------------------

/// `$VEXEL_FILES_BIN`, else `vexel-files` next to us (dev builds), else from `PATH`.
fn files_bin() -> PathBuf {
    if let Some(bin) = std::env::var_os("VEXEL_FILES_BIN").filter(|b| !b.is_empty()) {
        return PathBuf::from(bin);
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("vexel-files")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("vexel-files"))
}

/// Escapes the separators of the picker's `--filter` syntax (as vexel-portal does).
fn escape_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '|' | ';' | '=' | ' ' | '\n' | '\r' => {
                out.push_str(&format!("%{:02X}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

const IMAGE_GLOBS: [&str; 4] = ["*.iso", "*.img", "*.raw", "*.bin"];

pub fn picker_argv(title: &str, accept: &str, filter_label: &str, globs: &[&str]) -> Vec<String> {
    let globs = globs
        .iter()
        .map(|g| format!("glob:{g}"))
        .collect::<Vec<_>>()
        .join(";");
    vec![
        "--choose".into(),
        "open".into(),
        format!("--title={title}"),
        format!("--accept-label={accept}"),
        format!("--filter={}|{globs}", escape_field(filter_label)),
    ]
}

/// First local `file://` URI the picker printed, as a path.
pub fn parse_picker_output(stdout: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let uri = stdout
        .lines()
        .find(|l| l.starts_with("file://"))?
        .trim_end();
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    if !rest.starts_with('/') {
        return None;
    }
    let raw = rest.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(raw[i + 1]), hex(raw[i + 2])) {
                bytes.push((h << 4 | l) as u8);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    Some(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

/// Runs the picker (blocking): `Ok(None)` when the user cancelled.
pub fn pick_image() -> Result<Option<PathBuf>, String> {
    pick_file(
        &vexel_i18n::t("settings.disks.pick_title"),
        &vexel_i18n::t("settings.disks.pick_accept"),
        &vexel_i18n::t("settings.disks.pick_filter"),
        &IMAGE_GLOBS,
    )
}

/// Asks for a file. `Ok(None)` if none was picked.
pub fn pick_file(
    title: &str,
    accept: &str,
    filter_label: &str,
    globs: &[&str],
) -> Result<Option<PathBuf>, String> {
    let argv = picker_argv(title, accept, filter_label, globs);
    let out = std::process::Command::new(files_bin())
        .args(&argv)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| vexel_i18n::tf("settings.disks.err_picker", &[("detail", &e.to_string())]))?;
    if !out.status.success() {
        return Ok(None);
    }
    Ok(parse_picker_output(&String::from_utf8_lossy(&out.stdout)))
}

// -----------------------------------------------------------------------------
// UDisks2
// -----------------------------------------------------------------------------

fn proxy<'a>(conn: &'a Connection, path: &str, iface: &'static str) -> Result<Proxy<'a>, String> {
    zbus::blocking::proxy::Builder::<Proxy<'a>>::new(conn)
        .destination(DEST)
        .and_then(|b| b.path(path.to_string()))
        .and_then(|b| b.interface(iface))
        .map(|b| b.cache_properties(CacheProperties::No))
        .and_then(|b| b.build())
        .map_err(dbus_err)
}

/// Options for calls that may ask polkit: let the agent show its dialog.
fn auth_opts<'a>() -> std::collections::HashMap<&'static str, Value<'a>> {
    let mut o = std::collections::HashMap::new();
    o.insert("auth.no_user_interaction", Value::from(false));
    o
}

fn call_auth<R>(
    p: &Proxy<'_>,
    method: &str,
    body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
) -> Result<R, String>
where
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    p.call_with_flags::<_, _, R>(method, MethodFlags::AllowInteractiveAuth.into(), body)
        .map_err(dbus_err)?
        .ok_or_else(|| format!("{method}: no reply"))
}

/// `/dev/sdb` → UDisks2 block object, checked against its `Device` property.
fn resolve_block(conn: &Connection, dev_path: &str) -> Result<OwnedObjectPath, String> {
    let manager = proxy(conn, MANAGER_PATH, MANAGER_IFACE)?;
    let mut spec = std::collections::HashMap::new();
    spec.insert("path", Value::from(dev_path));
    let found: Vec<OwnedObjectPath> = manager
        .call("ResolveDevice", &(spec, auth_opts()))
        .map_err(dbus_err)?;
    for obj in found {
        let block = proxy(conn, obj.as_str(), BLOCK_IFACE)?;
        let dev: Vec<u8> = block.get_property("Device").map_err(dbus_err)?;
        let dev = String::from_utf8_lossy(dev.split(|b| *b == 0).next().unwrap_or_default());
        if dev == dev_path {
            return Ok(obj);
        }
    }
    Err(vexel_i18n::tf(
        "settings.disks.err_gone",
        &[("dev", dev_path)],
    ))
}

/// `Manager.CanFormat`: `Err(tool)` when UDisks lacks the mkfs program.
fn can_format(conn: &Connection, fs: FsKind) -> Result<(), String> {
    let manager = proxy(conn, MANAGER_PATH, MANAGER_IFACE)?;
    match manager.call::<_, _, (bool, String)>("CanFormat", &(fs.udisks_type(),)) {
        Ok((true, _)) => Ok(()),
        Ok((false, tool)) => Err(if tool.is_empty() {
            fs.mkfs_tool().to_string()
        } else {
            tool
        }),
        // Older UDisks without CanFormat: let Format report it.
        Err(_) => Ok(()),
    }
}

/// Which file systems UDisks can create here (`CanFormat`); queried by the tools worker.
pub fn query_fs_support() -> Vec<(FsKind, Option<String>)> {
    let Ok(conn) = Connection::system() else {
        return FsKind::ALL.iter().map(|&f| (f, None)).collect();
    };
    FsKind::ALL
        .iter()
        .map(|&f| (f, can_format(&conn, f).err()))
        .collect()
}

/// Unmounts every file system on `obj` (and inside an unlocked LUKS container on it), then
/// locks that container.
fn release_block(conn: &Connection, obj: &str) -> Result<(), String> {
    if let Ok(crypt) = proxy(conn, obj, CRYPT_IFACE) {
        if let Ok(clear) = crypt.get_property::<OwnedObjectPath>("CleartextDevice") {
            if clear.as_str() != "/" {
                release_block(conn, clear.as_str())?;
                call_auth::<()>(&crypt, "Lock", &(auth_opts(),))?;
            }
        }
    }
    if let Ok(fs) = proxy(conn, obj, FS_IFACE) {
        if let Ok(mps) = fs.get_property::<Vec<Vec<u8>>>("MountPoints") {
            if !mps.is_empty() {
                call_auth::<()>(&fs, "Unmount", &(auth_opts(),))?;
            }
        }
    }
    Ok(())
}

/// Frees `target` for exclusive use: the partition, or the disk and all its partitions.
fn release_target(conn: &Connection, disk_obj: &str, part_obj: Option<&str>) -> Result<(), String> {
    if let Some(part) = part_obj {
        return release_block(conn, part);
    }
    if let Ok(table) = proxy(conn, disk_obj, TABLE_IFACE) {
        if let Ok(parts) = table.get_property::<Vec<OwnedObjectPath>>("Partitions") {
            for p in parts {
                release_block(conn, p.as_str())?;
            }
        }
    }
    release_block(conn, disk_obj)
}

/// Polls UDisks jobs on `obj` (e.g. `format-erase`) once a second for progress, and
/// cancels them when asked. Stops when `stop` is set.
fn watch_jobs(
    obj: String,
    tx: WakeSender<DiskJobEvent>,
    cancel: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    let Ok(conn) = Connection::system() else {
        return;
    };
    let Ok(root) = proxy(&conn, ROOT_PATH, OBJMGR_IFACE) else {
        return;
    };
    let mut cancel_sent = false;
    while !stop.load(Ordering::SeqCst) {
        type Objects = std::collections::HashMap<
            OwnedObjectPath,
            std::collections::HashMap<String, std::collections::HashMap<String, OwnedValue>>,
        >;
        if let Ok(objects) = root.call::<_, _, Objects>("GetManagedObjects", &()) {
            for path in objects
                .keys()
                .filter(|p| p.as_str().starts_with("/org/freedesktop/UDisks2/jobs/"))
            {
                let Ok(job) = proxy(&conn, path.as_str(), JOB_IFACE) else {
                    continue;
                };
                let on_target = job
                    .get_property::<Vec<OwnedObjectPath>>("Objects")
                    .is_ok_and(|o| o.iter().any(|p| p.as_str() == obj));
                if !on_target {
                    continue;
                }
                let cancellable = job.get_property::<bool>("Cancelable").unwrap_or(false);
                if cancel.load(Ordering::SeqCst) && cancellable && !cancel_sent {
                    cancel_sent = true;
                    let _ = call_auth::<()>(&job, "Cancel", &(auth_opts(),));
                }
                if job.get_property::<bool>("ProgressValid").unwrap_or(false) {
                    let frac = job
                        .get_property::<f64>("Progress")
                        .unwrap_or(0.0)
                        .clamp(0.0, 1.0);
                    let total = job.get_property::<u64>("Bytes").unwrap_or(0).max(1);
                    let _ = tx.send(DiskJobEvent::Progress {
                        done: (frac * total as f64) as u64,
                        total,
                        cancellable,
                    });
                }
            }
        }
        for _ in 0..10 {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Options for `Block.Format`; `fs` is `None` for a partition table.
fn format_opts<'a>(
    fs: Option<FsKind>,
    label: Option<&'a str>,
    erase: bool,
) -> std::collections::HashMap<&'static str, Value<'a>> {
    let mut o = auth_opts();
    o.insert("tear-down", Value::from(true));
    o.insert("update-partition-type", Value::from(true));
    if let Some(l) = label.filter(|l| !l.is_empty()) {
        o.insert("label", Value::from(l));
    }
    if erase {
        o.insert("erase", Value::from("zero"));
    }
    // mkfs gives the top directory to root: nobody else could save anything on the drive.
    if fs == Some(FsKind::Ext4) {
        o.insert("take-ownership", Value::from(true));
    }
    o
}

fn run_format(
    conn: &Connection,
    target: &DiskTarget,
    fs: FsKind,
    label: &str,
    erase: bool,
    tx: &WakeSender<DiskJobEvent>,
    cancel: &Arc<AtomicBool>,
) -> Result<String, String> {
    validate_label(fs, label)?;
    if let Err(tool) = can_format(conn, fs) {
        return Err(vexel_i18n::tf(
            "settings.disks.err_missing_tool",
            &[("fs", fs.name()), ("tool", &tool)],
        ));
    }
    let disk_obj = resolve_block(conn, &target.disk_path)?;
    let part_obj = match &target.part_path {
        Some(p) => Some(resolve_block(conn, p)?),
        None => None,
    };
    let _ = tx.send(DiskJobEvent::Phase(vexel_i18n::t(
        "settings.disks.phase_unmount",
    )));
    release_target(
        conn,
        disk_obj.as_str(),
        part_obj.as_ref().map(|p| p.as_str()),
    )?;

    let fmt_obj = part_obj.clone().unwrap_or_else(|| disk_obj.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = erase.then(|| {
        let (obj, tx, cancel, stop) = (
            fmt_obj.as_str().to_string(),
            tx.clone(),
            cancel.clone(),
            stop.clone(),
        );
        std::thread::Builder::new()
            .name("vexel-disk-jobs".into())
            .spawn(move || watch_jobs(obj, tx, cancel, stop))
            .ok()
    });
    let _ = tx.send(DiskJobEvent::Phase(vexel_i18n::t(if erase {
        "settings.disks.phase_erase"
    } else {
        "settings.disks.phase_format"
    })));

    let res = (|| {
        let block = proxy(conn, fmt_obj.as_str(), BLOCK_IFACE)?;
        if target.part_path.is_some() {
            return call_auth::<()>(
                &block,
                "Format",
                &(fs.udisks_type(), format_opts(Some(fs), Some(label), erase)),
            );
        }
        // Whole disk: fresh GPT, then one partition over all of it.
        call_auth::<()>(&block, "Format", &("gpt", format_opts(None, None, erase)))?;
        if cancel.load(Ordering::SeqCst) {
            return Err(vexel_i18n::t("settings.disks.err_cancelled"));
        }
        let _ = tx.send(DiskJobEvent::Phase(vexel_i18n::t(
            "settings.disks.phase_format",
        )));
        let table = proxy(conn, disk_obj.as_str(), TABLE_IFACE)?;
        let mut fmt = format_opts(Some(fs), Some(label), false);
        fmt.remove("tear-down");
        let args = (
            FIRST_PARTITION_OFFSET,
            0u64, // the rest of the disk
            fs.gpt_type(),
            "",
            auth_opts(),
            fs.udisks_type(),
            fmt,
        );
        // The PartitionTable interface can show up a moment after Format returns.
        let mut tries = 0;
        loop {
            match table.call_with_flags::<_, _, OwnedObjectPath>(
                "CreatePartitionAndFormat",
                MethodFlags::AllowInteractiveAuth.into(),
                &args,
            ) {
                Ok(_) => break Ok(()),
                Err(zbus::Error::MethodError(name, _, _))
                    if tries < 10
                        && ["UnknownInterface", "UnknownMethod", "UnknownObject"]
                            .iter()
                            .any(|n| name.as_str().ends_with(n)) =>
                {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(300));
                }
                Err(e) => break Err(dbus_err(e)),
            }
        }
    })();
    stop.store(true, Ordering::SeqCst);
    if let Some(Some(h)) = watcher {
        let _ = h.join();
    }
    res?;
    let name = if label.is_empty() {
        fs.name().to_string()
    } else {
        format!("„{label}“ ({})", fs.name())
    };
    Ok(vexel_i18n::tf(
        "settings.disks.done_format",
        &[("dev", target.device()), ("name", &name)],
    ))
}

fn run_write(
    conn: &Connection,
    target: &DiskTarget,
    dev: &DiskDevice,
    image: &Path,
    tx: &WakeSender<DiskJobEvent>,
    cancel: &Arc<AtomicBool>,
) -> Result<String, String> {
    let io_err =
        |e: std::io::Error| vexel_i18n::tf("settings.disks.err_io", &[("detail", &e.to_string())]);
    let mut src = File::open(image).map_err(io_err)?;
    let meta = src.metadata().map_err(io_err)?;
    if !meta.is_file() {
        return Err(vexel_i18n::t("settings.disks.err_image_not_file"));
    }
    let total = meta.len();
    check_image_size(total, dev.size_bytes)?;
    let canonical = image.canonicalize().unwrap_or_else(|_| image.to_path_buf());
    if image_on_disk(&canonical, dev) {
        return Err(vexel_i18n::t("settings.disks.err_image_on_target"));
    }

    let disk_obj = resolve_block(conn, &target.disk_path)?;
    let _ = tx.send(DiskJobEvent::Phase(vexel_i18n::t(
        "settings.disks.phase_unmount",
    )));
    release_target(conn, disk_obj.as_str(), None)?;

    let block = proxy(conn, disk_obj.as_str(), BLOCK_IFACE)?;
    let mut opts = auth_opts();
    opts.insert(
        "flags",
        Value::from(libc::O_EXCL | libc::O_SYNC | libc::O_CLOEXEC),
    );
    let fd: zbus::zvariant::OwnedFd = call_auth(&block, "OpenDevice", &("w", opts))?;
    let mut dst = File::from(std::os::fd::OwnedFd::from(fd));

    let _ = tx.send(DiskJobEvent::Phase(vexel_i18n::tf(
        "settings.disks.phase_write",
        &[(
            "image",
            &image
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        )],
    )));
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut done: u64 = 0;
    let mut last_report = Instant::now() - PROGRESS_EVERY;
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = dst.sync_all();
            drop(dst);
            let _ = call_auth::<()>(&block, "Rescan", &(auth_opts(),));
            return Err(vexel_i18n::t("settings.disks.err_write_cancelled"));
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_err(e)),
        };
        dst.write_all(&buf[..n]).map_err(io_err)?;
        done += n as u64;
        if last_report.elapsed() >= PROGRESS_EVERY {
            last_report = Instant::now();
            let _ = tx.send(DiskJobEvent::Progress {
                done,
                total,
                cancellable: true,
            });
        }
    }
    if done != total {
        return Err(vexel_i18n::t("settings.disks.err_image_changed"));
    }
    let _ = tx.send(DiskJobEvent::Progress {
        done,
        total,
        cancellable: false,
    });
    let _ = tx.send(DiskJobEvent::Phase(vexel_i18n::t(
        "settings.disks.phase_sync",
    )));
    dst.sync_all().map_err(io_err)?;
    drop(dst);
    // The kernel re-reads the partition table when the last writer closes; ask anyway.
    let _ = call_auth::<()>(&block, "Rescan", &(auth_opts(),));
    Ok(vexel_i18n::tf(
        "settings.disks.done_write",
        &[
            (
                "image",
                &image
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            ),
            ("dev", &target.disk_path),
        ],
    ))
}

/// Runs `op` on the calling (worker) thread; blocks while polkit asks for a password.
pub fn run_op(
    op: &DiskOp,
    tx: &WakeSender<DiskJobEvent>,
    cancel: &Arc<AtomicBool>,
) -> Result<String, String> {
    let target = match op {
        DiskOp::Format { target, .. } | DiskOp::WriteImage { target, .. } => target,
    };
    // Re-check on a fresh lsblk: same drive, still not system.
    let snap = vexel_protocol::sys::tools::query_disks_snapshot();
    let dev = check_target(&snap, target)?.clone();
    let conn = Connection::system()
        .map_err(|e| vexel_i18n::tf("settings.disks.err_failed", &[("detail", &e.to_string())]))?;
    match op {
        DiskOp::Format {
            fs, label, erase, ..
        } => run_format(&conn, target, *fs, label, *erase, tx, cancel),
        DiskOp::WriteImage { image, .. } => run_write(&conn, target, &dev, image, tx, cancel),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vexel_protocol::sys::tools::DiskPartition;

    fn part(path: &str, mp: &str) -> DiskPartition {
        DiskPartition {
            name: path.trim_start_matches("/dev/").into(),
            path: path.into(),
            label: String::new(),
            fstype: "exfat".into(),
            size_bytes: 1 << 30,
            fsused_bytes: None,
            fssize_bytes: None,
            mountpoint: mp.into(),
            removable: true,
        }
    }

    #[test]
    fn ext4_drives_belong_to_the_user() {
        let owned = |fs| format_opts(fs, Some("DATA"), false).contains_key("take-ownership");
        assert!(owned(Some(FsKind::Ext4)));
        // No owners on these, and none for the partition table.
        assert!(!owned(Some(FsKind::Exfat)));
        assert!(!owned(None));
    }

    fn stick() -> DiskDevice {
        DiskDevice {
            name: "sdb".into(),
            path: "/dev/sdb".into(),
            model: "Ultra".into(),
            size_bytes: 32_000_000_000,
            removable: true,
            transport: "USB".into(),
            partitions: vec![part("/dev/sdb1", "/run/media/ml/STICK")],
            system: false,
            read_only: false,
        }
    }

    #[test]
    fn labels_follow_file_system_limits() {
        assert!(validate_label(FsKind::Fat32, "").is_ok());
        assert!(validate_label(FsKind::Fat32, "USB_STICK").is_ok());
        assert!(
            validate_label(FsKind::Fat32, "ABCDEFGHIJKL").is_err(),
            "12 > 11"
        );
        assert!(validate_label(FsKind::Fat32, "Müll").is_err(), "non-ASCII");
        assert!(validate_label(FsKind::Fat32, "A.B").is_err());
        assert!(
            validate_label(FsKind::Exfat, "Urlaubsfotos 26").is_ok(),
            "15 chars"
        );
        assert!(validate_label(FsKind::Exfat, "Urlaubsfotos 2026").is_err());
        assert!(validate_label(FsKind::Exfat, "Bilder äöü").is_ok());
        assert!(validate_label(FsKind::Exfat, "a/b").is_err());
        assert!(validate_label(FsKind::Ext4, "sixteen-chars-ok").is_ok());
        assert!(
            validate_label(FsKind::Ext4, "äääääääää").is_err(),
            "18 bytes"
        );
        assert!(validate_label(FsKind::Ntfs, &"x".repeat(128)).is_ok());
        assert!(validate_label(FsKind::Ntfs, &"x".repeat(129)).is_err());
        assert!(validate_label(FsKind::Ntfs, "a\nb").is_err());
    }

    #[test]
    fn exfat_is_the_default_for_removable_and_usb_drives() {
        let mut d = stick();
        assert_eq!(FsKind::default_for(&d), FsKind::Exfat);
        d.removable = false; // USB HDDs often report rm=0
        assert_eq!(FsKind::default_for(&d), FsKind::Exfat);
        d.transport = "SATA".into();
        assert_eq!(FsKind::default_for(&d), FsKind::Ext4);
    }

    #[test]
    fn target_is_rechecked_against_a_fresh_listing() {
        let dev = stick();
        let t = DiskTarget::of(&dev, Some("/dev/sdb1".into()));
        let mut snap = DisksSnapshot {
            devices: vec![dev.clone()],
        };
        assert!(check_target(&snap, &t).is_ok());
        // Another stick now sits at /dev/sdb.
        snap.devices[0].model = "Other".into();
        assert!(check_target(&snap, &t).is_err());
        snap.devices[0] = dev.clone();
        snap.devices[0].system = true;
        assert!(check_target(&snap, &t).is_err(), "became a system disk");
        snap.devices[0] = dev.clone();
        snap.devices[0].read_only = true;
        assert!(check_target(&snap, &t).is_err());
        snap.devices[0] = dev.clone();
        snap.devices[0].partitions.clear();
        assert!(check_target(&snap, &t).is_err(), "partition gone");
        snap.devices.clear();
        assert!(check_target(&snap, &t).is_err(), "unplugged");
    }

    #[test]
    fn image_checks() {
        let dev = stick();
        assert!(image_on_disk(
            Path::new("/run/media/ml/STICK/nixos.iso"),
            &dev
        ));
        assert!(!image_on_disk(
            Path::new("/home/ml/Downloads/nixos.iso"),
            &dev
        ));
        assert!(
            !image_on_disk(Path::new("/run/media/ml/STICK2/x.iso"), &dev),
            "path prefix, not string prefix"
        );
        assert!(check_image_size(1 << 30, dev.size_bytes).is_ok());
        assert!(check_image_size(dev.size_bytes, dev.size_bytes).is_ok());
        assert!(check_image_size(dev.size_bytes + 1, dev.size_bytes).is_err());
        assert!(check_image_size(0, dev.size_bytes).is_err());
    }

    #[test]
    fn picker_round_trip() {
        let argv = picker_argv(
            "Abbild wählen",
            "Öffnen",
            "Abbilder (*.iso, *.img)",
            &IMAGE_GLOBS,
        );
        assert_eq!(&argv[..2], ["--choose", "open"]);
        assert!(argv.contains(&"--title=Abbild wählen".to_string()));
        assert!(argv.iter().any(|a| a
            == "--filter=Abbilder%20(*.iso,%20*.img)|glob:*.iso;glob:*.img;glob:*.raw;glob:*.bin"));
        assert_eq!(
            parse_picker_output("file:///home/ml/Downloads/my%20image.iso\nfilter 0\n"),
            Some(PathBuf::from("/home/ml/Downloads/my image.iso"))
        );
        assert_eq!(parse_picker_output(""), None);
        assert_eq!(parse_picker_output("file://host/x.iso\n"), None);
    }

    #[test]
    fn errors_are_translated() {
        let denied = describe_error(
            "org.freedesktop.UDisks2.Error.NotAuthorizedDismissed",
            "dismissed",
        );
        assert_eq!(denied, vexel_i18n::t("settings.disks.err_denied"));
        assert_eq!(
            describe_error(
                "org.freedesktop.UDisks2.Error.Failed",
                "Error unmounting /dev/sdb1: target is busy"
            ),
            vexel_i18n::t("settings.disks.err_busy")
        );
        assert_eq!(
            describe_error("org.freedesktop.UDisks2.Error.DeviceBusy", ""),
            vexel_i18n::t("settings.disks.err_busy")
        );
        let other = describe_error("org.freedesktop.UDisks2.Error.Failed", "mkfs failed: bad");
        assert!(other.contains("mkfs failed: bad"), "{other}");
    }
}
