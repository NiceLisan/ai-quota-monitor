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
const GET_USER_STATUS_PATH: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const GET_MODEL_CONFIGS_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/GetCommandModelConfigs";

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
    fn discover(&self, preferred: PreferredHost) -> Option<AntigravityEndpoint>;
}

/// Real Windows local loopback discoverer (invoked ONLY when user enables `loopback_probe_enabled`).
#[derive(Default)]
pub struct SystemAntigravityDiscoverer;

impl AntigravityEndpointDiscoverer for SystemAntigravityDiscoverer {
    #[cfg(windows)]
    fn discover(&self, preferred: PreferredHost) -> Option<AntigravityEndpoint> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let ps_out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_Process -Filter \"Name='language_server.exe' OR Name='language_server_windows_x64.exe'\" | Select-Object ProcessId,Name,ExecutablePath,CommandLine | ConvertTo-Json -Compress",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;

        if !ps_out.status.success() {
            return None;
        }
        let raw_json = String::from_utf8_lossy(&ps_out.stdout);
        let trimmed = raw_json.trim();
        if trimmed.is_empty() {
            return None;
        }

        let val: Value = serde_json::from_str(trimmed).ok()?;
        let items: Vec<&Value> = if let Some(arr) = val.as_array() {
            arr.iter().collect()
        } else {
            vec![&val]
        };

        let csrf_re = Regex::new(r"--csrf_token(?:=|\s+)([^\s]+)").ok()?;
        let mut candidates = Vec::new();
        for item in items {
            let pid = item.get("ProcessId").and_then(Value::as_u64)? as u32;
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
            if let Some(port) = find_loopback_port_for_pid(pid) {
                candidates.push(AntigravityEndpoint {
                    pid,
                    port,
                    use_tls: true,
                    host_kind,
                    csrf_token: token,
                });
            }
        }

        candidates.sort_by_key(|c| match (preferred, c.host_kind) {
            (PreferredHost::DesktopApp, PreferredHost::DesktopApp) => 0,
            (PreferredHost::Ide, PreferredHost::Ide) => 0,
            (PreferredHost::Auto, PreferredHost::DesktopApp) => 0,
            _ => 1,
        });
        candidates.into_iter().next()
    }

    #[cfg(not(windows))]
    fn discover(&self, _preferred: PreferredHost) -> Option<AntigravityEndpoint> {
        None
    }
}

#[cfg(windows)]
fn find_loopback_port_for_pid(pid: u32) -> Option<u16> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let out = std::process::Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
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
    ports.into_iter().next()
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
            match self.call_rpc(ep, GET_USER_STATUS_PATH, scheme).await {
                Ok(json) => return parse_antigravity_response(&json, now_utc),
                Err(ProbeError::AuthExpired) => return Err(ProbeError::AuthExpired),
                Err(ProbeError::RateLimited) => return Err(ProbeError::RateLimited),
                Err(_) => {
                    // Fallback endpoint per cyberadityacode / community schema
                    match self.call_rpc(ep, GET_MODEL_CONFIGS_PATH, scheme).await {
                        Ok(json) => return parse_antigravity_response(&json, now_utc),
                        Err(ProbeError::AuthExpired) => return Err(ProbeError::AuthExpired),
                        Err(err) => last_err = err,
                    }
                }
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

        let Some(ep) = self.discoverer.discover(preferred) else {
            return Err(ProbeError::ClientOffline(
                "未检测到运行中的 Antigravity 服务".to_string(),
            ));
        };

        let result = self.probe_endpoint(&ep, ctx.now_utc).await;
        if result.is_ok() {
            if let Ok(mut g) = self.cached_endpoint.lock() {
                *g = Some(ep);
            }
        }
        result
    }
}

