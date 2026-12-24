use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{cmd_result_msg, run_cmd_timeout, run_cmd_with_stdin_timeout, run_privileged_msg};

// -----------------------------------------------------------------------------
// Printers (CUPS)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrinterInfo {
    pub name: String,
    pub state: String,
    pub is_default: bool,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintJobInfo {
    pub id: String,
    pub printer: String,
    pub user: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrintersSnapshot {
    pub cups_available: bool,
    pub printers: Vec<PrinterInfo>,
    pub jobs: Vec<PrintJobInfo>,
    pub discovered_uris: Vec<String>,
}

pub fn parse_lpstat_output(p_out: &str, d_out: &str, v_out: &str) -> Vec<PrinterInfo> {
    let default_name = d_out
        .lines()
        .find_map(|l| l.split_once(':').map(|(_, rhs)| rhs.trim().to_string()))
        .unwrap_or_default();

    let mut uris: HashMap<String, String> = parse_lpstat_devices(v_out).into_iter().collect();

    let mut printers = Vec::new();
    for line in p_out.lines() {
        let Some(rest) = line.strip_prefix("printer ") else {
            continue;
        };
        let mut parts = rest.splitn(2, ' ');
        let name = parts.next().unwrap_or("").trim().to_string();
        if name.is_empty() {
            continue;
        }
        let state = parts.next().unwrap_or("").trim().to_string();
        let uri = uris.remove(&name).unwrap_or_default();
        printers.push(PrinterInfo {
            is_default: !default_name.is_empty() && name == default_name,
            name,
            state,
            uri,
        });
    }
    printers.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.cmp(&b.name))
    });
    printers
}

pub fn parse_lpstat_jobs(o_out: &str) -> Vec<PrintJobInfo> {
    let mut jobs = Vec::new();
    for line in o_out.lines() {
        let mut toks = line.split_whitespace();
        let Some(id) = toks.next() else {
            continue;
        };
        let user = toks.next().unwrap_or("").to_string();
        let printer = id
            .rsplit_once('-')
            .map(|(p, _)| p.to_string())
            .unwrap_or_else(|| id.to_string());
        jobs.push(PrintJobInfo {
            id: id.to_string(),
            printer,
            user,
        });
    }
    jobs
}

pub fn query_printers_snapshot(discover: bool) -> PrintersSnapshot {
    let mut snap = PrintersSnapshot::default();
    let t = Duration::from_millis(1800);
    let Some(r_out) = run_cmd_timeout("lpstat", &["-r"], t) else {
        return snap;
    };
    snap.cups_available =
        r_out.status.success() && String::from_utf8_lossy(&r_out.stdout).contains("running");
    if !snap.cups_available {
        return snap;
    }

    let p_str = run_cmd_timeout("lpstat", &["-p"], t)
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let d_str = run_cmd_timeout("lpstat", &["-d"], t)
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let v_str = run_cmd_timeout("lpstat", &["-v"], t)
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    snap.printers = parse_lpstat_output(&p_str, &d_str, &v_str);

    if let Some(o_out) = run_cmd_timeout("lpstat", &["-o"], t) {
        if o_out.status.success() {
            snap.jobs = parse_lpstat_jobs(&String::from_utf8_lossy(&o_out.stdout));
        }
    }

    if discover {
        if let Some(out) = run_cmd_timeout("lpinfo", &["-v"], Duration::from_secs(5)) {
            if out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    let mut parts = line.split_whitespace();
                    let _kind = parts.next();
                    if let Some(uri) = parts.next() {
                        if uri.contains("://") && !snap.discovered_uris.iter().any(|u| u == uri) {
                            snap.discovered_uris.push(uri.to_string());
                        }
                    }
                }
            }
        }
    }
    snap
}

pub fn set_default_printer(name: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout("lpoptions", &["-d", name], Duration::from_secs(3)),
        &vexel_i18n::tf("sys.printers.default_set", &[("name", name)]),
    )
}

pub fn print_test_page(name: &str) -> Result<String, String> {
    let body = format!("VEXEL DE Test Page\nPrinter: {name}\nStatus: OK\n");
    cmd_result_msg(
        run_cmd_with_stdin_timeout(
            "lp",
            &["-d", name, "-t", "VEXEL Test Page"],
            &body,
            Duration::from_secs(6),
        ),
        &vexel_i18n::tf("sys.printers.test_page_queued", &[("name", name)]),
    )
}

pub fn cancel_print_job(job_id: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout("cancel", &[job_id], Duration::from_secs(4)),
        &vexel_i18n::tf("sys.printers.job_cancelled", &[("id", job_id)]),
    )
}

