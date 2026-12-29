use crate::config::CodexAnchorConfig;
use crate::model::{ProviderId, QuotaPoolSnapshot};
use crate::resilience::{ProviderCircuitBreaker, QuietHoursChecker};
use crate::storage::{LeaseStatus, StateStore};
use async_trait::async_trait;
use rand::Rng;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::Mutex;

pub const BACKOFF_SECONDS: [u64; 3] = [60, 180, 420];
pub const EARLY_BOUNDARY_RETRY_SECONDS: u64 = 60;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorRequest {
    pub provider_id: ProviderId,
    pub pool_id: String,
    pub prompt: String,
    pub ephemeral_session: bool,
    pub expected_old_reset_utc: Option<i64>,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnchorReceipt {
    pub reply_preview: String,
    pub updated_pools: Vec<QuotaPoolSnapshot>,
    pub new_resets_at_utc: Option<i64>,
    pub duration_ms: i64,
    pub exit_code: i32,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum AnchorError {
    #[error("Authentication expired (401/403)")]
    AuthExpired,
    #[error("Account or endpoint rate limit blocked")]
    RateLimitBlocked,
    #[error("Transient error: {0}")]
    Transient(String),
    #[error("Usage limit not yet lifted")]
    UsageLimitStillActive(String),
    #[error("Active writer conflict on host thread")]
    ActiveWriterConflict,
    #[error("Executable not found: {0}")]
    ExecutableNotFound(String),
    #[error("Process timeout after {0}s")]
    Timeout(u64),
}

impl AnchorError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::AuthExpired => "auth_expired",
            Self::RateLimitBlocked => "rate_limit_blocked",
            Self::Transient(_) => "transient_error",
            Self::UsageLimitStillActive(_) => "usage_limit_exceeded",
            Self::ActiveWriterConflict => "active_writer_conflict",
            Self::ExecutableNotFound(_) => "executable_not_found",
            Self::Timeout(_) => "timeout",
        }
    }

    pub fn is_terminal_circuit_trip(&self) -> bool {
        matches!(self, Self::AuthExpired | Self::RateLimitBlocked)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitterRange {
    pub min_secs: u64,
    pub max_secs: u64,
}

impl JitterRange {
    pub fn compute_guard_secs(&self, base_buffer_secs: u64) -> u64 {
        let jitter = if self.max_secs <= self.min_secs {
            self.min_secs
        } else {
            rand::thread_rng().gen_range(self.min_secs..=self.max_secs)
        };
        base_buffer_secs.saturating_add(jitter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorNotification {
    pub title: String,
    pub body: String,
    pub is_urgent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorOutcome {
    Succeeded,
    AlreadyActivated,
    LeaseConflict,
    SuppressedKillSwitch,
    SuppressedDisabled,
    SuppressedQuietHours,
    SuppressedOffline,
    SuppressedCircuitOpen,
    CircuitTripped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnchorSummary {
    pub outcome: AnchorOutcome,
    pub lease_key: Option<String>,
    pub attempts: u32,
    pub updated_pools: Vec<QuotaPoolSnapshot>,
    pub new_resets_at_utc: Option<i64>,
    pub notification: Option<AnchorNotification>,
}

#[async_trait]
pub trait AnchorExecutor: Send + Sync {
    fn provider_id(&self) -> ProviderId;
    async fn has_recent_human_activity(
        &self,
        within_secs: u64,
        now_utc: i64,
    ) -> Result<bool, AnchorError>;
    async fn execute_anchor(&self, req: &AnchorRequest) -> Result<AnchorReceipt, AnchorError>;
}

#[async_trait]
pub trait Sleeper: Send + Sync {
    async fn sleep(&self, duration: Duration);
}

#[derive(Debug, Default)]
pub struct TokioSleeper;

#[async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

pub struct AnchorOrchestrator {
    store: Arc<StateStore>,
    circuit: Arc<Mutex<ProviderCircuitBreaker>>,
    sleeper: Arc<dyn Sleeper>,
}

impl AnchorOrchestrator {
    pub fn new(
        store: Arc<StateStore>,
        circuit: Arc<Mutex<ProviderCircuitBreaker>>,
        sleeper: Arc<dyn Sleeper>,
    ) -> Self {
        Self {
            store,
            circuit,
            sleeper,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn maybe_anchor_codex(
        &self,
        executor: &dyn AnchorExecutor,
        cfg: &CodexAnchorConfig,
        kill_switch: bool,
        is_offline: bool,
        pool_id: &str,
        expected_reset_utc: i64,
        now_utc: i64,
    ) -> AnchorSummary {
        if kill_switch {
            return AnchorSummary {
                outcome: AnchorOutcome::SuppressedKillSwitch,
                lease_key: None,
                attempts: 0,
                updated_pools: vec![],
                new_resets_at_utc: None,
                notification: None,
            };
        }
        if !cfg.enabled {
            return AnchorSummary {
                outcome: AnchorOutcome::SuppressedDisabled,
                lease_key: None,
                attempts: 0,
                updated_pools: vec![],
                new_resets_at_utc: None,
                notification: None,
            };
        }
        if is_offline {
            return AnchorSummary {
                outcome: AnchorOutcome::SuppressedOffline,
                lease_key: None,
                attempts: 0,
                updated_pools: vec![],
                new_resets_at_utc: None,
                notification: None,
            };
        }
        if QuietHoursChecker::is_quiet_now(&cfg.quiet_hours, now_utc) {
            let lease_key =
                StateStore::make_lease_key(ProviderId::Codex, pool_id, expected_reset_utc);
            let _ = self.store.append_audit_log(
                &lease_key,
                ProviderId::Codex,
                now_utc,
                Some(expected_reset_utc),
                None,
                0,
                None,
                None,
                "suppressed_quiet_hours",
                None,
            );
            return AnchorSummary {
                outcome: AnchorOutcome::SuppressedQuietHours,
                lease_key: Some(lease_key),
                attempts: 0,
                updated_pools: vec![],
                new_resets_at_utc: None,
                notification: None,
            };
        }
        if self.circuit.lock().await.is_open() {
            return AnchorSummary {
                outcome: AnchorOutcome::SuppressedCircuitOpen,
                lease_key: None,
                attempts: 0,
                updated_pools: vec![],
                new_resets_at_utc: None,
                notification: None,
            };
        }

        // Guard: suppress anchor if the user already started a human session recently.
        if let Ok(true) = executor
            .has_recent_human_activity(cfg.human_activity_suppress_seconds, now_utc)
            .await
        {
            let lease_key =
                StateStore::make_lease_key(ProviderId::Codex, pool_id, expected_reset_utc);
            let _ = self.store.append_audit_log(
                &lease_key,
                ProviderId::Codex,
                now_utc,
                Some(expected_reset_utc),
                None,
                0,
                None,
                None,
                "already_activated_human",
                None,
            );
            return AnchorSummary {
                outcome: AnchorOutcome::AlreadyActivated,
                lease_key: Some(lease_key),
                attempts: 0,
                updated_pools: vec![],
                new_resets_at_utc: None,
                notification: None,
            };
        }

        let lease_key = StateStore::make_lease_key(ProviderId::Codex, pool_id, expected_reset_utc);
        let acquired = match self.store.try_acquire_lease(
            &lease_key,
            ProviderId::Codex,
            pool_id,
            expected_reset_utc,
            now_utc,
        ) {
            Ok(val) => val,
            Err(err) => {
                return AnchorSummary {
                    outcome: AnchorOutcome::Failed,
                    lease_key: Some(lease_key),
                    attempts: 0,
                    updated_pools: vec![],
                    new_resets_at_utc: None,
                    notification: Some(AnchorNotification {
                        title: "AI Quota Monitor — 锚定失败".into(),
                        body: format!("无法获取周期幂等锁: {err}"),
                        is_urgent: true,
                    }),
                };
            }
        };

        if !acquired {
            return AnchorSummary {
                outcome: AnchorOutcome::LeaseConflict,
                lease_key: Some(lease_key),
                attempts: 0,
                updated_pools: vec![],
                new_resets_at_utc: None,
                notification: None,
            };
        }

        let req = AnchorRequest {
            provider_id: ProviderId::Codex,
            pool_id: pool_id.to_string(),
            prompt: cfg.prompt.clone(),
            ephemeral_session: cfg.ephemeral_session,
            expected_old_reset_utc: Some(expected_reset_utc),
            timeout_secs: 45,
        };

        let mut early_boundary_retried = false;
        let max_attempts = BACKOFF_SECONDS.len() as u32;
        let mut attempt: u32 = 0;

        loop {
            attempt = attempt.saturating_add(1);
            match executor.execute_anchor(&req).await {
                Ok(receipt) => {
                    // Pitfall T2: If server still reports old reset time, retry once after 60s.
                    let same_cycle = receipt
                        .new_resets_at_utc
                        .is_some_and(|new_ts| new_ts <= expected_reset_utc);
                    if same_cycle && !early_boundary_retried {
                        early_boundary_retried = true;
                        self.sleeper
                            .sleep(Duration::from_secs(EARLY_BOUNDARY_RETRY_SECONDS))
                            .await;
                        continue;
                    }

                    self.circuit.lock().await.record_success();
                    let _ = self.store.update_lease_status(
                        &lease_key,
                        LeaseStatus::Succeeded,
                        attempt,
                        Some(now_utc),
                    );
                    let _ = self.store.append_audit_log(
                        &lease_key,
                        ProviderId::Codex,
                        now_utc,
                        Some(expected_reset_utc),
                        receipt.new_resets_at_utc,
                        receipt.duration_ms,
                        Some(&receipt.reply_preview),
                        Some(receipt.exit_code),
                        "succeeded",
                        None,
                    );

                    let notification = cfg.notify_toast.then(|| AnchorNotification {
                        title: "Codex 新周期已自动锚定".into(),
                        body: "已通过无痕禁网对话完成重置锚定。".into(),
                        is_urgent: false,
                    });

                    return AnchorSummary {
                        outcome: AnchorOutcome::Succeeded,
                        lease_key: Some(lease_key),
                        attempts: attempt,
                        updated_pools: receipt.updated_pools,
                        new_resets_at_utc: receipt.new_resets_at_utc,
                        notification,
                    };
                }
                Err(err) if err.is_terminal_circuit_trip() => {
                    self.circuit.lock().await.trip_immediately(err.error_code());
                    let _ = self.store.update_lease_status(
                        &lease_key,
                        LeaseStatus::FailedTerminal,
                        attempt,
                        Some(now_utc),
                    );
                    let _ = self.store.append_audit_log(
                        &lease_key,
                        ProviderId::Codex,
                        now_utc,
                        Some(expected_reset_utc),
                        None,
                        0,
                        None,
                        None,
                        "circuit_tripped",
                        Some(err.error_code()),
                    );
                    return AnchorSummary {
                        outcome: AnchorOutcome::CircuitTripped,
                        lease_key: Some(lease_key),
                        attempts: attempt,
                        updated_pools: vec![],
                        new_resets_at_utc: None,
                        notification: Some(AnchorNotification {
                            title: "Codex 自动锚定已熔断暂停".into(),
                            body: format!(
                                "检测到高风险错误（{}），已自动停止重试，请检查登录态。",
                                err.error_code()
                            ),
                            is_urgent: true,
                        }),
                    };
                }
                Err(err) => {
                    if attempt < max_attempts {
                        let wait_secs = BACKOFF_SECONDS[(attempt - 1) as usize];
                        self.sleeper.sleep(Duration::from_secs(wait_secs)).await;
                        continue;
                    }

                    self.circuit.lock().await.trip_immediately(err.error_code());
                    let _ = self.store.update_lease_status(
                        &lease_key,
                        LeaseStatus::FailedTerminal,
                        attempt,
                        Some(now_utc),
                    );
                    let _ = self.store.append_audit_log(
                        &lease_key,
                        ProviderId::Codex,
                        now_utc,
                        Some(expected_reset_utc),
                        None,
                        0,
                        None,
                        None,
                        "failed",
                        Some(err.error_code()),
                    );
                    return AnchorSummary {
                        outcome: AnchorOutcome::CircuitTripped,
                        lease_key: Some(lease_key),
                        attempts: attempt,
                        updated_pools: vec![],
                        new_resets_at_utc: None,
                        notification: Some(AnchorNotification {
                            title: "Codex 自动锚定失败并熔断".into(),
                            body: format!(
                                "连续 {attempt} 次尝试失败（{}），已暂停自动锚定。",
                                err.error_code()
                            ),
                            is_urgent: true,
                        }),
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct NoopSleeper {
        slept: Mutex<Vec<u64>>,
    }

    #[async_trait]
    impl Sleeper for NoopSleeper {
        async fn sleep(&self, duration: Duration) {
            self.slept.lock().await.push(duration.as_secs());
        }
    }

    struct MockExecutor {
        human_active: bool,
        responses: Mutex<VecDeque<Result<AnchorReceipt, AnchorError>>>,
        calls: AtomicUsize,
    }

    #[async_trait]
    impl AnchorExecutor for MockExecutor {
        fn provider_id(&self) -> ProviderId {
            ProviderId::Codex
        }

        async fn has_recent_human_activity(
            &self,
            _within_secs: u64,
            _now_utc: i64,
        ) -> Result<bool, AnchorError> {
            Ok(self.human_active)
        }

        async fn execute_anchor(&self, _req: &AnchorRequest) -> Result<AnchorReceipt, AnchorError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.responses
                .lock()
                .await
                .pop_front()
                .unwrap_or(Err(AnchorError::Transient("no more mock responses".into())))
        }
    }

    fn enabled_cfg() -> CodexAnchorConfig {
        CodexAnchorConfig {
            enabled: true,
            notify_toast: true,
            ..CodexAnchorConfig::default()
        }
    }

    #[tokio::test]
    async fn anchor_succeeds_once_and_blocks_duplicate_cycle() {
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        let circuit = Arc::new(Mutex::new(ProviderCircuitBreaker::new(3)));
        let sleeper = Arc::new(NoopSleeper {
            slept: Mutex::new(vec![]),
        });
        let orch = AnchorOrchestrator::new(store.clone(), circuit, sleeper);

        let exec = MockExecutor {
            human_active: false,
            responses: Mutex::new(VecDeque::from([Ok(AnchorReceipt {
                reply_preview: "今天是 2026-12-29".into(),
                updated_pools: vec![],
                new_resets_at_utc: Some(1_798_538_420),
                duration_ms: 420,
                exit_code: 0,
            })])),
            calls: AtomicUsize::new(0),
        };

        let first = orch
            .maybe_anchor_codex(
                &exec,
                &enabled_cfg(),
                false,
                false,
                "codex_5h",
                1_798_520_400,
                1_798_520_425,
            )
            .await;
        assert_eq!(first.outcome, AnchorOutcome::Succeeded);
        assert_eq!(first.attempts, 1);

        let second = orch
            .maybe_anchor_codex(
                &exec,
                &enabled_cfg(),
                false,
                false,
                "codex_5h",
                1_798_520_420,
                1_798_520_450,
            )
            .await;
        assert_eq!(second.outcome, AnchorOutcome::LeaseConflict);
        assert_eq!(exec.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn anchor_suppresses_on_recent_human_activity_and_kill_switch() {
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        let circuit = Arc::new(Mutex::new(ProviderCircuitBreaker::new(3)));
        let sleeper = Arc::new(NoopSleeper {
            slept: Mutex::new(vec![]),
        });
        let orch = AnchorOrchestrator::new(store, circuit, sleeper);
        let exec = MockExecutor {
            human_active: true,
            responses: Mutex::new(VecDeque::new()),
            calls: AtomicUsize::new(0),
        };

        let ks = orch
            .maybe_anchor_codex(
                &exec,
                &enabled_cfg(),
                true,
                false,
                "codex_5h",
                1_798_520_400,
                1_798_520_420,
            )
            .await;
        assert_eq!(ks.outcome, AnchorOutcome::SuppressedKillSwitch);

        let active = orch
            .maybe_anchor_codex(
                &exec,
                &enabled_cfg(),
                false,
                false,
                "codex_5h",
                1_798_520_400,
                1_798_520_420,
            )
            .await;
        assert_eq!(active.outcome, AnchorOutcome::AlreadyActivated);
        assert_eq!(exec.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn anchor_trips_immediately_without_retry_on_auth_expired() {
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        let circuit = Arc::new(Mutex::new(ProviderCircuitBreaker::new(3)));
        let sleeper = Arc::new(NoopSleeper {
            slept: Mutex::new(vec![]),
        });
        let orch = AnchorOrchestrator::new(store, circuit.clone(), sleeper.clone());
        let exec = MockExecutor {
            human_active: false,
            responses: Mutex::new(VecDeque::from([Err(AnchorError::AuthExpired)])),
            calls: AtomicUsize::new(0),
        };

        let res = orch
            .maybe_anchor_codex(
                &exec,
                &enabled_cfg(),
                false,
                false,
                "codex_5h",
                1_798_520_400,
                1_798_520_420,
            )
            .await;
        assert_eq!(res.outcome, AnchorOutcome::CircuitTripped);
        assert_eq!(res.attempts, 1);
        assert!(circuit.lock().await.is_open());
        assert!(sleeper.slept.lock().await.is_empty());
    }

    #[tokio::test]
    async fn anchor_retries_with_backoff_and_early_boundary() {
        let store = Arc::new(StateStore::open_in_memory().unwrap());
        let circuit = Arc::new(Mutex::new(ProviderCircuitBreaker::new(3)));
        let sleeper = Arc::new(NoopSleeper {
            slept: Mutex::new(vec![]),
        });
        let orch = AnchorOrchestrator::new(store, circuit, sleeper.clone());
        let exec = MockExecutor {
            human_active: false,
            responses: Mutex::new(VecDeque::from([
                Err(AnchorError::Transient("network hiccup".into())),
                Ok(AnchorReceipt {
                    reply_preview: "old window".into(),
                    updated_pools: vec![],
                    new_resets_at_utc: Some(1_798_520_400),
                    duration_ms: 300,
                    exit_code: 0,
                }),
                Ok(AnchorReceipt {
                    reply_preview: "new window".into(),
                    updated_pools: vec![],
                    new_resets_at_utc: Some(1_798_538_420),
                    duration_ms: 310,
                    exit_code: 0,
                }),
            ])),
            calls: AtomicUsize::new(0),
        };

        let res = orch
            .maybe_anchor_codex(
                &exec,
                &enabled_cfg(),
                false,
                false,
                "codex_5h",
                1_798_520_400,
                1_798_520_420,
            )
            .await;
        assert_eq!(res.outcome, AnchorOutcome::Succeeded);
        assert_eq!(res.attempts, 3);
        assert_eq!(*sleeper.slept.lock().await, vec![60, 60]);
    }
}
