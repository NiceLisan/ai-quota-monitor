use crate::model::{
    PoolLifecycleState, ProviderId, ProviderSnapshot, QuotaPoolSnapshot, SourceTier,
};
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use thiserror::Error;

pub const CURRENT_SCHEMA_VERSION: u32 = 1;
pub const LEASE_BUCKET_SECONDS: i64 = 300;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Mutex poisoned")]
    Poisoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseStatus {
    Acquired,
    Succeeded,
    FailedTerminal,
    Suppressed,
}

impl LeaseStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acquired => "acquired",
            Self::Succeeded => "succeeded",
            Self::FailedTerminal => "failed_terminal",
            Self::Suppressed => "suppressed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnchorAuditRecord {
    pub id: i64,
    pub lease_key: String,
    pub provider_id: String,
    pub triggered_at_utc: i64,
    pub old_resets_at_utc: Option<i64>,
    pub new_resets_at_utc: Option<i64>,
    pub duration_ms: i64,
    pub reply_preview: Option<String>,
    pub exit_code: Option<i32>,
    pub outcome: String,
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHealthRecord {
    pub provider_id: String,
    pub consecutive_failures: u32,
    pub last_success_at_utc: Option<i64>,
    pub last_error_code: Option<String>,
    pub circuit_open: bool,
    pub updated_at_utc: i64,
}

/// Thread-safe SQLite WAL persistence store.
pub struct StateStore {
    conn: Mutex<Connection>,
}

impl StateStore {
    pub fn open(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init(Some(path))?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init(None)?;
        Ok(store)
    }

    fn init(&self, db_path: Option<&Path>) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.busy_timeout(std::time::Duration::from_millis(5000))?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        let user_version: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if user_version > 0 && user_version < CURRENT_SCHEMA_VERSION {
            if let Some(path) = db_path {
                let backup = path.with_extension(format!("v{user_version}.db.bak"));
                let _ = fs_remove_if_exists(&backup);
                let backup_str = backup.to_string_lossy().replace('\'', "''");
                let _ = conn.execute(&format!("VACUUM INTO '{backup_str}'"), []);
            }
        }

        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS quota_snapshots (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                provider_id TEXT NOT NULL,
                pool_id TEXT NOT NULL,
                display_name TEXT NOT NULL,
                remaining_percent REAL NOT NULL,
                used_percent REAL,
                window_minutes INTEGER,
                resets_at_utc INTEGER,
                pool_state TEXT NOT NULL,
                show_used_percent INTEGER NOT NULL DEFAULT 0,
                source_tier TEXT NOT NULL,
                plan_badge TEXT,
                captured_at_utc INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_snapshots_lookup
                ON quota_snapshots(provider_id, pool_id, captured_at_utc DESC);

            CREATE TABLE IF NOT EXISTS anchor_leases (
                lease_key TEXT PRIMARY KEY,
                provider_id TEXT NOT NULL,
                pool_id TEXT NOT NULL,
                expected_reset_utc INTEGER NOT NULL,
                status TEXT NOT NULL,
                attempt_count INTEGER NOT NULL DEFAULT 1,
                acquired_at_utc INTEGER NOT NULL,
                finished_at_utc INTEGER
            );

            CREATE TABLE IF NOT EXISTS anchor_audit_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                lease_key TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                triggered_at_utc INTEGER NOT NULL,
                old_resets_at_utc INTEGER,
                new_resets_at_utc INTEGER,
                duration_ms INTEGER NOT NULL,
                reply_preview TEXT,
                exit_code INTEGER,
                outcome TEXT NOT NULL,
                error_code TEXT
            );
            CREATE INDEX IF NOT EXISTS idx_audit_time
                ON anchor_audit_logs(triggered_at_utc DESC);

