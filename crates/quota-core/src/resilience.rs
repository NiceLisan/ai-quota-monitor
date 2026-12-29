use crate::config::QuietHoursConfig;
use chrono::{DateTime, Local, NaiveTime, Timelike, Utc};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Per-provider circuit breaker preventing repeated hammering on auth or rate-limit errors.
#[derive(Debug)]
pub struct ProviderCircuitBreaker {
    failure_threshold: u32,
    consecutive_failures: u32,
    open: bool,
    last_error_code: Option<String>,
}

impl ProviderCircuitBreaker {
    pub fn new(failure_threshold: u32) -> Self {
        Self {
            failure_threshold: failure_threshold.max(1),
            consecutive_failures: 0,
            open: false,
            last_error_code: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    pub fn last_error_code(&self) -> Option<&str> {
        self.last_error_code.as_deref()
    }

    pub fn record_success(&mut self) {
        self.consecutive_failures = 0;
        self.open = false;
        self.last_error_code = None;
    }

    /// Returns `true` if this failure opened the circuit.
    pub fn record_transient_failure(&mut self, code: impl Into<String>) -> bool {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_error_code = Some(code.into());
        if self.consecutive_failures >= self.failure_threshold {
            self.open = true;
            true
        } else {
            false
        }
    }

    /// Immediately trips the circuit (e.g., 401/403 AuthExpired or account-level risk error).
    pub fn trip_immediately(&mut self, code: impl Into<String>) {
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        self.last_error_code = Some(code.into());
        self.open = true;
    }

    pub fn reset(&mut self) {
        self.consecutive_failures = 0;
        self.open = false;
        self.last_error_code = None;
    }
}

/// Singleflight deduplication + manual refresh cooldown gate driven by monotonic `Instant`.
#[derive(Debug)]
pub struct RefreshGate {
    in_flight: AtomicBool,
    cooldown: Duration,
    last_manual_at: Mutex<Option<Instant>>,
}

impl RefreshGate {
    pub fn new(cooldown_secs: u64) -> Self {
        Self {
            in_flight: AtomicBool::new(false),
            cooldown: Duration::from_secs(cooldown_secs),
            last_manual_at: Mutex::new(None),
        }
    }

    pub fn is_in_flight(&self) -> bool {
        self.in_flight.load(Ordering::SeqCst)
    }

    pub fn manual_cooldown_remaining_secs(&self, now: Instant) -> u64 {
        let guard = self.last_manual_at.lock().ok();
        if let Some(Some(last)) = guard.as_deref() {
            let elapsed = now.saturating_duration_since(*last);
            if elapsed < self.cooldown {
                return (self.cooldown - elapsed).as_secs_f64().ceil() as u64;
            }
        }
        0
    }

    /// Attempts to begin a refresh. Returns `Some(guard)` or `None` if already running / cooling down.
    pub fn try_begin(&self, is_manual: bool, now: Instant) -> Option<RefreshFlightGuard<'_>> {
        if is_manual && self.manual_cooldown_remaining_secs(now) > 0 {
            return None;
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return None;
        }
        if is_manual {
            if let Ok(mut guard) = self.last_manual_at.lock() {
                *guard = Some(now);
            }
        }
        Some(RefreshFlightGuard { gate: self })
    }
}

pub struct RefreshFlightGuard<'a> {
    gate: &'a RefreshGate,
}

impl Drop for RefreshFlightGuard<'_> {
    fn drop(&mut self) {
        self.gate.in_flight.store(false, Ordering::SeqCst);
    }
}

/// Smoothly tracks local wall-clock skew relative to authoritative server UTC timestamps.
#[derive(Debug, Default)]
pub struct ClockSkewTracker {
    skew_secs: i64,
    initialized: bool,
}

impl ClockSkewTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe_server_utc(&mut self, server_utc_secs: i64, local_utc_secs: i64) {
        let sample = (server_utc_secs - local_utc_secs).clamp(-3600, 3600);
        if !self.initialized {
            self.skew_secs = sample;
            self.initialized = true;
        } else {
            // Simple integer EMA to resist single-packet jitter.
            self.skew_secs = (self.skew_secs * 3 + sample) / 4;
        }
    }

    pub fn adjusted_now_utc(&self, local_utc_secs: i64) -> i64 {
        local_utc_secs + self.skew_secs
    }

    pub fn skew_secs(&self) -> i64 {
        self.skew_secs
    }
}

