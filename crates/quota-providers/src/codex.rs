use crate::{ProbeContext, ProbeError, ProviderCapabilities, QuotaProvider};
use async_trait::async_trait;
use chrono::DateTime;
use quota_core::{
    classify_pool_state, AnchorError, AnchorExecutor, AnchorReceipt, AnchorRequest, ProviderId,
    ProviderSnapshot, QuotaPoolSnapshot, SourceTier,
};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

const TAIL_BYTES: u64 = 65_536;
const MAX_SCAN_FILES: usize = 10;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct CodexProvider {
    sessions_dir: PathBuf,
    enabled: RwLock<bool>,
}

impl CodexProvider {
    pub fn new(sessions_dir: PathBuf, enabled: bool) -> Self {
        Self {
            sessions_dir,
            enabled: RwLock::new(enabled),
        }
    }

    pub fn default_host_sessions_dir() -> PathBuf {
        dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex")
            .join("sessions")
    }

    pub fn set_enabled(&self, enabled: bool) {
        if let Ok(mut guard) = self.enabled.write() {
            *guard = enabled;
        }
    }
}

#[async_trait]
impl QuotaProvider for CodexProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Codex
    }

    fn display_name(&self) -> &'static str {
        "Codex"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_auto_anchor: true,
            supports_local_log_replay: true,
            supports_loopback_ipc: false,
        }
    }

    async fn probe(&self, ctx: &ProbeContext) -> Result<ProviderSnapshot, ProbeError> {
        let enabled = self.enabled.read().map(|g| *g).unwrap_or(true);
        if !enabled {
            return Err(ProbeError::Disabled);
        }
        let dir = self.sessions_dir.clone();
        let now_utc = ctx.now_utc;
        tokio::task::spawn_blocking(move || scan_codex_sessions(&dir, now_utc))
            .await
            .map_err(|e| ProbeError::Other(e.to_string()))?
    }
}

fn collect_jsonl_files_by_mtime(root: &Path) -> Vec<(SystemTime, PathBuf)> {
    let mut files = Vec::new();
    collect_recursive(root, &mut files);
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files
}

fn collect_recursive(dir: &Path, out: &mut Vec<(SystemTime, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_recursive(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            out.push((mtime, path));
        }
    }
}

fn read_tail_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buf).ok()?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if start > 0 {
        if let Some(idx) = text.find('\n') {
            text = text[idx + 1..].to_string();
        }
    }
    Some(text)
}

#[derive(Debug, Clone)]
pub struct ParsedRateEvent {
    pub limit_id: String,
    pub plan_type: Option<String>,
    pub pools: Vec<QuotaPoolSnapshot>,
    pub event_ts_utc: Option<i64>,
}

fn scan_codex_sessions(sessions_dir: &Path, now_utc: i64) -> Result<ProviderSnapshot, ProbeError> {
    if !sessions_dir.exists() {
        return Err(ProbeError::ClientOffline(
            "未检测到 Codex 会话目录（~/.codex/sessions）".to_string(),
        ));
    }

    let files = collect_jsonl_files_by_mtime(sessions_dir);
    if files.is_empty() {
        return Err(ProbeError::ClientOffline(
            "未找到 Codex 会话日志".to_string(),
        ));
    }

    let mut best_codex: Option<(i64, ParsedRateEvent)> = None;
    let mut best_fallback: Option<(i64, ParsedRateEvent)> = None;

    for (mtime, path) in files.into_iter().take(MAX_SCAN_FILES) {
        let mtime_utc = mtime
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(now_utc);
        let Some(tail) = read_tail_utf8(&path, TAIL_BYTES) else {
            continue;
        };
        if let Some(parsed) = parse_codex_session_tail(&tail, now_utc) {
            let ts = parsed.event_ts_utc.unwrap_or(mtime_utc);
            if parsed.limit_id == "codex" {
                if best_codex.as_ref().is_none_or(|(b, _)| ts > *b) {
                    best_codex = Some((ts, parsed));
                }
            } else if best_fallback.as_ref().is_none_or(|(b, _)| ts > *b) {
                best_fallback = Some((ts, parsed));
            }
        }
    }

    let Some((captured_at_utc, chosen)) = best_codex.or(best_fallback) else {
        return Err(ProbeError::ClientOffline(
            "日志中暂未包含 rate_limits 额度事件".to_string(),
        ));
    };

    let mut pools = chosen.pools;
    // Display weekly first, then 5h, matching reference card hierarchy.
    pools.sort_by_key(|p| match p.pool_id.as_str() {
        "codex_weekly" => 0,
        "codex_5h" => 1,
        _ => 2,
    });

    Ok(ProviderSnapshot {
        provider_id: ProviderId::Codex,
        display_name: "Codex".to_string(),
        plan_badge: chosen.plan_type.map(|s| s.to_uppercase()),
        is_backup: false,
        source_tier: SourceTier::LocalJsonl,
        source_label: SourceTier::LocalJsonl.display_label_zh().to_string(),
        pools,
        captured_at_utc,
        status_message: None,
        degraded: false,
        auth_expired: false,
        client_offline: false,
        circuit_open: false,
        last_anchor_at_utc: None,
        last_anchor_outcome: None,
    })
}

