//! How long the learner really spent on a card: thinking until the answer is
//! shown, then choosing a grade. Time while the app is not focused (minimised,
//! another window, screen off) does not count, and a pause without any input
//! counts at most IDLE_CAP. The figures go into the review log for a later
//! analysis; scheduling does not use them yet.
use std::time::{Duration, Instant};

/// The longest stretch without input that still counts as attention.
pub const IDLE_CAP: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timing {
    /// Attentive time from the prompt to Show answer.
    pub think_ms: u64,
    /// Attentive time from the answer to the grade.
    pub answer_ms: u64,
    /// think + answer.
    pub active_ms: u64,
    /// Clock time from the prompt to the grade, pauses included.
    pub wall_ms: u64,
    /// The app lost focus at least once (left, minimised, screen off).
    pub focus_lost: bool,
    /// A pause without input was cut to IDLE_CAP.
    pub idle_capped: bool,
    /// Good or Easy after unusually long thinking, counted one grade lower.
    pub hesitant: bool,
    /// The grade pressed, when `hesitant` changed it.
    pub chosen: Option<String>,
}

impl Timing {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "think_ms": self.think_ms, "answer_ms": self.answer_ms, "active_ms": self.active_ms,
            "wall_ms": self.wall_ms, "focus_lost": self.focus_lost, "idle_capped": self.idle_capped,
            "hesitant": self.hesitant, "chosen": self.chosen,
        })
    }
}

pub struct AnswerClock {
    shown: Instant,
    last: Instant,
    active: Duration,
    think: Option<Duration>,
    focused: bool,
    focus_lost: bool,
    idle_capped: bool,
}

impl Default for AnswerClock {
    fn default() -> Self {
        Self::start_at(Instant::now())
    }
}

impl AnswerClock {
    pub fn start_at(now: Instant) -> Self {
        Self { shown: now, last: now, active: Duration::ZERO, think: None, focused: true, focus_lost: false, idle_capped: false }
    }
    pub fn restart(&mut self) {
        *self = Self::start_at(Instant::now());
    }
    /// Count the time since the last activity, if the app was focused.
    fn credit(&mut self, now: Instant) {
        if self.focused {
            let mut gap = now.saturating_duration_since(self.last);
            if gap > IDLE_CAP {
                gap = IDLE_CAP;
                self.idle_capped = true;
            }
            self.active += gap;
        }
        self.last = now;
    }
    /// Feed one frame: window focus and whether the user did anything.
    pub fn observe(&mut self, now: Instant, focused: bool, activity: bool) {
        if focused != self.focused {
            if focused {
                // Back in the app: the time away is not counted.
                self.last = now;
            } else {
                self.credit(now);
                self.focus_lost = true;
            }
            self.focused = focused;
        } else if activity {
            self.credit(now);
        }
    }
    pub fn tick(&mut self, ctx: &eframe::egui::Context) {
        let (focused, activity) = ctx.input(|i| (i.focused, !i.events.is_empty()));
        self.observe(Instant::now(), focused, activity);
    }
    /// Show answer was pressed; later calls for the same card change nothing.
    /// Returns true the first time.
    pub fn reveal_at(&mut self, now: Instant) -> bool {
        if self.think.is_none() {
            self.credit(now);
            self.think = Some(self.active);
            return true;
        }
        false
    }
    pub fn reveal(&mut self) -> bool {
        self.reveal_at(Instant::now())
    }
    /// A grade was chosen.
    pub fn finish_at(&mut self, now: Instant) -> Timing {
        self.credit(now);
        let think = self.think.unwrap_or(self.active);
        Timing {
            think_ms: think.as_millis() as u64,
            answer_ms: self.active.saturating_sub(think).as_millis() as u64,
            active_ms: self.active.as_millis() as u64,
            wall_ms: now.saturating_duration_since(self.shown).as_millis() as u64,
            focus_lost: self.focus_lost,
            idle_capped: self.idle_capped,
            ..Default::default()
        }
    }
    pub fn finish(&mut self) -> Timing {
        self.finish_at(Instant::now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attentive_time_skips_focus_loss_and_caps_idle_pauses() {
        let t0 = Instant::now();
        let s = |n: u64| t0 + Duration::from_secs(n);
        let mut clock = AnswerClock::start_at(t0);
        clock.observe(s(5), true, true);          // reading, a tap at 5 s
        clock.observe(s(8), false, false);        // left the app at 8 s
        clock.observe(s(300), true, false);       // back after almost 5 minutes
        clock.reveal_at(s(310));                  // Show answer 10 s later
        let t = clock.finish_at(s(314));          // graded 4 s after
        assert_eq!(t.think_ms, 18_000);           // 8 s before leaving + 10 s after
        assert_eq!(t.answer_ms, 4_000);
        assert_eq!(t.active_ms, 22_000);
        assert_eq!(t.wall_ms, 314_000);
        assert!(t.focus_lost && !t.idle_capped);

        let mut idle = AnswerClock::start_at(t0);
        idle.reveal_at(s(200));                   // stared at the screen 200 s without input
        let t = idle.finish_at(s(203));
        assert_eq!(t.think_ms, 60_000);
        assert_eq!(t.answer_ms, 3_000);
        assert!(t.idle_capped && !t.focus_lost);
    }
}