pub struct QuietHoursChecker;

impl QuietHoursChecker {
    pub fn is_quiet_now(cfg: &QuietHoursConfig, utc_secs: i64) -> bool {
        if !cfg.enabled {
            return false;
        }
        let Some(dt_utc) = DateTime::<Utc>::from_timestamp(utc_secs, 0) else {
            return false;
        };
        let local_dt = dt_utc.with_timezone(&Local);
        let cur_mins = local_dt.hour() * 60 + local_dt.minute();
        Self::is_minute_in_window(cur_mins, &cfg.start, &cfg.end)
    }

    pub fn is_minute_in_window(cur_mins: u32, start: &str, end: &str) -> bool {
        let Some(s) = parse_hhmm_minutes(start) else {
            return false;
        };
        let Some(e) = parse_hhmm_minutes(end) else {
            return false;
        };
        if s == e {
            return false;
        }
        if s < e {
            cur_mins >= s && cur_mins < e
        } else {
            // Overnight wrap-around window, e.g. 23:00 -> 07:00
            cur_mins >= s || cur_mins < e
        }
    }
}

fn parse_hhmm_minutes(raw: &str) -> Option<u32> {
    let parsed = NaiveTime::parse_from_str(raw.trim(), "%H:%M").ok()?;
    Some(parsed.hour() * 60 + parsed.minute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circuit_breaker_opens_on_threshold_and_immediately_on_auth_error() {
        let mut cb = ProviderCircuitBreaker::new(3);
        assert!(!cb.record_transient_failure("timeout"));
        assert!(!cb.record_transient_failure("timeout"));
        assert!(cb.record_transient_failure("timeout"));
        assert!(cb.is_open());

        cb.reset();
        assert!(!cb.is_open());
        cb.trip_immediately("auth_expired");
        assert!(cb.is_open());
    }

    #[test]
    fn refresh_gate_deduplicates_and_enforces_manual_cooldown() {
        let gate = RefreshGate::new(30);
        let t0 = Instant::now();
        {
            let _g1 = gate.try_begin(true, t0).expect("first manual allowed");
            assert!(gate.try_begin(false, t0).is_none());
        }
        assert!(gate.try_begin(true, t0 + Duration::from_secs(10)).is_none());
        assert!(gate.manual_cooldown_remaining_secs(t0 + Duration::from_secs(10)) >= 19);
        assert!(gate
            .try_begin(false, t0 + Duration::from_secs(10))
            .is_some());
        assert!(gate.try_begin(true, t0 + Duration::from_secs(31)).is_some());
    }

    #[test]
    fn quiet_hours_handles_overnight_window() {
        assert!(QuietHoursChecker::is_minute_in_window(
            23 * 60 + 30,
            "23:00",
            "07:00"
        ));
        assert!(QuietHoursChecker::is_minute_in_window(
            6 * 60 + 59,
            "23:00",
            "07:00"
        ));
        assert!(!QuietHoursChecker::is_minute_in_window(
            7 * 60,
            "23:00",
            "07:00"
        ));
        assert!(!QuietHoursChecker::is_minute_in_window(
            12 * 60,
            "23:00",
            "07:00"
        ));
        assert!(QuietHoursChecker::is_minute_in_window(
            13 * 60,
            "12:00",
            "14:00"
        ));
        assert!(!QuietHoursChecker::is_minute_in_window(
            14 * 60,
            "12:00",
            "14:00"
        ));
    }

    #[test]
    fn clock_skew_tracker_smooths_samples() {
        let mut tracker = ClockSkewTracker::new();
        tracker.observe_server_utc(1020, 1000);
        assert_eq!(tracker.skew_secs(), 20);
        tracker.observe_server_utc(1024, 1000);
        assert_eq!(tracker.skew_secs(), 21);
        assert_eq!(tracker.adjusted_now_utc(2000), 2021);
    }
}
