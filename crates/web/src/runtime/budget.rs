//! The budget of long tasks (ADR 0028 section 16): a level that fills with
//! the long part of each task and drains at half the speed of real time (a
//! leaky bucket). At the capacity the scripts stop.
//!
//! Tasks of at most 1 s go on without end once the level has room, that is while it is
//! below the capacity less 500 ms: such a task fills at most half of its time, which the
//! drain takes away again while it runs.

use std::time::{Duration, Instant};

/// The capacity of the budget: the most that the level may reach before the
/// scripts stop (ADR 0028 section 16).
pub const SCRIPT_BUDGET: Duration = Duration::from_secs(30);

/// The part of a task that does not fill the budget. The window handles
/// input between tasks.
pub const TASK_ALLOWANCE: Duration = Duration::from_millis(500);

/// The animation frame callbacks of one frame do not fill the budget while
/// they have taken less than this together (a rendering update follows
/// them).
pub(crate) const FRAME_EXEMPTION: Duration = Duration::from_secs(5);

/// A level of real time. The time of each change comes in as an argument, so
/// that the tests need no clock.
#[derive(Clone, Copy, Debug)]
pub struct LongTaskBudget {
    capacity: Duration,
    /// The level at the time `at`.
    level: Duration,
    at: Option<Instant>,
    /// All that was filled, without the drain.
    total: Duration,
    /// A change reached the capacity and [`LongTaskBudget::take_filled`] has not said so.
    filled: bool,
}

impl Default for LongTaskBudget {
    fn default() -> LongTaskBudget {
        LongTaskBudget::new(SCRIPT_BUDGET)
    }
}

impl LongTaskBudget {
    /// An empty budget of `capacity`.
    pub fn new(capacity: Duration) -> LongTaskBudget {
        LongTaskBudget {
            capacity,
            level: Duration::ZERO,
            at: None,
            total: Duration::ZERO,
            filled: false,
        }
    }

    /// All that was filled so far, without the drain.
    pub(crate) fn total(&self) -> Duration {
        self.total
    }

    /// The level at which the scripts stop.
    pub fn capacity(&self) -> Duration {
        self.capacity
    }

    /// Changes the capacity. The level stays.
    pub fn set_capacity(&mut self, capacity: Duration) {
        self.capacity = capacity;
    }

    /// The level at `now`: what was filled, less half of the time since.
    pub fn level_at(&self, now: Instant) -> Duration {
        let passed = self
            .at
            .map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        self.level.saturating_sub(passed / 2)
    }

    /// What is left below the capacity at `now`.
    pub fn remaining_at(&self, now: Instant) -> Duration {
        self.capacity.saturating_sub(self.level_at(now))
    }

    /// True if the level is at the capacity at `now`.
    pub fn is_full_at(&self, now: Instant) -> bool {
        self.level_at(now) >= self.capacity
    }

    /// True once after a change that reached the capacity, also when the drain has taken
    /// the level below it since.
    pub fn take_filled(&mut self) -> bool {
        std::mem::take(&mut self.filled)
    }

    /// Adds `amount` at `now`, after the drain up to then.
    pub fn add(&mut self, now: Instant, amount: Duration) {
        self.level = self.level_at(now).saturating_add(amount);
        self.total = self.total.saturating_add(amount);
        self.at = Some(now);
        self.filled |= self.level >= self.capacity;
    }

    /// Raises the level to the capacity at `now`: a task used all that was
    /// left.
    pub fn fill_up(&mut self, now: Instant) {
        let level = self.level_at(now);
        self.total = self
            .total
            .saturating_add(self.capacity.saturating_sub(level));
        self.level = level.max(self.capacity);
        self.at = Some(now);
        self.filled = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Runs tasks of `length` without a pause, each with the fill and the
    /// deadline of `ScriptRuntime::task`, until the budget is full. Returns
    /// the time from the start, or `None` after an hour.
    fn stops_after(length: Duration) -> Option<Duration> {
        let mut budget = LongTaskBudget::new(30 * S);
        let start = Instant::now();
        let mut now = start;
        while now - start < 3600 * S {
            let allowed = budget.remaining_at(now) + TASK_ALLOWANCE;
            let ran = length.min(30 * S).min(allowed);
            now += ran;
            budget.add(now, ran.saturating_sub(TASK_ALLOWANCE));
            if ran >= allowed {
                budget.fill_up(now);
            }
            if budget.is_full_at(now) {
                return Some(now - start);
            }
        }
        None
    }

    #[test]
    fn a_page_of_tasks_of_one_second_goes_on() {
        assert_eq!(stops_after(ms(400)), None);
        assert_eq!(stops_after(S), None);
    }

    #[test]
    fn tasks_of_4900_ms_stop_after_about_75_seconds() {
        let after = stops_after(ms(4900)).unwrap();
        assert!(after > 60 * S && after < 85 * S, "{after:?}");
    }

    #[test]
    fn a_page_that_hangs_stops_after_about_30_seconds() {
        let after = stops_after(3600 * S).unwrap();
        assert!(after >= 30 * S && after < 33 * S, "{after:?}");
    }

    #[test]
    fn the_level_drains_at_half_speed_down_to_zero() {
        let start = Instant::now();
        let mut budget = LongTaskBudget::new(10 * S);
        budget.add(start, 4 * S);
        assert_eq!(budget.level_at(start), 4 * S);
        assert_eq!(budget.level_at(start + 2 * S), 3 * S);
        assert_eq!(budget.remaining_at(start + 2 * S), 7 * S);
        assert_eq!(budget.level_at(start + 100 * S), Duration::ZERO);
        // The drain comes before the fill.
        budget.add(start + 100 * S, S);
        assert_eq!(budget.level_at(start + 100 * S), S);
        // The total does not drain.
        assert_eq!(budget.total(), 5 * S);
    }

    #[test]
    fn full_means_at_the_capacity_and_ends_with_the_drain() {
        let start = Instant::now();
        let mut budget = LongTaskBudget::new(S);
        assert!(!budget.is_full_at(start));
        assert!(!budget.take_filled());
        budget.fill_up(start);
        assert!(budget.is_full_at(start));
        assert!(budget.take_filled() && !budget.take_filled());
        assert!(!budget.is_full_at(start + ms(1)));
        budget.set_capacity(2 * S);
        assert_eq!(budget.remaining_at(start), S);
    }
}
