//! The settings file `term.kdl`, which all terminal windows share.

use std::path::PathBuf;
use std::time::SystemTime;

use vexel_protocol::{app_config_path, file_mtime, ConfigError, TermAppConfig};

/// Keeps the settings of one window in step with the file.
///
/// The file is always written whole, so a window has to take over what other windows changed
/// ([`SettingsFile::refresh`]) before it changes something itself. Which profile is active is
/// up to each window; the file says which one new windows start with.
pub struct SettingsFile {
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
    /// The profile new windows start with.
    start_profile: String,
}

impl SettingsFile {
    pub fn load() -> (Self, TermAppConfig) {
        Self::load_from(app_config_path("term"))
    }

    fn load_from(path: Option<PathBuf>) -> (Self, TermAppConfig) {
        let mtime = path.as_deref().and_then(file_mtime);
        let cfg = path
            .as_deref()
            .and_then(|p| TermAppConfig::from_file(p).ok())
            .unwrap_or_default();
        let file = Self {
            path,
            mtime,
            start_profile: cfg.active_profile.clone(),
        };
        (file, cfg)
    }

    /// Reads the file again if it changed, into `cfg`. The window keeps its active profile
    /// unless that is gone. Returns whether `cfg` is different now.
    pub fn refresh(&mut self, cfg: &mut TermAppConfig) -> bool {
        let Some(path) = self.path.as_deref() else {
            return false;
        };
        let mtime = file_mtime(path);
        if mtime == self.mtime {
            return false;
        }
        // Missing or broken (somebody is editing it): keep what we have, look again later.
        let Ok(mut new) = TermAppConfig::from_file(path) else {
            return false;
        };
        self.mtime = mtime;
        self.start_profile = new.active_profile.clone();
        new.select_profile(&cfg.active_profile);
        if new == *cfg {
            return false;
        }
        *cfg = new;
        true
    }

    /// The user chose the active profile of `cfg`: new windows start with it as well.
    pub fn set_start_profile(&mut self, cfg: &TermAppConfig) {
        self.start_profile = cfg.active_profile.clone();
    }

    pub fn save(&mut self, cfg: &TermAppConfig) -> Result<(), ConfigError> {
        let Some(path) = self.path.as_deref() else {
            return Err(ConfigError::Invalid(
                "HOME / XDG_CONFIG_HOME not set".into(),
            ));
        };
        let mut on_disk = cfg.clone();
        on_disk.active_profile = self.start_profile.clone();
        on_disk.save_to_file(path)?;
        self.mtime = file_mtime(path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settings file in a directory of its own, removed at the end.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("vexel-term-test-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn open(&self) -> (SettingsFile, TermAppConfig) {
            SettingsFile::load_from(Some(self.0.join("term.kdl")))
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Changes a setting the way a window does. File times only tick every few milliseconds.
    fn change(
        (file, cfg): &mut (SettingsFile, TermAppConfig),
        change: impl FnOnce(&mut TermAppConfig),
    ) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        file.refresh(cfg);
        change(cfg);
        cfg.sync_to_active_profile();
        file.save(cfg).unwrap();
    }

    #[test]
    fn two_windows_keep_each_others_changes() {
        let dir = TempFile::new("two");
        let (mut a, mut b) = (dir.open(), dir.open());
        change(&mut a, |cfg| cfg.scrollback_lines = 25_000);
        change(&mut a, |cfg| cfg.font_size = Some(15.0));
        change(&mut b, |cfg| cfg.confirm_close_busy = false);
        change(&mut b, |cfg| cfg.padding = Some(4));
        assert_eq!(b.1.scrollback_lines, 25_000, "b has it as well now");

        let (_, saved) = dir.open();
        assert_eq!(saved.scrollback_lines, 25_000);
        assert_eq!(saved.font_size, Some(15.0));
        assert_eq!(saved.padding, Some(4));
        assert!(!saved.confirm_close_busy);

        // Nothing new: nothing to do.
        assert!(!b.0.refresh(&mut b.1));
        assert!(a.0.refresh(&mut a.1));
        assert_eq!(a.1, b.1);
    }

    #[test]
    fn every_window_has_its_own_active_profile() {
        let dir = TempFile::new("profile");
        let (mut a, mut b) = (dir.open(), dir.open());
        // `vexel-term --profile Presentation`: not what other windows start with.
        assert!(b.1.select_profile("Presentation"));
        change(&mut b, |cfg| cfg.font_size = Some(22.0));
        let (_, saved) = dir.open();
        assert_eq!(saved.active_profile, "Default");
        let size = |cfg: &TermAppConfig, name: &str| {
            let profile = cfg.profiles.iter().find(|p| p.name == name);
            profile.unwrap().font_size
        };
        assert_eq!(size(&saved, "Presentation"), Some(22.0));
        assert_ne!(size(&saved, "Default"), Some(22.0));

        // Chosen in the settings: new windows start with it, open ones stay as they are.
        std::thread::sleep(std::time::Duration::from_millis(20));
        a.0.refresh(&mut a.1);
        let name = a.1.create_profile(false);
        a.0.set_start_profile(&a.1);
        a.0.save(&a.1).unwrap();
        change(&mut b, |cfg| cfg.scrollback_lines = 2000);
        assert_eq!(b.1.active_profile, "Presentation");
        assert_eq!(dir.open().1.active_profile, name);

        // The profile of a window is deleted in another one.
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(a.0.refresh(&mut a.1));
        assert!(a.1.select_profile("Presentation") && a.1.delete_active_profile());
        a.0.set_start_profile(&a.1);
        a.0.save(&a.1).unwrap();
        assert!(b.0.refresh(&mut b.1));
        assert_eq!(b.1.active_profile, a.1.active_profile);
    }

    #[test]
    fn a_broken_or_missing_file_changes_nothing() {
        let dir = TempFile::new("broken");
        let mut a = dir.open();
        change(&mut a, |cfg| cfg.scrollback_lines = 25_000);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.0.join("term.kdl"), "profile \"Default { ").unwrap();
        assert!(!a.0.refresh(&mut a.1));
        assert_eq!(a.1.scrollback_lines, 25_000);
        std::fs::remove_file(dir.0.join("term.kdl")).unwrap();
        assert!(!a.0.refresh(&mut a.1));
        assert_eq!(a.1.scrollback_lines, 25_000);
    }
}