/// Name and address of every print queue, from `lpstat -v`.
fn parse_lpstat_devices(v_out: &str) -> Vec<(String, String)> {
    // "device for LaserJet: ipp://192.168.1.50/ipp/print"
    v_out
        .lines()
        .filter_map(|line| line.strip_prefix("device for ")?.split_once(':'))
        .map(|(name, uri)| (name.trim().to_string(), uri.trim().to_string()))
        .collect()
}

/// Longest queue name given to a found printer (CUPS allows 127 characters).
const PRINTER_NAME_LEN: usize = 60;

/// The queue name for a printer found at `uri`: its network name or address in letters,
/// digits and `_`. `lpadmin -p` changes the queue that has the name already, so a name taken
/// by another printer gets a number. The same printer keeps its queue.
fn printer_queue_name(uri: &str, existing: &[(String, String)]) -> String {
    if let Some((name, _)) = existing.iter().find(|(_, u)| u == uri) {
        return name.clone();
    }
    let address = uri.split_once("://").map_or("", |(_, rest)| rest);
    let address = address.split('?').next().unwrap_or(address);
    // "HP%20LaserJet%20M428._ipp._tcp.local/": the part in front is the printer's name.
    let address = address.split("._").next().unwrap_or(address);
    let mut bytes = Vec::with_capacity(address.len());
    let mut rest = address.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        let decoded = (b == b'%')
            .then(|| std::str::from_utf8(tail.get(..2)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        bytes.push(decoded.unwrap_or(b));
        rest = if decoded.is_some() { &tail[2..] } else { tail };
    }
    let mut base = String::new();
    for c in String::from_utf8_lossy(&bytes).chars() {
        if c.is_ascii_alphanumeric() {
            base.push(c);
        } else if !base.is_empty() && !base.ends_with('_') {
            base.push('_');
        }
    }
    base.truncate(PRINTER_NAME_LEN);
    let base = match base.trim_end_matches('_') {
        "" => "VexelPrinter",
        base => base,
    };
    // CUPS does not tell upper and lower case apart.
    let taken = |name: &str| existing.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
    std::iter::once(base.to_string())
        .chain((2..).map(|n| format!("{base}_{n}")))
        .find(|name| !taken(name))
        .unwrap_or_else(|| base.to_string())
}

pub fn add_discovered_printer(uri: &str) -> Result<String, String> {
    // Without the list of printers there is no telling which names are free. (It fails with
    // "No destinations added" when there are none yet.)
    let existing = run_cmd_timeout("lpstat", &["-v"], Duration::from_secs(4))
        .ok_or_else(|| vexel_i18n::t("sys.printers.list_failed"))?;
    let existing = parse_lpstat_devices(&String::from_utf8_lossy(&existing.stdout));
    let name = printer_queue_name(uri, &existing);
    let args = ["-p", &name, "-E", "-v", uri, "-m", "everywhere"];
    let ok_msg = vexel_i18n::tf("sys.printers.added", &[("name", &name)]);
    if let Some(out) = run_cmd_timeout("lpadmin", &args, Duration::from_secs(8)) {
        if out.status.success() {
            return Ok(ok_msg);
        }
    }
    run_privileged_msg("lpadmin", &args, None, &ok_msg)
}

// -----------------------------------------------------------------------------
// Storage / Disks (lsblk + udisksctl)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskPartition {
    pub name: String,
    pub path: String,
    pub label: String,
    pub fstype: String,
    pub size_bytes: u64,
    pub fsused_bytes: Option<u64>,
    pub fssize_bytes: Option<u64>,
    pub mountpoint: String,
    pub removable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskDevice {
    pub name: String,
    pub path: String,
    pub model: String,
    pub size_bytes: u64,
    pub removable: bool,
    pub transport: String,
    pub partitions: Vec<DiskPartition>,
    /// Holds something the running system needs (see [`system_disk_flags`]): Settings never
    /// offers to format or overwrite it.
    #[serde(default)]
    pub system: bool,
    #[serde(default)]
    pub read_only: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisksSnapshot {
    pub devices: Vec<DiskDevice>,
}

pub fn format_bytes_human(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.0} MiB", b / MIB)
    } else {
        format!("{} KiB", bytes / 1024)
    }
}

