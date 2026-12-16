use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{cmd_result_msg, run_cmd_timeout, run_cmd_with_stdin_timeout};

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

    let mut uris: HashMap<String, String> = HashMap::new();
    for line in v_out.lines() {
        // "device for LaserJet: ipp://192.168.1.50/ipp/print"
        if let Some(rest) = line.strip_prefix("device for ") {
            if let Some((name, uri)) = rest.split_once(':') {
                uris.insert(name.trim().to_string(), uri.trim().to_string());
            }
        }
    }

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
        &format!("Default printer: {name}"),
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
        &format!("Test page queued on {name}"),
    )
}

pub fn cancel_print_job(job_id: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout("cancel", &[job_id], Duration::from_secs(4)),
        &format!("Cancelled job {job_id}"),
    )
}

pub fn add_discovered_printer(uri: &str) -> Result<String, String> {
    let clean_name: String = uri
        .split("://")
        .nth(1)
        .unwrap_or("printer")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(28)
        .collect();
    let name = if clean_name.is_empty() {
        "VexelPrinter".to_string()
    } else {
        clean_name
    };
    let args = ["-p", &name, "-E", "-v", uri, "-m", "everywhere"];
    if let Some(out) = run_cmd_timeout("lpadmin", &args, Duration::from_secs(8)) {
        if out.status.success() {
            return Ok(format!("Added printer {name}"));
        }
    }
    let mut pk = vec!["lpadmin"];
    pk.extend_from_slice(&args);
    cmd_result_msg(
        run_cmd_timeout("pkexec", &pk, Duration::from_secs(20)),
        &format!("Added printer {name}"),
    )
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

pub fn parse_lsblk_json(json_str: &str) -> DisksSnapshot {
    let mut snap = DisksSnapshot::default();
    let Ok(val) = serde_json::from_str::<Value>(json_str) else {
        return snap;
    };
    let Some(devs) = val.get("blockdevices").and_then(|v| v.as_array()) else {
        return snap;
    };
    for d in devs {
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
            "NAME,PATH,MODEL,SIZE,RM,TRAN,FSTYPE,LABEL,MOUNTPOINT,FSUSED,FSSIZE,TYPE",
        ],
        Duration::from_secs(2),
    ) else {
        return DisksSnapshot::default();
    };
    if !out.status.success() {
        return DisksSnapshot::default();
    }
    parse_lsblk_json(&String::from_utf8_lossy(&out.stdout))
}

pub fn mount_partition(dev_path: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "udisksctl",
            &["mount", "-b", dev_path],
            Duration::from_secs(8),
        ),
        &format!("Mounted {dev_path}"),
    )
}

pub fn unmount_partition(dev_path: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "udisksctl",
            &["unmount", "-b", dev_path],
            Duration::from_secs(8),
        ),
        &format!("Unmounted {dev_path}"),
    )
}

pub fn eject_disk(dev_path: &str) -> Result<String, String> {
    cmd_result_msg(
        run_cmd_timeout(
            "udisksctl",
            &["power-off", "-b", dev_path],
            Duration::from_secs(8),
        ),
        &format!("Safely ejected {dev_path}"),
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
        &format!("Default app set to {desktop_id}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
