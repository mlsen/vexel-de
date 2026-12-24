//! The user's `vexel.kdl` as Settings reads and writes it.
//!
//! The file can change while the window is open: people edit it by hand (the "Open config
//! folder" button invites them to), and the taskbar saves its pinned apps there. Saving
//! therefore reads the file again and puts only what was changed in Settings on top.

use std::path::{Path, PathBuf};

use serde_json::Value;
use vexel_protocol::{Keybind, VexelConfig};

use crate::backend::theme_is_installed;

pub struct ConfigFile {
    path: PathBuf,
    /// Defaults + system config: the user's file stores only what differs.
    base: VexelConfig,
    /// The file's content when it was last read or written.
    seen: VexelConfig,
}

impl ConfigFile {
    pub fn new(path: PathBuf, base: VexelConfig, seen: VexelConfig) -> Self {
        Self { path, base, seen }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn base(&self) -> &VexelConfig {
        &self.base
    }

    /// Whether both configs would be written as the same file.
    pub fn same_content(&self, a: &VexelConfig, b: &VexelConfig) -> bool {
        a.to_kdl_string_over(&self.base) == b.to_kdl_string_over(&self.base)
    }

    /// What the file says now; `None` if there is none.
    fn read(&self) -> Result<Option<VexelConfig>, String> {
        if !self.path.exists() {
            return Ok(None);
        }
        let mut config =
            VexelConfig::from_file_over(&self.path, &self.base).map_err(|e| e.to_string())?;
        config.retain_known_theme_binds(theme_is_installed);
        Ok(Some(config))
    }

    /// Takes over what changed in the file since it was last read; what `configs` changed
    /// themselves stays. They are left alone if the file cannot be read.
    pub fn refresh(&mut self, configs: [&mut VexelConfig; 2]) -> Result<(), String> {
        if let Some(now) = self.read()? {
            for config in configs {
                *config = merge(&self.seen, config, &now);
            }
            self.seen = now;
        }
        Ok(())
    }

    /// Writes `config` after taking over what changed in the file meanwhile. A file that
    /// cannot be read is kept as a copy first, whose path is returned.
    pub fn save(&mut self, config: &mut VexelConfig) -> Result<Option<PathBuf>, String> {
        let backup = match self.read() {
            Ok(Some(now)) => {
                *config = merge(&self.seen, config, &now);
                self.seen = now;
                None
            }
            Ok(None) => None,
            Err(err) => {
                let copy = back_up(&self.path).map_err(|e| e.to_string())?;
                tracing::warn!(error = %err, backup = %copy.display(), "vexel.kdl is not readable, kept a copy before saving");
                Some(copy)
            }
        };
        // What the next start will read. Never write a file it could not.
        let mut written =
            VexelConfig::from_kdl_str_over(&config.to_kdl_string_over(&self.base), &self.base)
                .map_err(|e| e.to_string())?;
        config
            .save_to_file_over(&self.path, &self.base)
            .map_err(|e| e.to_string())?;
        // The rows of the shortcut list stay where they are.
        written.keybinds = config.keybinds.clone();
        self.seen = written.clone();
        *config = written;
        Ok(backup)
    }
}

/// Copies `path` next to itself as `vexel.kdl.bak`, or `.bak2`, `.bak3`, ... so that an older
/// copy with other content is never overwritten.
fn back_up(path: &Path) -> std::io::Result<PathBuf> {
    let content = std::fs::read(path)?;
    let mut copy = path.with_extension("kdl.bak");
    let mut n = 1;
    while copy.exists() {
        if std::fs::read(&copy).is_ok_and(|old| old == content) {
            return Ok(copy);
        }
        n += 1;
        copy = path.with_extension(format!("kdl.bak{n}"));
    }
    std::fs::write(&copy, content)?;
    Ok(copy)
}

/// `theirs` (the file) with the changes `ours` (Settings) made to `base` (the file as last
/// seen). Where both changed the same setting, Settings wins: that was the last action.
fn merge(base: &VexelConfig, ours: &VexelConfig, theirs: &VexelConfig) -> VexelConfig {
    let json = |c: &VexelConfig| serde_json::to_value(c).ok();
    let mut merged = (|| {
        let value = merge_value(Some(json(base)?), Some(json(ours)?), Some(json(theirs)?))?;
        serde_json::from_value::<VexelConfig>(value).ok()
    })()
    .unwrap_or_else(|| ours.clone());
    // Reading the file back puts the binds in another order: not a change.
    let reordered = base.keybinds.len() == theirs.keybinds.len()
        && base.keybinds.iter().all(|b| theirs.keybinds.contains(b));
    let their_binds = if reordered { base } else { theirs };
    merged.keybinds = merge_list(
        &base.keybinds,
        &ours.keybinds,
        &their_binds.keybinds,
        |a: &Keybind, b: &Keybind| a.same_combo(b.mods, &b.key),
    );
    // Settings does not edit the taskbar's pinned apps, not even with "Reset to defaults".
    merged.pinned_apps = theirs.pinned_apps.clone();
    merged
}

fn merge_value(base: Option<Value>, ours: Option<Value>, theirs: Option<Value>) -> Option<Value> {
    if ours == base {
        return theirs;
    }
    if theirs == base || ours == theirs {
        return ours;
    }
    match (base, ours, theirs) {
        (base, Some(Value::Object(mut ours)), Some(Value::Object(mut theirs))) => {
            let mut base = match base {
                Some(Value::Object(map)) => map,
                _ => Default::default(),
            };
            let mut keys: Vec<String> = theirs.keys().cloned().collect();
            keys.extend(ours.keys().filter(|k| !theirs.contains_key(*k)).cloned());
            Some(Value::Object(
                keys.into_iter()
                    .filter_map(|k| {
                        merge_value(base.remove(&k), ours.remove(&k), theirs.remove(&k))
                            .map(|v| (k, v))
                    })
                    .collect(),
            ))
        }
        (Some(Value::Array(base)), Some(Value::Array(ours)), Some(Value::Array(theirs))) => {
            Some(Value::Array(merge_list(&base, &ours, &theirs, |_, _| {
                false
            })))
        }
        (_, ours, _) => ours,
    }
}

/// Lists merge per entry: what Settings removed goes, what it added comes at the end and
/// replaces the entries of `theirs` it conflicts with.
fn merge_list<T: Clone + PartialEq>(
    base: &[T],
    ours: &[T],
    theirs: &[T],
    conflict: impl Fn(&T, &T) -> bool,
) -> Vec<T> {
    if ours == base {
        return theirs.to_vec();
    }
    if theirs == base {
        return ours.to_vec();
    }
    // `a` without the entries of `b`, counting equal entries.
    let without = |a: &[T], b: &[T]| {
        let mut left = a.to_vec();
        for entry in b {
            if let Some(i) = left.iter().position(|x| x == entry) {
                left.remove(i);
            }
        }
        left
    };
    let added = without(ours, base);
    let mut merged = without(theirs, &without(base, ours));
    // Added on both sides: once is enough.
    let added = without(&added, &without(theirs, base));
    merged.retain(|t| !added.iter().any(|a| conflict(a, t)));
    merged.extend(added);
    merged
}

/// Settings shows the theme the desktop has. When it was switched elsewhere (a shortcut,
/// vexel-ctl), saving must not bring the old one back, and the switch is no unsaved change.
pub fn follow_theme_switch(
    shown: &str,
    live: &str,
    config: &mut VexelConfig,
    saved: &mut VexelConfig,
) {
    if shown != live {
        config.theme = live.to_string();
        saved.theme = live.to_string();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A config file with `kdl` in it, opened by Settings.
    fn open(name: &str, kdl: &str) -> (Dir, ConfigFile, VexelConfig) {
        let dir =
            std::env::temp_dir().join(format!("vexel-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("vexel.kdl");
        std::fs::write(&path, kdl).unwrap();
        let layers = VexelConfig::load_layers(None, Some(&path));
        let file = ConfigFile::new(path, layers.base, layers.config.clone());
        (Dir(dir), file, layers.config)
    }

    fn spawned_by(config: &VexelConfig, combo: &str) -> Option<String> {
        config
            .keybinds
            .iter()
            .find(|b| b.combo_string() == combo)
            .map(|b| format!("{:?}", b.action))
    }

    #[test]
    fn edits_by_hand_survive_a_switch_in_settings() {
        let (_dir, mut file, mut config) =
            open("hand", "ui { desktops 3; }\nautostart { spawn \"one\"; }\n");
        let by_hand = "ui { desktops 3; focus-follows-mouse true; }\n\
             autostart { spawn \"one\"; spawn \"two\"; }\n\
             keybinds { bind \"Super+E\" { spawn \"nvim\"; }; }\n";
        std::fs::write(file.path(), by_hand).unwrap();
        let expected = VexelConfig::from_kdl_str_over(by_hand, file.base()).unwrap();
        assert!(expected.focus_follows_mouse);
        assert_ne!(expected.keybinds, config.keybinds);

        config.desktops = 6;
        assert_eq!(file.save(&mut config), Ok(None));
        let on_disk = VexelConfig::load_layers(None, Some(file.path())).config;
        assert_eq!(on_disk.desktops, 6);
        assert!(on_disk.focus_follows_mouse);
        assert_eq!(
            spawned_by(&on_disk, "Super+E"),
            spawned_by(&expected, "Super+E")
        );
        assert_eq!(on_disk.autostart, ["one", "two"]);
        // The window shows the edits as well.
        assert!(config.focus_follows_mouse);
        assert_eq!(config.keybinds, on_disk.keybinds);
    }

    /// The merge goes through JSON; a value that did not survive that would silently undo
    /// what was edited by hand.
    #[test]
    fn every_kind_of_setting_survives_the_merge() {
        use vexel_protocol::{OutputConfig, OutputTransform, SnapZone, WindowRule};
        let binds = r#"
keybinds {
    bind "Super+E" { spawn "nvim \"a b\""; }
    bind "Super+Alt+Left" { snap "top-left"; }
    unbind "Super+Space"
}
"#;
        let (_dir, mut file, mut config) = open("full", "");
        let mut by_hand = VexelConfig::from_kdl_str_over(binds, file.base()).unwrap();
        assert_ne!(by_hand.keybinds, config.keybinds);
        by_hand.theme = "catppuccin-mocha".into();
        by_hand.locale = Some("de".into());
        by_hand.ui_scale = Some(1.35);
        by_hand.wallpaper = Some("/home/u/Bilder/Bärlauch.png".into());
        by_hand.input.pointer.accel_speed = 0.35;
        by_hand.terminal.opacity = 0.92;
        by_hand.night_light_temp_k = 3600;
        by_hand.idle_lock_secs = Some(300);
        by_hand.outputs.insert(
            "HDMI-A-1".into(),
            OutputConfig {
                scale: Some(1.15),
                x: Some(-1920),
                y: Some(200),
                transform: OutputTransform::Rotate90,
                primary: true,
                mode: Some("3840x2160@60".into()),
            },
        );
        let docked = by_hand.outputs.clone();
        by_hand.output_profiles.insert("eDP-1@BOE".into(), docked);
        by_hand.window_rules.push(WindowRule {
            app_id: Some("pavucontrol".into()),
            title: None,
            floating: Some(true),
            center: None,
            desktop: Some(2),
            sticky: None,
            snap: Some(SnapZone::TopLeft),
            width: Some(820),
            height: Some(540),
            ssd: Some(false),
        });
        let written = by_hand.to_kdl_string_over(file.base());
        std::fs::write(file.path(), &written).unwrap();

        config.desktops = 7;
        file.save(&mut config).unwrap();
        by_hand.desktops = 7;
        assert_eq!(
            std::fs::read_to_string(file.path()).unwrap(),
            by_hand.to_kdl_string_over(file.base())
        );
    }

    #[test]
    fn a_broken_file_is_kept_as_a_copy() {
        let (_dir, mut file, mut config) = open("broken", "ui { desktops 3; }\n");
        let copy = |ext: &str| file.path().with_extension(ext);
        let (bak, bak2) = (copy("kdl.bak"), copy("kdl.bak2"));
        std::fs::write(file.path(), "ui { desktops 5; }\nkeybinds {").unwrap();
        config.focus_follows_mouse = true;
        assert_eq!(file.save(&mut config), Ok(Some(bak.clone())));
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            "ui { desktops 5; }\nkeybinds {"
        );
        // Broken again: the first copy stays.
        std::fs::write(file.path(), "wallpaper {").unwrap();
        assert_eq!(file.save(&mut config), Ok(Some(bak2.clone())));
        assert_eq!(
            std::fs::read_to_string(&bak).unwrap(),
            "ui { desktops 5; }\nkeybinds {"
        );
        assert_eq!(std::fs::read_to_string(&bak2).unwrap(), "wallpaper {");
        let on_disk = VexelConfig::load_layers(None, Some(file.path()));
        assert!(on_disk.user_error.is_none());
        assert!(on_disk.config.focus_follows_mouse);
        assert_eq!(on_disk.config.desktops, 3);
    }

    #[test]
    fn reloading_takes_the_file_over_and_keeps_unsaved_edits() {
        let (_dir, mut file, mut config) = open("reload", "ui { desktops 3; }\n");
        let mut saved = config.clone();
        config.night_light_enabled = true;
        std::fs::write(file.path(), "ui { desktops 7; }\n").unwrap();
        file.refresh([&mut config, &mut saved]).unwrap();
        assert_eq!((config.desktops, saved.desktops), (7, 7));
        assert!(config.night_light_enabled && !saved.night_light_enabled);
        assert!(!file.same_content(&config, &saved));

        std::fs::write(file.path(), "ui { desktops").unwrap();
        assert!(file.refresh([&mut config, &mut saved]).is_err());
        assert_eq!(config.desktops, 7);
    }

    #[test]
    fn the_same_shortcut_changed_on_both_sides_ends_up_bound_once() {
        let kdl = |cmd: &str| format!("keybinds {{ bind \"Super+E\" {{ spawn \"{cmd}\"; }}; }}\n");
        let (_dir, mut file, mut config) = open("binds", &kdl("files"));
        std::fs::write(
            file.path(),
            format!("{}autostart {{ spawn \"sync\"; }}\n", kdl("term")),
        )
        .unwrap();
        for b in &mut config.keybinds {
            if b.combo_string() == "Super+E" {
                b.action = vexel_protocol::BindAction::Spawn("editor".into());
            }
        }
        file.save(&mut config).unwrap();
        let bound: Vec<_> = config
            .keybinds
            .iter()
            .filter(|b| b.combo_string() == "Super+E")
            .collect();
        assert_eq!(bound.len(), 1);
        assert_eq!(
            bound[0].action,
            vexel_protocol::BindAction::Spawn("editor".into())
        );
    }

    #[test]
    fn lists_merge_per_entry() {
        let l = |s: &str| s.chars().collect::<Vec<char>>();
        let m = |b, o, t| merge_list(&l(b), &l(o), &l(t), |_, _| false);
        assert_eq!(m("abc", "ac", "abcd"), l("acd"));
        assert_eq!(m("abc", "abcx", "bc"), l("bcx"));
        // One of two equal entries removed; the same one added on both sides.
        assert_eq!(m("aab", "ab", "aabc"), l("abc"));
        assert_eq!(m("a", "ax", "axy"), l("axy"));
    }

    #[test]
    fn resetting_leaves_the_pinned_apps_alone() {
        let (_dir, mut file, mut config) =
            open("reset", "ui { desktops 3; }\npinned { app \"firefox\"; }\n");
        let pinned = config.pinned_apps.clone();
        config = file.base().clone();
        file.save(&mut config).unwrap();
        assert_eq!(config.pinned_apps, pinned);
        assert_eq!(config.desktops, VexelConfig::default().desktops);
    }

    #[test]
    fn a_theme_switched_elsewhere_is_not_switched_back() {
        let (_dir, mut file, mut config) = open("theme", "theme \"catppuccin-latte\"\n");
        let mut saved = config.clone();
        follow_theme_switch(
            "catppuccin-latte",
            "catppuccin-mocha",
            &mut config,
            &mut saved,
        );
        assert!(file.same_content(&config, &saved), "nothing to save");
        config.desktops = 5;
        file.save(&mut config).unwrap();
        let on_disk = VexelConfig::load_layers(None, Some(file.path())).config;
        assert_eq!(on_disk.theme, "catppuccin-mocha");
        // A theme picked in Settings itself stays an unsaved change.
        config.theme = "catppuccin-frappe".into();
        follow_theme_switch(
            "catppuccin-frappe",
            "catppuccin-frappe",
            &mut config,
            &mut saved,
        );
        assert!(!file.same_content(&config, &saved));
    }
}