            CREATE TABLE IF NOT EXISTS provider_health (
                provider_id TEXT PRIMARY KEY,
                consecutive_failures INTEGER NOT NULL DEFAULT 0,
                last_success_at_utc INTEGER,
                last_error_code TEXT,
                circuit_open INTEGER NOT NULL DEFAULT 0,
                updated_at_utc INTEGER NOT NULL
            );
            "#,
        )?;

        if user_version < CURRENT_SCHEMA_VERSION {
            conn.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
        }
        Ok(())
    }

    pub fn save_provider_snapshot(&self, snap: &ProviderSnapshot) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let tx = conn.transaction()?;
        for pool in &snap.pools {
            let state_json =
                serde_json::to_string(&pool.state).unwrap_or_else(|_| "\"unknown\"".into());
            let state_str = state_json.trim_matches('"');
            tx.execute(
                r#"
                INSERT INTO quota_snapshots (
                    provider_id, pool_id, display_name, remaining_percent, used_percent,
                    window_minutes, resets_at_utc, pool_state, show_used_percent,
                    source_tier, plan_badge, captured_at_utc
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                "#,
                params![
                    snap.provider_id.as_str(),
                    pool.pool_id,
                    pool.display_name,
                    pool.remaining_percent,
                    pool.used_percent,
                    pool.window_minutes.map(i64::from),
                    pool.resets_at_utc,
                    state_str,
                    if pool.show_used_percent { 1 } else { 0 },
                    snap.source_tier.as_str(),
                    snap.plan_badge,
                    snap.captured_at_utc,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn load_latest_provider_snapshot(
        &self,
        provider_id: ProviderId,
        is_backup: bool,
    ) -> Result<Option<ProviderSnapshot>, StorageError> {
        self.load_latest_snapshot_inner(provider_id, is_backup, None)
    }

    /// Loads the latest non-degraded snapshot emitted directly by an ephemeral anchor receipt.
    pub fn load_latest_anchor_receipt_snapshot(
        &self,
        provider_id: ProviderId,
    ) -> Result<Option<ProviderSnapshot>, StorageError> {
        self.load_latest_snapshot_inner(provider_id, false, Some(SourceTier::AnchorReceipt))
    }

    fn load_latest_snapshot_inner(
        &self,
        provider_id: ProviderId,
        is_backup: bool,
        only_tier: Option<SourceTier>,
    ) -> Result<Option<ProviderSnapshot>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let tier_filter = only_tier.map(SourceTier::as_str);
        let mut stmt = if tier_filter.is_some() {
            conn.prepare(
                r#"
                SELECT pool_id, display_name, remaining_percent, used_percent, window_minutes,
                       resets_at_utc, pool_state, show_used_percent, source_tier, plan_badge, captured_at_utc
                FROM quota_snapshots s
                WHERE s.provider_id = ?1
                  AND s.source_tier = ?2
                  AND s.id = (
                    SELECT s2.id FROM quota_snapshots s2
                    WHERE s2.provider_id = s.provider_id
                      AND s2.pool_id = s.pool_id
                      AND s2.source_tier = ?2
                    ORDER BY s2.captured_at_utc DESC, s2.id DESC
                    LIMIT 1
                  )
                ORDER BY s.id ASC
                "#,
            )?
        } else {
            conn.prepare(
                r#"
                SELECT pool_id, display_name, remaining_percent, used_percent, window_minutes,
                       resets_at_utc, pool_state, show_used_percent, source_tier, plan_badge, captured_at_utc
                FROM quota_snapshots s
                WHERE s.provider_id = ?1
                  AND s.id = (
                    SELECT s2.id FROM quota_snapshots s2
                    WHERE s2.provider_id = s.provider_id AND s2.pool_id = s.pool_id
                    ORDER BY s2.captured_at_utc DESC, s2.id DESC
                    LIMIT 1
                  )
                ORDER BY s.id ASC
                "#,
            )?
        };

        let mut pools = Vec::new();
        let mut latest_ts = 0i64;
        let mut plan_badge = None;
        let mut source_tier = SourceTier::FallbackCache;

        let map_row = |row: &rusqlite::Row<'_>| {
            let state_raw: String = row.get(6)?;
            let state: PoolLifecycleState = serde_json::from_str(&format!("\"{state_raw}\""))
                .unwrap_or(PoolLifecycleState::Unknown);
            let show_used: i64 = row.get(7)?;
            let tier_raw: String = row.get(8)?;
            let badge: Option<String> = row.get(9)?;
            let captured: i64 = row.get(10)?;
            Ok((
                QuotaPoolSnapshot {
                    pool_id: row.get(0)?,
                    display_name: row.get(1)?,
                    remaining_percent: row.get(2)?,
                    used_percent: row.get(3)?,
                    window_minutes: row.get::<_, Option<i64>>(4)?.map(|v| v as u32),
                    resets_at_utc: row.get(5)?,
                    state,
                    show_used_percent: show_used != 0,
                },
                SourceTier::parse(&tier_raw),
                badge,
                captured,
            ))
        };

        let collected = if let Some(tf) = tier_filter {
            stmt.query_map(params![provider_id.as_str(), tf], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            stmt.query_map(params![provider_id.as_str()], map_row)?
                .collect::<Result<Vec<_>, _>>()?
        };

        for (pool, tier, badge, captured) in collected {
            if captured >= latest_ts {
                latest_ts = captured;
                source_tier = tier;
                if badge.is_some() {
                    plan_badge = badge;
                }
            }
            pools.push(pool);
        }

        if pools.is_empty() {
            return Ok(None);
        }

        let (resolved_tier, resolved_label, degraded) =
            if only_tier == Some(SourceTier::AnchorReceipt) {
                (
                    SourceTier::AnchorReceipt,
                    SourceTier::AnchorReceipt.display_label_zh().to_string(),
                    false,
                )
            } else {
                (
                    SourceTier::FallbackCache,
                    format!("缓存({})", source_tier.display_label_zh()),
                    true,
                )
            };

        Ok(Some(ProviderSnapshot {
            provider_id,
            display_name: provider_id.display_name().to_string(),
            plan_badge,
            is_backup,
            source_tier: resolved_tier,
            source_label: resolved_label,
            pools,
            captured_at_utc: latest_ts,
            status_message: None,
            degraded,
            auth_expired: false,
            client_offline: false,
            circuit_open: false,
            last_anchor_at_utc: None,
            last_anchor_outcome: None,
        }))
    }

    /// Quantizes reset timestamp into a 5-minute bucket to prevent micro-drift double-anchoring.
    pub fn make_lease_key(
        provider_id: ProviderId,
        pool_id: &str,
        expected_reset_utc: i64,
    ) -> String {
        let bucket = expected_reset_utc.div_euclid(LEASE_BUCKET_SECONDS);
        format!("{}:{}:{}", provider_id.as_str(), pool_id, bucket)
    }

    /// Atomically acquires a single-cycle idempotency lease. Returns `true` iff newly acquired.
    pub fn try_acquire_lease(
        &self,
        lease_key: &str,
        provider_id: ProviderId,
        pool_id: &str,
        expected_reset_utc: i64,
        now_utc: i64,
    ) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let changed = conn.execute(
            r#"
            INSERT OR IGNORE INTO anchor_leases (
                lease_key, provider_id, pool_id, expected_reset_utc,
                status, attempt_count, acquired_at_utc
            ) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)
            "#,
            params![
                lease_key,
                provider_id.as_str(),
                pool_id,
                expected_reset_utc,
                LeaseStatus::Acquired.as_str(),
                now_utc
            ],
        )?;
        Ok(changed == 1)
    }

    pub fn update_lease_status(
        &self,
        lease_key: &str,
        status: LeaseStatus,
        attempt_count: u32,
        finished_at_utc: Option<i64>,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        conn.execute(
            r#"
            UPDATE anchor_leases
            SET status = ?2, attempt_count = ?3, finished_at_utc = ?4
            WHERE lease_key = ?1
            "#,
            params![lease_key, status.as_str(), attempt_count, finished_at_utc],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_audit_log(
        &self,
        lease_key: &str,
        provider_id: ProviderId,
        triggered_at_utc: i64,
        old_resets_at_utc: Option<i64>,
        new_resets_at_utc: Option<i64>,
        duration_ms: i64,
        reply_preview: Option<&str>,
        exit_code: Option<i32>,
        outcome: &str,
        error_code: Option<&str>,
    ) -> Result<(), StorageError> {
        let sanitized_preview = reply_preview.map(|s| {
            let redacted = redact_secrets(s);
            truncate_chars(&redacted, 200)
        });
        let sanitized_err = error_code.map(redact_secrets);

        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        conn.execute(
            r#"
            INSERT INTO anchor_audit_logs (
                lease_key, provider_id, triggered_at_utc, old_resets_at_utc,
                new_resets_at_utc, duration_ms, reply_preview, exit_code, outcome, error_code
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
            "#,
            params![
                lease_key,
                provider_id.as_str(),
                triggered_at_utc,
                old_resets_at_utc,
                new_resets_at_utc,
                duration_ms,
                sanitized_preview,
                exit_code,
                outcome,
                sanitized_err,
            ],
        )?;
        Ok(())
    }

    pub fn recent_audit_logs(&self, limit: usize) -> Result<Vec<AnchorAuditRecord>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let mut stmt = conn.prepare(
            r#"
            SELECT id, lease_key, provider_id, triggered_at_utc, old_resets_at_utc,
                   new_resets_at_utc, duration_ms, reply_preview, exit_code, outcome, error_code
            FROM anchor_audit_logs
            ORDER BY triggered_at_utc DESC, id DESC
            LIMIT ?1
            "#,
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(AnchorAuditRecord {
                id: r.get(0)?,
                lease_key: r.get(1)?,
                provider_id: r.get(2)?,
                triggered_at_utc: r.get(3)?,
                old_resets_at_utc: r.get(4)?,
                new_resets_at_utc: r.get(5)?,
                duration_ms: r.get(6)?,
                reply_preview: r.get(7)?,
                exit_code: r.get(8)?,
                outcome: r.get(9)?,
                error_code: r.get(10)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn latest_anchor_summary(
        &self,
        provider_id: ProviderId,
    ) -> Result<Option<(i64, String)>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let row = conn
            .query_row(
                r#"
                SELECT triggered_at_utc, outcome
                FROM anchor_audit_logs
                WHERE provider_id = ?1
                ORDER BY triggered_at_utc DESC, id DESC
                LIMIT 1
                "#,
                params![provider_id.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    pub fn upsert_provider_health(&self, rec: &ProviderHealthRecord) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        conn.execute(
            r#"
            INSERT INTO provider_health (
                provider_id, consecutive_failures, last_success_at_utc,
                last_error_code, circuit_open, updated_at_utc
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(provider_id) DO UPDATE SET
                consecutive_failures = excluded.consecutive_failures,
                last_success_at_utc = excluded.last_success_at_utc,
                last_error_code = excluded.last_error_code,
                circuit_open = excluded.circuit_open,
                updated_at_utc = excluded.updated_at_utc
            "#,
            params![
                rec.provider_id,
                rec.consecutive_failures,
                rec.last_success_at_utc,
                rec.last_error_code.as_deref().map(redact_secrets),
                if rec.circuit_open { 1 } else { 0 },
                rec.updated_at_utc,
            ],
        )?;
        Ok(())
    }

    pub fn prune_old_snapshots(&self, now_utc: i64, keep_days: i64) -> Result<usize, StorageError> {
        let cutoff = now_utc - keep_days * 86_400;
        let conn = self.conn.lock().map_err(|_| StorageError::Poisoned)?;
        let deleted = conn.execute(
            "DELETE FROM quota_snapshots WHERE captured_at_utc < ?1",
            params![cutoff],
        )?;
        Ok(deleted)
    }
}

fn fs_remove_if_exists(path: &Path) -> std::io::Result<()> {
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

/// Strips accidental token / bearer / API key fragments before storing logs in SQLite.
pub fn redact_secrets(input: &str) -> String {
    static PATTERNS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();
    let pats = PATTERNS.get_or_init(|| {
        vec![
            (
                Regex::new(r"(?i)bearer\s+[a-zA-Z0-9\-\._~\+\/]+=*").expect("valid regex"),
                "Bearer <REDACTED>",
            ),
            (
                Regex::new(r"(?i)(x-codeium-csrf-token|csrf_token|access_token|refresh_token|cookie)\s*[:=]\s*[^\s,;]+")
                    .expect("valid regex"),
                "$1=<REDACTED>",
            ),
            (
                Regex::new(r"\b(sk-[a-zA-Z0-9_\-]{12,}|AIza[0-9A-Za-z_\-]{16,}|ghp_[A-Za-z0-9]{16,}|gho_[A-Za-z0-9]{16,})\b")
                    .expect("valid regex"),
                "<REDACTED>",
            ),
        ]
    });
    let mut out = input.to_string();
    for (re, rep) in pats {
        out = re.replace_all(&out, *rep).into_owned();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_lock_allows_only_one_acquisition_per_bucket() {
        let store = StateStore::open_in_memory().unwrap();
        let k1 = StateStore::make_lease_key(ProviderId::Codex, "codex_5h", 1_798_520_400);
        let k2 = StateStore::make_lease_key(ProviderId::Codex, "codex_5h", 1_798_520_450);
        assert_eq!(k1, k2);
        assert!(store
            .try_acquire_lease(
                &k1,
                ProviderId::Codex,
                "codex_5h",
                1_798_520_400,
                1_798_520_420
            )
            .unwrap());
        assert!(!store
            .try_acquire_lease(
                &k2,
                ProviderId::Codex,
                "codex_5h",
                1_798_520_450,
                1_798_520_470
            )
            .unwrap());
    }

    #[test]
    fn audit_log_redacts_secrets_and_truncates() {
        let store = StateStore::open_in_memory().unwrap();
        store
            .append_audit_log(
                "codex:codex_5h:100",
                ProviderId::Codex,
                1_798_520_420,
                Some(1_798_520_400),
                Some(1_798_538_420),
                850,
                Some("Authorization Bearer eyJhbGciOiJIUzI1NiJ9.secret sk-1234567890abcdef csrf_token=abc123 现在是 03:20"),
                Some(0),
                "succeeded",
                None,
            )
            .unwrap();
        let logs = store.recent_audit_logs(5).unwrap();
        assert_eq!(logs.len(), 1);
        let preview = logs[0].reply_preview.as_deref().unwrap();
        assert!(!preview.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(!preview.contains("sk-1234567890abcdef"));
        assert!(!preview.contains("abc123"));
        assert!(preview.contains("<REDACTED>"));
        assert!(preview.contains("现在是 03:20"));
    }

    #[test]
    fn sqlite_snapshot_round_trip_and_prune() {
        let store = StateStore::open_in_memory().unwrap();
        let now = 1_798_520_400;
        let snap = ProviderSnapshot {
            provider_id: ProviderId::Codex,
            display_name: "Codex".into(),
            plan_badge: Some("PROLITE".into()),
            is_backup: false,
            source_tier: SourceTier::LocalJsonl,
            source_label: "本地日志".into(),
            pools: vec![QuotaPoolSnapshot {
                pool_id: "codex_weekly".into(),
                display_name: "周额度".into(),
                remaining_percent: 93.0,
                used_percent: Some(7.0),
                window_minutes: Some(10_080),
                resets_at_utc: Some(now + 500_000),
                state: PoolLifecycleState::ActiveCountdown,
                show_used_percent: true,
            }],
            captured_at_utc: now,
            status_message: None,
            degraded: false,
            auth_expired: false,
            client_offline: false,
            circuit_open: false,
            last_anchor_at_utc: None,
            last_anchor_outcome: None,
        };
        store.save_provider_snapshot(&snap).unwrap();
        let loaded = store
            .load_latest_provider_snapshot(ProviderId::Codex, false)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.plan_badge.as_deref(), Some("PROLITE"));
        assert!(loaded.degraded);
        assert_eq!(loaded.pools.len(), 1);
        assert_eq!(loaded.pools[0].remaining_percent, 93.0);

        let pruned = store.prune_old_snapshots(now + 31 * 86_400, 30).unwrap();
        assert_eq!(pruned, 1);
    }

    #[test]
    fn loads_latest_anchor_receipt_snapshot_without_degraded_flag() {
        let store = StateStore::open_in_memory().unwrap();
        let now = 1_798_520_400;
        let jsonl_snap = ProviderSnapshot {
            provider_id: ProviderId::Codex,
            display_name: "Codex".into(),
            plan_badge: Some("PLUS".into()),
            is_backup: false,
            source_tier: SourceTier::LocalJsonl,
            source_label: "本地日志".into(),
            pools: vec![QuotaPoolSnapshot {
                pool_id: "codex_5h".into(),
                display_name: "5h额度".into(),
                remaining_percent: 100.0,
                used_percent: Some(0.0),
                window_minutes: Some(300),
                resets_at_utc: Some(now - 60),
                state: PoolLifecycleState::WindowExpiredPending,
                show_used_percent: true,
            }],
            captured_at_utc: now - 300,
            status_message: None,
            degraded: false,
            auth_expired: false,
            client_offline: false,
            circuit_open: false,
            last_anchor_at_utc: None,
            last_anchor_outcome: None,
        };
        let receipt_snap = ProviderSnapshot {
            source_tier: SourceTier::AnchorReceipt,
            source_label: "锚定回执".into(),
            captured_at_utc: now,
            pools: vec![QuotaPoolSnapshot {
                pool_id: "codex_5h".into(),
                display_name: "5h额度".into(),
                remaining_percent: 100.0,
                used_percent: Some(0.0),
                window_minutes: Some(300),
                resets_at_utc: Some(now + 18_000),
                state: PoolLifecycleState::ActiveCountdown,
                show_used_percent: true,
            }],
            ..jsonl_snap.clone()
        };
        store.save_provider_snapshot(&jsonl_snap).unwrap();
        store.save_provider_snapshot(&receipt_snap).unwrap();

        let loaded = store
            .load_latest_anchor_receipt_snapshot(ProviderId::Codex)
            .unwrap()
            .unwrap();
        assert!(!loaded.degraded);
        assert_eq!(loaded.source_tier, SourceTier::AnchorReceipt);
        assert_eq!(loaded.source_label, "锚定回执");
        assert_eq!(loaded.captured_at_utc, now);
        assert_eq!(loaded.pools[0].resets_at_utc, Some(now + 18_000));
    }
}
