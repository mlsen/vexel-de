//! The helper processes of a session (shell, polkit agent, Xwayland bridge): starts them
//! again when they die, so that a crash does not cost the taskbar until the next login.

use super::*;

/// A process that ran this long was fine: a later crash is a new one, not the same again.
const SETTLED_AFTER: Duration = Duration::from_secs(60);
/// Attempts in a row before giving up on one that dies right away every time.
const MAX_RESTARTS: u32 = 6;

#[derive(Debug, Default)]
pub struct Daemon {
    child: Option<Child>,
    started: Option<Instant>,
    /// Crashes in a row, without a time in between in which it ran fine.
    crashes: u32,
    restart_at: Option<Instant>,
}

impl Daemon {
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(|c| c.id())
    }

    /// It runs, or is to be started again.
    pub(super) fn is_wanted(&self) -> bool {
        self.child.is_some() || self.restart_at.is_some()
    }

    pub fn started(&mut self, child: Child) {
        self.child = Some(child);
        self.started = Some(Instant::now());
        self.restart_at = None;
    }

    /// Ends it for good: what the compositor stops itself is not started again.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        *self = Self::default();
    }

    /// Notices that the process died, and returns whether it is time to start it again.
    /// The first restart comes after a second, each further one after twice the time.
    fn wants_restart(&mut self, name: &str, now: Instant) -> bool {
        if let Some(status) = self
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
        {
            self.child = None;
            if self
                .started
                .is_some_and(|t| now.saturating_duration_since(t) >= SETTLED_AFTER)
            {
                self.crashes = 0;
            }
            warn!(name, %status, "session helper ended unexpectedly");
            self.schedule_restart(name, now);
        }
        if self.restart_at.is_some_and(|at| now >= at) {
            self.restart_at = None;
            return true;
        }
        false
    }

    pub(super) fn schedule_restart(&mut self, name: &str, now: Instant) {
        if self.crashes >= MAX_RESTARTS {
            error!(name, "session helper keeps ending — not starting it again");
            return;
        }
        self.restart_at = Some(now + Duration::from_secs(1 << self.crashes));
        self.crashes += 1;
    }
}

impl VexelState {
    /// Called on every turn of the main loop (at least once a second).
    pub fn check_session_daemons(&mut self) {
        let now = Instant::now();
        if self.shell.wants_restart("vexel-shell", now) && self.start_shell(None).is_err() {
            self.shell.schedule_restart("vexel-shell", now);
        }
        if self.polkit_agent.wants_restart("vexel-polkit", now) && !self.start_polkit_agent() {
            self.polkit_agent.schedule_restart("vexel-polkit", now);
        }
        if self.xwayland.wants_restart("xwayland-satellite", now) {
            // Same display number: apps that are running or start later have it as DISPLAY.
            if let Some(display) = self.xwayland_display.clone() {
                if !self.start_xwayland(&display) {
                    self.xwayland.schedule_restart("xwayland-satellite", now);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(daemon: &mut Daemon, now: Instant) {
        daemon.started(Command::new("sleep").arg("60").spawn().unwrap());
        daemon.started = Some(now);
    }

    fn crash(daemon: &mut Daemon, now: Instant) {
        let child = daemon.child.as_mut().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!daemon.wants_restart("test", now), "not at once");
        assert_eq!(daemon.pid(), None);
    }

    #[test]
    fn a_helper_that_died_is_started_again_later_and_later() {
        let mut daemon = Daemon::default();
        let mut now = Instant::now();
        for wait in [1, 2, 4, 8, 16, 32] {
            run(&mut daemon, now);
            crash(&mut daemon, now);
            assert!(!daemon.wants_restart("test", now + Duration::from_secs(wait - 1)));
            now += Duration::from_secs(wait);
            assert!(daemon.wants_restart("test", now));
            assert!(!daemon.wants_restart("test", now), "only once");
        }
        // It never lasted: enough.
        run(&mut daemon, now);
        crash(&mut daemon, now);
        assert!(!daemon.wants_restart("test", now + Duration::from_secs(3600)));

        // Started by hand later on, and it ran for a while: a new chance.
        run(&mut daemon, now);
        crash(&mut daemon, now + Duration::from_secs(3600));
        assert!(daemon.wants_restart("test", now + Duration::from_secs(3601)));
    }

    #[test]
    fn a_shell_that_cannot_be_replaced_comes_back() {
        let (_event_loop, _display, mut state) = super::super::tests::make_test_state();
        let missing = Some("/nonexistent/vexel-shell");
        let later = Instant::now() + Duration::from_secs(3600);
        assert!(state.restart_shell(missing).is_err());
        assert!(
            !state.shell.wants_restart("test", later),
            "there was no shell in this session"
        );
        run(&mut state.shell, Instant::now());
        assert!(state.restart_shell(missing).is_err());
        assert!(state.restart_shell(missing).is_err(), "tried once more");
        assert!(state.shell.wants_restart("test", later));
    }

    #[test]
    fn a_running_or_stopped_helper_is_left_alone() {
        let mut daemon = Daemon::default();
        let later = Instant::now() + Duration::from_secs(3600);
        assert!(!daemon.wants_restart("test", later), "never started");
        run(&mut daemon, Instant::now());
        assert!(!daemon.wants_restart("test", later));
        assert!(daemon.pid().is_some());
        daemon.stop();
        assert!(!daemon.wants_restart("test", later));
    }
}
