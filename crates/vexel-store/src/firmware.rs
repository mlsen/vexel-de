//! Firmware updates through fwupd (`fwupdmgr --json`).
//!
//! fwupd checks polkit itself for refresh and install, so the commands run as the session
//! user and the vexel-polkit agent asks for a password when fwupd wants one.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;

use serde_json::Value;

use crate::backend::{run_cmd_streaming_both, WorkerEvent};

/// fwupdmgr's exit code for "nothing to do" (no devices or no updates).
const EXIT_NOTHING_TO_DO: i32 = 2;

/// Flags that keep fwupdmgr from asking questions or uploading reports on its own.
const QUIET_FLAGS: &[&str] = &[
    "--no-unreported-check",
    "--no-metadata-check",
    "--no-remote-check",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareUpdate {
    pub device_id: String,
    pub name: String,
    pub vendor: String,
    pub current_version: String,
    pub new_version: String,
    pub summary: String,
    /// The device only switches to the new firmware after a reboot or shutdown.
    pub needs_reboot: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FirmwareStatus {
    /// Not checked yet.
    #[default]
    Unknown,
    /// fwupd isn't installed or its daemon can't be reached.
    Unavailable,
    Ready(Vec<FirmwareUpdate>),
    Error(String),
}

impl FirmwareStatus {
    pub fn message(&self) -> String {
        match self {
            Self::Unknown => vexel_i18n::t("store.fw.not_checked"),
            Self::Unavailable => vexel_i18n::t("store.fw.unavailable"),
            Self::Error(error) => vexel_i18n::tf("store.fw.error", &[("error", error)]),
            Self::Ready(list) if list.is_empty() => vexel_i18n::t("store.fw.none"),
            Self::Ready(list) => {
                vexel_i18n::tf("store.fw.found", &[("count", &list.len().to_string())])
            }
        }
    }

    pub fn refresh_result(&self, refresh: Result<(), String>) -> (bool, String) {
        match refresh {
            Err(error) => (
                false,
                vexel_i18n::tf("store.fw.error", &[("error", &error)]),
            ),
            Ok(()) => (matches!(self, Self::Ready(_)), self.message()),
        }
    }

    pub fn updates(&self) -> &[FirmwareUpdate] {
        match self {
            FirmwareStatus::Ready(list) => list,
            _ => &[],
        }
    }
}

fn find_fwupdmgr() -> Option<PathBuf> {
    let system = Path::new("/run/current-system/sw/bin/fwupdmgr");
    if system.is_file() {
        return Some(system.to_path_buf());
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join("fwupdmgr"))
            .find(|p| p.is_file())
    })
}

fn fwupdmgr(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    // Plain ASCII progress and English error texts, which `classify_failure` matches.
    cmd.env("LC_ALL", "C.UTF-8").stdin(Stdio::null());
    cmd
}

/// fwupd device ids are SHA-1 hex digests; anything else never reaches the command line.
pub fn is_valid_device_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn has_flag(v: &Value, flag: &str) -> bool {
    v.get("Flags")
        .and_then(Value::as_array)
        .is_some_and(|flags| flags.iter().any(|f| f.as_str() == Some(flag)))
}

/// Parses `fwupdmgr get-updates --json`: one entry per device, offering its newest release
/// (fwupd lists the releases of a device newest first).
pub fn parse_get_updates_json(raw: &str) -> Result<Vec<FirmwareUpdate>, String> {
    let root: Value =
        serde_json::from_str(raw).map_err(|e| format!("fwupdmgr returned invalid JSON: {e}"))?;
    let devices = root
        .get("Devices")
        .and_then(Value::as_array)
        .ok_or_else(|| "fwupdmgr JSON has no \"Devices\" list".to_string())?;
    let mut out = Vec::new();
    for dev in devices {
        let device_id = str_field(dev, "DeviceId");
        if !is_valid_device_id(&device_id) {
            continue;
        }
        let Some(release) = dev
            .get("Releases")
            .and_then(Value::as_array)
            .and_then(|r| r.first())
        else {
            continue;
        };
        let new_version = str_field(release, "Version");
        if new_version.is_empty() {
            continue;
        }
        let name = match str_field(dev, "Name") {
            n if n.is_empty() => str_field(release, "Name"),
            n => n,
        };
        out.push(FirmwareUpdate {
            device_id,
            name,
            vendor: str_field(dev, "Vendor"),
            current_version: str_field(dev, "Version"),
            new_version,
            summary: str_field(release, "Summary"),
            needs_reboot: has_flag(dev, "needs-reboot") || has_flag(dev, "needs-shutdown"),
        });
    }
    Ok(out)
}

