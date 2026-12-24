//! Monitor arrangement: remembering it per set of connected monitors and keeping the
//! monitors next to each other.

use super::*;
use smithay::reexports::{
    calloop::timer::{TimeoutAction, Timer},
    wayland_server::backend::GlobalId,
};

type Rect = Rectangle<i32, Logical>;

/// How far `b` is away from `a` horizontally and vertically (0 or less: they touch or
/// share that axis).
fn gap(a: &Rect, b: &Rect) -> (i32, i32) {
    let dx = (b.loc.x - (a.loc.x + a.size.w)).max(a.loc.x - (b.loc.x + b.size.w));
    let dy = (b.loc.y - (a.loc.y + a.size.h)).max(a.loc.y - (b.loc.y + b.size.h));
    (dx, dy)
}

/// Moves monitors that lost touch with their neighbours back to them, and those a neighbour
/// has grown into aside. Positions are remembered in logical pixels, so another scale, mode
/// or rotation of one monitor leaves a gap next to it that the pointer cannot cross (or an
/// overlap). The first rectangle (the primary monitor) stays where it is. Monitors placed
/// at the same spot (mirrored) stay together.
pub(super) fn close_layout_gaps(rects: &mut [Rect]) {
    let wanted = rects.to_vec();
    let mut settled = vec![0];
    let mut open: Vec<usize> = (1..rects.len()).collect();
    while !open.is_empty() {
        // The monitor closest to those already in place goes next, next to that neighbour.
        let distance = |&(idx, anchor): &(usize, usize)| {
            let (a, r) = (rects[anchor], rects[idx]);
            let (dx, dy) = gap(&a, &r);
            // The pointer does not get across where only the corners meet: a neighbour with a
            // real edge comes first unless it is far away.
            let corner = if (dx, dy) == (0, 0) {
                a.size.w.min(a.size.h).min(r.size.w).min(r.size.h)
            } else {
                0
            };
            let apart = wanted[idx].loc - wanted[anchor].loc;
            (
                dx.max(0) + dy.max(0) + corner,
                apart.x.abs() + apart.y.abs(),
            )
        };
        let Some((idx, anchor)) = open
            .iter()
            .flat_map(|&idx| settled.iter().map(move |&anchor| (idx, anchor)))
            .min_by_key(distance)
        else {
            break;
        };
        open.retain(|&i| i != idx);

        let a = rects[anchor];
        let r = &mut rects[idx];
        let (dx, dy) = gap(&a, r);
        // Diagonally apart: meeting at the corner is not enough to get across.
        let shared_x = if dy == 0 {
            a.size.w.min(r.size.w) / 4
        } else {
            0
        };
        let shared_y = if dx >= 0 {
            a.size.h.min(r.size.h) / 4
        } else {
            0
        };
        if dx > 0 {
            let by = dx + shared_x;
            r.loc.x += if r.loc.x > a.loc.x { -by } else { by };
        }
        if dy > 0 {
            let by = dy + shared_y;
            r.loc.y += if r.loc.y > a.loc.y { -by } else { by };
        }

        let covers = |rects: &[Rect], other: usize| {
            let (dx, dy) = gap(&rects[other], &rects[idx]);
            dx < 0 && dy < 0 && wanted[other].loc != wanted[idx].loc
        };
        for _ in 0..settled.len() {
            let Some(&other) = settled.iter().find(|&&other| covers(rects, other)) else {
                break;
            };
            // Where it was put tells the side it belongs to.
            let o = rects[other];
            let r = &mut rects[idx];
            let side = wanted[idx].loc - wanted[other].loc;
            let share = |offset: i32, before: i32, after: i32| {
                offset.abs() as f64 / if offset < 0 { before } else { after }.max(1) as f64
            };
            if share(side.x, r.size.w, o.size.w) >= share(side.y, r.size.h, o.size.h) {
                r.loc.x = if side.x < 0 {
                    o.loc.x - r.size.w
                } else {
                    o.loc.x + o.size.w
                };
            } else {
                r.loc.y = if side.y < 0 {
                    o.loc.y - r.size.h
                } else {
                    o.loc.y + o.size.h
                };
            }
        }
        if settled.iter().any(|&other| covers(rects, other)) {
            // No room between the others: it goes to the end of the row on its side.
            let row = settled.iter().map(|&i| rects[i]);
            if wanted[idx].loc.x < wanted[0].loc.x {
                if let Some(end) = row.min_by_key(|o| o.loc.x) {
                    rects[idx].loc = (end.loc.x - rects[idx].size.w, end.loc.y).into();
                }
            } else if let Some(end) = row.max_by_key(|o| o.loc.x + o.size.w) {
                rects[idx].loc = (end.loc.x + end.size.w, end.loc.y).into();
            }
        }
        settled.push(idx);
    }
}