/// Parses a rollout JSONL tail from end to start, finding the newest `token_count.rate_limits`.
pub fn parse_codex_session_tail(tail: &str, now_utc: i64) -> Option<ParsedRateEvent> {
    let mut fallback: Option<ParsedRateEvent> = None;
    for line in tail.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains("rate_limits") {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let payload = ev.get("payload").unwrap_or(&ev);
        if payload.get("type").and_then(Value::as_str) != Some("token_count") {
            continue;
        }
        let Some(rl) = payload.get("rate_limits") else {
            continue;
        };
        let event_ts_utc = ev
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());

        if let Some(parsed) = parse_codex_rate_limits(rl, now_utc, event_ts_utc) {
            if parsed.limit_id == "codex" {
                return Some(parsed);
            }
            if fallback.is_none() {
                fallback = Some(parsed);
            }
        }
    }
    fallback
}

/// CRITICAL schema invariant verified against live Codex rollouts:
/// NEVER assume `primary = 5h` and `secondary = weekly`. On `prolite`, `primary` holds
/// `window_minutes: 10080` and `secondary` is `null`. Always classify by `window_minutes`.
pub fn parse_codex_rate_limits(
    rl: &Value,
    now_utc: i64,
    event_ts_utc: Option<i64>,
) -> Option<ParsedRateEvent> {
    let limit_id = rl
        .get("limit_id")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let plan_type = rl
        .get("plan_type")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut pools = Vec::new();
    for slot in ["primary", "secondary"] {
        if let Some(window) = rl.get(slot).filter(|v| v.is_object()) {
            if let Some(pool) = parse_single_window(window, now_utc) {
                pools.push(pool);
            }
        }
    }

    if pools.is_empty() {
        return None;
    }

    Some(ParsedRateEvent {
        limit_id,
        plan_type,
        pools,
        event_ts_utc,
    })
}

fn parse_single_window(window: &Value, now_utc: i64) -> Option<QuotaPoolSnapshot> {
    let used_pct = window.get("used_percent").and_then(Value::as_f64)? as f32;
    let remaining_pct = (100.0 - used_pct).clamp(0.0, 100.0);
    let window_minutes = window
        .get("window_minutes")
        .and_then(Value::as_u64)
        .map(|v| v as u32);
    let resets_at_utc = window.get("resets_at").and_then(Value::as_i64);

    let (pool_id, display_name) = match window_minutes {
        Some(m) if m <= 360 => ("codex_5h".to_string(), "5h额度".to_string()),
        Some(m) if m >= 1440 => ("codex_weekly".to_string(), "周额度".to_string()),
        Some(m) => (format!("codex_{m}m"), format!("{m}m额度")),
        None => ("codex_unknown".to_string(), "额度".to_string()),
    };

    let state = classify_pool_state(remaining_pct, resets_at_utc, now_utc, false);

    Some(QuotaPoolSnapshot {
        pool_id,
        display_name,
        remaining_percent: remaining_pct,
        used_percent: Some(used_pct.clamp(0.0, 100.0)),
        window_minutes,
        resets_at_utc,
        state,
        show_used_percent: true,
    })
}

/// Official `codex.exe` executor creating isolated, no-network, `--ephemeral` anchor sessions.
pub struct CodexAnchorExecutor {
    sessions_dir: PathBuf,
    anchor_cwd: PathBuf,
    custom_exe_path: RwLock<Option<PathBuf>>,
}

impl CodexAnchorExecutor {
    pub fn new(
        sessions_dir: PathBuf,
        anchor_cwd: PathBuf,
        custom_exe_path: Option<PathBuf>,
    ) -> Self {
        Self {
            sessions_dir,
            anchor_cwd,
            custom_exe_path: RwLock::new(custom_exe_path),
        }
    }