/// Maps a failed fwupdmgr run to "fwupd is off" or an error to show.
fn classify_failure(code: Option<i32>, stdout: &str, stderr: &str) -> FirmwareStatus {
    let text = format!("{stderr}\n{stdout}");
    let lower = text.to_ascii_lowercase();
    if code == Some(EXIT_NOTHING_TO_DO) {
        return FirmwareStatus::Ready(Vec::new());
    }
    if lower.contains("failed to connect to daemon")
        || lower.contains("org.freedesktop.fwupd was not provided")
        || lower.contains("serviceunknown")
        || lower.contains("could not connect")
    {
        return FirmwareStatus::Unavailable;
    }
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("fwupdmgr failed")
        .to_string();
    FirmwareStatus::Error(line)
}

/// Asks fwupd for pending firmware updates (local metadata only, no download).
pub fn check_firmware_updates() -> FirmwareStatus {
    let Some(bin) = find_fwupdmgr() else {
        return FirmwareStatus::Unavailable;
    };
    // This probe also runs at startup, ahead of the first package request.
    // A stalled daemon must not block every queued Store action indefinitely.
    let mut args = vec!["get-updates", "--json"];
    args.extend_from_slice(QUIET_FLAGS);
    let Some(out) = vexel_protocol::sys::run_cmd_timeout(
        &bin.to_string_lossy(),
        &args,
        std::time::Duration::from_secs(15),
    ) else {
        return FirmwareStatus::Unavailable;
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    check_result(out.status.code(), &stdout, &stderr)
}

fn check_result(code: Option<i32>, stdout: &str, stderr: &str) -> FirmwareStatus {
    if code != Some(0) {
        return classify_failure(code, stdout, stderr);
    }
    match parse_get_updates_json(stdout) {
        Ok(list) => FirmwareStatus::Ready(list),
        Err(error) => FirmwareStatus::Error(error),
    }
}

/// Downloads fresh metadata from the enabled remotes (LVFS).
pub fn refresh_metadata(evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    let bin = find_fwupdmgr().ok_or_else(|| vexel_i18n::t("store.fw.unavailable"))?;
    let mut cmd = fwupdmgr(&bin);
    cmd.args(["refresh", "--force"]).args(QUIET_FLAGS);
    run_cmd_streaming_both(cmd, evt_tx)
}

/// Flashes the newest firmware onto one device. fwupd stages updates that need a reboot.
pub fn install_update(device_id: &str, evt_tx: &Sender<WorkerEvent>) -> Result<(), String> {
    if !is_valid_device_id(device_id) {
        return Err(format!("invalid fwupd device id '{device_id}'"));
    }
    let bin = find_fwupdmgr().ok_or_else(|| vexel_i18n::t("store.fw.unavailable"))?;
    let mut cmd = fwupdmgr(&bin);
    cmd.args(["update", device_id, "--assume-yes", "--no-reboot-check"])
        .args(QUIET_FLAGS);
    run_cmd_streaming_both(cmd, evt_tx)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shape of `fwupdmgr get-updates --json` (fwupd 2.x): device fields as reported for a
    /// real Logitech receiver, plus a UEFI capsule that needs a reboot.
    const SAMPLE: &str = r#"{
  "Devices" : [
    {
      "Name" : "Bolt Receiver",
      "DeviceId" : "67af2c685a1b4a35a4bbcc04a919dd21512d8383",
      "Guid" : [ "1a4c5a2b-2d2f-5c4a-8a0e-7e9d0f4bbf2e" ],
      "Summary" : "Miniaturised USB wireless receiver",
      "Plugin" : "logitech_hidpp",
      "Protocols" : [ "com.logitech.unifyingsigned" ],
      "Flags" : [ "updatable", "signed-payload", "can-emulation-tag" ],
      "Vendor" : "Logitech",
      "VendorIds" : [ "USB:0x046D" ],
      "Version" : "MPR05.05_B0030",
      "VersionFormat" : "plain",
      "Icons" : [ "usb-receiver" ],
      "InstallDuration" : 30,
      "Created" : 1797143513,
      "Releases" : [
        {
          "AppstreamId" : "com.logitech.Bolt.firmware",
          "RemoteId" : "lvfs",
          "Name" : "Bolt Receiver",
          "Summary" : "Firmware for the Logitech Bolt receiver",
          "Description" : "<p>Fixes pairing with some keyboards.</p>",
          "Version" : "MPR05.05_B0032",
          "Filename" : "abc.cab",
          "Protocol" : "com.logitech.unifyingsigned",
          "Checksum" : [ "1234" ],
          "License" : "LicenseRef-proprietary",
          "Size" : 76543,
          "Created" : 1795000000,
          "Urgency" : "medium",
          "Vendor" : "Logitech",
          "Flags" : [ "trusted-payload", "trusted-metadata", "is-upgrade" ]
        },
        {
          "Version" : "MPR05.05_B0031",
          "Summary" : "Older release",
          "Flags" : [ "is-upgrade" ]
        }
      ]
    },
    {
      "Name" : "System Firmware",
      "DeviceId" : "a45df35ac0e948ee180fe216a5f703f32dda163f",
      "Flags" : [ "internal", "updatable", "require-ac", "needs-reboot" ],
      "Vendor" : "LENOVO",
      "Version" : "0.1.42",
      "Releases" : [
        { "Version" : "0.1.45", "Summary" : "Lenovo ThinkPad System Firmware", "Flags" : [ "is-upgrade" ] }
      ]
    },
    {
      "Name" : "No release listed",
      "DeviceId" : "0000000000000000000000000000000000000001",
      "Version" : "1.0",
      "Releases" : []
    },
    {
      "Name" : "Bad id",
      "DeviceId" : "--force; rm -rf /",
      "Version" : "1.0",
      "Releases" : [ { "Version" : "2.0" } ]
    }
  ]
}"#;

    #[test]
    fn parses_updates_newest_release_first() {
        let list = parse_get_updates_json(SAMPLE).unwrap();
        assert_eq!(list.len(), 2);
        let bolt = &list[0];
        assert_eq!(bolt.name, "Bolt Receiver");
        assert_eq!(bolt.vendor, "Logitech");
        assert_eq!(bolt.current_version, "MPR05.05_B0030");
        assert_eq!(bolt.new_version, "MPR05.05_B0032");
        assert_eq!(bolt.summary, "Firmware for the Logitech Bolt receiver");
        assert!(!bolt.needs_reboot);
        let uefi = &list[1];
        assert_eq!(uefi.device_id, "a45df35ac0e948ee180fe216a5f703f32dda163f");
        assert_eq!(
            (uefi.current_version.as_str(), uefi.new_version.as_str()),
            ("0.1.42", "0.1.45")
        );
        assert!(uefi.needs_reboot);
    }

    #[test]
    fn empty_and_broken_output() {
        assert_eq!(
            parse_get_updates_json("{\n  \"Devices\" : []\n}\n"),
            Ok(vec![])
        );
        assert!(parse_get_updates_json("No updatable devices").is_err());
        assert!(parse_get_updates_json("{}").is_err());
    }

    #[test]
    fn a_failed_check_never_reports_up_to_date_after_a_refresh() {
        let current = check_result(Some(0), r#"{"Devices":[]}"#, "");
        assert_eq!(
            current.refresh_result(Ok(())),
            (true, vexel_i18n::t("store.fw.none"))
        );
        assert!(!current.refresh_result(Err("offline".into())).0);
        for status in [
            check_result(Some(0), "{", ""),
            check_result(Some(0), "{}", ""),
            check_result(Some(1), r#"{"Devices":[]}"#, "offline"),
            FirmwareStatus::Unavailable,
        ] {
            let (ok, message) = status.refresh_result(Ok(()));
            assert!(!ok);
            assert_ne!(message, vexel_i18n::t("store.fw.none"));
        }
    }

    #[test]
    fn classifies_failures() {
        assert_eq!(
            classify_failure(Some(2), "", "No updates available"),
            FirmwareStatus::Ready(vec![])
        );
        assert_eq!(
            classify_failure(
                Some(1),
                "",
                "Failed to connect to daemon: Error calling StartServiceByName for \
                 org.freedesktop.fwupd: Unit fwupd.service not found."
            ),
            FirmwareStatus::Unavailable
        );
        assert_eq!(
            classify_failure(Some(1), "", "\nNo remotes are enabled.\n"),
            FirmwareStatus::Error("No remotes are enabled.".into())
        );
    }

    #[test]
    fn device_ids_are_hex_only() {
        assert!(is_valid_device_id(
            "67af2c685a1b4a35a4bbcc04a919dd21512d8383"
        ));
        assert!(!is_valid_device_id(""));
        assert!(!is_valid_device_id("--force"));
        assert!(!is_valid_device_id("67af2c68 5a1b"));
    }
}