/// A monitor's place before a relayout and what is on it: windows and the pointer.
pub(super) struct OnBoard {
    output: Output,
    loc: Point<i32, Logical>,
    windows: Vec<Window>,
    pointer: bool,
}

impl VexelState {
    /// Takes the built-in panel out of the desktop while the lid is closed and another
    /// monitor is there, and puts it back otherwise. Pointer, windows and panels would end
    /// up on a dark screen else. Returns whether that changed `outputs`; the caller goes on
    /// with [`Self::outputs_changed`].
    pub fn sync_lid_outputs(&mut self) -> bool {
        let internal = |o: &Output| Self::is_internal_output(&o.name());
        if self.lid_closed && self.outputs.iter().any(|o| !internal(o)) {
            let closed: Vec<(usize, Output)> = self
                .outputs
                .iter()
                .cloned()
                .enumerate()
                .filter(|(_, o)| internal(o))
                .collect();
            if closed.is_empty() {
                return false;
            }
            for (_, output) in &closed {
                self.remove_output(output);
            }
            self.parked_outputs.extend(closed);
            if std::mem::take(&mut self.blanked_behind_lid) {
                self.dpms_off = false;
            }
        } else {
            if self.parked_outputs.is_empty() {
                return false;
            }
            for (idx, output) in std::mem::take(&mut self.parked_outputs) {
                self.outputs.insert(idx.min(self.outputs.len()), output);
            }
            if self.lid_closed && !self.dpms_off {
                self.dpms_off = true;
                self.blanked_behind_lid = true;
            }
        }
        self.dpms_dirty = true;
        true
    }

    /// Withdraws the `wl_output` of a monitor that is no longer in use. Programs hear about
    /// it at once, but one that is just about to bind it would be disconnected if it was
    /// gone already: it is only removed for good later.
    pub fn retire_output_global(&self, global: GlobalId) {
        self.display_handle.disable_global::<Self>(global.clone());
        let timer = Timer::from_duration(Duration::from_secs(10));
        let removal = self.loop_handle.insert_source(timer, move |_, _, state| {
            state.display_handle.remove_global::<Self>(global.clone());
            TimeoutAction::Drop
        });
        if let Err(err) = removal {
            warn!(error = %err, "failed to schedule removing a wl_output");
        }
    }

