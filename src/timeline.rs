//! Media time shared by the prompt, key bindings and pointer gestures.
use crate::command::SeekTarget;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scrub {
    pub origin: Option<f64>,
    pub target: f64,
    pub last_sent: Option<Instant>,
}

#[derive(Clone, Copy)]
pub struct PendingSeek {
    id: u64,
    pub target: f64,
    accepted: Option<Instant>,
}

impl PendingSeek {
    pub fn new(id: u64, target: f64) -> Self {
        Self {
            id,
            target,
            accepted: None,
        }
    }

    pub fn reply(pending: &mut Option<Self>, id: u64, success: bool) {
        if let Some(seek) = pending
            && seek.id == id
        {
            if success {
                seek.accepted = Some(Instant::now());
            } else {
                *pending = None;
            }
        }
    }

    pub fn restarted(pending: &mut Option<Self>) {
        // Playback restarts carry no request id. Ignore queued restarts
        // until mpv has acknowledged the latest command.
        pending.take_if(|seek| seek.accepted.is_some());
    }

    /// Two seeks that mpv took as one restart playback once, perhaps before
    /// the answer to the second. Returns whether one was waited for too long.
    pub fn give_up(pending: &mut Option<Self>, after: std::time::Duration) -> bool {
        let late = |seek: &mut Self| seek.accepted.is_some_and(|at| at.elapsed() >= after);
        pending.take_if(late).is_some()
    }
}

/// Where a seek lands. A time asked for by the clock may be the last `frame`.
/// Steps and percentages stop half a second earlier, so that a jump to the
/// end still shows something, and a step forward never goes back to that point.
pub fn resolve(target: SeekTarget, now: f64, duration: f64, frame: f64) -> f64 {
    let last = (duration - frame).max(0.0);
    let settled = (duration - 0.5).max(0.0);
    match target {
        SeekTarget::Relative(d) if d > 0.0 => (now + d).min(settled.max(now)),
        SeekTarget::Relative(d) => now + d,
        SeekTarget::Absolute(a) => a,
        SeekTarget::Percent(p) => (duration * p / 100.0).min(settled),
    }
    .clamp(0.0, last)
}

#[derive(Clone, Copy)]
pub struct Precision {
    pub cursor: f64,
    pub zoom: f64,
    pub step: Option<f64>,
}

impl Precision {
    pub fn window(self, duration: f64) -> (f64, f64) {
        let span = duration / self.zoom;
        ((self.cursor - span / 2.).clamp(0., duration - span), span)
    }
    pub fn shift(&mut self, delta: f64, duration: f64) {
        self.cursor = (self.cursor + delta).clamp(0., (duration - self.step.unwrap_or(0.001)).max(0.));
    }
}

pub fn timestamp(t: f64) -> String {
    let ms = (t * 1000.).round() as u64;
    format!("{}.{:03}", crate::text::clock((ms / 1000) as f64), ms % 1000)
}

#[test]
fn a_seek_without_a_landing_is_not_waited_for_for_good() {
    let mut pending = Some(PendingSeek::new(2, 30.0));
    PendingSeek::restarted(&mut pending);
    assert!(
        !PendingSeek::give_up(&mut pending, Default::default()),
        "not answered yet"
    );
    PendingSeek::reply(&mut pending, 2, true);
    assert!(!PendingSeek::give_up(&mut pending, std::time::Duration::from_secs(60)));
    assert!(PendingSeek::give_up(&mut pending, Default::default()));
    assert!(pending.is_none());
}

