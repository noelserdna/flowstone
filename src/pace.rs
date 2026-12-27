use std::time::{Duration, Instant};

/// Idle time that can be caught up afterwards. What was not used before that is lost, so there are no long bursts.
const SLACK: Duration = Duration::from_millis(50);

/// Sleeps as needed so that no more than so many bytes per second are spent.
pub struct Pace {
    /// 0: no limit
    bytes_per_second: u64,
    free_at: Instant,
}

impl Pace {
    pub fn new(bytes_per_second: u64) -> Self {
        Pace {
            bytes_per_second,
            free_at: Instant::now(),
        }
    }

    pub fn spend(&mut self, bytes: usize) {
        if self.bytes_per_second == 0 {
            return;
        }
        let now = Instant::now();
        let earliest = now.checked_sub(SLACK).unwrap_or(now);
        let cost = Duration::from_secs_f64(bytes as f64 / self.bytes_per_second as f64);
        self.free_at = self.free_at.max(earliest) + cost;
        std::thread::sleep(self.free_at.saturating_duration_since(now));
    }
}