fn json_u64(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn json_bool(v: Option<&Value>) -> bool {
    let Some(v) = v else {
        return false;
    };
    v.as_bool()
        .or_else(|| v.as_u64().map(|n| n != 0))
        .unwrap_or(false)
}

/// The volume on `node` (a partition, or a filesystem on a whole disk), if it
/// is a partition or carries a filesystem or mount.
fn volume_entry(node: &Value, removable: bool) -> Option<DiskPartition> {
    let str_of = |key: &str| {
        node.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let kind = str_of("type");
    let fstype = str_of("fstype");
    let mountpoint = str_of("mountpoint");
    if fstype.is_empty() && mountpoint.is_empty() && kind != "part" {
        return None;
    }
    Some(DiskPartition {
        name: str_of("name"),
        path: str_of("path"),
        label: str_of("label"),
        fstype,
        size_bytes: json_u64(node.get("size")).unwrap_or(0),
        fsused_bytes: json_u64(node.get("fsused")),
        fssize_bytes: json_u64(node.get("fssize")),
        mountpoint,
        removable,
    })
}

fn collect_partitions(node: &Value, removable_parent: bool, out: &mut Vec<DiskPartition>) {
    if let Some(children) = node.get("children").and_then(|c| c.as_array()) {
        for ch in children {
            let rm = removable_parent || json_bool(ch.get("rm"));
            out.extend(volume_entry(ch, rm));
            collect_partitions(ch, rm, out);
        }
    }
}

/// Where udisks (and udiskie) mount removable media for a user. Anything mounted
/// elsewhere (`/`, `/boot`, `/nix`, `/home`, `/var`, `/iso` of the live medium, `[SWAP]`,
/// fstab mounts like `/data`, ...) belongs to the running system.
pub fn is_user_mountpoint(mp: &str) -> bool {
    ["/run/media/", "/media/"]
        .iter()
        .any(|p| mp.len() > p.len() && mp.starts_with(p))
}

fn json_str<'a>(node: &'a Value, key: &str) -> &'a str {
    node.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

/// `MOUNTPOINTS` (all mounts, e.g. btrfs subvolumes) plus the legacy `MOUNTPOINT` column.
fn node_mountpoints(node: &Value) -> Vec<&str> {
    let mut mps: Vec<&str> = node
        .get("mountpoints")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|m| m.as_str()).collect())
        .unwrap_or_default();
    let single = json_str(node, "mountpoint");
    if !single.is_empty() && !mps.contains(&single) {
        mps.push(single);
    }
    mps.retain(|m| !m.is_empty());
    mps
}

/// Devices `/etc/fstab` refers to, by the ways it can name them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FstabRefs {
    pub uuids: HashSet<String>,
    pub labels: HashSet<String>,
    pub partuuids: HashSet<String>,
    pub paths: HashSet<String>,
}

