//! Clock trait for time injection

use jiff::Timestamp;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub fn format_millis(timestamp: impl std::borrow::Borrow<Timestamp>) -> String {
    jiff::fmt::temporal::DateTimePrinter::new()
        .precision(Some(3))
        .timestamp_to_string(timestamp.borrow())
}

// Chrono's Unix timestamps round down for instants before the epoch.
pub fn unix_seconds(timestamp: Timestamp) -> i64 {
    timestamp.as_nanosecond().div_euclid(1_000_000_000) as i64
}

pub fn unix_millis(timestamp: Timestamp) -> i64 {
    timestamp.as_nanosecond().div_euclid(1_000_000) as i64
}

pub mod serde_timestamp {
    use jiff::{Timestamp, fmt::temporal::DateTimePrinter};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(
        timestamp: &Timestamp,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let nanos = timestamp.subsec_nanosecond();
        let precision = if nanos == 0 {
            0
        } else if nanos % 1_000_000 == 0 {
            3
        } else if nanos % 1_000 == 0 {
            6
        } else {
            9
        };
        serializer.serialize_str(
            &DateTimePrinter::new()
                .precision(Some(precision))
                .timestamp_to_string(timestamp),
        )
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

#[allow(clippy::expect_used)]
pub fn system_time(timestamp: Timestamp) -> std::time::SystemTime {
    std::time::SystemTime::try_from(timestamp).expect("timestamp outside SystemTime range")
}

pub fn from_system_time(time: std::time::SystemTime) -> Timestamp {
    Timestamp::try_from(time).unwrap_or_else(|_| {
        if time < std::time::UNIX_EPOCH {
            Timestamp::MIN
        } else {
            Timestamp::MAX
        }
    })
}

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Timestamp;
    fn monotonic(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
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
    wall: Timestamp,
    mono: Instant,
}

// FakeClock is test infrastructure - panic on lock poison is acceptable
#[allow(clippy::expect_used)]
impl FakeClock {
    pub fn new(start: Timestamp) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeClockInner {
                wall: start,
                mono: Instant::now(),
            })),
        }
    }

    pub fn advance(&self, duration: Duration) {
        let mut inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.wall = inner.wall.checked_add(duration).expect("DateTime overflow");
        inner.mono += duration;
    }

    pub fn set(&self, wall: Timestamp) {
        let mut inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.wall = wall;
        inner.mono = Instant::now();
    }
}

#[allow(clippy::expect_used)]
impl Clock for FakeClock {
    fn now(&self) -> Timestamp {
        let inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.wall
    }

    fn monotonic(&self) -> Instant {
        let inner = self.inner.lock().expect("FakeClock lock poisoned");
        inner.mono
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn filesystem_timestamps_saturate_outside_jiff_range() {
        let epoch = std::time::UNIX_EPOCH;
        let before = epoch
            .checked_sub(Duration::from_secs(400_000_000_000))
            .unwrap();
        let after = epoch
            .checked_add(Duration::from_secs(400_000_000_000))
            .unwrap();
        assert_eq!(from_system_time(before), Timestamp::MIN);
        assert_eq!(from_system_time(epoch), Timestamp::UNIX_EPOCH);
        assert_eq!(from_system_time(after), Timestamp::MAX);
    }

    #[test]
    fn pre_epoch_timestamps_use_floor() {
        let timestamp: Timestamp = "1969-12-31T23:59:59.123456789Z".parse().unwrap();
        assert_eq!(unix_seconds(timestamp), -1);
        assert_eq!(unix_millis(timestamp), -877);
        assert_eq!(format_millis(timestamp), "1969-12-31T23:59:59.123Z");
    }

    #[test]
    fn test_fake_clock_advance() {
        let start = "2024-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
        let clock = FakeClock::new(start);

        assert_eq!(clock.now(), start);

        clock.advance(Duration::from_secs(60));
        let expected = "2024-01-01T00:01:00Z".parse::<Timestamp>().unwrap();
        assert_eq!(clock.now(), expected);
    }

    #[test]
    fn test_fake_clock_set() {
        let start = "2024-01-01T00:00:00Z".parse::<Timestamp>().unwrap();
        let clock = FakeClock::new(start);

        let new_time = "2025-06-15T12:30:00Z".parse::<Timestamp>().unwrap();
        clock.set(new_time);
        assert_eq!(clock.now(), new_time);
    }
}
