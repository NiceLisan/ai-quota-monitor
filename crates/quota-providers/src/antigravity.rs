use crate::{ProbeContext, ProbeError, ProviderCapabilities, QuotaProvider};
use async_trait::async_trait;
use chrono::DateTime;
use quota_core::{
    classify_pool_state, PreferredHost, ProviderId, ProviderSnapshot, QuotaPoolSnapshot, SourceTier,
};
use regex::Regex;
use reqwest::Client;
use serde_json::Value;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use zeroize::Zeroizing;

const CONNECT_PROTOCOL_HEADER: &str = "Connect-Protocol-Version";
const CSRF_HEADER: &str = "X-Codeium-Csrf-Token";
const RETRIEVE_QUOTA_SUMMARY_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const GET_USER_STATUS_PATH: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const GET_MODEL_CONFIGS_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/GetCommandModelConfigs";

/// A 5-hour sliding window never exceeds 5h 15m (`18_900s`).
/// Using 24h misclassifies a weekly bucket in its final day (e.g. `Resets in 9h 8m`) as 5h.
const FIVE_HOUR_MAX_SECS: i64 = 18_900;
/// Unix epoch sentinel (`1970-01-01T00:00:00Z`) represents an unstarted/standby bucket.
const UNSTARTED_EPOCH_CUTOFF: i64 = 86_400;

/// Ephemeral loopback target bound strictly to `127.0.0.1`.
/// Token stays wrapped in `Zeroizing<String>` and is never logged or persisted.
#[derive(Clone)]
pub struct AntigravityEndpoint {
    pub pid: u32,
    pub port: u16,
    pub use_tls: bool,
    pub host_kind: PreferredHost,
    pub csrf_token: Zeroizing<String>,
}

impl std::fmt::Debug for AntigravityEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AntigravityEndpoint")
            .field("pid", &self.pid)
            .field("port", &self.port)
            .field("use_tls", &self.use_tls)
            .field("host_kind", &self.host_kind)
            .field("csrf_token", &"<REDACTED>")
            .finish()
    }
}

pub trait AntigravityEndpointDiscoverer: Send + Sync {
    fn discover_all(&self, preferred: PreferredHost) -> Vec<AntigravityEndpoint>;
}

/// Real Windows local loopback discoverer (invoked ONLY when user enables `loopback_probe_enabled`).
#[derive(Default)]
pub struct SystemAntigravityDiscoverer;

impl AntigravityEndpointDiscoverer for SystemAntigravityDiscoverer {
    #[cfg(windows)]
    fn discover_all(&self, preferred: PreferredHost) -> Vec<AntigravityEndpoint> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let Ok(ps_out) = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_Process -Filter \"Name='language_server.exe' OR Name='language_server_windows_x64.exe'\" | Select-Object ProcessId,Name,ExecutablePath,CommandLine | ConvertTo-Json -Compress",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return Vec::new();
        };

        if !ps_out.status.success() {
            return Vec::new();
        }
        let raw_json = String::from_utf8_lossy(&ps_out.stdout);
        let trimmed = raw_json.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }

        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };
        let items: Vec<&Value> = if let Some(arr) = val.as_array() {
            arr.iter().collect()
        } else {
            vec![&val]
        };

        let Ok(csrf_re) = Regex::new(r"--csrf_token(?:=|\s+)([^\s]+)") else {
            return Vec::new();
        };
        let mut candidates = Vec::new();
        for item in items {
            let Some(pid) = item.get("ProcessId").and_then(Value::as_u64) else {
                continue;
            };
            let pid = pid as u32;
            let name = item.get("Name").and_then(Value::as_str).unwrap_or("");
            let cmdline = item
                .get("CommandLine")
                .and_then(Value::as_str)
                .unwrap_or("");
            let host_kind = if name.eq_ignore_ascii_case("language_server_windows_x64.exe") {
                PreferredHost::Ide
            } else {
                PreferredHost::DesktopApp
            };
            let Some(cap) = csrf_re.captures(cmdline) else {
                continue;
            };
            let token = Zeroizing::new(cap[1].trim_matches('"').to_string());
            for port in find_loopback_ports_for_pid(pid) {
                candidates.push(AntigravityEndpoint {
                    pid,
                    port,
                    use_tls: true,
                    host_kind,
                    csrf_token: token.clone(),
                });
            }
        }

        candidates.sort_by_key(|c| {
            let host_rank = match (preferred, c.host_kind) {
                (PreferredHost::DesktopApp, PreferredHost::DesktopApp) => 0,
                (PreferredHost::Ide, PreferredHost::Ide) => 0,
                (PreferredHost::Auto, PreferredHost::DesktopApp) => 0,
                _ => 1,
            };
            (host_rank, c.port)
        });
        candidates
    }

    #[cfg(not(windows))]
    fn discover_all(&self, _preferred: PreferredHost) -> Vec<AntigravityEndpoint> {
        Vec::new()
    }
}

