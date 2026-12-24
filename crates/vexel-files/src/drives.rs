//! Removable drives through UDisks2 (system D-Bus): listing, mounting,
//! unmounting and ejecting, without root (polkit asks when needed).
//!
//! A watcher thread re-reads `GetManagedObjects` whenever UDisks2 emits a signal
//! and sends the new list to the UI; mount / eject requests run on short-lived
//! threads and report back through the same channel.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Duration;

use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::proxy::MethodFlags;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const DEST: &str = "org.freedesktop.UDisks2";
const IF_BLOCK: &str = "org.freedesktop.UDisks2.Block";
const IF_FS: &str = "org.freedesktop.UDisks2.Filesystem";
const IF_DRIVE: &str = "org.freedesktop.UDisks2.Drive";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// D-Bus object of the block device with the file system.
    pub block: String,
    /// D-Bus object of the drive it belongs to (`/` if none).
    pub drive: String,
    pub label: String,
    pub device: String,
    pub size: u64,
    pub mount_point: Option<PathBuf>,
    pub can_eject: bool,
}

pub enum DriveEvent {
    List(Vec<Volume>),
    Mounted { label: String, path: PathBuf },
    Unmounted { label: String, ejected: bool },
    Failed(String),
}

type Objects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

fn get<'a>(props: &'a HashMap<String, OwnedValue>, key: &str) -> Option<&'a Value<'static>> {
    props.get(key).map(|v| &**v)
}

fn v_bool(props: &HashMap<String, OwnedValue>, key: &str) -> bool {
    matches!(get(props, key), Some(Value::Bool(true)))
}

fn v_str(props: &HashMap<String, OwnedValue>, key: &str) -> String {
    match get(props, key) {
        Some(Value::Str(s)) => s.to_string(),
        Some(Value::ObjectPath(p)) => p.to_string(),
        _ => String::new(),
    }
}

fn v_u64(props: &HashMap<String, OwnedValue>, key: &str) -> u64 {
    match get(props, key) {
        Some(Value::U64(n)) => *n,
        _ => 0,
    }
}

