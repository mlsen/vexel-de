use std::time::{Duration, Instant};

/// Reusable Wayland client key-repeat scheduler.
/// Wayland compositors advertise repeat rate/delay but do not emit repeated key events;
/// clients drive repeats cleanly using this lightweight timer in their `poll()` loop.
#[derive(Debug, Clone)]
pub struct KeyRepeater<T> {
    delay: Duration,
    interval: Duration,
    disabled: bool,
    held: Option<(T, Instant, Instant)>,
}

impl<T: Clone> KeyRepeater<T> {
    /// Default desktop typing feel: 280ms initial delay, ~29 chars/sec repeat rate.
    pub fn new(delay_ms: u64, interval_ms: u64) -> Self {
        Self {
            delay: Duration::from_millis(delay_ms.max(50)),
            interval: Duration::from_millis(interval_ms.max(10)),
            disabled: false,
            held: None,
        }
    }

    pub fn desktop_default() -> Self {
        Self::new(280, 34)
    }

    /// Updates repeat timing from Wayland `wl_keyboard::repeat_info(rate_cps, delay_ms)`.
    /// A rate `<= 0` disables repeating per the Wayland protocol; positive values update immediately.
    pub fn set_repeat_info(&mut self, rate_cps: i32, delay_ms: i32) {
        if delay_ms > 0 {
            self.delay = Duration::from_millis((delay_ms as u64).clamp(50, 2000));
        }
        if rate_cps <= 0 {
            self.disabled = true;
            self.held = None;
        } else {
            self.disabled = false;
            let interval_ms = (1000 / rate_cps.clamp(1, 100) as u64).max(10);
            self.interval = Duration::from_millis(interval_ms);
        }
    }

    pub fn on_press(&mut self, key: T) {
        if self.disabled {
            self.held = None;
            return;
        }
        let now = Instant::now();
        self.held = Some((key, now, now));
    }

    pub fn on_release_if(&mut self, predicate: impl FnOnce(&T) -> bool) {
        if let Some((ref cur, _, _)) = self.held {
            if predicate(cur) {
                self.held = None;
            }
        }
    }

    pub fn clear(&mut self) {
        self.held = None;
    }

    pub fn is_active(&self) -> bool {
        self.held.is_some()
    }

    /// Suggested `poll()` timeout in ms: sleeps directly until next repeat step, otherwise `idle_ms`.
    pub fn poll_timeout_ms(&self, idle_ms: i32) -> i32 {
        let Some((_, pressed_at, last_fire)) = self.held.as_ref() else {
            return idle_ms;
        };
        let now = Instant::now();
        let wait = if now.duration_since(*pressed_at) < self.delay {
            self.delay.saturating_sub(now.duration_since(*pressed_at))
        } else {
            self.interval.saturating_sub(now.duration_since(*last_fire))
        };
        (wait.as_millis() as i32).clamp(1, idle_ms.max(1))
    }

    /// Returns `Some(key)` whenever a repeat step is due.
    pub fn poll(&mut self) -> Option<T> {
        let (ref key, pressed_at, ref mut last_fire) = self.held.as_mut()?;
        let now = Instant::now();
        if now.duration_since(*pressed_at) >= self.delay
            && now.duration_since(*last_fire) >= self.interval
        {
            // Advance by interval (clamped so sleep gaps don't burst) to avoid repeat-rate drift
            let next = *last_fire + self.interval;
            *last_fire = if now.duration_since(next) > self.interval * 2 {
                now
            } else {
                next
            };
            return Some(key.clone());
        }
        None
    }
}

/// Makes an app's [`KeyRepeater`]s follow the repeat rate and delay chosen in the settings
/// (`wl_keyboard::repeat_info`, sent on start and on every change). Put it into the app's
/// `impl KeyboardHandler` (smithay-client-toolkit), naming the fields:
///
/// ```ignore
/// impl KeyboardHandler for App {
///     vexel_ui::follow_keyboard_repeat!(key_repeater);
///     // …
/// }
/// ```
#[macro_export]
macro_rules! follow_keyboard_repeat {
    ($($repeater:ident),+ $(,)?) => {
        fn update_repeat_info(
            &mut self,
            _: &$crate::fractional::wayland_client::Connection,
            _: &$crate::fractional::wayland_client::QueueHandle<Self>,
            _: &$crate::fractional::wayland_client::protocol::wl_keyboard::WlKeyboard,
            info: ::smithay_client_toolkit::seat::keyboard::RepeatInfo,
        ) {
            use ::smithay_client_toolkit::seat::keyboard::RepeatInfo;
            let (rate, delay) = match info {
                RepeatInfo::Repeat { rate, delay } => (
                    i32::try_from(rate.get()).unwrap_or(i32::MAX),
                    i32::try_from(delay).unwrap_or(i32::MAX),
                ),
                RepeatInfo::Disable => (0, 0),
            };
            $(self.$repeater.set_repeat_info(rate, delay);)+
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_after_delay_and_clears_on_release() {
        let mut rep = KeyRepeater::new(50, 15);
        rep.on_press('a');
        assert!(rep.is_active());
        assert_eq!(rep.poll(), None);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(rep.poll(), Some('a'));
        assert_eq!(rep.poll(), None);
        rep.on_release_if(|&c| c == 'b');
        assert!(rep.is_active());
        rep.on_release_if(|&c| c == 'a');
        assert!(!rep.is_active());
    }

    #[test]
    fn repeat_info_changes_timing_and_can_switch_repeating_off() {
        let mut rep = KeyRepeater::desktop_default();
        rep.set_repeat_info(100, 60);
        rep.on_press('a');
        assert!(rep.poll_timeout_ms(1000) <= 60);
        std::thread::sleep(Duration::from_millis(75));
        assert_eq!(rep.poll(), Some('a'));
        // Off: a key held right now stops as well.
        rep.set_repeat_info(0, 0);
        assert!(!rep.is_active());
        rep.on_press('b');
        assert!(!rep.is_active());
        rep.set_repeat_info(25, 250);
        rep.on_press('c');
        assert!(rep.is_active());
    }
}