#[cfg(windows)]
fn find_loopback_ports_for_pid(pid: u32) -> Vec<u16> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let Ok(out) = std::process::Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let pid_str = pid.to_string();
    let mut ports = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 5
            && cols[0] == "TCP"
            && cols[3] == "LISTENING"
            && cols[4] == pid_str
            && cols[1].starts_with("127.0.0.1:")
        {
            if let Some(port_s) = cols[1].rsplit(':').next() {
                if let Ok(port) = port_s.parse::<u16>() {
                    ports.push(port);
                }
            }
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

pub struct AntigravityProvider {
    enabled: RwLock<bool>,
    loopback_probe_enabled: RwLock<bool>,
    preferred_host: RwLock<PreferredHost>,
    discoverer: Arc<dyn AntigravityEndpointDiscoverer>,
    cached_endpoint: Mutex<Option<AntigravityEndpoint>>,
    client: Client,
}

impl AntigravityProvider {
    pub fn new(
        enabled: bool,
        loopback_probe_enabled: bool,
        preferred_host: PreferredHost,
        discoverer: Arc<dyn AntigravityEndpointDiscoverer>,
    ) -> Self {
        // Loopback-only HTTP client: allows local language_server self-signed cert strictly on 127.0.0.1.
        let client = Client::builder()
            .danger_accept_invalid_certs(true)
            .timeout(Duration::from_secs(3))
            .no_proxy()
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            enabled: RwLock::new(enabled),
            loopback_probe_enabled: RwLock::new(loopback_probe_enabled),
            preferred_host: RwLock::new(preferred_host),
            discoverer,
            cached_endpoint: Mutex::new(None),
            client,
        }
    }

    pub fn update_settings(
        &self,
        enabled: bool,
        loopback_probe_enabled: bool,
        preferred: PreferredHost,
    ) {
        if let Ok(mut g) = self.enabled.write() {
            *g = enabled;
        }
        if let Ok(mut g) = self.loopback_probe_enabled.write() {
            *g = loopback_probe_enabled;
        }
        if let Ok(mut g) = self.preferred_host.write() {
            *g = preferred;
        }
        if let Ok(mut c) = self.cached_endpoint.lock() {
            *c = None;
        }
    }

    async fn call_rpc(
        &self,
        ep: &AntigravityEndpoint,
        path: &str,
        scheme: &str,
    ) -> Result<Value, ProbeError> {
        let url = format!("{scheme}://127.0.0.1:{}{path}", ep.port);
        let resp = self
            .client
            .post(&url)
            .header(CONNECT_PROTOCOL_HEADER, "1")
            .header(CSRF_HEADER, ep.csrf_token.as_str())
            .header("Content-Type", "application/json")
            .body("{}")
            .send()
            .await
            .map_err(|e| ProbeError::ClientOffline(format!("loopback connect failed: {e}")))?;

        let status = resp.status();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            return Err(ProbeError::AuthExpired);
        }
        if status.as_u16() == 429 {
            return Err(ProbeError::RateLimited);
        }
        if !status.is_success() {
            return Err(ProbeError::Other(format!("HTTP {}", status.as_u16())));
        }

        resp.json::<Value>()
            .await
            .map_err(|e| ProbeError::Other(format!("invalid JSON response: {e}")))
    }

    async fn probe_endpoint(
        &self,
        ep: &AntigravityEndpoint,
        now_utc: i64,
    ) -> Result<ProviderSnapshot, ProbeError> {
        let schemes: &[&str] = if ep.use_tls {
            &["https", "http"]
        } else {
            &["http", "https"]
        };

        let mut last_err = ProbeError::ClientOffline("unreachable".into());
        for scheme in schemes {
            // 1. Prefer authoritative RetrieveUserQuotaSummary (exact 5h + weekly pool buckets).
            let summary_res = self.call_rpc(ep, RETRIEVE_QUOTA_SUMMARY_PATH, scheme).await;
            if let Err(ProbeError::AuthExpired) = summary_res {
                return Err(ProbeError::AuthExpired);
            }
            if let Err(ProbeError::RateLimited) = summary_res {
                return Err(ProbeError::RateLimited);
            }

            // 2. Also query GetUserStatus to enrich plan tier badge (and act as fallback source).
            let status_res = self.call_rpc(ep, GET_USER_STATUS_PATH, scheme).await;
            if let Err(ProbeError::AuthExpired) = status_res {
                return Err(ProbeError::AuthExpired);
            }
            if let Err(ProbeError::RateLimited) = status_res {
                return Err(ProbeError::RateLimited);
            }

            let plan_badge = status_res.as_ref().ok().and_then(extract_plan_badge);

            if let Ok(summary_json) = summary_res {
                if let Ok(mut snap) = parse_quota_summary_response(&summary_json, now_utc) {
                    if snap.plan_badge.is_none() {
                        snap.plan_badge = plan_badge;
                    }
                    return Ok(snap);
                }
            }

            if let Ok(status_json) = status_res {
                if let Ok(snap) = parse_antigravity_response(&status_json, now_utc) {
                    return Ok(snap);
                }
            }

            // 3. Last-resort fallback: GetCommandModelConfigs.
            match self.call_rpc(ep, GET_MODEL_CONFIGS_PATH, scheme).await {
                Ok(json) => return parse_antigravity_response(&json, now_utc),
                Err(ProbeError::AuthExpired) => return Err(ProbeError::AuthExpired),
                Err(ProbeError::RateLimited) => return Err(ProbeError::RateLimited),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }
}

#[async_trait]
impl QuotaProvider for AntigravityProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Antigravity
    }

    fn display_name(&self) -> &'static str {
        "Gemini (Antigravity)"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        // Confirmed decision: Gemini/Antigravity does NOT support auto-anchor.
        ProviderCapabilities {
            supports_auto_anchor: false,
            supports_local_log_replay: false,
            supports_loopback_ipc: true,
        }
    }

    async fn probe(&self, ctx: &ProbeContext) -> Result<ProviderSnapshot, ProbeError> {
        let enabled = self.enabled.read().map(|g| *g).unwrap_or(true);
        let loopback = self
            .loopback_probe_enabled
            .read()
            .map(|g| *g)
            .unwrap_or(true);
        if !enabled || !loopback {
            return Err(ProbeError::Disabled);
        }
        let preferred = self
            .preferred_host
            .read()
            .map(|g| *g)
            .unwrap_or(PreferredHost::Auto);

        let cached = self.cached_endpoint.lock().ok().and_then(|g| g.clone());
        if let Some(ep) = cached {
            match self.probe_endpoint(&ep, ctx.now_utc).await {
                Ok(snap) => return Ok(snap),
                Err(ProbeError::AuthExpired) => return Err(ProbeError::AuthExpired),
                Err(ProbeError::RateLimited) => return Err(ProbeError::RateLimited),
                Err(_) => {
                    if let Ok(mut g) = self.cached_endpoint.lock() {
                        *g = None;
                    }
                }
            }
        }

        let candidates = self.discoverer.discover_all(preferred);
        if candidates.is_empty() {
            return Err(ProbeError::ClientOffline(
                "未检测到运行中的 Antigravity 服务".to_string(),
            ));
        }

        let mut last_err = ProbeError::ClientOffline("未检测到可用的 Antigravity 回环端口".into());
        for ep in candidates {
            match self.probe_endpoint(&ep, ctx.now_utc).await {
                Ok(snap) => {
                    if let Ok(mut g) = self.cached_endpoint.lock() {
                        *g = Some(ep);
                    }
                    return Ok(snap);
                }
                Err(ProbeError::AuthExpired) => return Err(ProbeError::AuthExpired),
                Err(ProbeError::RateLimited) => return Err(ProbeError::RateLimited),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }
}

type PoolSlot = Option<(f32, Option<i64>)>;

fn parse_reset_timestamp(raw: Option<&Value>) -> Option<i64> {
    let s = raw?.as_str()?;
    let ts = DateTime::parse_from_rfc3339(s).ok()?.timestamp();
    // Treat Unix epoch sentinel (`1970-01-01T00:00:00Z`) as unstarted / standby.
    if ts <= UNSTARTED_EPOCH_CUTOFF {
        None
    } else {
        Some(ts)
    }
}

fn parse_remaining_percent(obj: &Value, reset_ts: Option<i64>) -> f32 {
    if let Some(f) = obj.get("remainingFraction").and_then(Value::as_f64) {
        return (f * 100.0).clamp(0.0, 100.0) as f32;
    }
    if let Some(p) = obj
        .get("remainingPercentage")
        .or_else(|| obj.get("remainingPercent"))
        .and_then(Value::as_f64)
    {
        return p.clamp(0.0, 100.0) as f32;
    }
    if let Some(u) = obj.get("usedFraction").and_then(Value::as_f64) {
        return ((1.0 - u) * 100.0).clamp(0.0, 100.0) as f32;
    }
    if let Some(u) = obj
        .get("usedPercentage")
        .or_else(|| obj.get("usedPercent"))
        .and_then(Value::as_f64)
    {
        return (100.0 - u).clamp(0.0, 100.0) as f32;
    }
    // Proto3 omits `remainingFraction` when 0.0 (exhausted) if resetTime is present.
    if reset_ts.is_some() {
        0.0
    } else {
        100.0
    }
}

fn merge_slot(slot: &mut PoolSlot, rem_pct: f32, reset_ts: Option<i64>) {
    match slot {
        None => *slot = Some((rem_pct, reset_ts)),
        Some((cur_rem, cur_reset)) => {
            if rem_pct < *cur_rem - 0.01 {
                *slot = Some((rem_pct, reset_ts));
            } else if (rem_pct - *cur_rem).abs() <= 0.01 {
                // On tie (e.g. both 100%), prefer an active reset timestamp over None,
                // or the earlier active reset timestamp when both are set.
                match (*cur_reset, reset_ts) {
                    (None, Some(_)) => *slot = Some((rem_pct, reset_ts)),
                    (Some(c), Some(n)) if n < c => *slot = Some((rem_pct, Some(n))),
                    _ => {}
                }
            }
        }
    }
}

fn classify_family(text: &str) -> (bool, bool) {
    let lower = text.to_lowercase();
    let is_gemini = lower.contains("gemini")
        || lower.contains("google")
        || lower.contains("neon")
        || lower.contains("carbon")
        || lower.contains("helium")
        || lower.contains("hydrogen");
    let is_third_party = lower.contains("claude")
        || lower.contains("gpt")
        || lower.contains("3p")
        || lower.contains("third");
    (is_gemini, is_third_party)
}

fn classify_is_weekly(text: &str, reset_ts: Option<i64>, now_utc: i64) -> bool {
    let lower = text.to_lowercase();
    if lower.contains("weekly") || lower.contains("week") || lower.contains("7d") {
        return true;
    }
    if lower.contains("5h")
        || lower.contains("five")
        || lower.contains("short")
        || lower.contains("session")
    {
        return false;
    }
    reset_ts.is_some_and(|ts| ts.saturating_sub(now_utc) > FIVE_HOUR_MAX_SECS)
}

fn build_four_pools(
    g5: PoolSlot,
    gw: PoolSlot,
    c5: PoolSlot,
    cw: PoolSlot,
    now_utc: i64,
) -> Vec<QuotaPoolSnapshot> {
    let build_pool = |pool_id: &str, name: &str, mins: u32, slot: PoolSlot| {
        let (rem, reset_ts) = slot.unwrap_or((100.0, None));
        let state = classify_pool_state(rem, reset_ts, now_utc, false);
        QuotaPoolSnapshot {
            pool_id: pool_id.to_string(),
            display_name: name.to_string(),
            remaining_percent: rem,
            used_percent: Some((100.0 - rem).clamp(0.0, 100.0)),
            window_minutes: Some(mins),
            resets_at_utc: reset_ts,
            state,
            show_used_percent: false,
        }
    };

    vec![
        build_pool("gemini_5h", "Gemini · 5h额度", 300, g5),
        build_pool("gemini_weekly", "Gemini · 周额度", 10_080, gw),
        build_pool("claude_gpt_5h", "Claude/GPT · 5h额度", 300, c5),
        build_pool("claude_gpt_weekly", "Claude/GPT · 周额度", 10_080, cw),
    ]
}

fn extract_plan_badge(json: &Value) -> Option<String> {
    let user_status = json.get("userStatus").unwrap_or(json);
    user_status
        .get("userTier")
        .and_then(|t| t.get("name").or(Some(t)))
        .or_else(|| {
            user_status
                .get("planStatus")
                .and_then(|p| p.get("planInfo"))
                .and_then(|info| info.get("planName"))
        })
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_uppercase())
}