/// fstab escapes blanks as `\040` (octal); `/dev/disk/by-label` names use `\x20` (hex).
fn unescape_fstab(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let digits = |r: std::ops::Range<usize>, radix| {
            std::str::from_utf8(&b[r])
                .ok()
                .and_then(|d| u8::from_str_radix(d, radix).ok())
        };
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1] == b'x' {
            if let Some(v) = digits(i + 2..i + 4, 16) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        if b[i] == b'\\' && i + 3 < b.len() && b[i + 1..i + 4].iter().all(u8::is_ascii_digit) {
            if let Some(v) = digits(i + 1..i + 4, 8) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_fstab_refs(fstab: &str) -> FstabRefs {
    let mut refs = FstabRefs::default();
    for line in fstab.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(src) = line.split_whitespace().next() else {
            continue;
        };
        let src = unescape_fstab(src);
        let (set, val) = if let Some(v) = src.strip_prefix("UUID=") {
            (&mut refs.uuids, v)
        } else if let Some(v) = src.strip_prefix("LABEL=") {
            (&mut refs.labels, v)
        } else if let Some(v) = src.strip_prefix("PARTUUID=") {
            (&mut refs.partuuids, v)
        } else if let Some(v) = src.strip_prefix("/dev/disk/by-uuid/") {
            (&mut refs.uuids, v)
        } else if let Some(v) = src.strip_prefix("/dev/disk/by-label/") {
            (&mut refs.labels, v)
        } else if let Some(v) = src.strip_prefix("/dev/disk/by-partuuid/") {
            (&mut refs.partuuids, v)
        } else if src.starts_with("/dev/") {
            (&mut refs.paths, src.as_str())
        } else {
            continue;
        };
        let val = val.trim_matches('"');
        if !val.is_empty() {
            set.insert(val.to_ascii_lowercase());
        }
    }
    refs
}

fn fstab_names(node: &Value, fstab: &FstabRefs) -> bool {
    let low = |k: &str| json_str(node, k).to_ascii_lowercase();
    let hit = |set: &HashSet<String>, v: String| !v.is_empty() && set.contains(&v);
    hit(&fstab.uuids, low("uuid"))
        || hit(&fstab.labels, low("label"))
        || hit(&fstab.partuuids, low("partuuid"))
        || hit(&fstab.paths, low("path"))
}

/// UUIDs of btrfs filesystems mounted somewhere outside the removable-media folders. A
/// multi-device btrfs shows its mount on one member only; the others count by UUID.
fn system_btrfs_uuids(node: &Value, out: &mut HashSet<String>) {
    if json_str(node, "fstype") == "btrfs"
        && node_mountpoints(node)
            .iter()
            .any(|m| !is_user_mountpoint(m))
    {
        let uuid = json_str(node, "uuid");
        if !uuid.is_empty() {
            out.insert(uuid.to_string());
        }
    }
    for ch in node
        .get("children")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
    {
        system_btrfs_uuids(ch, out);
    }
}

/// `node` or anything stacked on it (partitions, LUKS, LVM, RAID: lsblk lists a holder
/// under every device it sits on) is in use by the running system.
fn node_is_system(node: &Value, fstab: &FstabRefs, sys_btrfs: &HashSet<String>) -> bool {
    let fstype = json_str(node, "fstype");
    if node_mountpoints(node)
        .iter()
        .any(|m| !is_user_mountpoint(m))
        || fstype == "zfs_member"
        || fstab_names(node, fstab)
        || (fstype == "btrfs" && sys_btrfs.contains(json_str(node, "uuid")))
    {
        return true;
    }
    node.get("children")
        .and_then(|c| c.as_array())
        .is_some_and(|c| c.iter().any(|ch| node_is_system(ch, fstab, sys_btrfs)))
}

/// For each top-level lsblk device: whether it holds a mounted system path (`/`, `/boot`,
/// `/nix`, `/home`, `/var`, ...), active swap, the live medium (`/iso`), a ZFS pool
/// member, a device named in `/etc/fstab`, or a LUKS/LVM/RAID/btrfs stack under any of
/// those. Only disks for which this is `false` may be formatted or overwritten.
pub fn system_disk_flags(devs: &[Value], fstab: &str) -> Vec<bool> {
    let fstab = parse_fstab_refs(fstab);
    let mut sys_btrfs = HashSet::new();
    for d in devs {
        system_btrfs_uuids(d, &mut sys_btrfs);
    }
    devs.iter()
        .map(|d| node_is_system(d, &fstab, &sys_btrfs))
        .collect()
}

pub fn parse_lsblk_json(json_str: &str) -> DisksSnapshot {
    parse_lsblk_json_with_fstab(json_str, "")
}

pub fn parse_lsblk_json_with_fstab(json_str: &str, fstab: &str) -> DisksSnapshot {
    let mut snap = DisksSnapshot::default();
    let Ok(val) = serde_json::from_str::<Value>(json_str) else {
        return snap;
    };
    let Some(devs) = val.get("blockdevices").and_then(|v| v.as_array()) else {
        return snap;
    };
    let system = system_disk_flags(devs, fstab);
    for (d, system) in devs.iter().zip(system) {
        let kind = d.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let name = d.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if kind != "disk"
            || name.starts_with("loop")
            || name.starts_with("zram")
            || name.starts_with("ram")
        {
            continue;
        }
        let rm = json_bool(d.get("rm"));
        // A filesystem straight on the disk (no partition table, e.g. VM disks).
        let mut partitions: Vec<DiskPartition> = volume_entry(d, rm).into_iter().collect();
        collect_partitions(d, rm, &mut partitions);
        snap.devices.push(DiskDevice {
            name: name.to_string(),
            path: d
                .get("path")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            model: d
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
            size_bytes: json_u64(d.get("size")).unwrap_or(0),
            removable: rm,
            transport: d
                .get("tran")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_uppercase(),
            partitions,
            system,
            read_only: json_bool(d.get("ro")),
        });
    }
    snap
}

pub fn query_disks_snapshot() -> DisksSnapshot {
    let Some(out) = run_cmd_timeout(
        "lsblk",
        &[
            "-J",
            "-b",
            "-o",
            "NAME,PATH,MODEL,SIZE,RM,RO,TRAN,FSTYPE,LABEL,UUID,PARTUUID,MOUNTPOINT,MOUNTPOINTS,FSUSED,FSSIZE,TYPE",
        ],
        Duration::from_secs(2),
    ) else {
        return DisksSnapshot::default();
    };
    if !out.status.success() {
        return DisksSnapshot::default();
    }
    let fstab = fs::read_to_string("/etc/fstab").unwrap_or_default();
    parse_lsblk_json_with_fstab(&String::from_utf8_lossy(&out.stdout), &fstab)
}

pub fn mount_partition(dev_path: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "udisksctl",
            &["mount", "-b", dev_path],
            Duration::from_secs(8),
        ),
        &vexel_i18n::tf("sys.disks.mounted", &[("device", dev_path)]),
    )
}