    pub fn set_custom_exe_path(&self, path: Option<PathBuf>) {
        if let Ok(mut guard) = self.custom_exe_path.write() {
            *guard = path;
        }
    }

    /// Resolves newest `codex.exe`:
    /// custom override -> running `codex` process path -> newest mtime under `%LOCALAPPDATA%\OpenAI\Codex\bin` -> PATH.
    pub fn resolve_codex_exe(&self) -> Option<PathBuf> {
        if let Ok(guard) = self.custom_exe_path.read() {
            if let Some(custom) = guard.as_ref() {
                if custom.exists() {
                    return Some(custom.clone());
                }
            }
        }

        if let Some(running) = find_running_codex_exe() {
            return Some(running);
        }

        #[cfg(target_os = "macos")]
        {
            for fixed in [
                "/opt/homebrew/bin/codex",
                "/usr/local/bin/codex",
                "/Applications/Codex.app/Contents/Resources/codex",
            ] {
                let p = PathBuf::from(fixed);
                if p.is_file() {
                    return Some(p);
                }
            }
            if let Some(home) = dirs::home_dir() {
                let npm_bin = home.join(".npm-global").join("bin").join("codex");
                if npm_bin.is_file() {
                    return Some(npm_bin);
                }
                let mac_bin_root = home
                    .join("Library")
                    .join("Application Support")
                    .join("OpenAI")
                    .join("Codex")
                    .join("bin");
                if let Some(newest) = find_newest_codex_in_dir(&mac_bin_root) {
                    return Some(newest);
                }
            }
        }

        if let Some(local_data) = dirs::data_local_dir() {
            let bin_root = local_data.join("OpenAI").join("Codex").join("bin");
            if let Some(newest) = find_newest_codex_in_dir(&bin_root) {
                return Some(newest);
            }
        }

        find_in_path("codex.exe").or_else(|| find_in_path("codex"))
    }

    pub fn build_safe_args(ephemeral: bool) -> Vec<String> {
        let mut args = vec![
            "exec",
            "--web-search",
            "disabled",
            "--sandbox",
            "read-only",
            "--no-read-memories",
            "--no-subagents",
            "--ignore-user-config",
            "--ignore-rules",
            "--skip-git-repo-check",
            "--effort",
            "low",
            "--verbosity",
            "low",
            "--reasoning-summary",
            "none",
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();

        if ephemeral {
            args.push("--ephemeral".to_string());
        }
        args.push("--json".to_string());
        args.push("-".to_string());
        args
    }
}

fn find_newest_codex_in_dir(root: &Path) -> Option<PathBuf> {
    if !root.exists() {
        return None;
    }
    let mut found = Vec::new();
    collect_codex_exes(root, &mut found);
    found.sort_by_key(|a| std::cmp::Reverse(a.0));
    found.into_iter().next().map(|(_, p)| p)
}

fn collect_codex_exes(dir: &Path, out: &mut Vec<(SystemTime, PathBuf)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_codex_exes(&path, out);
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("codex.exe") || n == "codex")
        {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            out.push((mtime, path));
        }
    }
}

#[cfg(windows)]
fn find_running_codex_exe() -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "(Get-Process -Name 'codex' -ErrorAction SilentlyContinue | Where-Object { $_.Path } | Select-Object -First 1 -ExpandProperty Path)",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        return None;
    }
    let p = PathBuf::from(s);
    p.exists().then_some(p)
}

#[cfg(not(windows))]
fn find_running_codex_exe() -> Option<PathBuf> {
    None
}

fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[async_trait]
impl AnchorExecutor for CodexAnchorExecutor {
    fn provider_id(&self) -> ProviderId {
        ProviderId::Codex
    }

    async fn has_recent_human_activity(
        &self,
        within_secs: u64,
        now_utc: i64,
    ) -> Result<bool, AnchorError> {
        let files = collect_jsonl_files_by_mtime(&self.sessions_dir);
        let Some((mtime, _)) = files.into_iter().next() else {
            return Ok(false);
        };
        let mtime_utc = mtime
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Ok(now_utc.saturating_sub(mtime_utc) <= within_secs as i64)
    }