fn bytes_of(v: &Value<'_>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Value::Array(a) = v {
        for b in a.inner() {
            if let Value::U8(b) = b {
                out.push(*b);
            }
        }
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

/// `ay` (NUL-terminated byte string) property as text.
fn v_bytestring(props: &HashMap<String, OwnedValue>, key: &str) -> String {
    get(props, key)
        .map(|v| String::from_utf8_lossy(&bytes_of(v)).into_owned())
        .unwrap_or_default()
}

/// `aay` property (e.g. `MountPoints`).
fn v_bytestrings(props: &HashMap<String, OwnedValue>, key: &str) -> Vec<String> {
    match get(props, key) {
        Some(Value::Array(a)) => a
            .inner()
            .iter()
            .map(|v| String::from_utf8_lossy(&bytes_of(v)).into_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Turns UDisks2's object tree into the user-visible volumes: file systems that are
/// not system disks and not hidden by udev hints.
fn volumes_from(objects: &Objects) -> Vec<Volume> {
    let empty = HashMap::new();
    let mut out = Vec::new();
    for (path, ifaces) in objects {
        let (Some(block), Some(fs)) = (ifaces.get(IF_BLOCK), ifaces.get(IF_FS)) else {
            continue;
        };
        if v_bool(block, "HintIgnore") || v_bool(block, "HintSystem") {
            continue;
        }
        let drive_path = v_str(block, "Drive");
        let drive = objects
            .iter()
            .find(|(p, _)| p.as_str() == drive_path)
            .and_then(|(_, i)| i.get(IF_DRIVE))
            .unwrap_or(&empty);
        let size = v_u64(block, "Size");
        let mut label = v_str(block, "HintName");
        if label.is_empty() {
            label = v_str(block, "IdLabel");
        }
        if label.is_empty() {
            let model = format!("{} {}", v_str(drive, "Vendor"), v_str(drive, "Model"));
            let model = model.trim().to_string();
            label = if model.is_empty() {
                crate::fs_ops::format_size(size)
            } else {
                format!("{model} ({})", crate::fs_ops::format_size(size))
            };
        }
        let mount_point = v_bytestrings(fs, "MountPoints")
            .into_iter()
            .next()
            .map(PathBuf::from);
        out.push(Volume {
            block: path.to_string(),
            drive: drive_path,
            label,
            device: v_bytestring(block, "PreferredDevice"),
            size,
            mount_point,
            can_eject: v_bool(drive, "Ejectable") || v_bool(drive, "CanPowerOff"),
        });
    }
    out.sort_by_key(|v| v.label.to_lowercase());
    out
}

fn list(conn: &Connection) -> zbus::Result<Vec<Volume>> {
    let om = Proxy::new(
        conn,
        DEST,
        "/org/freedesktop/UDisks2",
        "org.freedesktop.DBus.ObjectManager",
    )?;
    let objects: Objects = om.call("GetManagedObjects", &())?;
    Ok(volumes_from(&objects))
}

/// Starts the watcher thread. Without a system bus or UDisks2 it ends quietly.
pub fn spawn_watcher(tx: Sender<DriveEvent>) {
    let _ = std::thread::Builder::new()
        .name("vexel-drives".into())
        .spawn(move || {
            let Ok(conn) = Connection::system() else {
                return;
            };
            let mut last = None;
            let mut send = |conn: &Connection| {
                if let Ok(v) = list(conn) {
                    if last.as_ref() != Some(&v) {
                        last = Some(v.clone());
                        let ok = tx.send(DriveEvent::List(v)).is_ok();
                        crate::waker::wake();
                        return ok;
                    }
                }
                true
            };
            if !send(&conn) {
                return;
            }
            let rule = format!("type='signal',sender='{DEST}'");
            let Ok(iter) = MessageIterator::for_match_rule(rule.as_str(), &conn, Some(64)) else {
                return;
            };
            for msg in iter {
                if msg.is_err() {
                    continue;
                }
                // Coalesce the burst of signals of one plug / mount.
                std::thread::sleep(Duration::from_millis(150));
                if !send(&conn) {
                    return;
                }
            }
        });
}

fn dbus_err(e: zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, msg, _) => msg.unwrap_or_else(|| name.to_string()),
        e => e.to_string(),
    }
}

fn call_mount(conn: &Connection, path: &str) -> Result<String, String> {
    let p = Proxy::new(conn, DEST, path, IF_FS).map_err(dbus_err)?;
    let opts: HashMap<&str, Value<'_>> = HashMap::new();
    p.call_with_flags::<_, _, String>("Mount", MethodFlags::AllowInteractiveAuth.into(), &(opts,))
        .map_err(dbus_err)?
        .ok_or_else(|| "Mount: no reply".to_string())
}

fn call_unit(conn: &Connection, path: &str, iface: &str, method: &str) -> Result<(), String> {
    let p = Proxy::new(conn, DEST, path, iface).map_err(dbus_err)?;
    let opts: HashMap<&str, Value<'_>> = HashMap::new();
    p.call_with_flags::<_, _, ()>(method, MethodFlags::AllowInteractiveAuth.into(), &(opts,))
        .map_err(dbus_err)
        .map(|_| ())
}

pub fn mount(vol: Volume, tx: Sender<DriveEvent>) {
    std::thread::spawn(move || {
        let res = Connection::system()
            .map_err(dbus_err)
            .and_then(|c| call_mount(&c, &vol.block));
        let _ = tx.send(match res {
            Ok(path) => DriveEvent::Mounted {
                label: vol.label,
                path: PathBuf::from(path),
            },
            Err(e) => DriveEvent::Failed(e),
        });
        crate::waker::wake();
    });
}

/// Unmounts `vol` and, with `eject`, every other mounted file system of the same
/// drive, then ejects / powers the drive off so it can be unplugged.
pub fn unmount(vol: Volume, eject: bool, all: Vec<Volume>, tx: Sender<DriveEvent>) {
    std::thread::spawn(move || {
        let res = (|| {
            let c = Connection::system().map_err(dbus_err)?;
            let targets: Vec<&Volume> = if eject && vol.drive != "/" {
                all.iter()
                    .filter(|v| v.drive == vol.drive && v.mount_point.is_some())
                    .collect()
            } else {
                vec![&vol]
            };
            for v in targets {
                if v.mount_point.is_some() {
                    call_unit(&c, &v.block, IF_FS, "Unmount")?;
                }
            }
            if eject && vol.drive != "/" {
                // Optical drives eject; USB sticks and disks power off.
                if call_unit(&c, &vol.drive, IF_DRIVE, "Eject").is_err() {
                    call_unit(&c, &vol.drive, IF_DRIVE, "PowerOff")?;
                }
            }
            Ok::<(), String>(())
        })();
        let _ = tx.send(match res {
            Ok(()) => DriveEvent::Unmounted {
                label: vol.label,
                ejected: eject,
            },
            Err(e) => DriveEvent::Failed(e),
        });
        crate::waker::wake();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Array;

    fn ov(v: Value<'static>) -> OwnedValue {
        OwnedValue::try_from(v).unwrap()
    }

    fn bytes(s: &str) -> Value<'static> {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        Value::from(b)
    }

    #[test]
    fn volumes_from_object_tree() {
        let mut objects: Objects = HashMap::new();
        let drive = OwnedObjectPath::try_from("/org/freedesktop/UDisks2/drives/Stick").unwrap();
        objects.insert(
            drive.clone(),
            HashMap::from([(
                IF_DRIVE.to_string(),
                HashMap::from([
                    ("Vendor".to_string(), ov(Value::from("SanDisk"))),
                    ("Model".to_string(), ov(Value::from("Ultra"))),
                    ("CanPowerOff".to_string(), ov(Value::Bool(true))),
                ]),
            )]),
        );
        let mut mps = Array::new(&zbus::zvariant::Signature::try_from("ay").unwrap());
        mps.append(bytes("/run/media/u/STICK")).unwrap();
        let block = |label: &str, system: bool, mounts: Option<Array<'static>>| {
            let mut fs = HashMap::new();
            if let Some(m) = mounts {
                fs.insert("MountPoints".to_string(), ov(Value::Array(m)));
            }
            HashMap::from([
                (
                    IF_BLOCK.to_string(),
                    HashMap::from([
                        ("IdLabel".to_string(), ov(Value::from(label.to_string()))),
                        ("HintSystem".to_string(), ov(Value::Bool(system))),
                        ("Size".to_string(), ov(Value::U64(8 << 30))),
                        (
                            "Drive".to_string(),
                            ov(Value::ObjectPath(drive.clone().into_inner())),
                        ),
                        ("PreferredDevice".to_string(), ov(bytes("/dev/sdb1"))),
                    ]),
                ),
                (IF_FS.to_string(), fs),
            ])
        };
        objects.insert(
            OwnedObjectPath::try_from("/org/freedesktop/UDisks2/block_devices/sdb1").unwrap(),
            block("STICK", false, Some(mps)),
        );
        objects.insert(
            OwnedObjectPath::try_from("/org/freedesktop/UDisks2/block_devices/sdb2").unwrap(),
            block("", false, None),
        );
        objects.insert(
            OwnedObjectPath::try_from("/org/freedesktop/UDisks2/block_devices/nvme0n1p2").unwrap(),
            block("root", true, None),
        );
        let v = volumes_from(&objects);
        assert_eq!(v.len(), 2);
        assert_eq!(
            v[0].label,
            format!("SanDisk Ultra ({})", crate::fs_ops::format_size(8 << 30))
        );
        assert_eq!(v[0].mount_point, None);
        assert_eq!(v[1].label, "STICK");
        assert_eq!(v[1].device, "/dev/sdb1");
        assert_eq!(v[1].mount_point, Some(PathBuf::from("/run/media/u/STICK")));
        assert!(v[1].can_eject);
    }
}