pub fn unmount_partition(dev_path: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "udisksctl",
            &["unmount", "-b", dev_path],
            Duration::from_secs(8),
        ),
        &vexel_i18n::tf("sys.disks.unmounted", &[("device", dev_path)]),
    )
}

pub fn eject_disk(dev_path: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "udisksctl",
            &["power-off", "-b", dev_path],
            Duration::from_secs(8),
        ),
        &vexel_i18n::tf("sys.disks.ejected", &[("device", dev_path)]),
    )
}

// -----------------------------------------------------------------------------
// Default Applications (xdg-mime + .desktop scan)
// -----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultAppCandidate {
    pub desktop_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultAppSlot {
    pub id: String,
    pub query_mime: String,
    pub apply_mimes: Vec<String>,
    pub current: String,
    pub candidates: Vec<DefaultAppCandidate>,
}

fn desktop_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(home) = env::var("HOME") {
        dirs.push(PathBuf::from(&home).join(".local/share/applications"));
        dirs.push(PathBuf::from(&home).join(".nix-profile/share/applications"));
    }
    if let Ok(xdg) = env::var("XDG_DATA_DIRS") {
        for p in xdg.split(':').filter(|s| !s.is_empty()) {
            dirs.push(PathBuf::from(p).join("applications"));
        }
    }
    dirs.push(PathBuf::from("/run/current-system/sw/share/applications"));
    dirs.push(PathBuf::from("/usr/share/applications"));
    dirs
}

pub fn query_default_apps() -> Vec<DefaultAppSlot> {
    let defs: &[(&str, &str, &[&str])] = &[
        (
            "browser",
            "x-scheme-handler/http",
            &[
                "x-scheme-handler/http",
                "x-scheme-handler/https",
                "text/html",
            ],
        ),
        ("files", "inode/directory", &["inode/directory"]),
        (
            "editor",
            "text/plain",
            &["text/plain", "text/markdown", "application/json"],
        ),
        (
            "images",
            "image/png",
            &["image/png", "image/jpeg", "image/webp", "image/gif"],
        ),
        (
            "mail",
            "x-scheme-handler/mailto",
            &["x-scheme-handler/mailto"],
        ),
    ];

    let mut by_mime: HashMap<String, Vec<DefaultAppCandidate>> = HashMap::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    for dir in desktop_dirs() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_string)
            else {
                continue;
            };
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let Ok(raw) = fs::read_to_string(&path) else {
                continue;
            };
            let mut in_entry = false;
            let mut name = String::new();
            let mut mimes = String::new();
            let mut hidden = false;
            for line in raw.lines() {
                let t = line.trim();
                if t.starts_with('[') {
                    in_entry = t == "[Desktop Entry]";
                    continue;
                }
                if !in_entry {
                    continue;
                }
                if let Some(v) = t.strip_prefix("Name=") {
                    if name.is_empty() {
                        name = v.trim().to_string();
                    }
                } else if let Some(v) = t.strip_prefix("MimeType=") {
                    mimes = v.trim().to_string();
                } else if t == "NoDisplay=true" || t == "Hidden=true" {
                    hidden = true;
                }
            }
            if hidden || name.is_empty() || mimes.is_empty() {
                continue;
            }
            for m in mimes.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                let list = by_mime.entry(m.to_string()).or_default();
                if !list.iter().any(|c| c.desktop_id == id) {
                    list.push(DefaultAppCandidate {
                        desktop_id: id.clone(),
                        name: name.clone(),
                    });
                }
            }
        }
    }

    let mut slots = Vec::new();
    for (id, qmime, amimes) in defs {
        let current = run_cmd_timeout(
            "xdg-mime",
            &["query", "default", qmime],
            Duration::from_millis(800),
        )
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
        let mut cands = by_mime.get(*qmime).cloned().unwrap_or_default();
        cands.sort_by_key(|a| a.name.to_ascii_lowercase());
        slots.push(DefaultAppSlot {
            id: (*id).to_string(),
            query_mime: (*qmime).to_string(),
            apply_mimes: amimes.iter().map(|s| (*s).to_string()).collect(),
            current,
            candidates: cands,
        });
    }
    slots
}