    async fn execute_anchor(&self, req: &AnchorRequest) -> Result<AnchorReceipt, AnchorError> {
        let exe = self
            .resolve_codex_exe()
            .ok_or_else(|| AnchorError::ExecutableNotFound("未找到官方 codex.exe".to_string()))?;

        fs::create_dir_all(&self.anchor_cwd)
            .map_err(|e| AnchorError::Transient(format!("无法创建隔离空目录: {e}")))?;

        let args = Self::build_safe_args(req.ephemeral_session);
        let start = Instant::now();

        let mut cmd = Command::new(&exe);
        cmd.args(&args)
            .current_dir(&self.anchor_cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| AnchorError::Transient(format!("启动 codex.exe 失败: {e}")))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(req.prompt.as_bytes())
                .await
                .map_err(|e| AnchorError::Transient(format!("写入 stdin 失败: {e}")))?;
            let _ = stdin.shutdown().await;
        }

        let output = tokio::time::timeout(
            Duration::from_secs(req.timeout_secs),
            child.wait_with_output(),
        )
        .await
        .map_err(|_| AnchorError::Timeout(req.timeout_secs))?
        .map_err(|e| AnchorError::Transient(format!("等待子进程失败: {e}")))?;

        let duration_ms = start.elapsed().as_millis() as i64;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let combined_lower = format!("{stdout}\n{stderr}").to_lowercase();

        if combined_lower.contains("401")
            || combined_lower.contains("403")
            || combined_lower.contains("unauthorized")
            || combined_lower.contains("authentication failed")
            || combined_lower.contains("re-authenticate")
        {
            return Err(AnchorError::AuthExpired);
        }
        if combined_lower.contains("already has an active writer")
            || combined_lower.contains("thread-store conflict")
        {
            return Err(AnchorError::ActiveWriterConflict);
        }
        if combined_lower.contains("usage_limit_exceeded")
            || combined_lower.contains("hit your usage limit")
        {
            return Err(AnchorError::UsageLimitStillActive(
                "usage limit still active".to_string(),
            ));
        }
        if combined_lower.contains("429") || combined_lower.contains("too many requests") {
            return Err(AnchorError::RateLimitBlocked);
        }

        let exit_code = output.status.code().unwrap_or(-1);
        if !output.status.success() {
            return Err(AnchorError::Transient(format!(
                "codex exec exited with code {exit_code}"
            )));
        }

        let now_utc = chrono::Utc::now().timestamp();
        let (reply_preview, updated_pools) = parse_codex_exec_json_output(&stdout, now_utc);
        let new_resets_at_utc = updated_pools
            .iter()
            .find(|p| p.pool_id == req.pool_id)
            .and_then(|p| p.resets_at_utc)
            .or_else(|| updated_pools.first().and_then(|p| p.resets_at_utc));

        Ok(AnchorReceipt {
            reply_preview,
            updated_pools,
            new_resets_at_utc,
            duration_ms,
            exit_code,
        })
    }
}

pub fn parse_codex_exec_json_output(
    stdout: &str,
    now_utc: i64,
) -> (String, Vec<QuotaPoolSnapshot>) {
    let mut reply = String::new();
    let mut latest_pools = Vec::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(ev) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        // Capture updated rate_limits if emitted anywhere in the event stream.
        let rl_opt = ev
            .get("payload")
            .and_then(|p| p.get("rate_limits"))
            .or_else(|| ev.get("rate_limits"));
        if let Some(rl) = rl_opt {
            if let Some(parsed) = parse_codex_rate_limits(rl, now_utc, Some(now_utc)) {
                latest_pools = parsed.pools;
            }
        }

        // Capture assistant message text across known Codex JSONL event shapes.
        if let Some(text) = extract_assistant_text(&ev) {
            reply = text;
        }
    }

    if reply.is_empty() {
        reply = stdout.lines().last().unwrap_or("").trim().to_string();
    }

    (reply, latest_pools)
}

