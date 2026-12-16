//! The time sidedb reads: a commit's time, a sync's record of when a replica last merged, and how long a folder's lock
//! has been waited for. Unit tests use [`FakeClock`] instead of the system's.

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

/// A clock that stands still until it's moved; a sleep moves it on by the time slept, at once.
#[cfg(test)]
#[derive(Debug)]
pub(crate) struct FakeClock {
    now: std::sync::Mutex<SystemTime>,
}

#[cfg(test)]
impl FakeClock {
    /// At `millis` after the Unix epoch.
    pub(crate) fn at_millis(millis: u64) -> Self {
        Self {
            now: std::sync::Mutex::new(UNIX_EPOCH + Duration::from_millis(millis)),
        }
    }

    pub(crate) fn advance(&self, by: Duration) {
        *self.now.lock().unwrap() += by;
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
        };
        assert_eq!(before_epoch.now_millis(), 0);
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