/// Parses both `GetUserStatus` and `GetCommandModelConfigs` Connect-RPC JSON responses
/// into the 4 normalized pools: `gemini_5h`, `gemini_weekly`, `claude_gpt_5h`, `claude_gpt_weekly`.
pub fn parse_antigravity_response(
    json: &Value,
    now_utc: i64,
) -> Result<ProviderSnapshot, ProbeError> {
    let configs = json
        .get("userStatus")
        .and_then(|u| u.get("cascadeModelConfigData"))
        .and_then(|c| c.get("clientModelConfigs"))
        .and_then(Value::as_array)
        .or_else(|| json.get("clientModelConfigs").and_then(Value::as_array))
        .ok_or_else(|| ProbeError::Other("响应缺少 clientModelConfigs 字段".to_string()))?;

    let mut g5: Option<(f32, Option<i64>)> = None;
    let mut gw: Option<(f32, Option<i64>)> = None;
    let mut c5: Option<(f32, Option<i64>)> = None;
    let mut cw: Option<(f32, Option<i64>)> = None;

    for cfg in configs {
        let label = cfg
            .get("label")
            .or_else(|| cfg.get("model"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_lowercase();
        let is_gemini = label.contains("gemini");
        let is_third_party = label.contains("claude") || label.contains("gpt");
        if !is_gemini && !is_third_party {
            continue;
        }

        let Some(qi) = cfg.get("quotaInfo") else {
            continue;
        };
        let reset_ts = qi
            .get("resetTime")
            .and_then(Value::as_str)
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());

        // Proto3 omits `remainingFraction` when 0.0 (exhausted) if resetTime is present.
        let remaining_pct = match qi.get("remainingFraction").and_then(Value::as_f64) {
            Some(f) => (f * 100.0).clamp(0.0, 100.0) as f32,
            None if reset_ts.is_some() => 0.0,
            None => 100.0,
        };

        let is_weekly = label.contains("week")
            || reset_ts.is_some_and(|ts| ts.saturating_sub(now_utc) > 24 * 3600);

        let slot = match (is_gemini, is_weekly) {
            (true, false) => &mut g5,
            (true, true) => &mut gw,
            (false, false) => &mut c5,
            (false, true) => &mut cw,
        };

        // Pick most constrained remaining percentage per pool bucket.
        match slot {
            Some((cur, _)) if remaining_pct >= *cur => {}
            _ => *slot = Some((remaining_pct, reset_ts)),
        }
    }

    let build_pool = |pool_id: &str, name: &str, mins: u32, slot: Option<(f32, Option<i64>)>| {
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

    let pools = vec![
        build_pool("gemini_5h", "Gemini · 5h额度", 300, g5),
        build_pool("gemini_weekly", "Gemini · 周额度", 10_080, gw),
        build_pool("claude_gpt_5h", "Claude/GPT · 5h额度", 300, c5),
        build_pool("claude_gpt_weekly", "Claude/GPT · 周额度", 10_080, cw),
    ];

    let plan_badge = json
        .get("userStatus")
        .and_then(|u| u.get("userTier"))
        .and_then(|t| t.get("name").or(Some(t)))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_uppercase());

    Ok(ProviderSnapshot {
        provider_id: ProviderId::Antigravity,
        display_name: "Gemini (Antigravity)".to_string(),
        plan_badge,
        is_backup: false,
        source_tier: SourceTier::LoopbackIpc,
        source_label: SourceTier::LoopbackIpc.display_label_zh().to_string(),
        pools,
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

    struct StaticDiscoverer(AntigravityEndpoint);
    impl AntigravityEndpointDiscoverer for StaticDiscoverer {
        fn discover(&self, _preferred: PreferredHost) -> Option<AntigravityEndpoint> {
            Some(self.0.clone())
        }
    }

    async fn spawn_mock_server(
        responses: Vec<(u16, String, String)>,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            for (expected_status, expected_path_fragment, body) in responses {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let (status, resp_body) = if req.contains(&expected_path_fragment) {
                    (expected_status, body)
                } else {
                    (404, "{}".to_string())
                };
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
    async fn parses_four_pools_from_mock_loopback_server() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T01:00:00Z")
            .unwrap()
            .timestamp();
        let body = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {"label": "Gemini 3 Pro", "quotaInfo": {"remainingFraction": 1.0, "resetTime": "2026-12-29T05:50:00Z"}},
                        {"label": "Gemini Weekly", "quotaInfo": {"remainingFraction": 0.9, "resetTime": "2027-01-04T00:00:00Z"}},
                        {"label": "Claude Sonnet", "quotaInfo": {"remainingFraction": 1.0}},
                        {"label": "GPT-OSS", "quotaInfo": {"resetTime": "2027-01-04T00:00:00Z"}}
                    ]
                }
            }
        }"#.to_string();

        let (port, handle) = spawn_mock_server(vec![(200, "GetUserStatus".into(), body)]).await;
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
            Arc::new(StaticDiscoverer(ep)),
        );
        let snap = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap.pools.len(), 4);
        assert_eq!(
            snap.pools[0].state,
            quota_core::PoolLifecycleState::ActiveCountdown
        );
        assert_eq!(snap.pools[0].remaining_percent, 100.0);
        assert_eq!(
            snap.pools[2].state,
            quota_core::PoolLifecycleState::FullStandby
        );
        assert_eq!(snap.pools[3].remaining_percent, 0.0);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn returns_auth_expired_on_401_without_fallback() {
        let (port, handle) =
            spawn_mock_server(vec![(401, "GetUserStatus".into(), "{}".into())]).await;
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
            Arc::new(StaticDiscoverer(ep)),
        );
        let err = provider
            .probe(&ProbeContext {
                now_utc: 1_798_500_000,
            })
            .await
            .unwrap_err();
        assert_eq!(err, ProbeError::AuthExpired);
        handle.await.unwrap();
    }

    #[tokio::test]
    async fn falls_back_to_get_command_model_configs() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T01:00:00Z")
            .unwrap()
            .timestamp();
        let fallback_body = r#"{"clientModelConfigs":[{"label":"Gemini Flash","quotaInfo":{"remainingFraction":0.75,"resetTime":"2026-12-29T04:00:00Z"}}]}"#.to_string();
        let (port, handle) = spawn_mock_server(vec![
            (500, "GetUserStatus".into(), "{}".into()),
            (200, "GetCommandModelConfigs".into(), fallback_body),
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
            Arc::new(StaticDiscoverer(ep)),
        );
        let snap = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap.pools[0].remaining_percent, 75.0);
        handle.await.unwrap();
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
            Arc::new(StaticDiscoverer(ep)),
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