fn extract_assistant_text(ev: &Value) -> Option<String> {
    if ev.get("type").and_then(Value::as_str) == Some("item.completed") {
        if let Some(item) = ev.get("item") {
            if item.get("type").and_then(Value::as_str) == Some("agent_message") {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    return Some(text.to_string());
                }
            }
        }
    }
    let payload = ev.get("payload")?;
    if payload.get("type").and_then(Value::as_str) == Some("agent_message") {
        return payload
            .get("message")
            .and_then(Value::as_str)
            .map(String::from);
    }
    if payload.get("type").and_then(Value::as_str) == Some("task_complete") {
        return payload
            .get("last_agent_message")
            .and_then(Value::as_str)
            .map(String::from);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_plus_with_5h_primary_and_weekly_secondary() {
        let now = 1_798_500_000;
        let line = r#"{"timestamp":"2026-12-29T00:50:00Z","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":4.0,"window_minutes":300,"resets_at":1798520409},"secondary":{"used_percent":1.0,"window_minutes":10080,"resets_at":1799107209},"plan_type":"plus"}}}"#;
        let parsed = parse_codex_session_tail(line, now).unwrap();
        assert_eq!(parsed.plan_type.as_deref(), Some("plus"));
        assert_eq!(parsed.pools.len(), 2);
        let p5 = parsed
            .pools
            .iter()
            .find(|p| p.pool_id == "codex_5h")
            .unwrap();
        let pw = parsed
            .pools
            .iter()
            .find(|p| p.pool_id == "codex_weekly")
            .unwrap();
        assert_eq!(p5.remaining_percent, 96.0);
        assert_eq!(pw.remaining_percent, 99.0);
    }

    #[test]
    fn parses_prolite_with_weekly_in_primary_and_null_secondary() {
        let now = 1_795_500_000;
        let line = r#"{"timestamp":"2026-11-26T12:51:21Z","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":56.0,"window_minutes":10080,"resets_at":1795828280},"secondary":null,"plan_type":"prolite"}}}"#;
        let parsed = parse_codex_session_tail(line, now).unwrap();
        assert_eq!(parsed.plan_type.as_deref(), Some("prolite"));
        assert_eq!(parsed.pools.len(), 1);
        assert_eq!(parsed.pools[0].pool_id, "codex_weekly");
        assert_eq!(parsed.pools[0].display_name, "周额度");
        assert_eq!(parsed.pools[0].remaining_percent, 44.0);
    }

    #[tokio::test]
    async fn codex_provider_marks_expired_window() {
        let dir = tempdir().unwrap();
        let session = dir.path().join("rollout-test.jsonl");
        let line = r#"{"timestamp":"2026-12-28T00:00:00Z","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":7.0,"window_minutes":10080,"resets_at":1700000000},"secondary":null,"plan_type":"prolite"}}}"#;
        fs::write(&session, line).unwrap();

        let provider = CodexProvider::new(dir.path().to_path_buf(), true);
        let snap = provider
            .probe(&ProbeContext {
                now_utc: 1_798_500_000,
            })
            .await
            .unwrap();
        assert_eq!(snap.plan_badge.as_deref(), Some("PROLITE"));
        assert_eq!(
            snap.pools[0].state,
            quota_core::PoolLifecycleState::WindowExpiredPending
        );
    }

    #[test]
    fn safe_anchor_args_enforce_no_web_and_ephemeral() {
        let args = CodexAnchorExecutor::build_safe_args(true);
        assert!(args.windows(2).any(|w| w == ["--web-search", "disabled"]));
        assert!(args.windows(2).any(|w| w == ["--sandbox", "read-only"]));
        assert!(args.contains(&"--ephemeral".to_string()));
        assert!(args.contains(&"--ignore-user-config".to_string()));
        assert!(args.contains(&"--no-read-memories".to_string()));
        assert!(args.contains(&"--no-subagents".to_string()));
        assert!(args.contains(&"--json".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("-"));
    }

    #[test]
    fn parses_codex_exec_json_output_reply_and_rate_limits() {
        let stdout = r#"{"type":"thread.started","thread_id":"t1"}
{"type":"item.completed","item":{"type":"agent_message","text":"今天是 2026年12月29日。"}}
{"payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":0.0,"window_minutes":300,"resets_at":1798538400},"plan_type":"plus"}}}"#;
        let (reply, pools) = parse_codex_exec_json_output(stdout, 1_798_520_400);
        assert_eq!(reply, "今天是 2026年12月29日。");
        assert_eq!(pools.len(), 1);
        assert_eq!(pools[0].resets_at_utc, Some(1_798_538_400));
    }

    #[tokio::test]
    async fn human_activity_suppression_detects_fresh_rollout() {
        let dir = tempdir().unwrap();
        let cwd = dir.path().join("cwd");
        fs::write(dir.path().join("rollout.jsonl"), "{}").unwrap();
        let exec = CodexAnchorExecutor::new(dir.path().to_path_buf(), cwd, None);
        let now_utc = chrono::Utc::now().timestamp();
        assert!(exec.has_recent_human_activity(120, now_utc).await.unwrap());
        assert!(!exec
            .has_recent_human_activity(10, now_utc + 60)
            .await
            .unwrap());
    }
}
