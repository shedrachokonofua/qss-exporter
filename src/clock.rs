//! Clock trait for time injection

use chrono::{DateTime, Utc};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> DateTime<Utc>;
    fn monotonic(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn monotonic(&self) -> Instant {
        Instant::now()
    }
}

#[derive(Clone)]
pub struct FakeClock {
    inner: Arc<Mutex<FakeClockInner>>,
}

struct FakeClockInner {
    wall: DateTime<Utc>,
    mono: Instant,
}

// FakeClock is test infrastructure - panic on lock poison is acceptable
#[allow(clippy::expect_used)]
impl FakeClock {
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeClockInner {
                wall: start,
                mono: Instant::now(),
            })),
        }
    }

    pub fn advance(&self, duration: Duration) {
        let mut inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.wall = inner
            .wall
            .checked_add_signed(chrono::Duration::from_std(duration).expect("duration overflow"))
            .expect("DateTime overflow");
        inner.mono += duration;
    }

    pub fn set(&self, wall: DateTime<Utc>) {
        let mut inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.wall = wall;
        inner.mono = Instant::now();
    }
}

#[allow(clippy::expect_used)]
impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        let inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.wall
    }

    fn monotonic(&self) -> Instant {
        let inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.mono
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_fake_clock_advance() {
        let start = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        let clock = FakeClock::new(start);

        assert_eq!(clock.now(), start);

        clock.advance(Duration::from_secs(60));
        let expected = Utc.with_ymd_and_hms(2024, 1, 1, 0, 1, 0).unwrap();
        assert_eq!(clock.now(), expected);
    }

    #[test]
    fn test_fake_clock_set() {
        let start = Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0).unwrap();
        let clock = FakeClock::new(start);

        let new_time = Utc.with_ymd_and_hms(2025, 6, 15, 12, 30, 0).unwrap();
        clock.set(new_time);
        assert_eq!(clock.now(), new_time);
    }
}
