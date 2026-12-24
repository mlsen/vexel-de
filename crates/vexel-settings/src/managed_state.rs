//! What the running system has for the VEXEL OS switches on the System page.
//!
//! `vexel-managed.nix` only holds what was changed in Settings. Everything else comes from
//! `configuration.nix`, where the installer writes the chosen profiles, snapshots, TPM2,
//! hibernation and fingerprint. A switch the managed file leaves unset therefore shows what
//! the running system has (like the service switches do), not "off".

use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedSwitch {
    Dev,
    Gaming,
    Flatpak,
    Snapshots,
    Tpm2,
    Hibernation,
    Fingerprint,
    Ocr,
    ScreenRec,
}

impl ManagedSwitch {
    const ALL: [ManagedSwitch; 9] = [
        Self::Dev,
        Self::Gaming,
        Self::Flatpak,
        Self::Snapshots,
        Self::Tpm2,
        Self::Hibernation,
        Self::Fingerprint,
        Self::Ocr,
        Self::ScreenRec,
    ];
}

const SYSTEM_BIN: &str = "/run/current-system/sw/bin";
const SYSTEM_UNITS: &str = "/etc/systemd/system";

/// Whether the running system has `sw` on, judged by what the NixOS option installs:
/// `bin(name)` says whether the system profile has that program, `unit(name)` whether
/// systemd has that unit (for hibernation: a unit whose name starts with `name`).
pub fn active_in_system(
    sw: ManagedSwitch,
    bin: &dyn Fn(&str) -> bool,
    unit: &dyn Fn(&str) -> bool,
) -> bool {
    match sw {
        // vexelOs.profiles.dev: tools nothing else in VEXEL OS brings along.
        ManagedSwitch::Dev => ["lazygit", "gh", "nom"].iter().all(|b| bin(b)),
        ManagedSwitch::Gaming => ["gamemoderun", "mangohud", "lutris"].iter().all(|b| bin(b)),
        ManagedSwitch::Flatpak => bin("flatpak"),
        ManagedSwitch::Snapshots => bin("vexel-snapshot"),
        ManagedSwitch::Tpm2 => bin("vexel-tpm2-enroll"),
        // vexelOs.hibernation creates its swap file through a `mkswap-<path>.service`.
        ManagedSwitch::Hibernation => unit("mkswap-"),
        ManagedSwitch::Fingerprint => unit("fprintd.service"),
        ManagedSwitch::Ocr => bin("tesseract"),
        ManagedSwitch::ScreenRec => bin("wf-recorder"),
    }
}

fn probe_system() -> [bool; 9] {
    let bin = |name: &str| Path::new(SYSTEM_BIN).join(name).exists();
    let unit = |name: &str| {
        if name.ends_with('-') {
            std::fs::read_dir(SYSTEM_UNITS).is_ok_and(|dir| {
                dir.flatten()
                    .any(|e| e.file_name().to_string_lossy().starts_with(name))
            })
        } else {
            Path::new(SYSTEM_UNITS).join(name).exists()
        }
    };
    ManagedSwitch::ALL.map(|sw| active_in_system(sw, &bin, &unit))
}

/// The value a switch shows and toggles from: the managed file's, else the running system's
/// (probed once per run; a rebuild from here writes explicit values for what it changed).
pub fn effective(file_value: Option<bool>, sw: ManagedSwitch) -> bool {
    static SYSTEM: OnceLock<[bool; 9]> = OnceLock::new();
    file_value.unwrap_or_else(|| {
        let system = SYSTEM.get_or_init(probe_system);
        ManagedSwitch::ALL
            .iter()
            .position(|s| *s == sw)
            .is_some_and(|i| system[i])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_flipped_during_a_rebuild_survives_it() {
        let requested = vexel_protocol::VexelManagedConfig {
            profile_dev: Some(true),
            ..Default::default()
        };
        // Meanwhile: Flatpak here, a package in the store.
        let mut edited = requested.clone();
        edited.flatpak = Some(true);
        let mut applied = requested.clone();
        applied.packages = vec!["htop".into()];

        let after = edited.merged_onto(&requested, &applied);
        assert_eq!((after.profile_dev, after.flatpak), (Some(true), Some(true)));
        assert_eq!(after.packages, ["htop"]);
        assert_ne!(after, applied, "still to be applied");
        // Nothing flipped: the window shows exactly what was applied.
        assert_eq!(requested.merged_onto(&requested, &applied), applied);
    }

    #[test]
    fn unset_switches_follow_the_running_system() {
        // A system installed with the gaming profile, snapshots and hibernation.
        let bins = [
            "gamemoderun",
            "mangohud",
            "lutris",
            "vexel-snapshot",
            "gh",
            "flatpak",
        ];
        let bin = |n: &str| bins.contains(&n);
        let unit = |n: &str| n == "mkswap-";
        let on = |sw| active_in_system(sw, &bin, &unit);
        assert!(on(ManagedSwitch::Gaming));
        assert!(on(ManagedSwitch::Snapshots));
        assert!(on(ManagedSwitch::Hibernation));
        assert!(on(ManagedSwitch::Flatpak));
        // `gh` alone (installed from the Store) is not the dev profile.
        assert!(!on(ManagedSwitch::Dev));
        assert!(!on(ManagedSwitch::Tpm2));
        assert!(!on(ManagedSwitch::Fingerprint));
        assert!(!on(ManagedSwitch::Ocr));
        assert!(!on(ManagedSwitch::ScreenRec));
    }

    #[test]
    fn the_managed_file_wins_over_the_probe() {
        for sw in ManagedSwitch::ALL {
            assert!(effective(Some(true), sw));
            assert!(!effective(Some(false), sw));
        }
    }
}