fn extract_summary_groups(json: &Value) -> Option<&Vec<Value>> {
    json.get("quotaSummary")
        .and_then(|q| q.get("groups"))
        .and_then(Value::as_array)
        .or_else(|| {
            json.get("userStatus")
                .and_then(|u| u.get("quotaSummary"))
                .and_then(|q| q.get("groups"))
                .and_then(Value::as_array)
        })
        .or_else(|| json.get("groups").and_then(Value::as_array))
        .or_else(|| json.get("quotaGroups").and_then(Value::as_array))
}

/// Parses authoritative `RetrieveUserQuotaSummary` JSON containing `groups[].buckets[]`.
pub fn parse_quota_summary_response(
    json: &Value,
    now_utc: i64,
) -> Result<ProviderSnapshot, ProbeError> {
    let groups = extract_summary_groups(json)
        .ok_or_else(|| ProbeError::Other("响应缺少 quotaSummary.groups 字段".to_string()))?;

    let mut g5: PoolSlot = None;
    let mut gw: PoolSlot = None;
    let mut c5: PoolSlot = None;
    let mut cw: PoolSlot = None;
    let mut matched_any = false;

    for group in groups {
        let group_meta = format!(
            "{} {} {} {}",
            group
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or(""),
            group.get("groupId").and_then(Value::as_str).unwrap_or(""),
            group.get("id").and_then(Value::as_str).unwrap_or(""),
            group
                .get("modelFamily")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let (group_gemini, group_third_party) = classify_family(&group_meta);

        let buckets = group
            .get("buckets")
            .or_else(|| group.get("quotaBuckets"))
            .and_then(Value::as_array);
        let Some(buckets) = buckets else {
            continue;
        };

        for bucket in buckets {
            let bucket_meta = format!(
                "{} {} {} {} {}",
                bucket.get("window").and_then(Value::as_str).unwrap_or(""),
                bucket.get("bucketId").and_then(Value::as_str).unwrap_or(""),
                bucket
                    .get("displayName")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                bucket
                    .get("windowType")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                bucket.get("duration").and_then(Value::as_str).unwrap_or(""),
            );
            let (b_gemini, b_third_party) = classify_family(&bucket_meta);
            let is_gemini = group_gemini || b_gemini;
            let is_third_party = group_third_party || b_third_party;
            if !is_gemini && !is_third_party {
                continue;
            }

            let reset_ts = parse_reset_timestamp(bucket.get("resetTime"));
            let remaining_pct = parse_remaining_percent(bucket, reset_ts);
            let is_weekly = classify_is_weekly(&bucket_meta, reset_ts, now_utc);

            let slot = match (is_gemini, is_weekly) {
                (true, false) => &mut g5,
                (true, true) => &mut gw,
                (false, false) => &mut c5,
                (false, true) => &mut cw,
            };
            merge_slot(slot, remaining_pct, reset_ts);
            matched_any = true;
        }
    }

    if !matched_any {
        return Err(ProbeError::Other(
            "quotaSummary 未包含可识别的模型额度桶".to_string(),
        ));
    }

    Ok(ProviderSnapshot {
        provider_id: ProviderId::Antigravity,
        display_name: "Gemini (Antigravity)".to_string(),
        plan_badge: extract_plan_badge(json),
        is_backup: false,
        source_tier: SourceTier::LoopbackIpc,
        source_label: SourceTier::LoopbackIpc.display_label_zh().to_string(),
        pools: build_four_pools(g5, gw, c5, cw, now_utc),
        captured_at_utc: now_utc,
        status_message: None,
        degraded: false,
        auth_expired: false,
        client_offline: false,
        circuit_open: false,
        last_anchor_at_utc: None,
        last_anchor_outcome: None,
    })
}

/// Parses `GetUserStatus` (including embedded `userStatus.quotaSummary` if present)
/// and `GetCommandModelConfigs` Connect-RPC JSON responses into 4 normalized pools.
pub fn parse_antigravity_response(
    json: &Value,
    now_utc: i64,
) -> Result<ProviderSnapshot, ProbeError> {
    if extract_summary_groups(json).is_some() {
        if let Ok(mut snap) = parse_quota_summary_response(json, now_utc) {
            if snap.plan_badge.is_none() {
                snap.plan_badge = extract_plan_badge(json);
            }
            return Ok(snap);
        }
    }

    let configs = json
        .get("userStatus")
        .and_then(|u| u.get("cascadeModelConfigData"))
        .and_then(|c| c.get("clientModelConfigs"))
        .and_then(Value::as_array)
        .or_else(|| json.get("clientModelConfigs").and_then(Value::as_array))
        .ok_or_else(|| ProbeError::Other("响应缺少 clientModelConfigs 字段".to_string()))?;

    let mut g5: PoolSlot = None;
    let mut gw: PoolSlot = None;
    let mut c5: PoolSlot = None;
    let mut cw: PoolSlot = None;

    for cfg in configs {
        let model_or_alias = cfg.get("modelOrAlias");
        let ident = format!(
            "{} {} {} {} {} {}",
            cfg.get("label").and_then(Value::as_str).unwrap_or(""),
            cfg.get("displayName").and_then(Value::as_str).unwrap_or(""),
            cfg.get("model").and_then(Value::as_str).unwrap_or(""),
            cfg.get("modelId").and_then(Value::as_str).unwrap_or(""),
            model_or_alias
                .and_then(|m| m.get("model"))
                .and_then(Value::as_str)
                .unwrap_or(""),
            model_or_alias
                .and_then(|m| m.get("alias"))
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let (is_gemini, is_third_party) = classify_family(&ident);
        if !is_gemini && !is_third_party {
            continue;
        }

        if let Some(buckets) = cfg
            .get("quotaBuckets")
            .or_else(|| cfg.get("buckets"))
            .and_then(Value::as_array)
        {
            for bucket in buckets {
                let b_meta = format!(
                    "{} {} {}",
                    bucket.get("window").and_then(Value::as_str).unwrap_or(""),
                    bucket.get("bucketId").and_then(Value::as_str).unwrap_or(""),
                    bucket
                        .get("displayName")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                );
                let reset_ts = parse_reset_timestamp(bucket.get("resetTime"));
                let rem = parse_remaining_percent(bucket, reset_ts);
                let is_weekly = classify_is_weekly(&b_meta, reset_ts, now_utc);
                let slot = match (is_gemini, is_weekly) {
                    (true, false) => &mut g5,
                    (true, true) => &mut gw,
                    (false, false) => &mut c5,
                    (false, true) => &mut cw,
                };
                merge_slot(slot, rem, reset_ts);
            }
            continue;
        }

        if let Some(qi) = cfg.get("quotaInfo") {
            let reset_ts = parse_reset_timestamp(qi.get("resetTime"));
            let remaining_pct = parse_remaining_percent(qi, reset_ts);
            let is_weekly = classify_is_weekly(&ident, reset_ts, now_utc);
            let slot = match (is_gemini, is_weekly) {
                (true, false) => &mut g5,
                (true, true) => &mut gw,
                (false, false) => &mut c5,
                (false, true) => &mut cw,
            };
            merge_slot(slot, remaining_pct, reset_ts);
        }

        if let Some(wqi) = cfg.get("weeklyQuotaInfo") {
            let reset_ts = parse_reset_timestamp(wqi.get("resetTime"));
            let remaining_pct = parse_remaining_percent(wqi, reset_ts);
            let slot = if is_gemini { &mut gw } else { &mut cw };
            merge_slot(slot, remaining_pct, reset_ts);
        }
    }

    Ok(ProviderSnapshot {
        provider_id: ProviderId::Antigravity,
        display_name: "Gemini (Antigravity)".to_string(),
        plan_badge: extract_plan_badge(json),
        is_backup: false,
        source_tier: SourceTier::LoopbackIpc,
        source_label: SourceTier::LoopbackIpc.display_label_zh().to_string(),
        pools: build_four_pools(g5, gw, c5, cw, now_utc),
        captured_at_utc: now_utc,
        status_message: None,
        degraded: false,
        auth_expired: false,
        client_offline: false,
        circuit_open: false,
        last_anchor_at_utc: None,
        last_anchor_outcome: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct StaticDiscoverer(Vec<AntigravityEndpoint>);
    impl AntigravityEndpointDiscoverer for StaticDiscoverer {
        fn discover_all(&self, _preferred: PreferredHost) -> Vec<AntigravityEndpoint> {
            self.0.clone()
        }
    }

    async fn spawn_mock_router(
        routes: Vec<(String, u16, String)>,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut status = 404u16;
                let mut resp_body = "{}".to_string();
                for (fragment, s, body) in &routes {
                    if first_line.contains(fragment) {
                        status = *s;
                        resp_body = body.clone();
                        break;
                    }
                }
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });
        (port, handle)
    }

    #[tokio::test]
    async fn parses_retrieve_user_quota_summary_with_weekly_under_24h_and_epoch_sentinel() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:20:00Z")
            .unwrap()
            .timestamp();
        let summary_body = r#"{
            "quotaSummary": {
                "groups": [
                    {
                        "displayName": "Gemini Models",
                        "buckets": [
                            {
                                "bucketId": "gemini-weekly",
                                "displayName": "Weekly limit",
                                "window": "weekly",
                                "remainingFraction": 0.96,
                                "resetTime": "2026-12-29T12:28:00Z"
                            },
                            {
                                "bucketId": "gemini-5h",
                                "displayName": "5h limit",
                                "window": "5h",
                                "remainingFraction": 0.82,
                                "resetTime": "2026-12-29T05:41:00Z"
                            }
                        ]
                    },
                    {
                        "displayName": "Claude and GPT models",
                        "buckets": [
                            {
                                "bucketId": "3p-weekly",
                                "window": "weekly",
                                "remainingFraction": 1.0,
                                "resetTime": "1970-01-01T00:00:00Z"
                            },
                            {
                                "bucketId": "3p-5h",
                                "window": "5h",
                                "remainingFraction": 1.0,
                                "resetTime": "1970-01-01T00:00:00Z"
                            }
                        ]
                    }
                ]
            }
        }"#
        .to_string();
        let status_body = r#"{
            "userStatus": {
                "userTier": { "name": "Google AI Ultra" }
            }
        }"#
        .to_string();

        let (port, handle) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 200, summary_body),
            ("GetUserStatus".into(), 200, status_body),
        ])
        .await;
        let ep = AntigravityEndpoint {
            pid: 99999,
            port,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("mock-csrf-only".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep])),
        );
        let snap = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap.plan_badge.as_deref(), Some("GOOGLE AI ULTRA"));
        let g5 = snap
            .pools
            .iter()
            .find(|p| p.pool_id == "gemini_5h")
            .unwrap();
        let gw = snap
            .pools
            .iter()
            .find(|p| p.pool_id == "gemini_weekly")
            .unwrap();
        let c5 = snap
            .pools
            .iter()
            .find(|p| p.pool_id == "claude_gpt_5h")
            .unwrap();
        let cw = snap
            .pools
            .iter()
            .find(|p| p.pool_id == "claude_gpt_weekly")
            .unwrap();

        assert_eq!(g5.remaining_percent, 82.0);
        assert_eq!(g5.state, quota_core::PoolLifecycleState::ActiveCountdown);
        assert_eq!(gw.remaining_percent, 96.0);
        assert_eq!(gw.state, quota_core::PoolLifecycleState::ActiveCountdown);
        assert_eq!(c5.remaining_percent, 100.0);
        assert_eq!(c5.resets_at_utc, None);
        assert_eq!(c5.state, quota_core::PoolLifecycleState::FullStandby);
        assert_eq!(cw.state, quota_core::PoolLifecycleState::FullStandby);
        handle.abort();
    }

    #[tokio::test]
    async fn falls_back_to_get_user_status_with_model_or_alias_and_5h_heuristic() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:20:00Z")
            .unwrap()
            .timestamp();
        let body = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {"modelOrAlias": {"model": "gemini-4-neon"}, "quotaInfo": {"remainingFraction": 0.96, "resetTime": "2026-12-29T12:28:00Z"}},
                        {"label": "Gemini Flash", "quotaInfo": {"remainingFraction": 0.82, "resetTime": "2026-12-29T05:41:00Z"}},
                        {"label": "Claude Sonnet", "quotaInfo": {"remainingFraction": 1.0}},
                        {"label": "GPT-OSS", "quotaInfo": {"resetTime": "2027-01-04T00:00:00Z"}}
                    ]
                }
            }
        }"#
        .to_string();

        let (port, handle) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 404, "{}".into()),
            ("GetUserStatus".into(), 200, body),
        ])
        .await;
        let ep = AntigravityEndpoint {
            pid: 99999,
            port,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("mock-csrf-only".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep])),
        );
        let snap = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap.pools[0].remaining_percent, 82.0);
        assert_eq!(snap.pools[1].remaining_percent, 96.0);
        assert_eq!(
            snap.pools[2].state,
            quota_core::PoolLifecycleState::FullStandby
        );
        assert_eq!(snap.pools[3].remaining_percent, 0.0);
        handle.abort();
    }

    #[tokio::test]
    async fn returns_auth_expired_on_401_without_fallback() {
        let (port, handle) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 401, "{}".into()),
            ("GetUserStatus".into(), 200, "{}".into()),
        ])
        .await;
        let ep = AntigravityEndpoint {
            pid: 99999,
            port,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("mock".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep])),
        );
        let err = provider
            .probe(&ProbeContext {
                now_utc: 1_798_500_000,
            })
            .await
            .unwrap_err();
        assert_eq!(err, ProbeError::AuthExpired);
        handle.abort();
    }

    #[tokio::test]
    async fn falls_back_to_get_command_model_configs() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T01:00:00Z")
            .unwrap()
            .timestamp();
        let fallback_body = r#"{"clientModelConfigs":[{"label":"Gemini Flash","quotaInfo":{"remainingFraction":0.75,"resetTime":"2026-12-29T04:00:00Z"}}]}"#.to_string();
        let (port, handle) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 500, "{}".into()),
            ("GetUserStatus".into(), 500, "{}".into()),
            ("GetCommandModelConfigs".into(), 200, fallback_body),
        ])
        .await;
        let ep = AntigravityEndpoint {
            pid: 99999,
            port,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("mock".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep])),
        );
        let snap = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap.pools[0].remaining_percent, 75.0);
        handle.abort();
    }

    #[tokio::test]
    async fn disabled_loopback_probe_does_not_hit_network() {
        let ep = AntigravityEndpoint {
            pid: 1,
            port: 1,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("unused".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            false,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep])),
        );
        assert_eq!(
            provider
                .probe(&ProbeContext {
                    now_utc: 1_798_500_000,
                })
                .await
                .unwrap_err(),
            ProbeError::Disabled
        );
    }
}
