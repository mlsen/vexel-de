//! The settings file `edit.kdl`, which all editor windows share.

use std::path::PathBuf;
use std::time::SystemTime;

use vexel_protocol::{app_config_path, file_mtime, ConfigError, EditAppConfig};

/// Keeps the settings of one window in step with the file. The file is always written whole,
/// so a window has to take over what other windows changed ([`SettingsFile::refresh`]) before
/// it changes something itself.
pub struct SettingsFile {
    path: Option<PathBuf>,
    mtime: Option<SystemTime>,
}

impl SettingsFile {
    pub fn load() -> (Self, EditAppConfig) {
        Self::load_from(app_config_path("edit"))
    }

    fn load_from(path: Option<PathBuf>) -> (Self, EditAppConfig) {
        // Taken before reading: a change in between is noticed later.
        let mtime = path.as_deref().and_then(file_mtime);
        let cfg = path
            .as_deref()
            .and_then(|p| EditAppConfig::from_file(p).ok())
            .unwrap_or_default();
        (Self { path, mtime }, cfg)
    }

    /// Reads the file again if it changed. Returns the settings if they differ from `cfg`.
    pub fn refresh(&mut self, cfg: &EditAppConfig) -> Option<EditAppConfig> {
        let path = self.path.as_deref()?;
        let mtime = file_mtime(path);
        if mtime == self.mtime {
            return None;
        }
        // Missing or broken (somebody is editing it): keep what we have, look again later.
        let new = EditAppConfig::from_file(path).ok()?;
        self.mtime = mtime;
        (new != *cfg).then_some(new)
    }

    pub fn save(&mut self, cfg: &EditAppConfig) -> Result<(), ConfigError> {
        let Some(path) = self.path.as_deref() else {
            return Err(ConfigError::Invalid(
                "HOME / XDG_CONFIG_HOME not set".into(),
            ));
        };
        cfg.save_to_file(path)?;
        self.mtime = file_mtime(path);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_windows_keep_each_others_changes() {
        let dir = std::env::temp_dir().join(format!("vexel-edit-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("edit.kdl");
        let open = || SettingsFile::load_from(Some(file.clone()));
        // Changes a setting the way a window does. File times only tick every few milliseconds.
        let change = |win: &mut (SettingsFile, EditAppConfig), f: fn(&mut EditAppConfig)| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            if let Some(new) = win.0.refresh(&win.1) {
                win.1 = new;
            }
            f(&mut win.1);
            win.0.save(&win.1).unwrap();
        };

        let (mut a, mut b) = (open(), open());
        assert_eq!(a.1, EditAppConfig::default());
        change(&mut a, |cfg| cfg.tab_width = 8);
        change(&mut b, |cfg| cfg.trim_trailing_whitespace = true);
        let saved = open().1;
        assert_eq!((saved.tab_width, saved.trim_trailing_whitespace), (8, true));
        assert!(b.0.refresh(&b.1).is_none(), "nothing new");
        assert_eq!(a.0.refresh(&a.1), Some(saved.clone()));

        // A broken or missing file changes nothing.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, "tab-width { ").unwrap();
        assert!(b.0.refresh(&b.1).is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(b.0.refresh(&b.1).is_none());
        assert_eq!(b.1, saved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