    /// Monitors were added or removed: arranges those that are there now and brings windows
    /// and pointer back onto them.
    pub fn outputs_changed(&mut self) {
        if !self.apply_matching_output_profile() {
            self.relayout_outputs();
        }
        self.clamp_windows_to_outputs();
        let on_an_output = self.outputs.iter().any(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|g| g.to_f64().contains(self.pointer_location))
        });
        if !on_an_output {
            if let Some(primary) = self.primary_output() {
                let geo = self.output_geometry_or_default(Some(&primary));
                self.pointer_location = (
                    geo.loc.x as f64 + geo.size.w as f64 * 0.5,
                    geo.loc.y as f64 + geo.size.h as f64 * 0.5,
                )
                    .into();
            }
        }
        // The surface under the pointer may be gone or have moved.
        self.refresh_pointer_focus();
        self.mark_dirty();
    }

    pub(super) fn outputs_with_contents(&self) -> Vec<OnBoard> {
        let geometry = |o: &Output| self.space.output_geometry(o);
        // Not `output_at`: what lies on no monitor (its one was removed) is on none here.
        let output_at = |p: Point<f64, Logical>| {
            self.outputs
                .iter()
                .position(|o| geometry(o).is_some_and(|g| g.to_f64().contains(p)))
        };
        let pointer_on = output_at(self.pointer_location);
        let mut windows = vec![Vec::new(); self.outputs.len()];
        for window in self.space.elements() {
            if let Some(idx) = self.window_center(window).and_then(output_at) {
                windows[idx].push(window.clone());
            }
        }
        self.outputs
            .iter()
            .zip(windows)
            .enumerate()
            .filter_map(|(idx, (output, windows))| {
                Some(OnBoard {
                    output: output.clone(),
                    loc: geometry(output)?.loc,
                    windows,
                    pointer: pointer_on == Some(idx),
                })
            })
            .collect()
    }

    pub(super) fn carry_contents_along(&mut self, before: Vec<OnBoard>) {
        for OnBoard {
            output,
            loc,
            windows,
            pointer,
        } in before
        {
            let by = match self.space.output_geometry(&output) {
                Some(geo) if geo.loc != loc => geo.loc - loc,
                _ => continue,
            };
            if pointer {
                self.pointer_location += by.to_f64();
            }
            for window in windows {
                if let Some(at) = self.space.element_location(&window) {
                    self.relocate_window(&window, at + by);
                }
                if let Some(meta) =
                    Self::window_key(&window).and_then(|k| self.window_meta.get_mut(&k))
                {
                    if let Some((_, target, _)) = &mut meta.pending_location {
                        *target += by;
                    }
                }
            }
        }
    }

    /// The user is arranging the monitors: from now on every connected one has the position
    /// it is at, not only the one being moved. Otherwise the others would line up anew
    /// around it.
    pub(super) fn hold_output_positions(&mut self) {
        if self.outputs.len() < 2 {
            return;
        }
        for out in self.outputs.clone() {
            let name = out.name();
            let geo = self.output_geometry_or_default(Some(&out));
            let explicit = self.explicit_outputs.get(&name);
            let (x, y) = (explicit.and_then(|c| c.x), explicit.and_then(|c| c.y));
            let entry = self.config.outputs.entry(name).or_default();
            entry.x = x.or(Some(geo.loc.x));
            entry.y = y.or(Some(geo.loc.y));
        }
    }

    /// Lines the connected monitors up side by side again, whatever placed them before.
    /// [`Self::remember_output_layout`] takes that over into the learned profile.
    pub fn reset_output_positions(&mut self) {
        for out in &self.outputs {
            let name = out.name();
            for entry in [
                self.explicit_outputs.get_mut(&name),
                self.config.outputs.get_mut(&name),
            ]
            .into_iter()
            .flatten()
            {
                entry.x = None;
                entry.y = None;
            }
        }
        self.relayout_outputs();
        self.clamp_windows_to_outputs();
        self.pointer_location =
            self.clamp_pointer_to_outputs(self.pointer_location, self.pointer_location);
        self.notify_shell("theme_changed");
        self.mark_dirty();
    }

    /// `vexel.kdl` was edited (see [`Self::follow_edited_output_config`]) and the new
    /// arrangement is in effect: remember it. What was forgotten is already gone from the
    /// learned profile, so this always has something to write.
    pub(super) fn relearn_output_layout(&mut self) {
        self.learn_output_layout();
        self.schedule_learned_profiles_save();
    }

    /// Everything that depends on where the monitors are, after [`Self::relayout_outputs`]
    /// moved or turned them: windows and pointer stay reachable.
    pub(super) fn follow_moved_outputs(&mut self) {
        self.title_cache.clear();
        self.wallpaper_cache.clear();
        self.blurred_wallpaper_cache.clear();
        self.alt_tab_cache = None;
        self.clamp_windows_to_outputs();
        self.pointer_location =
            self.clamp_pointer_to_outputs(self.pointer_location, self.pointer_location);
    }

    /// Name and place of every connected monitor, sorted by name.
    pub(super) fn output_places(&self) -> Vec<(String, Rect)> {
        let mut places: Vec<_> = self
            .outputs
            .iter()
            .map(|o| (o.name(), self.output_geometry_or_default(Some(o))))
            .collect();
        places.sort_by(|a, b| a.0.cmp(&b.0));
        places
    }

    /// `vexel.kdl` was read again: what the user edited in it since the last time counts
    /// more than what was learned before. Returns whether the overall `ui { scale }` is to
    /// be applied to all monitors, and whether the arrangement has to be learned anew.
    pub(super) fn follow_edited_output_config(&mut self) -> (bool, bool) {
        let before = std::mem::replace(&mut self.file_outputs, self.config.outputs.clone());
        let before_scale = std::mem::replace(&mut self.file_ui_scale, self.config.ui_scale);
        // Settings writes the scale it has just applied: nothing left to do then.
        let live_scale = self.theme.typography.ui_scale;
        let scale_edited = self.file_ui_scale != before_scale
            && self
                .file_ui_scale
                .is_some_and(|s| (s - live_scale).abs() > 0.005);

        let none = vexel_protocol::OutputConfig::default();
        let mut relearn = scale_edited;
        let (full_key, conn_key) = self.active_output_profile_keys();
        if let Some(profile) = self.learned_profiles.profile_mut(&full_key, &conn_key) {
            for (name, learned) in profile {
                relearn |= vexel_protocol::output_profiles::forget_removed_settings(
                    learned,
                    before.get(name).unwrap_or(&none),
                    self.file_outputs.get(name).unwrap_or(&none),
                );
                if scale_edited {
                    learned.scale = None;
                }
            }
        }
        (scale_edited, relearn)
    }

    /// The user changed scale, position, rotation or mode: remember this arrangement for the
    /// connected monitors. It counts at once, so a reload right afterwards keeps it; the
    /// state file (never `vexel.kdl`) is written once things are quiet for two seconds, so
    /// key repeat or slider drags write it only once.
    pub fn remember_output_layout(&mut self) {
        if self.learn_output_layout() {
            self.schedule_learned_profiles_save();
        }
    }

    /// The learned profile was changed: write it to the state file soon.
    fn schedule_learned_profiles_save(&mut self) {
        if self.learned_profiles_path.is_none() {
            return;
        }
        if let Some(token) = self.profile_snapshot_timer.take() {
            self.loop_handle.remove(token);
        }
        let timer =
            smithay::reexports::calloop::timer::Timer::from_duration(Duration::from_secs(2));
        match self.loop_handle.insert_source(timer, |_, _, state| {
            state.profile_snapshot_timer = None;
            state.save_learned_profiles();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        }) {
            Ok(token) => self.profile_snapshot_timer = Some(token),
            Err(err) => warn!(error = %err, "failed to schedule saving the monitor profile"),
        }
    }

    /// Takes the current arrangement over into the learned profile of the connected
    /// monitors. Returns whether that changed it.
    fn learn_output_layout(&mut self) -> bool {
        let (full_key, _) = self.active_output_profile_keys();
        if self.outputs.is_empty() || full_key.is_empty() {
            return false;
        }
        let primary_name = self.primary_output().map(|o| o.name());
        let snapshot: HashMap<String, vexel_protocol::OutputConfig> = self
            .outputs
            .iter()
            .map(|out| {
                let name = out.name();
                // Position and mode only if the user picked one (Settings, vexel.kdl or an
                // earlier profile). Recording whatever is in effect would pin it: monitors
                // that line up by themselves could no longer do so after a scale change, a
                // VM could not follow its window size, and auto-DPI would scale for a stale
                // size.
                let mut ocfg = self.config.outputs.get(&name).cloned().unwrap_or_default();
                ocfg.scale = Some(out.current_scale().fractional_scale() as f32);
                ocfg.primary = primary_name.as_deref() == Some(name.as_str());
                (name, ocfg)
            })
            .collect();
        if self.learned_profiles.profiles.get(&full_key) == Some(&snapshot) {
            return false;
        }
        self.learned_profiles.profiles.insert(full_key, snapshot);
        true
    }

    fn save_learned_profiles(&self) {
        let Some(path) = &self.learned_profiles_path else {
            return;
        };
        if let Err(err) = self.learned_profiles.save_atomic(path) {
            warn!(path = %path.display(), error = %err, "failed to persist monitor profile");
        }
    }

    /// Writes a pending change to the state file right away (the session is ending).
    pub fn flush_learned_profiles(&mut self) {
        if let Some(token) = self.profile_snapshot_timer.take() {
            self.loop_handle.remove(token);
            self.save_learned_profiles();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::make_test_state;
    use super::*;
    use smithay::output::{Mode as OutputMode, PhysicalProperties, Subpixel};
    use smithay::utils::Transform;
    use vexel_protocol::{IpcMethod, IpcRequest, OutputConfig, OutputTransform};

    /// A state with TEST-1 and TEST-2 (2560x1440 each), a config file and a state file.
    struct Session {
        _event_loop: smithay::reexports::calloop::EventLoop<'static, VexelState>,
        _display: Display<VexelState>,
        state: VexelState,
        dir: PathBuf,
    }

    impl Drop for Session {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    impl Session {
        fn new(label: &str) -> Self {
            let (event_loop, display, mut state) = make_test_state();
            let second = Output::new(
                "TEST-2".into(),
                PhysicalProperties {
                    size: (600, 340).into(),
                    subpixel: Subpixel::Unknown,
                    make: "VEXEL".into(),
                    model: "Test".into(),
                },
            );
            second.change_current_state(
                Some(OutputMode {
                    size: (2560, 1440).into(),
                    refresh: 60_000,
                }),
                Some(Transform::Normal),
                Some(smithay::output::Scale::Fractional(1.0)),
                None,
            );
            state.outputs.push(second);
            let dir = std::env::temp_dir()
                .join(format!("vexel-wm-outputs-{label}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            state.config_path = Some(dir.join("vexel.kdl"));
            state.learned_profiles_path = Some(dir.join("output-profiles.json"));
            let mut session = Self {
                _event_loop: event_loop,
                _display: display,
                state,
                dir,
            };
            session.save("ui { scale 1.0; }");
            session
        }

        fn ipc(&mut self, method: IpcMethod) {
            let resp = self.state.handle_ipc_request(IpcRequest::new(1, method));
            assert!(resp.error.is_none(), "{:?}", resp.error);
        }

        /// What Settings does with every change: write the file, then reload.
        fn save(&mut self, kdl: &str) {
            fs::write(self.dir.join("vexel.kdl"), kdl).unwrap();
            self.ipc(IpcMethod::Reload);
        }

        /// The two seconds after a change went by.
        fn wait(&mut self) {
            self.state.flush_learned_profiles();
        }

        fn configure(&mut self, name: &str, set: impl FnOnce(&mut OutputConfig)) {
            let mut c = OutputConfig::default();
            set(&mut c);
            let transform = (c.transform != OutputTransform::Normal).then_some(c.transform);
            self.ipc(IpcMethod::SetOutputConfig {
                name: name.into(),
                x: c.x,
                y: c.y,
                transform,
                primary: c.primary.then_some(true),
                width: None,
                height: None,
                refresh_mhz: None,
            });
        }

        fn output(&self, name: &str) -> &Output {
            self.state
                .outputs
                .iter()
                .find(|o| o.name() == name)
                .unwrap()
        }

        fn geometry(&self, name: &str) -> (i32, i32, i32, i32) {
            let g = self
                .state
                .output_geometry_or_default(Some(self.output(name)));
            (g.loc.x, g.loc.y, g.size.w, g.size.h)
        }

        fn scale(&self, name: &str) -> f64 {
            self.output(name).current_scale().fractional_scale()
        }
    }

    #[test]
    fn a_rotated_monitor_can_be_turned_back() {
        let mut s = Session::new("rotate");
        s.configure("TEST-2", |c| c.transform = OutputTransform::Rotate90);
        s.save("ui { scale 1.0; }\noutputs { output \"TEST-2\" { transform \"90\"; }; }");
        s.wait();
        assert_eq!(s.output("TEST-2").current_transform(), Transform::_90);
        s.ipc(IpcMethod::SetOutputConfig {
            name: "TEST-2".into(),
            x: None,
            y: None,
            transform: Some(OutputTransform::Normal),
            primary: None,
            width: None,
            height: None,
            refresh_mhz: None,
        });
        // Settings leaves "normal" out of the file.
        s.save("ui { scale 1.0; }");
        assert_eq!(s.output("TEST-2").current_transform(), Transform::Normal);
        s.wait();
        s.save("ui { scale 1.0; }");
        assert_eq!(s.output("TEST-2").current_transform(), Transform::Normal);
    }

    #[test]
    fn the_overall_scale_ends_where_the_slider_was_released() {
        let mut s = Session::new("slider");
        s.ipc(IpcMethod::SetScale { scale: 1.4 });
        s.wait();
        s.ipc(IpcMethod::SetScale { scale: 1.6 });
        s.save("ui { scale 1.6; }");
        assert!((s.scale("TEST-1") - 1.6).abs() < 1e-3);
        assert!((s.scale("TEST-2") - 1.6).abs() < 1e-3);
        // Changed by hand in vexel.kdl.
        s.wait();
        s.save("ui { scale 1.2; }");
        assert!((s.scale("TEST-1") - 1.2).abs() < 1e-3);
        assert!((s.scale("TEST-2") - 1.2).abs() < 1e-3);
        s.wait();
        s.save("ui { scale 1.2; }");
        assert!((s.scale("TEST-2") - 1.2).abs() < 1e-3);
    }

    #[test]
    fn neighbours_follow_a_scale_change() {
        let mut s = Session::new("gap");
        assert_eq!(s.geometry("TEST-2"), (2560, 0, 2560, 1440));
        for (pct, width) in [("1.25", 2048), ("1.6", 1600), ("1.0", 2560)] {
            let scale: f32 = pct.parse().unwrap();
            s.ipc(IpcMethod::SetOutputScale {
                name: "TEST-1".into(),
                scale,
            });
            s.save(&format!(
                "ui {{ scale 1.0; }}\noutputs {{ output \"TEST-1\" {{ scale {pct}; }}; }}"
            ));
            s.wait();
            assert_eq!(s.geometry("TEST-1").2, width);
            assert_eq!(s.geometry("TEST-2").0, width, "at {pct}");
        }
    }
    #[test]
    fn resetting_the_arrangement_and_the_scale_of_a_monitor_works() {
        let mut s = Session::new("reset");
        let below = "x 0; y 1440; scale 1.5;";
        s.configure("TEST-2", |c| (c.x, c.y) = (Some(0), Some(1440)));
        s.ipc(IpcMethod::SetOutputScale {
            name: "TEST-2".into(),
            scale: 1.5,
        });
        s.save(&format!(
            "ui {{ scale 1.0; }}\noutputs {{ output \"TEST-2\" {{ {below} }}; }}"
        ));
        s.wait();
        assert_eq!(s.geometry("TEST-2"), (0, 1440, 1707, 960));

        // Scale back to "Auto": Settings applies the overall scale and drops the entry.
        s.ipc(IpcMethod::SetOutputScale {
            name: "TEST-2".into(),
            scale: 1.0,
        });
        s.save("ui { scale 1.0; }\noutputs { output \"TEST-2\" { x 0; y 1440; }; }");
        s.wait();
        assert_eq!(s.geometry("TEST-2"), (0, 1440, 2560, 1440));

        s.ipc(IpcMethod::ResetOutputPositions);
        s.save("ui { scale 1.0; }");
        s.wait();
        s.save("ui { scale 1.0; }");
        assert_eq!(s.geometry("TEST-2"), (2560, 0, 2560, 1440));

        // Taking the lines out of vexel.kdl by hand does the same.
        s.save(&format!(
            "ui {{ scale 1.0; }}\noutputs {{ output \"TEST-2\" {{ {below} }}; }}"
        ));
        s.configure("TEST-1", |c| c.transform = OutputTransform::Rotate180);
        s.wait();
        assert_eq!(s.geometry("TEST-2"), (0, 1440, 1707, 960));
        s.save("ui { scale 1.0; }");
        assert_eq!(s.geometry("TEST-2"), (2560, 0, 2560, 1440));
    }

    #[test]
    fn placing_the_first_monitor_right_of_the_second_works() {
        let mut s = Session::new("place");
        // Settings: right edge of TEST-2.
        s.configure("TEST-1", |c| (c.x, c.y) = (Some(5120), Some(0)));
        let kdl = "ui { scale 1.0; }\noutputs { output \"TEST-1\" { x 5120; y 0; }; }";
        s.save(kdl);
        s.wait();
        s.save(kdl);
        assert_eq!(s.geometry("TEST-1").0, 5120);
        assert_eq!(s.geometry("TEST-2").0, 2560);
        // An arranged neighbour closes up as well.
        s.ipc(IpcMethod::SetScale { scale: 1.25 });
        s.save(&kdl.replace("1.0", "1.25"));
        assert_eq!(s.geometry("TEST-1"), (5120, 0, 2048, 1152));
        assert_eq!(s.geometry("TEST-2"), (3072, 0, 2048, 1152));
    }

    #[test]
    fn scales_chosen_by_shortcut_survive_an_unrelated_save() {
        let mut s = Session::new("shortcut");
        s.ipc(IpcMethod::SetScale { scale: 1.5 });
        s.save("ui { scale 1.0; }\ndisplay { night-light true; }");
        assert_eq!(s.scale("TEST-1"), 1.5);
        assert_eq!(s.scale("TEST-2"), 1.5);
        // Each monitor with its own scale (auto-DPI) and Settings writing down the one of
        // the primary monitor.
        let mut s = Session::new("autodpi");
        s.state.apply_single_output_scale("TEST-1", 1.75);
        s.state.config.output_scales.clear();
        s.state.learned_profiles = Default::default();
        s.save("ui { scale 1.75; }\ndisplay { night-light true; }");
        assert_eq!(s.scale("TEST-1"), 1.75);
        assert_eq!(s.scale("TEST-2"), 1.0);
    }

    #[test]
    fn the_state_file_is_written_once_things_are_quiet_or_at_the_end() {
        let mut s = Session::new("flush");
        let path = s.dir.join("output-profiles.json");
        s.ipc(IpcMethod::SetScale { scale: 1.4 });
        let first = s.state.profile_snapshot_timer;
        assert!(first.is_some());
        s.ipc(IpcMethod::SetScale { scale: 1.6 });
        assert_ne!(
            s.state.profile_snapshot_timer, first,
            "the wait starts again"
        );
        assert!(!path.exists());
        s.state.request_exit();
        let saved = vexel_protocol::output_profiles::LearnedOutputProfiles::load(&path);
        let (key, _) = s.state.active_output_profile_keys();
        assert_eq!(saved.profiles[&key]["TEST-1"].scale, Some(1.6));
        assert_eq!(saved.profiles[&key]["TEST-1"].x, None, "never arranged");
    }

    #[test]
    fn what_was_forgotten_stays_forgotten_after_the_next_start() {
        let saved = |s: &Session| {
            let path = s.dir.join("output-profiles.json");
            let all = vexel_protocol::output_profiles::LearnedOutputProfiles::load(&path);
            let (key, _) = s.state.active_output_profile_keys();
            all.profiles[&key]["TEST-2"].clone()
        };
        let place = |s: &mut Session| {
            s.configure("TEST-2", |c| (c.x, c.y) = (Some(0), Some(1440)));
            s.save("ui { scale 1.0; }\noutputs { output \"TEST-2\" { x 0; y 1440; }; }");
            s.wait();
        };
        let mut s = Session::new("forget");
        place(&mut s);
        assert_eq!(saved(&s).y, Some(1440));
        // "Reset arrangement" in Settings.
        s.ipc(IpcMethod::ResetOutputPositions);
        s.save("ui { scale 1.0; }");
        s.wait();
        assert_eq!((saved(&s).x, saved(&s).y), (None, None));
        // Taken out of vexel.kdl by hand.
        place(&mut s);
        assert_eq!(saved(&s).y, Some(1440));
        s.save("ui { scale 1.0; }");
        s.wait();
        assert_eq!((saved(&s).x, saved(&s).y), (None, None));
    }

    #[test]
    fn a_monitor_with_its_own_scale_gets_it_back_after_the_overall_slider() {
        let mut s = Session::new("own-scale");
        let kdl = "ui { scale 1.0; }\noutputs { output \"TEST-2\" { scale 1.5; }; }";
        s.save(kdl);
        assert_eq!(s.scale("TEST-2"), 1.5);
        // Dragged away and back again: nothing in the file changed.
        s.ipc(IpcMethod::SetScale { scale: 1.2 });
        s.ipc(IpcMethod::SetScale { scale: 1.0 });
        s.save(kdl);
        assert_eq!(s.scale("TEST-1"), 1.0);
        assert_eq!(s.scale("TEST-2"), 1.5);
    }

    #[test]
    fn the_pointer_stays_on_a_monitor_when_the_file_moves_them() {
        let mut s = Session::new("pointer");
        s.save("ui { scale 1.0; }\noutputs { output \"TEST-2\" { x 0; y 1440; }; }");
        s.state.pointer_location = (100.0, 2800.0).into();
        s.save("ui { scale 1.0; }");
        assert_eq!(s.geometry("TEST-2"), (2560, 0, 2560, 1440));
        let pos = s.state.pointer_location;
        assert!(s.state.outputs.iter().any(|o| {
            let geo = s.state.output_geometry_or_default(Some(o));
            geo.to_f64().contains(pos)
        }));
    }

    fn rects(list: &[(i32, i32, i32, i32)]) -> Vec<Rect> {
        list.iter()
            .map(|&(x, y, w, h)| Rectangle::new((x, y).into(), (w, h).into()))
            .collect()
    }

    #[track_caller]
    fn check(before: &[(i32, i32, i32, i32)], after: &[(i32, i32, i32, i32)]) {
        let mut r = rects(before);
        close_layout_gaps(&mut r);
        assert_eq!(r, rects(after));
    }

    #[test]
    fn layout_gaps_and_overlaps_are_closed() {
        // Layouts without a gap stay as they are: one monitor, side by side, stacked,
        // touching at a corner, mirrored.
        for ok in [
            &[(0, 0, 2560, 1440)][..],
            &[(0, 0, 2560, 1440), (2560, 200, 1920, 1080)],
            &[
                (0, 0, 2560, 1440),
                (-1920, 0, 1920, 1080),
                (0, 1440, 800, 600),
            ],
            &[(0, 0, 2560, 1440), (2560, 1440, 1920, 1080)],
            &[(0, 0, 2560, 1440), (0, 0, 1920, 1080)],
        ] {
            check(ok, ok);
        }
        // The primary one shrank: the row to the right follows, also from the far end.
        check(
            &[
                (0, 0, 2048, 1152),
                (5120, 0, 1920, 1080),
                (2560, 0, 2560, 1440),
            ],
            &[
                (0, 0, 2048, 1152),
                (4608, 0, 1920, 1080),
                (2048, 0, 2560, 1440),
            ],
        );
        // It grew past both neighbours.
        check(
            &[
                (0, 0, 5120, 2880),
                (1700, 200, 1920, 1080),
                (3620, 200, 1920, 1080),
            ],
            &[
                (0, 0, 5120, 2880),
                (5120, 200, 1920, 1080),
                (7040, 200, 1920, 1080),
            ],
        );
        // Left and above, shrunk and grown.
        check(
            &[
                (0, 0, 2560, 1440),
                (-2560, 0, 2048, 1152),
                (0, -1440, 2048, 1152),
            ],
            &[
                (0, 0, 2560, 1440),
                (-2048, 0, 2048, 1152),
                (0, -1152, 2048, 1152),
            ],
        );
        check(
            &[
                (0, 0, 2560, 1440),
                (-1280, 0, 2560, 1440),
                (0, -720, 2560, 1440),
            ],
            &[
                (0, 0, 2560, 1440),
                (-2560, 0, 2560, 1440),
                (0, -1440, 2560, 1440),
            ],
        );
        // Only a strip was shared: it does not end up at the corner.
        check(
            &[(0, 0, 2048, 1152), (2560, 1400, 2560, 1440)],
            &[(0, 0, 2048, 1152), (2048, 864, 2560, 1440)],
        );
        check(
            &[(0, 0, 640, 400), (773, -800, 1280, 800)],
            &[(0, 0, 640, 400), (480, -800, 1280, 800)],
        );
        check(
            &[(0, 0, 1440, 2560), (1440, -460, 640, 400)],
            &[(0, 0, 1440, 2560), (1440, -300, 640, 400)],
        );
        // The one on the right shrank: the one below it follows, although it still touches
        // the corner of the first.
        check(
            &[
                (0, 0, 1920, 1080),
                (1920, 0, 1280, 720),
                (1920, 1080, 1440, 2560),
            ],
            &[
                (0, 0, 1920, 1080),
                (1920, 0, 1280, 720),
                (1920, 720, 1440, 2560),
            ],
        );
        // The far one on the left grew over the one in between: no overlap is left.
        let mut r = rects(&[
            (0, 0, 1920, 1080),
            (-1280, 0, 853, 533),
            (-5120, 0, 4800, 2700),
        ]);
        close_layout_gaps(&mut r);
        for (a, b) in [(0, 1), (0, 2), (1, 2)] {
            let (dx, dy) = gap(&r[a], &r[b]);
            assert!(dx >= 0 || dy >= 0, "{r:?}");
        }
    }
}