pub fn set_default_app(desktop_id: &str, mimes: &[String]) -> Result<String, String> {
    let mut args = vec!["default", desktop_id];
    for m in mimes {
        args.push(m.as_str());
    }
    cmd_result_msg(
        run_cmd_timeout("xdg-mime", &args, Duration::from_secs(3)),
        &vexel_i18n::tf("sys.apps.default_set", &[("app", desktop_id)]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_printers_do_not_take_over_each_others_queue() {
        let m428 =
            "dnssd://HP%20LaserJet%20Pro%20MFP%20M428fdw%20%5B1A2B%5D._ipp._tcp.local/?uuid=1";
        let m479 =
            "dnssd://HP%20LaserJet%20Pro%20MFP%20M479fdw%20%5B3C4D%5D._ipp._tcp.local/?uuid=2";
        assert_eq!(
            printer_queue_name(m428, &[]),
            "HP_LaserJet_Pro_MFP_M428fdw_1A2B"
        );
        let first = [(printer_queue_name(m428, &[]), m428.to_string())];
        assert_eq!(
            printer_queue_name(m479, &first),
            "HP_LaserJet_Pro_MFP_M479fdw_3C4D"
        );
        // Added again: the same queue, also one that still has a name from before.
        assert_eq!(printer_queue_name(m428, &first), first[0].0);
        let old = parse_lpstat_devices(&format!(
            "device for HP_20LaserJet_20Pro_20MFP_20: {m428}\n"
        ));
        assert_eq!(
            printer_queue_name(m428, &old),
            "HP_20LaserJet_20Pro_20MFP_20"
        );

        // Same name, other printer: numbered, whatever the case.
        let mut queues = vec![("PRINTER_LOCAL_631_ipp_print".to_string(), "usb://x".into())];
        let uri = "ipp://printer.local:631/ipp/print";
        assert_eq!(
            printer_queue_name(uri, &queues),
            "printer_local_631_ipp_print_2"
        );
        queues.push(("printer_local_631_ipp_print_2".into(), "usb://y".into()));
        assert_eq!(
            printer_queue_name(uri, &queues),
            "printer_local_631_ipp_print_3"
        );

        // Odd addresses still give a usable name.
        assert_eq!(printer_queue_name("ipp://%C3%BC%2", &[]), "2");
        assert_eq!(printer_queue_name("ipp://%/", &[]), "VexelPrinter");
        assert_eq!(printer_queue_name("nonsense", &[]), "VexelPrinter");
        let long = format!("ipp://{}", "a%20".repeat(200));
        assert!(printer_queue_name(&long, &[]).len() <= PRINTER_NAME_LEN);
    }

    #[test]
    fn parses_lpstat_printers_and_jobs() {
        let p = "printer HP_LaserJet is idle.  enabled since Sun 13 Dec\nprinter Canon_Office disabled\n";
        let d = "system default destination: HP_LaserJet\n";
        let v = "device for HP_LaserJet: ipp://192.168.1.50/ipp/print\n";
        let printers = parse_lpstat_output(p, d, v);
        assert_eq!(printers.len(), 2);
        assert_eq!(printers[0].name, "HP_LaserJet");
        assert!(printers[0].is_default);
        assert_eq!(printers[0].uri, "ipp://192.168.1.50/ipp/print");

        let jobs = parse_lpstat_jobs("HP_LaserJet-42 ml 1024 Sun 13 Dec\n");
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "HP_LaserJet-42");
        assert_eq!(jobs[0].printer, "HP_LaserJet");
    }

    #[test]
    fn parses_lsblk_json_devices_and_partitions() {
        let raw = r#"{
          "blockdevices": [
            {
              "name": "nvme0n1",
              "path": "/dev/nvme0n1",
              "model": "Samsung SSD 980 PRO",
              "size": 1000204886016,
              "rm": false,
              "tran": "nvme",
              "type": "disk",
              "children": [
                {
                  "name": "nvme0n1p2",
                  "path": "/dev/nvme0n1p2",
                  "label": "vexel-root",
                  "fstype": "btrfs",
                  "size": 999000000000,
                  "fsused": 120000000000,
                  "fssize": 999000000000,
                  "mountpoint": "/",
                  "rm": false,
                  "type": "part"
                }
              ]
            }
          ]
        }"#;
        let snap = parse_lsblk_json(raw);
        assert_eq!(snap.devices.len(), 1);
        assert_eq!(snap.devices[0].model, "Samsung SSD 980 PRO");
        assert_eq!(snap.devices[0].partitions.len(), 1);
        assert_eq!(snap.devices[0].partitions[0].mountpoint, "/");
        assert_eq!(snap.devices[0].partitions[0].fstype, "btrfs");
    }

    #[test]
    fn filesystem_on_whole_disk_is_listed() {
        let raw = r#"{"blockdevices": [
            {"name": "vda", "path": "/dev/vda", "model": null, "size": 8589934592, "rm": false,
             "tran": null, "fstype": "ext4", "label": "nixos", "mountpoint": "/",
             "fsused": 4000000000, "fssize": 8400000000, "type": "disk"},
            {"name": "vdb", "path": "/dev/vdb", "size": 1073741824, "rm": false, "type": "disk"}
        ]}"#;
        let snap = parse_lsblk_json(raw);
        assert_eq!(snap.devices.len(), 2);
        let vda = &snap.devices[0].partitions;
        assert_eq!(vda.len(), 1);
        assert_eq!(
            (
                vda[0].path.as_str(),
                vda[0].mountpoint.as_str(),
                vda[0].fstype.as_str()
            ),
            ("/dev/vda", "/", "ext4")
        );
        assert!(
            snap.devices[1].partitions.is_empty(),
            "blank disk has no volume"
        );
    }

    fn flags(raw: &str, fstab: &str) -> Vec<(String, bool)> {
        let snap = parse_lsblk_json_with_fstab(raw, fstab);
        snap.devices
            .into_iter()
            .map(|d| (d.name, d.system))
            .collect()
    }

    fn disk(name: &str, children: &str) -> String {
        format!(
            r#"{{"name": "{name}", "path": "/dev/{name}", "size": 1000, "rm": false,
                "type": "disk", "mountpoints": [null], "children": [{children}]}}"#
        )
    }

    fn wrap(disks: &[String]) -> String {
        format!(r#"{{"blockdevices": [{}]}}"#, disks.join(","))
    }

    #[test]
    fn user_mountpoints() {
        assert!(is_user_mountpoint("/run/media/ml/STICK"));
        assert!(is_user_mountpoint("/media/ml/BACKUP"));
        for sys in [
            "/",
            "/boot",
            "/boot/efi",
            "/nix",
            "/home",
            "/var",
            "/iso",
            "[SWAP]",
        ] {
            assert!(!is_user_mountpoint(sys), "{sys}");
        }
        assert!(!is_user_mountpoint("/run/media/"));
        assert!(!is_user_mountpoint("/mnt/usb"));
        assert!(!is_user_mountpoint("/run/mediafoo"));
    }

    #[test]
    fn plain_root_boot_and_swap_disks_are_system() {
        let raw = wrap(&[
            disk(
                "nvme0n1",
                r#"{"name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "type": "part", "fstype": "vfat",
                    "mountpoints": ["/boot"]},
                   {"name": "nvme0n1p2", "path": "/dev/nvme0n1p2", "type": "part", "fstype": "ext4",
                    "mountpoint": "/", "mountpoints": ["/"]}"#,
            ),
            disk(
                "sda",
                r#"{"name": "sda1", "path": "/dev/sda1", "type": "part", "fstype": "swap",
                    "mountpoints": ["[SWAP]"]}"#,
            ),
            disk(
                "sdb",
                r#"{"name": "sdb1", "path": "/dev/sdb1", "type": "part", "fstype": "exfat",
                    "mountpoints": ["/run/media/ml/STICK"]}"#,
            ),
            disk("sdc", ""),
        ]);
        assert_eq!(
            flags(&raw, ""),
            [
                ("nvme0n1".into(), true),
                ("sda".into(), true),
                ("sdb".into(), false),
                ("sdc".into(), false)
            ]
        );
    }

    #[test]
    fn luks_lvm_and_btrfs_subvolumes_under_system_mounts() {
        // nvme: ESP at /boot/efi on p1; p2 is LUKS → LVM → root / home.
        let luks = r#"{"name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "type": "part",
                        "fstype": "vfat", "mountpoints": ["/boot/efi"]},
                      {"name": "nvme0n1p2", "path": "/dev/nvme0n1p2", "type": "part",
                       "fstype": "crypto_LUKS", "mountpoints": [null], "children": [
                         {"name": "cryptroot", "path": "/dev/mapper/cryptroot", "type": "crypt",
                          "fstype": "LVM2_member", "mountpoints": [null], "children": [
                            {"name": "vg-home", "path": "/dev/mapper/vg-home", "type": "lvm",
                             "fstype": "ext4", "mountpoints": ["/home"]}]}]}"#;
        // Only the LUKS stack, no ESP: still system through the nested /home.
        let nested_only = r#"{"name": "sdd1", "path": "/dev/sdd1", "type": "part",
                       "fstype": "crypto_LUKS", "mountpoints": [null], "children": [
                         {"name": "c", "path": "/dev/mapper/c", "type": "crypt",
                          "fstype": "LVM2_member", "mountpoints": [null], "children": [
                            {"name": "vg-var", "path": "/dev/mapper/vg-var", "type": "lvm",
                             "fstype": "xfs", "mountpoints": ["/var"]}]}]}"#;
        // btrfs with subvolumes: mountpoints lists every mount; legacy column only one.
        let btrfs = r#"{"name": "sde1", "path": "/dev/sde1", "type": "part", "fstype": "btrfs",
                        "uuid": "aaaa", "mountpoint": "/run/media/ml/x",
                        "mountpoints": ["/run/media/ml/x", "/nix"]}"#;
        // Second member of the same multi-device btrfs shows no mount at all.
        let btrfs_member = r#"{"name": "sdf1", "path": "/dev/sdf1", "type": "part",
                        "fstype": "btrfs", "uuid": "aaaa", "mountpoints": [null]}"#;
        // A locked LUKS stick and an inactive LVM PV are fine to format.
        let locked = r#"{"name": "sdg1", "path": "/dev/sdg1", "type": "part",
                         "fstype": "crypto_LUKS", "mountpoints": [null]}"#;
        let raw = wrap(&[
            disk("nvme0n1", luks),
            disk("sdd", nested_only),
            disk("sde", btrfs),
            disk("sdf", btrfs_member),
            disk("sdg", locked),
        ]);
        let got: Vec<bool> = flags(&raw, "").into_iter().map(|(_, s)| s).collect();
        assert_eq!(got, [true, true, true, true, false]);
    }

    #[test]
    fn live_medium_fstab_entries_and_zfs_are_system() {
        // NixOS live ISO: the stick's partition is mounted at /iso.
        let iso = r#"{"name": "sdb1", "path": "/dev/sdb1", "type": "part", "fstype": "iso9660",
                      "label": "nixos-vexel", "mountpoints": ["/iso"]}"#;
        // Unmounted, but configured in /etc/fstab (by UUID, by label, by path).
        let by_uuid = r#"{"name": "sdc1", "path": "/dev/sdc1", "type": "part", "fstype": "ext4",
                          "uuid": "B9D92082-b4ed", "mountpoints": [null]}"#;
        let by_label = r#"{"name": "sdd1", "path": "/dev/sdd1", "type": "part", "fstype": "ext4",
                           "label": "my data", "mountpoints": [null]}"#;
        let by_path = r#"{"name": "sde1", "path": "/dev/sde1", "type": "part", "fstype": "vfat",
                          "mountpoints": [null]}"#;
        let zfs = r#"{"name": "sdf1", "path": "/dev/sdf1", "type": "part",
                      "fstype": "zfs_member", "mountpoints": [null]}"#;
        let fstab = "\
# comment
/dev/disk/by-uuid/b9d92082-b4ed /data ext4 defaults,nofail 0 2
LABEL=my\\040data /srv ext4 defaults 0 2
/dev/sde1 /mnt/x vfat noauto 0 0
tmpfs /tmp tmpfs defaults 0 0
";
        let raw = wrap(&[
            disk("sdb", iso),
            disk("sdc", by_uuid),
            disk("sdd", by_label),
            disk("sde", by_path),
            disk("sdf", zfs),
        ]);
        let got: Vec<bool> = flags(&raw, fstab).into_iter().map(|(_, s)| s).collect();
        assert_eq!(got, [true, true, true, true, true]);
        // Without the fstab only the live medium and the ZFS member stay protected.
        let got: Vec<bool> = flags(&raw, "").into_iter().map(|(_, s)| s).collect();
        assert_eq!(got, [true, false, false, false, true]);
    }

    #[test]
    fn filesystem_on_whole_disk_mounted_as_root_is_system() {
        let raw = r#"{"blockdevices": [
            {"name": "vda", "path": "/dev/vda", "size": 8589934592, "rm": false, "ro": false,
             "fstype": "ext4", "mountpoint": "/", "type": "disk"},
            {"name": "sr0", "path": "/dev/sr0", "size": 1000, "rm": true, "ro": true, "type": "disk"}
        ]}"#;
        let snap = parse_lsblk_json(raw);
        assert!(snap.devices[0].system);
        assert!(!snap.devices[1].system && snap.devices[1].read_only);
    }

    #[test]
    fn fstab_unescapes_label_names() {
        let refs = parse_fstab_refs(
            "/dev/disk/by-label/USB\\x20STICK /a vfat 0 0\nPARTUUID=\"ABC\" /b ext4 0 0\n",
        );
        assert!(refs.labels.contains("usb stick"));
        assert!(refs.partuuids.contains("abc"));
    }
}
