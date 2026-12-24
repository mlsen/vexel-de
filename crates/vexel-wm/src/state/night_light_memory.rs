//! Remembers Night Light as the user switched it in the quick settings. That switch does not
//! write `vexel.kdl`, but the choice is to last until it is changed there or in the file.

use super::*;

/// `(enabled, temperature)` as `vexel.kdl` says.
pub(super) fn configured(config: &VexelConfig) -> (bool, u32) {
    (
        config.night_light_enabled,
        config.night_light_temp_k.clamp(2500, 6500),
    )
}

/// It lies next to the learned monitor profiles.
fn file(profiles_path: &std::path::Path) -> PathBuf {
    profiles_path.with_file_name("night-light.json")
}

/// The remembered choice, unless `vexel.kdl` was changed since: that one is newer then.
pub(super) fn load(profiles_path: &std::path::Path, config: &VexelConfig) -> Option<(bool, u32)> {
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(file(profiles_path)).ok()?).ok()?;
    let pair = |v: &serde_json::Value| {
        let temp = u32::try_from(v.get("temp_k")?.as_u64()?).ok()?;
        Some((v.get("enabled")?.as_bool()?, temp.clamp(2500, 6500)))
    };
    (pair(saved.get("config")?)? == configured(config))
        .then(|| pair(&saved))
        .flatten()
}

impl VexelState {
    pub(super) fn remember_night_light(&self) {
        let Some(path) = self.learned_profiles_path.as_deref().map(file) else {
            return;
        };
        let config = configured(&self.config);
        let result = if (self.night_light_enabled, self.night_light_temp_k) == config {
            match fs::remove_file(&path) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        } else {
            let json = json!({
                "enabled": self.night_light_enabled,
                "temp_k": self.night_light_temp_k,
                "config": { "enabled": config.0, "temp_k": config.1 },
            });
            let tmp = path.with_extension("json.tmp");
            path.parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::write(&tmp, json.to_string()))
                .and_then(|()| fs::rename(&tmp, &path))
        };
        if let Err(err) = result {
            warn!(path = %path.display(), error = %err, "failed to remember Night Light");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::make_test_state;
    use super::*;
    use vexel_protocol::{IpcMethod, IpcRequest};

    #[test]
    fn night_light_from_the_quick_settings_lasts_until_it_is_changed() {
        let (_event_loop, _display, mut state) = make_test_state();
        let dir = std::env::temp_dir().join(format!("vexel-wm-night-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let profiles = dir.join("output-profiles.json");
        state.config_path = Some(dir.join("vexel.kdl"));
        state.learned_profiles_path = Some(profiles.clone());
        let save = |state: &mut VexelState, kdl: &str| {
            fs::write(dir.join("vexel.kdl"), kdl).unwrap();
            state.reload_config_and_theme().unwrap();
        };
        let switch = |state: &mut VexelState, enabled| {
            let method = IpcMethod::SetNightLight {
                enabled,
                temp_k: None,
            };
            let resp = state.handle_ipc_request(IpcRequest::new(1, method));
            assert!(resp.error.is_none());
        };
        let at_login = |state: &VexelState| load(&profiles, &state.config).map(|(on, _)| on);
        save(&mut state, "desktops 4");
        assert!(!state.night_light_enabled);

        // Something else is saved in the settings: it stays on, after the next login too.
        switch(&mut state, true);
        save(&mut state, "desktops 5");
        assert!(state.night_light_enabled);
        assert_eq!(at_login(&state), Some(true));

        // On in the file, switched off in the quick settings.
        save(&mut state, "display { night-light true; }");
        assert!(state.night_light_enabled);
        assert_eq!(at_login(&state), None, "the file is newer");
        switch(&mut state, false);
        save(&mut state, "desktops 3\ndisplay { night-light true; }");
        assert!(!state.night_light_enabled);
        assert_eq!(at_login(&state), Some(false));

        // Another temperature in the settings counts at once.
        save(
            &mut state,
            "display { night-light true; night-light-temp 3000; }",
        );
        assert!(state.night_light_enabled);
        assert_eq!(state.night_light_temp_k, 3000);

        // Back to what the file says: nothing to remember.
        switch(&mut state, false);
        switch(&mut state, true);
        assert!(!file(&profiles).exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
