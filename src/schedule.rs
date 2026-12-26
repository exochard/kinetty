//! Redraws and transient UI expiry share one wake-up deadline.
use std::time::{Duration, Instant};

pub struct Schedule {
    next_draw: Instant,
    pub dirty: bool,
}

impl Schedule {
    pub fn new(now: Instant) -> Self {
        Self {
            next_draw: now,
            dirty: true,
        }
    }

    pub fn wait(&self, now: Instant, paused: bool, reveal: Option<Instant>, message: Option<Instant>) -> Duration {
        let idle = Duration::from_millis(if paused { 250 } else { 100 });
        [self.dirty.then_some(self.next_draw), reveal, message]
            .into_iter()
            .flatten()
            .map(|t| t.saturating_duration_since(now))
            .fold(idle, Duration::min)
    }

    /// Whether to draw now. The next time comes no sooner than after `pace`.
    pub fn draw_due(&mut self, now: Instant, pace: Duration) -> bool {
        if !self.dirty || now < self.next_draw {
            return false;
        }
        self.dirty = false;
        self.next_draw = now + pace;
        true
    }
}

#[test]
fn dirty_overlay_wakes_before_idle_and_yields_to_expiry() {
    let now = Instant::now();
    let pace = Duration::from_millis(30);
    let mut schedule = Schedule::new(now);
    assert!(schedule.draw_due(now, pace));
    schedule.dirty = true;
    let due = schedule.next_draw;
    assert_eq!(schedule.wait(now, true, None, None), due - now);
    let expiry = now + (due - now) / 2;
    assert_eq!(schedule.wait(now, true, Some(expiry), None), expiry - now);
    assert!(schedule.draw_due(due, pace));
    assert!(!schedule.draw_due(due, pace));
}
