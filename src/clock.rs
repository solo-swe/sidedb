//! The time sidedb reads: a commit's time, a sync's record of when a replica last merged, and how long a folder's lock
//! has been waited for. No test of the crate's own reads the system's unless it asks for it: a store has the test's own
//! (`default_clock`), or a [`FakeClock`] the test moves.

use std::fmt::Debug;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A source of the time, and a way to wait.
pub(crate) trait Clock: Debug + Send + Sync {
    fn now(&self) -> SystemTime;

    fn sleep(&self, duration: Duration);

    /// Milliseconds since the Unix epoch; 0 before it.
    fn now_millis(&self) -> i64 {
        self.now().duration_since(UNIX_EPOCH).map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
    }
}

/// The operating system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// The clock a store reads unless it is given another: the system's.
#[cfg(not(test))]
pub(crate) fn default_clock() -> std::sync::Arc<dyn Clock> {
    std::sync::Arc::new(SystemClock)
}

/// The clock a store reads unless it is given another: in a test, the test's own, never the machine's.
#[cfg(test)]
pub(crate) fn default_clock() -> std::sync::Arc<dyn Clock> {
    std::sync::Arc::new(TestClock)
}

/// A test's own time, which its thread keeps: each reading is a millisecond after the one before, and a sleep moves it on
/// at once. So two writes never share a millisecond, which would make them one revision (ADR-007), and how fast the
/// machine is changes nothing.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
pub(crate) struct TestClock;

#[cfg(test)]
thread_local! {
    static TEST_MILLIS: std::cell::Cell<u64> = const { std::cell::Cell::new(1_798_000_000_000) };
}

#[cfg(test)]
impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        self.sleep(Duration::from_millis(1));
        UNIX_EPOCH + Duration::from_millis(TEST_MILLIS.get())
    }

    fn sleep(&self, duration: Duration) {
        let slept = u64::try_from(duration.as_millis()).unwrap();
        TEST_MILLIS.set(TEST_MILLIS.get() + slept);
    }
}

/// What a test has happen at a time on a [`FakeClock`]: another store's write while one waits.
#[cfg(test)]
type ClockAction = Box<dyn FnOnce() + Send>;

/// A clock that stands still until it's moved; a sleep moves it on by the time slept, at once, and runs what was
/// scheduled up to then.
#[cfg(test)]
pub(crate) struct FakeClock {
    now: std::sync::Mutex<SystemTime>,
    /// Actions by when they run, the earliest last
    actions: std::sync::Mutex<Vec<(SystemTime, ClockAction)>>,
}

#[cfg(test)]
impl Debug for FakeClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeClock")
            .field("now", &self.now())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
impl FakeClock {
    /// At `millis` after the Unix epoch.
    pub(crate) fn at_millis(millis: u64) -> Self {
        Self {
            now: std::sync::Mutex::new(UNIX_EPOCH + Duration::from_millis(millis)),
            actions: std::sync::Mutex::default(),
        }
    }

    /// Moves the clock on, running each action scheduled up to the new time at its own time, in order.
    pub(crate) fn advance(&self, by: Duration) {
        let end = self.now() + by;
        loop {
            let next = {
                let mut actions = self.actions.lock().unwrap();
                match actions.last() {
                    Some((when, _)) if *when <= end => actions.pop(),
                    _ => None,
                }
            };
            let Some((when, action)) = next else { break };
            let mut now = self.now.lock().unwrap();
            *now = (*now).max(when);
            drop(now);
            action();
        }
        let mut now = self.now.lock().unwrap();
        *now = (*now).max(end);
    }

    /// Runs `action` once the clock reaches `after` from now: a sleep or an advance past it runs it.
    pub(crate) fn schedule(&self, after: Duration, action: impl FnOnce() + Send + 'static) {
        let when = self.now() + after;
        let mut actions = self.actions.lock().unwrap();
        // Before every action due at the same time or earlier: those run first
        let at = actions
            .iter()
            .position(|(t, _)| *t <= when)
            .unwrap_or(actions.len());
        actions.insert(at, (when, Box::new(action)));
    }
}

#[cfg(test)]
impl Clock for FakeClock {
    fn now(&self) -> SystemTime {
        *self.now.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        self.advance(duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn milliseconds_count_from_the_epoch_and_never_below_it() {
        let clock = FakeClock::at_millis(1_500);
        assert_eq!(clock.now_millis(), 1_500);
        clock.sleep(Duration::from_millis(250));
        assert_eq!(clock.now_millis(), 1_750);
        let before_epoch = FakeClock {
            now: std::sync::Mutex::new(UNIX_EPOCH - Duration::from_secs(1)),
            actions: std::sync::Mutex::default(),
        };
        assert_eq!(before_epoch.now_millis(), 0);
    }

    #[test]
    fn a_scheduled_action_runs_at_its_time_in_order_once() {
        let clock = std::sync::Arc::new(FakeClock::at_millis(0));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        for (at, name) in [(300, "late"), (100, "early"), (100, "early too")] {
            let (seen, at_clock) = (seen.clone(), clock.clone());
            clock.schedule(Duration::from_millis(at), move || {
                seen.lock().unwrap().push((name, at_clock.now_millis()));
            });
        }
        clock.sleep(Duration::from_millis(99));
        assert!(seen.lock().unwrap().is_empty(), "not before its time");
        clock.sleep(Duration::from_millis(250));
        assert_eq!(
            *seen.lock().unwrap(),
            [("early", 100), ("early too", 100), ("late", 300)]
        );
        assert_eq!(clock.now_millis(), 349, "then on to the end of the sleep");
        clock.sleep(Duration::from_secs(1));
        assert_eq!(seen.lock().unwrap().len(), 3, "each once");
        assert!(format!("{clock:?}").starts_with("FakeClock { now: "));
    }

    #[test]
    fn a_tests_clock_gives_no_time_twice_and_sleeps_at_once() {
        let clock = default_clock();
        let first = clock.now_millis();
        assert_eq!(default_clock().now_millis(), first + 1, "one for the test");
        clock.sleep(Duration::from_secs(3_600));
        assert_eq!(clock.now_millis(), first + 3_600_002);
    }

    #[test]
    fn the_system_clock_reads_the_time_and_sleeps() {
        let clock = SystemClock;
        let before = SystemTime::now();
        clock.sleep(Duration::ZERO);
        assert!(clock.now() >= before);
        assert!(clock.now_millis() > 0);
    }
}