#[test]
fn only_clock_times_reach_the_last_frame() {
    let at = |target, now| resolve(target, now, 10.0, 0.04);
    assert_eq!(at(SeekTarget::Absolute(9.9), 0.0), 9.9);
    assert_eq!(at(SeekTarget::Absolute(99.0), 0.0), 9.96);
    assert_eq!(at(SeekTarget::Percent(100.0), 0.0), 9.5);
    assert_eq!(at(SeekTarget::Relative(5.0), 8.0), 9.5);
    assert_eq!(at(SeekTarget::Relative(5.0), 9.8), 9.8);
    assert_eq!(at(SeekTarget::Relative(-5.0), 2.0), 0.0);
    assert_eq!(resolve(SeekTarget::Relative(5.0), 0.0, 0.3, 0.04), 0.0);
}

#[test]
fn preview_window_and_clock_follow_media_edges() {
    let mut p = Precision {
        cursor: 0.,
        zoom: 4.,
        step: Some(0.04),
    };
    assert_eq!(p.window(60.), (0., 15.));
    p.shift(30., 60.);
    assert_eq!(p.window(60.), (22.5, 15.));
    p.shift(60., 60.);
    assert_eq!(p.window(60.), (45., 15.));
    assert_eq!(timestamp(p.cursor), "0:59.960");
    assert_eq!(timestamp(59.9999), "1:00.000");
}

pub fn time_at(column: usize, width: usize, duration: f64) -> f64 {
    duration * column as f64 / width.saturating_sub(1).max(1) as f64
}

pub fn column_at(time: f64, width: usize, duration: f64) -> usize {
    let end = width.saturating_sub(1) as f64;
    (time / duration * end).round().clamp(0.0, end) as usize
}

#[derive(Default)]
pub struct Jumps {
    past: Vec<f64>,
    future: Vec<f64>,
}

#[derive(Clone, Copy)]
pub enum Motion {
    Jump,
    Back,
    Forward,
    Automatic,
}

impl Jumps {
    pub fn destination(&self, motion: Motion) -> Option<f64> {
        match motion {
            Motion::Back => self.past.last().copied(),
            Motion::Forward => self.future.last().copied(),
            _ => None,
        }
    }

    pub fn record(&mut self, motion: Motion, from: f64, to: f64) {
        match motion {
            Motion::Jump if from != to => {
                self.past.push(from);
                self.future.clear();
            }
            Motion::Back => {
                self.past.pop();
                self.future.push(from);
            }
            Motion::Forward => {
                self.future.pop();
                self.past.push(from);
            }
            Motion::Automatic | Motion::Jump => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latest_seek_survives_stale_replies_and_restarts() {
        let seek = PendingSeek {
            id: 2,
            target: 10.0,
            accepted: None,
        };
        let mut pending = Some(seek);
        PendingSeek::reply(&mut pending, 1, false);
        PendingSeek::reply(&mut pending, 1, true);
        PendingSeek::restarted(&mut pending);
        assert_eq!(pending.unwrap().target, 10.0);
        PendingSeek::reply(&mut pending, 2, true);
        PendingSeek::restarted(&mut pending);
        assert!(pending.is_none());
        pending = Some(seek);
        PendingSeek::reply(&mut pending, 2, false);
        assert!(pending.is_none());
    }

    #[test]
    fn only_a_new_jump_discards_forward_history() {
        let mut h = Jumps::default();
        h.record(Motion::Jump, 2.0, 10.0);
        h.record(Motion::Back, 12.0, 2.0);
        h.record(Motion::Automatic, 2.0, 8.0);
        assert_eq!(h.destination(Motion::Forward), Some(12.0));
        h.record(Motion::Forward, 8.0, 12.0);
        assert_eq!(h.destination(Motion::Back), Some(8.0));
        h.record(Motion::Back, 12.0, 8.0);
        h.record(Motion::Jump, 8.0, 15.0);
        assert_eq!(h.destination(Motion::Forward), None);
    }
    #[test]
    fn pointer_and_prompt_agree_at_the_midpoint() {
        let t = time_at(10, 21, 30.0);
        assert_eq!(t, resolve(SeekTarget::Percent(50.0), 0.0, 30.0, 0.04));
        assert_eq!(column_at(t, 21, 30.0), 10);
    }
}
