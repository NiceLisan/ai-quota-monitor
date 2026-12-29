use crate::{ProbeContext, ProbeError, ProviderCapabilities, QuotaProvider};
use async_trait::async_trait;
use chrono::DateTime;
use quota_core::{
    classify_pool_state, PoolLifecycleState, PreferredHost, ProviderId, ProviderSnapshot,
    QuotaPoolSnapshot, SourceTier,
};
use regex::Regex;
use reqwest::Client;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use zeroize::Zeroizing;

const CONNECT_PROTOCOL_HEADER: &str = "Connect-Protocol-Version";
const CSRF_HEADER: &str = "X-Codeium-Csrf-Token";
const ANTIGRAVITY_CSRF_HEADER: &str = "X-Antigravity-Csrf-Token";
const METADATA_REQUEST_BODY: &str =
    r#"{"metadata":{"ideName":"antigravity","extensionName":"antigravity","locale":"en"}}"#;
const RETRIEVE_QUOTA_SUMMARY_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const GET_USER_STATUS_PATH: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const GET_MODEL_CONFIGS_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/GetCommandModelConfigs";

const SOURCE_LABEL_AUTHORITATIVE: &str = "本机回环";
const SOURCE_LABEL_COMPAT: &str = "本机回环(兼容)";

/// A 5-hour sliding window never exceeds 5h 15m (`18_900s`).
/// Using 24h misclassifies a weekly bucket in its final day (e.g. `Resets in 9h 8m`) as 5h.
const FIVE_HOUR_MAX_SECS: i64 = 18_900;
/// Unix epoch sentinel (`1970-01-01T00:00:00Z`) represents an unstarted/standby bucket.
const UNSTARTED_EPOCH_CUTOFF: i64 = 86_400;
const MAX_RECURSIVE_DEPTH: usize = 5;
const DIAG_MAX_DEPTH: usize = 6;
const DIAG_MAX_KEYS: usize = 24;
const DIAG_MAX_ARRAY_ITEMS: usize = 2;

const GROUP_ARRAY_KEYS: &[&str] = &[
    "groups",
    "quotaGroups",
    "quota_groups",
    "modelGroups",
    "model_groups",
];
const BUCKET_ARRAY_KEYS: &[&str] = &[
    "buckets",
    "quotaBuckets",
    "quota_buckets",
    "limits",
    "windows",
];
const SUMMARY_CONTAINER_KEYS: &[&str] = &[
    "quotaSummary",
    "quota_summary",
    "userQuotaSummary",
    "user_quota_summary",
];
const RESET_TIME_KEYS: &[&str] = &[
    "resetTime",
    "reset_time",
    "quotaResetTimeStamp",
    "quotaResetTimestamp",
    "quota_reset_time_stamp",
    "quota_reset_timestamp",
    "resetsAt",
    "resets_at",
    "refreshTime",
    "refresh_time",
    "nextResetTime",
    "next_reset_time",
];
const RESET_RELATIVE_KEYS: &[&str] = &[
    "resetInSeconds",
    "reset_in_seconds",
    "refreshInSeconds",
    "refresh_in_seconds",
    "resetDuration",
    "reset_duration",
    "refreshDuration",
    "refresh_duration",
];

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

/// Reads Antigravity Desktop App 2.0 (`v2.34+`) service discovery JSON files
/// from `~/.gemini/antigravity/daemon/*.json` in strictly read-only mode, newest first.
pub fn discover_from_daemon_dir(dir: &Path) -> Vec<AntigravityEndpoint> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }
        let mtime = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        let name_lower = entry.file_name().to_string_lossy().to_lowercase();
        files.push((mtime, name_lower, path));
    }

    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

    let mut endpoints = Vec::new();
    for (_mtime, name_lower, path) in files {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(token_raw) = get_str_any(&val, &["csrfToken", "csrf_token", "token"]) else {
            continue;
        };
        let token_trimmed = token_raw.trim();
        if token_trimmed.is_empty() {
            continue;
        }
        let token = Zeroizing::new(token_trimmed.to_string());
        let pid = get_val_any(&val, &["pid", "processId", "process_id"])
            .and_then(parse_i64_val)
            .and_then(|p| u32::try_from(p).ok())
            .unwrap_or(0);
        let host_kind = if name_lower.contains("ide") {
            PreferredHost::Ide
        } else {
            PreferredHost::DesktopApp
        };

        let mut added_explicit = false;
        if let Some(port) = get_val_any(&val, &["httpsPort", "https_port"])
            .and_then(parse_i64_val)
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
        {
            endpoints.push(AntigravityEndpoint {
                pid,
                port,
                use_tls: true,
                host_kind,
                csrf_token: token.clone(),
            });
            added_explicit = true;
        }
        if let Some(port) = get_val_any(&val, &["httpPort", "http_port"])
            .and_then(parse_i64_val)
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p > 0)
        {
            endpoints.push(AntigravityEndpoint {
                pid,
                port,
                use_tls: false,
                host_kind,
                csrf_token: token.clone(),
            });
            added_explicit = true;
        }

        if !added_explicit {
            if let Some(port) = val
                .get("port")
                .and_then(parse_i64_val)
                .and_then(|p| u16::try_from(p).ok())
                .filter(|&p| p > 0)
            {
                endpoints.push(AntigravityEndpoint {
                    pid,
                    port,
                    use_tls: false,
                    host_kind,
                    csrf_token: token.clone(),
                });
            } else if let Some(addr) = val.get("address").and_then(Value::as_str) {
                let trimmed = addr.trim();
                let port_str = trimmed
                    .strip_prefix("127.0.0.1:")
                    .or_else(|| trimmed.strip_prefix("localhost:"));
                if let Some(port) = port_str
                    .and_then(|s| s.parse::<u16>().ok())
                    .filter(|&p| p > 0)
                {
                    endpoints.push(AntigravityEndpoint {
                        pid,
                        port,
                        use_tls: false,
                        host_kind,
                        csrf_token: token,
                    });
                }
            }
        }
    }
    endpoints
}

/// Extracts prioritized LanguageServer RPC ports from process command line & netstat/lsof,
/// strictly excluding `--extension_server_port` (which rejects LanguageServer RPCs with 403).
#[cfg(any(windows, target_os = "macos", test))]
fn extract_cmdline_ports(cmdline: &str, netstat_ports: &[u16]) -> Vec<(u8, u16)> {
    use std::collections::BTreeMap;

    let Ok(https_port_re) = Regex::new(r"--(?:https_server_port|server_port)(?:=|\s+)(\d+)") else {
        return Vec::new();
    };
    let Ok(generic_port_re) = Regex::new(r"--port(?:=|\s+)(\d+)") else {
        return Vec::new();
    };
    let Ok(ext_port_re) = Regex::new(r"--extension_server_port(?:=|\s+)(\d+)") else {
        return Vec::new();
    };

    let mut excluded: HashSet<u16> = HashSet::new();
    for cap in ext_port_re.captures_iter(cmdline) {
        if let Ok(port) = cap[1].parse::<u16>() {
            if port > 0 {
                excluded.insert(port);
            }
        }
    }

    let mut port_ranks: BTreeMap<u16, u8> = BTreeMap::new();
    for cap in https_port_re.captures_iter(cmdline) {
        if let Ok(port) = cap[1].parse::<u16>() {
            if port > 0 && !excluded.contains(&port) {
                port_ranks.insert(port, 0);
            }
        }
    }
    for &port in netstat_ports {
        if port > 0 && !excluded.contains(&port) {
            port_ranks.entry(port).or_insert(1);
        }
    }
    for cap in generic_port_re.captures_iter(cmdline) {
        if let Ok(port) = cap[1].parse::<u16>() {
            if port > 0 && !excluded.contains(&port) {
                port_ranks.entry(port).or_insert(1);
            }
        }
    }

    let mut out: Vec<(u8, u16)> = port_ranks
        .into_iter()
        .map(|(port, rank)| (rank, port))
        .collect();
    out.sort_unstable();
    out
}

fn host_preference_rank(preferred: PreferredHost, host_kind: PreferredHost) -> u8 {
    match (preferred, host_kind) {
        (PreferredHost::DesktopApp, PreferredHost::DesktopApp) => 0,
        (PreferredHost::Ide, PreferredHost::Ide) => 0,
        (PreferredHost::Auto, PreferredHost::DesktopApp) => 0,
        _ => 1,
    }
}

#[cfg(windows)]
fn discover_windows_process_endpoints(
    preferred: PreferredHost,
) -> Vec<(u8, u8, usize, u16, AntigravityEndpoint)> {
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

    let mut ranked = Vec::new();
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
        let netstat_ports = find_loopback_ports_for_pid(pid);
        let host_rank = host_preference_rank(preferred, host_kind);

        for (port_rank, port) in extract_cmdline_ports(cmdline, &netstat_ports) {
            ranked.push((
                host_rank,
                1u8,
                usize::from(port_rank),
                port,
                AntigravityEndpoint {
                    pid,
                    port,
                    use_tls: true,
                    host_kind,
                    csrf_token: token.clone(),
                },
            ));
        }
    }
    ranked
}

#[cfg(target_os = "macos")]
fn find_macos_loopback_ports_for_pid(pid: u32) -> Vec<u16> {
    let pid_str = pid.to_string();
    let Ok(out) = std::process::Command::new("lsof")
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-a", "-p", &pid_str])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut ports = Vec::new();
    for line in text.lines() {
        for token in line.split_whitespace() {
            let port_str = token
                .strip_prefix("127.0.0.1:")
                .or_else(|| token.strip_prefix("localhost:"))
                .or_else(|| token.strip_prefix("*:"));
            if let Some(p_s) = port_str {
                if let Ok(port) = p_s.parse::<u16>() {
                    if port > 0 {
                        ports.push(port);
                    }
                }
            }
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[cfg(target_os = "macos")]
fn discover_macos_process_endpoints(
    preferred: PreferredHost,
) -> Vec<(u8, u8, usize, u16, AntigravityEndpoint)> {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-axo", "pid=,args="])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let Ok(csrf_re) = Regex::new(r"--csrf_token(?:=|\s+)([^\s]+)") else {
        return Vec::new();
    };

    let text = String::from_utf8_lossy(&out.stdout);
    let mut ranked = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.contains("language_server") || !trimmed.contains("--csrf_token") {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let Some(pid_s) = parts.next() else {
            continue;
        };
        let Some(cmdline) = parts.next().map(str::trim) else {
            continue;
        };
        let Ok(pid) = pid_s.parse::<u32>() else {
            continue;
        };
        let Some(cap) = csrf_re.captures(cmdline) else {
            continue;
        };
        let token = Zeroizing::new(cap[1].trim_matches('"').to_string());
        let host_kind = if cmdline.contains("language_server_macos")
            || cmdline.to_lowercase().contains("ide")
        {
            PreferredHost::Ide
        } else {
            PreferredHost::DesktopApp
        };
        let lsof_ports = find_macos_loopback_ports_for_pid(pid);
        let host_rank = host_preference_rank(preferred, host_kind);
        for (port_rank, port) in extract_cmdline_ports(cmdline, &lsof_ports) {
            ranked.push((
                host_rank,
                1u8,
                usize::from(port_rank),
                port,
                AntigravityEndpoint {
                    pid,
                    port,
                    use_tls: true,
                    host_kind,
                    csrf_token: token.clone(),
                },
            ));
        }
    }
    ranked
}

impl AntigravityEndpointDiscoverer for SystemAntigravityDiscoverer {
    fn discover_all(&self, preferred: PreferredHost) -> Vec<AntigravityEndpoint> {
        let mut ranked: Vec<(u8, u8, usize, u16, AntigravityEndpoint)> = Vec::new();

        if let Some(home) = dirs::home_dir() {
            let daemon_dir = home.join(".gemini").join("antigravity").join("daemon");
            for (idx, ep) in discover_from_daemon_dir(&daemon_dir)
                .into_iter()
                .enumerate()
            {
                let host_rank = host_preference_rank(preferred, ep.host_kind);
                ranked.push((host_rank, 0u8, idx, ep.port, ep));
            }
        }

        #[cfg(windows)]
        {
            ranked.extend(discover_windows_process_endpoints(preferred));
        }

        #[cfg(target_os = "macos")]
        {
            ranked.extend(discover_macos_process_endpoints(preferred));
        }

        ranked.sort_by_key(|(host_rank, source_rank, order_rank, port, _)| {
            (*host_rank, *source_rank, *order_rank, *port)
        });

        let mut seen: HashSet<(u16, bool)> = HashSet::new();
        let mut deduped = Vec::with_capacity(ranked.len());
        for (_, _, _, _, ep) in ranked {
            if seen.insert((ep.port, ep.use_tls)) {
                deduped.push(ep);
            }
        }
        deduped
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
            && (cols[1].starts_with("127.0.0.1:") || cols[1].starts_with("0.0.0.0:"))
        {
            if let Some(port_s) = cols[1].rsplit(':').next() {
                if let Ok(port) = port_s.parse::<u16>() {
                    if port > 0 {
                        ports.push(port);
                    }
                }
            }
        }
    }
    ports.sort_unstable();
    ports.dedup();
    ports
}

struct RpcAttempt {
    status: Option<u16>,
    transport_err: bool,
    body: Option<Value>,
    err: Option<ProbeError>,
}

impl RpcAttempt {
    fn is_auth_or_rate_err(&self) -> Option<ProbeError> {
        match &self.err {
            Some(ProbeError::AuthExpired) => Some(ProbeError::AuthExpired),
            Some(ProbeError::RateLimited) => Some(ProbeError::RateLimited),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct CandidateDiag {
    index: usize,
    host_kind: &'static str,
    scheme: &'static str,
    summary_http_status: Option<u16>,
    summary_retry_http_status: Option<u16>,
    summary_parse_error: Option<&'static str>,
    summary_schema: Option<Value>,
    status_http_status: Option<u16>,
    status_parse_error: Option<&'static str>,
    status_schema: Option<Value>,
    model_configs_http_status: Option<u16>,
    authoritative_summary: bool,
    error_kind: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
struct DiagPoolSummary {
    pool_id: String,
    remaining_percent: f32,
    has_reset_ts: bool,
    state: PoolLifecycleState,
}

#[derive(Debug, Clone, Serialize)]
struct AntigravityDiagReport {
    captured_at_utc: i64,
    preferred_host: PreferredHost,
    candidate_count: usize,
    candidates: Vec<CandidateDiag>,
    selected_source: Option<&'static str>,
    error_kind: Option<&'static str>,
    pools: Vec<DiagPoolSummary>,
}

struct EndpointProbeOutcome {
    snapshot: ProviderSnapshot,
    winning_scheme_tls: bool,
    authoritative_summary: bool,
    diag: CandidateDiag,
}

pub struct AntigravityProvider {
    enabled: RwLock<bool>,
    loopback_probe_enabled: RwLock<bool>,
    preferred_host: RwLock<PreferredHost>,
    discoverer: Arc<dyn AntigravityEndpointDiscoverer>,
    cached_endpoint: Mutex<Option<AntigravityEndpoint>>,
    diag_log_path: Option<PathBuf>,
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
            .connect_timeout(Duration::from_millis(800))
            .timeout(Duration::from_millis(2500))
            .no_proxy()
            .build()
            .unwrap_or_else(|_| Client::new());

        Self {
            enabled: RwLock::new(enabled),
            loopback_probe_enabled: RwLock::new(loopback_probe_enabled),
            preferred_host: RwLock::new(preferred_host),
            discoverer,
            cached_endpoint: Mutex::new(None),
            diag_log_path: None,
            client,
        }
    }

    pub fn with_diag_log_path(mut self, path: PathBuf) -> Self {
        self.diag_log_path = Some(path);
        self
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

    fn write_diag_report(&self, report: &AntigravityDiagReport) {
        let Some(path) = &self.diag_log_path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let Ok(payload) = serde_json::to_vec_pretty(report) else {
            return;
        };
        let tmp_path = path.with_extension("json.tmp");
        if std::fs::write(&tmp_path, payload).is_ok() {
            if path.exists() {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::rename(&tmp_path, path);
        }
    }

    async fn call_rpc(
        &self,
        ep: &AntigravityEndpoint,
        path: &str,
        scheme: &str,
        body: &str,
    ) -> RpcAttempt {
        let url = format!("{scheme}://127.0.0.1:{}{path}", ep.port);
        let resp = match self
            .client
            .post(&url)
            .header(CONNECT_PROTOCOL_HEADER, "1")
            .header(CSRF_HEADER, ep.csrf_token.as_str())
            .header(ANTIGRAVITY_CSRF_HEADER, ep.csrf_token.as_str())
            .header("Content-Type", "application/json")
            .body(body.to_owned())
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return RpcAttempt {
                    status: None,
                    transport_err: true,
                    body: None,
                    err: Some(ProbeError::ClientOffline(format!(
                        "loopback connect failed: {e}"
                    ))),
                };
            }
        };

        let status = resp.status();
        let code = status.as_u16();
        if code == 401 || code == 403 {
            return RpcAttempt {
                status: Some(code),
                transport_err: false,
                body: None,
                err: Some(ProbeError::AuthExpired),
            };
        }
        if code == 429 {
            return RpcAttempt {
                status: Some(code),
                transport_err: false,
                body: None,
                err: Some(ProbeError::RateLimited),
            };
        }
        if !status.is_success() {
            return RpcAttempt {
                status: Some(code),
                transport_err: false,
                body: None,
                err: Some(ProbeError::Other(format!("HTTP {code}"))),
            };
        }

        match resp.json::<Value>().await {
            Ok(json) => RpcAttempt {
                status: Some(code),
                transport_err: false,
                body: Some(json),
                err: None,
            },
            Err(e) => RpcAttempt {
                status: Some(code),
                transport_err: false,
                body: None,
                err: Some(ProbeError::Other(format!("invalid JSON response: {e}"))),
            },
        }
    }

    async fn probe_endpoint(
        &self,
        ep: &AntigravityEndpoint,
        index: usize,
        now_utc: i64,
    ) -> Result<EndpointProbeOutcome, (ProbeError, Box<CandidateDiag>)> {
        let schemes: &[&str] = if ep.use_tls {
            &["https", "http"]
        } else {
            &["http", "https"]
        };

        let mut last_err = ProbeError::ClientOffline("unreachable".into());
        let mut last_diag = CandidateDiag {
            index,
            host_kind: host_kind_label(ep.host_kind),
            scheme: schemes[0],
            summary_http_status: None,
            summary_retry_http_status: None,
            summary_parse_error: None,
            summary_schema: None,
            status_http_status: None,
            status_parse_error: None,
            status_schema: None,
            model_configs_http_status: None,
            authoritative_summary: false,
            error_kind: Some("transport_error"),
        };

        for &scheme in schemes {
            let mut diag = CandidateDiag {
                index,
                host_kind: host_kind_label(ep.host_kind),
                scheme,
                summary_http_status: None,
                summary_retry_http_status: None,
                summary_parse_error: None,
                summary_schema: None,
                status_http_status: None,
                status_parse_error: None,
                status_schema: None,
                model_configs_http_status: None,
                authoritative_summary: false,
                error_kind: None,
            };

            // 1. Prefer authoritative RetrieveUserQuotaSummary (exact 5h + weekly pool buckets).
            let summary_attempt = self
                .call_rpc(ep, RETRIEVE_QUOTA_SUMMARY_PATH, scheme, "{}")
                .await;
            diag.summary_http_status = summary_attempt.status;
            if summary_attempt.transport_err {
                diag.error_kind = Some("transport_error");
                last_err = summary_attempt
                    .err
                    .unwrap_or_else(|| ProbeError::ClientOffline("unreachable".into()));
                last_diag = diag;
                continue;
            }
            if let Some(fatal) = summary_attempt.is_auth_or_rate_err() {
                diag.error_kind = Some(fatal.error_code());
                return Err((fatal, Box::new(diag)));
            }

            let mut summary_snapshot: Option<ProviderSnapshot> = None;
            if let Some(summary_json) = &summary_attempt.body {
                diag.summary_schema = Some(redact_json_schema(summary_json, 0));
                match parse_quota_summary_response(summary_json, now_utc) {
                    Ok(snap) => summary_snapshot = Some(snap),
                    Err(e) => diag.summary_parse_error = Some(classify_parse_error(&e)),
                }
            } else if summary_attempt.status == Some(200) {
                diag.summary_parse_error = Some("invalid_json");
            } else {
                diag.summary_parse_error = Some("http_error");
            }

            // If empty body `{}` failed or yielded no groups, retry once with metadata body.
            if summary_snapshot.is_none() {
                let retry_attempt = self
                    .call_rpc(
                        ep,
                        RETRIEVE_QUOTA_SUMMARY_PATH,
                        scheme,
                        METADATA_REQUEST_BODY,
                    )
                    .await;
                diag.summary_retry_http_status = retry_attempt.status;
                if let Some(fatal) = retry_attempt.is_auth_or_rate_err() {
                    diag.error_kind = Some(fatal.error_code());
                    return Err((fatal, Box::new(diag)));
                }
                if let Some(retry_json) = &retry_attempt.body {
                    if diag.summary_schema.is_none() {
                        diag.summary_schema = Some(redact_json_schema(retry_json, 0));
                    }
                    match parse_quota_summary_response(retry_json, now_utc) {
                        Ok(snap) => {
                            diag.summary_parse_error = None;
                            summary_snapshot = Some(snap);
                        }
                        Err(e) => diag.summary_parse_error = Some(classify_parse_error(&e)),
                    }
                }
            }

            // 2. Query GetUserStatus with metadata body to enrich plan badge (and act as fallback).
            let mut status_attempt = self
                .call_rpc(ep, GET_USER_STATUS_PATH, scheme, METADATA_REQUEST_BODY)
                .await;
            if status_attempt.status == Some(400) {
                status_attempt = self.call_rpc(ep, GET_USER_STATUS_PATH, scheme, "{}").await;
            }
            diag.status_http_status = status_attempt.status;
            if let Some(fatal) = status_attempt.is_auth_or_rate_err() {
                diag.error_kind = Some(fatal.error_code());
                return Err((fatal, Box::new(diag)));
            }
            if let Some(status_json) = &status_attempt.body {
                diag.status_schema = Some(redact_json_schema(status_json, 0));
            }

            let plan_badge = status_attempt.body.as_ref().and_then(extract_plan_badge);
            let winning_scheme_tls = scheme == "https";

            if let Some(mut snap) = summary_snapshot {
                if snap.plan_badge.is_none() {
                    snap.plan_badge = plan_badge;
                }
                snap.source_label = SOURCE_LABEL_AUTHORITATIVE.to_string();
                diag.authoritative_summary = true;
                return Ok(EndpointProbeOutcome {
                    snapshot: snap,
                    winning_scheme_tls,
                    authoritative_summary: true,
                    diag,
                });
            }

            if let Some(status_json) = &status_attempt.body {
                if extract_summary_groups(status_json).is_some() {
                    if let Ok(mut snap) = parse_quota_summary_response(status_json, now_utc) {
                        if snap.plan_badge.is_none() {
                            snap.plan_badge = plan_badge;
                        }
                        snap.source_label = SOURCE_LABEL_AUTHORITATIVE.to_string();
                        diag.authoritative_summary = true;
                        return Ok(EndpointProbeOutcome {
                            snapshot: snap,
                            winning_scheme_tls,
                            authoritative_summary: true,
                            diag,
                        });
                    }
                }
                match parse_antigravity_response(status_json, now_utc) {
                    Ok(mut snap) => {
                        if snap.plan_badge.is_none() {
                            snap.plan_badge = plan_badge;
                        }
                        snap.source_label = SOURCE_LABEL_COMPAT.to_string();
                        diag.authoritative_summary = false;
                        return Ok(EndpointProbeOutcome {
                            snapshot: snap,
                            winning_scheme_tls,
                            authoritative_summary: false,
                            diag,
                        });
                    }
                    Err(e) => {
                        diag.status_parse_error = Some(classify_parse_error(&e));
                        last_err = e;
                    }
                }
            } else if let Some(err) = status_attempt.err {
                diag.status_parse_error = Some("http_error");
                last_err = err;
            }

            // 3. Last-resort fallback: GetCommandModelConfigs.
            let model_attempt = self
                .call_rpc(ep, GET_MODEL_CONFIGS_PATH, scheme, "{}")
                .await;
            diag.model_configs_http_status = model_attempt.status;
            if let Some(fatal) = model_attempt.is_auth_or_rate_err() {
                diag.error_kind = Some(fatal.error_code());
                return Err((fatal, Box::new(diag)));
            }
            if let Some(model_json) = &model_attempt.body {
                match parse_antigravity_response(model_json, now_utc) {
                    Ok(mut snap) => {
                        if snap.plan_badge.is_none() {
                            snap.plan_badge = plan_badge;
                        }
                        snap.source_label = SOURCE_LABEL_COMPAT.to_string();
                        diag.authoritative_summary = false;
                        return Ok(EndpointProbeOutcome {
                            snapshot: snap,
                            winning_scheme_tls,
                            authoritative_summary: false,
                            diag,
                        });
                    }
                    Err(e) => {
                        diag.error_kind = Some(classify_parse_error(&e));
                        last_err = e;
                    }
                }
            } else if let Some(err) = model_attempt.err {
                diag.error_kind = Some(err.error_code());
                last_err = err;
            }
            last_diag = diag;
        }
        Err((last_err, Box::new(last_diag)))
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

        let mut candidate_diags: Vec<CandidateDiag> = Vec::new();
        let mut best_fallback: Option<(AntigravityEndpoint, EndpointProbeOutcome)> = None;
        let mut skipped_pid_port: Option<(u32, u16)> = None;
        let mut saw_auth_expired = false;
        let mut saw_rate_limited = false;

        let cached = self.cached_endpoint.lock().ok().and_then(|g| g.clone());
        if let Some(ep) = cached {
            skipped_pid_port = Some((ep.pid, ep.port));
            match self.probe_endpoint(&ep, 0, ctx.now_utc).await {
                Ok(outcome) if outcome.authoritative_summary => {
                    candidate_diags.push(outcome.diag.clone());
                    let mut cached_ep = ep;
                    cached_ep.use_tls = outcome.winning_scheme_tls;
                    if let Ok(mut g) = self.cached_endpoint.lock() {
                        *g = Some(cached_ep);
                    }
                    self.write_diag_report(&build_diag_report(
                        ctx.now_utc,
                        preferred,
                        1,
                        candidate_diags,
                        Some(SOURCE_LABEL_AUTHORITATIVE),
                        None,
                        &outcome.snapshot.pools,
                    ));
                    return Ok(outcome.snapshot);
                }
                Ok(outcome) => {
                    candidate_diags.push(outcome.diag.clone());
                    if let Ok(mut g) = self.cached_endpoint.lock() {
                        *g = None;
                    }
                    best_fallback = Some((ep, outcome));
                }
                Err((err @ (ProbeError::AuthExpired | ProbeError::RateLimited), diag)) => {
                    candidate_diags.push(*diag);
                    if let Ok(mut g) = self.cached_endpoint.lock() {
                        *g = None;
                    }
                    if matches!(err, ProbeError::AuthExpired) {
                        saw_auth_expired = true;
                    } else {
                        saw_rate_limited = true;
                    }
                }
                Err((_err, diag)) => {
                    candidate_diags.push(*diag);
                    if let Ok(mut g) = self.cached_endpoint.lock() {
                        *g = None;
                    }
                    skipped_pid_port = None;
                }
            }
        }

        let discoverer = Arc::clone(&self.discoverer);
        let candidates = tokio::task::spawn_blocking(move || discoverer.discover_all(preferred))
            .await
            .unwrap_or_default();
        let candidate_count = candidates.len();

        if candidates.is_empty() {
            if let Some((mut ep, outcome)) = best_fallback {
                ep.use_tls = outcome.winning_scheme_tls;
                if let Ok(mut g) = self.cached_endpoint.lock() {
                    *g = Some(ep);
                }
                self.write_diag_report(&build_diag_report(
                    ctx.now_utc,
                    preferred,
                    candidate_count,
                    candidate_diags,
                    Some(SOURCE_LABEL_COMPAT),
                    None,
                    &outcome.snapshot.pools,
                ));
                return Ok(outcome.snapshot);
            }
            let err = if saw_auth_expired {
                ProbeError::AuthExpired
            } else if saw_rate_limited {
                ProbeError::RateLimited
            } else {
                ProbeError::ClientOffline("未检测到运行中的 Antigravity 服务".to_string())
            };
            self.write_diag_report(&build_diag_report(
                ctx.now_utc,
                preferred,
                0,
                candidate_diags,
                None,
                Some(err.error_code()),
                &[],
            ));
            return Err(err);
        }

        let mut last_err = ProbeError::ClientOffline("未检测到可用的 Antigravity 回环端口".into());
        for (idx, ep) in candidates.into_iter().enumerate() {
            if skipped_pid_port == Some((ep.pid, ep.port)) {
                continue;
            }
            let diag_idx = if skipped_pid_port.is_some() {
                idx + 1
            } else {
                idx
            };
            match self.probe_endpoint(&ep, diag_idx, ctx.now_utc).await {
                Ok(outcome) if outcome.authoritative_summary => {
                    candidate_diags.push(outcome.diag.clone());
                    let mut chosen = ep;
                    chosen.use_tls = outcome.winning_scheme_tls;
                    if let Ok(mut g) = self.cached_endpoint.lock() {
                        *g = Some(chosen);
                    }
                    self.write_diag_report(&build_diag_report(
                        ctx.now_utc,
                        preferred,
                        candidate_count,
                        candidate_diags,
                        Some(SOURCE_LABEL_AUTHORITATIVE),
                        None,
                        &outcome.snapshot.pools,
                    ));
                    return Ok(outcome.snapshot);
                }
                Ok(outcome) => {
                    candidate_diags.push(outcome.diag.clone());
                    let new_score = fallback_score(&outcome.snapshot);
                    let replace = match &best_fallback {
                        None => true,
                        Some((_, cur)) => new_score > fallback_score(&cur.snapshot),
                    };
                    if replace {
                        best_fallback = Some((ep, outcome));
                    }
                }
                Err((err @ (ProbeError::AuthExpired | ProbeError::RateLimited), diag)) => {
                    candidate_diags.push(*diag);
                    if matches!(err, ProbeError::AuthExpired) {
                        saw_auth_expired = true;
                    } else {
                        saw_rate_limited = true;
                    }
                    last_err = err;
                }
                Err((err, diag)) => {
                    candidate_diags.push(*diag);
                    last_err = err;
                }
            }
        }

        if let Some((mut ep, outcome)) = best_fallback {
            ep.use_tls = outcome.winning_scheme_tls;
            if let Ok(mut g) = self.cached_endpoint.lock() {
                *g = Some(ep);
            }
            self.write_diag_report(&build_diag_report(
                ctx.now_utc,
                preferred,
                candidate_count,
                candidate_diags,
                Some(SOURCE_LABEL_COMPAT),
                None,
                &outcome.snapshot.pools,
            ));
            return Ok(outcome.snapshot);
        }

        let final_err = if saw_auth_expired {
            ProbeError::AuthExpired
        } else if saw_rate_limited {
            ProbeError::RateLimited
        } else {
            last_err
        };
        self.write_diag_report(&build_diag_report(
            ctx.now_utc,
            preferred,
            candidate_count,
            candidate_diags,
            None,
            Some(final_err.error_code()),
            &[],
        ));
        Err(final_err)
    }
}

type PoolSlot = Option<(f32, Option<i64>)>;

fn host_kind_label(kind: PreferredHost) -> &'static str {
    match kind {
        PreferredHost::DesktopApp => "desktop_app",
        PreferredHost::Ide => "ide",
        PreferredHost::Auto => "auto",
    }
}

fn fallback_score(snap: &ProviderSnapshot) -> (bool, usize, usize) {
    let has_non_full = snap.pools.iter().any(|p| p.remaining_percent < 99.9);
    let active_count = snap
        .pools
        .iter()
        .filter(|p| p.state == PoolLifecycleState::ActiveCountdown)
        .count();
    let populated_count = snap
        .pools
        .iter()
        .filter(|p| p.remaining_percent < 99.9 || p.resets_at_utc.is_some())
        .count();
    (has_non_full, active_count, populated_count)
}

fn classify_parse_error(err: &ProbeError) -> &'static str {
    let msg = err.to_string();
    if msg.contains("groups") {
        "missing_groups"
    } else if msg.contains("桶") {
        "no_matching_buckets"
    } else if msg.contains("clientModelConfigs") {
        "missing_client_model_configs"
    } else {
        "parse_failed"
    }
}

fn build_diag_report(
    captured_at_utc: i64,
    preferred_host: PreferredHost,
    candidate_count: usize,
    candidates: Vec<CandidateDiag>,
    selected_source: Option<&'static str>,
    error_kind: Option<&'static str>,
    pools: &[QuotaPoolSnapshot],
) -> AntigravityDiagReport {
    AntigravityDiagReport {
        captured_at_utc,
        preferred_host,
        candidate_count,
        candidates,
        selected_source,
        error_kind,
        pools: pools
            .iter()
            .map(|p| DiagPoolSummary {
                pool_id: p.pool_id.clone(),
                remaining_percent: p.remaining_percent,
                has_reset_ts: p.resets_at_utc.is_some(),
                state: p.state,
            })
            .collect(),
    }
}

/// Strictly redacts every JSON value to structural placeholders only (zero PII/tokens/ports).
fn redact_json_schema(val: &Value, depth: usize) -> Value {
    match val {
        Value::Null => Value::String("<null>".to_string()),
        Value::Bool(_) => Value::String("<bool>".to_string()),
        Value::Number(_) => Value::String("<num>".to_string()),
        Value::String(_) => Value::String("<str>".to_string()),
        Value::Array(arr) => {
            if depth >= DIAG_MAX_DEPTH {
                return Value::String(format!("<arr:{}>", arr.len()));
            }
            let mut out: Vec<Value> = arr
                .iter()
                .take(DIAG_MAX_ARRAY_ITEMS)
                .map(|item| redact_json_schema(item, depth + 1))
                .collect();
            if arr.len() > DIAG_MAX_ARRAY_ITEMS {
                out.push(Value::String(format!("<len:{}>", arr.len())));
            }
            Value::Array(out)
        }
        Value::Object(map) => {
            if depth >= DIAG_MAX_DEPTH {
                return Value::String(format!("<obj:{}>", map.len()));
            }
            let mut out = Map::new();
            for (i, (k, v)) in map.iter().enumerate() {
                if i >= DIAG_MAX_KEYS {
                    out.insert(
                        "<truncated>".to_string(),
                        Value::String(format!("<total:{}>", map.len())),
                    );
                    break;
                }
                out.insert(k.clone(), redact_json_schema(v, depth + 1));
            }
            Value::Object(out)
        }
    }
}

fn get_val_any<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| obj.get(*k))
}

fn get_str_any<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
}

fn parse_f64_val(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|n| n.is_finite())
}

fn parse_i64_val(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok()))
        .or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f as i64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

fn parse_duration_seconds(v: &Value) -> Option<i64> {
    if let Some(n) = parse_f64_val(v) {
        return Some(n.round() as i64);
    }
    let s = v.as_str()?.trim();
    let stripped = s.strip_suffix('s').or_else(|| s.strip_suffix('S'))?;
    let secs = stripped.trim().parse::<f64>().ok()?;
    if secs.is_finite() {
        Some(secs.round() as i64)
    } else {
        None
    }
}

fn parse_timestamp_value(raw: &Value) -> Option<i64> {
    let ts = match raw {
        Value::String(s) => {
            let trimmed = s.trim();
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                dt.timestamp()
            } else if let Ok(num) = trimmed.parse::<i64>() {
                if num.abs() > 1_000_000_000_000 {
                    num / 1000
                } else {
                    num
                }
            } else {
                return None;
            }
        }
        Value::Number(_) => {
            let num = parse_i64_val(raw)?;
            if num.abs() > 1_000_000_000_000 {
                num / 1000
            } else {
                num
            }
        }
        Value::Object(map) => {
            let sec_val = map.get("seconds")?;
            parse_i64_val(sec_val)?
        }
        _ => return None,
    };

    // Treat Unix epoch sentinel (`1970-01-01T00:00:00Z`) as unstarted / standby.
    if ts <= UNSTARTED_EPOCH_CUTOFF {
        None
    } else {
        Some(ts)
    }
}

fn extract_reset_timestamp(obj: &Value, now_utc: i64) -> Option<i64> {
    if let Some(raw) = get_val_any(obj, RESET_TIME_KEYS) {
        if let Some(ts) = parse_timestamp_value(raw) {
            return Some(ts);
        }
    }
    if let Some(rel) = get_val_any(obj, RESET_RELATIVE_KEYS) {
        if let Some(secs) = parse_duration_seconds(rel) {
            if secs > 0 {
                let ts = now_utc.saturating_add(secs);
                if ts > UNSTARTED_EPOCH_CUTOFF {
                    return Some(ts);
                }
            }
        }
    }
    None
}

fn parse_remaining_percent(obj: &Value, reset_ts: Option<i64>) -> f32 {
    if let Some(f) =
        get_val_any(obj, &["remainingFraction", "remaining_fraction"]).and_then(parse_f64_val)
    {
        let pct = if f > 1.0 && f <= 100.0 { f } else { f * 100.0 };
        return pct.clamp(0.0, 100.0) as f32;
    }
    if let Some(p) = get_val_any(
        obj,
        &[
            "remainingPercentage",
            "remaining_percentage",
            "remainingPercent",
            "remaining_percent",
        ],
    )
    .and_then(parse_f64_val)
    {
        return p.clamp(0.0, 100.0) as f32;
    }
    if let Some(u) = get_val_any(obj, &["usedFraction", "used_fraction"]).and_then(parse_f64_val) {
        let pct = if u > 1.0 && u <= 100.0 {
            100.0 - u
        } else {
            (1.0 - u) * 100.0
        };
        return pct.clamp(0.0, 100.0) as f32;
    }
    if let Some(u) = get_val_any(
        obj,
        &[
            "usedPercentage",
            "used_percentage",
            "usedPercent",
            "used_percent",
        ],
    )
    .and_then(parse_f64_val)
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
        || lower.contains("hydrogen")
        || lower.contains("argon")
        || lower.contains("1p")
        || lower.contains("first_party")
        || lower.contains("first-party");
    let is_third_party = lower.contains("claude")
        || lower.contains("gpt")
        || lower.contains("openai")
        || lower.contains("anthropic")
        || lower.contains("opus")
        || lower.contains("sonnet")
        || lower.contains("haiku")
        || lower.contains("oss")
        || lower.contains("3p")
        || lower.contains("third_party")
        || lower.contains("third-party")
        || lower.contains("third");
    (is_gemini, is_third_party)
}

fn classify_is_weekly(bucket: &Value, text: &str, reset_ts: Option<i64>, now_utc: i64) -> bool {
    if let Some(mins) =
        get_val_any(bucket, &["windowMinutes", "window_minutes"]).and_then(parse_i64_val)
    {
        return mins > 360;
    }
    if let Some(secs) = get_val_any(
        bucket,
        &[
            "windowSeconds",
            "window_seconds",
            "durationSeconds",
            "duration_seconds",
        ],
    )
    .and_then(parse_i64_val)
    {
        return secs > 21_600;
    }
    let lower = text.to_lowercase();
    if lower.contains("weekly")
        || lower.contains("week")
        || lower.contains("7d")
        || lower.contains("168h")
        || lower.contains("p7d")
        || lower.contains("10080")
    {
        return true;
    }
    if lower.contains("5h")
        || lower.contains("five")
        || lower.contains("short")
        || lower.contains("session")
        || lower.contains("300m")
        || lower.contains("pt5h")
        || lower.contains("18000")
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
    let user_status = get_val_any(json, &["userStatus", "user_status"]).unwrap_or(json);
    let tier = get_val_any(user_status, &["userTier", "user_tier"])
        .and_then(|t| get_str_any(t, &["name"]).or_else(|| t.as_str()));
    let plan = get_val_any(user_status, &["planStatus", "plan_status"])
        .and_then(|p| get_val_any(p, &["planInfo", "plan_info"]))
        .and_then(|info| get_str_any(info, &["planName", "plan_name"]));
    tier.or(plan)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_uppercase())
}

fn get_group_array_in(obj: &Value) -> Option<&Vec<Value>> {
    GROUP_ARRAY_KEYS
        .iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_array))
        .filter(|arr| !arr.is_empty())
}

fn array_looks_like_groups_or_buckets(arr: &[Value]) -> bool {
    if arr.is_empty() {
        return false;
    }
    arr.iter().any(|item| {
        let Some(obj) = item.as_object() else {
            return false;
        };
        let has_buckets = BUCKET_ARRAY_KEYS.iter().any(|k| {
            obj.get(*k)
                .and_then(Value::as_array)
                .is_some_and(|b| !b.is_empty())
        });
        let looks_like_bucket = [
            "remainingFraction",
            "remaining_fraction",
            "remainingPercentage",
            "remaining_percentage",
            "quotaResetTimeStamp",
            "resetTime",
        ]
        .iter()
        .any(|k| obj.contains_key(*k));
        has_buckets || looks_like_bucket
    })
}

fn find_groups_array_recursive(val: &Value, depth: usize) -> Option<&Vec<Value>> {
    if depth > MAX_RECURSIVE_DEPTH {
        return None;
    }
    match val {
        Value::Object(map) => {
            for v in map.values() {
                if let Some(arr) = v.as_array() {
                    if array_looks_like_groups_or_buckets(arr) {
                        return Some(arr);
                    }
                }
            }
            for v in map.values() {
                if matches!(v, Value::Object(_) | Value::Array(_)) {
                    if let Some(found) = find_groups_array_recursive(v, depth + 1) {
                        return Some(found);
                    }
                }
            }
            None
        }
        Value::Array(arr) => {
            if array_looks_like_groups_or_buckets(arr) {
                return Some(arr);
            }
            for item in arr {
                if matches!(item, Value::Object(_) | Value::Array(_)) {
                    if let Some(found) = find_groups_array_recursive(item, depth + 1) {
                        return Some(found);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_summary_groups(json: &Value) -> Option<&Vec<Value>> {
    if let Some(resp) = json.get("response") {
        if let Some(groups) = get_group_array_in(resp) {
            return Some(groups);
        }
        for key in SUMMARY_CONTAINER_KEYS {
            if let Some(container) = resp.get(*key) {
                if let Some(groups) = get_group_array_in(container) {
                    return Some(groups);
                }
            }
        }
    }

    for key in SUMMARY_CONTAINER_KEYS {
        if let Some(container) = json.get(*key) {
            if let Some(groups) = get_group_array_in(container) {
                return Some(groups);
            }
        }
    }

    if let Some(us) = get_val_any(json, &["userStatus", "user_status"]) {
        for key in SUMMARY_CONTAINER_KEYS {
            if let Some(container) = us.get(*key) {
                if let Some(groups) = get_group_array_in(container) {
                    return Some(groups);
                }
            }
        }
        if let Some(groups) = get_group_array_in(us) {
            return Some(groups);
        }
    }

    if let Some(groups) = get_group_array_in(json) {
        return Some(groups);
    }

    find_groups_array_recursive(json, 0)
}

fn collect_secondary_group_meta(group: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(desc) = get_str_any(group, &["description"]) {
        parts.push(desc.to_string());
    }
    for key in ["models", "modelIds", "model_ids"] {
        if let Some(arr) = group.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    parts.push(s.to_string());
                } else if let Some(s) =
                    get_str_any(item, &["id", "model", "modelId", "model_id", "name"])
                {
                    parts.push(s.to_string());
                }
            }
        }
    }
    parts.join(" ")
}

fn bucket_meta_string(bucket: &Value) -> String {
    format!(
        "{} {} {} {} {} {} {}",
        get_str_any(bucket, &["window"]).unwrap_or(""),
        get_str_any(bucket, &["bucketId", "bucket_id", "id"]).unwrap_or(""),
        get_str_any(bucket, &["displayName", "display_name", "name", "title"]).unwrap_or(""),
        get_str_any(bucket, &["windowType", "window_type"]).unwrap_or(""),
        get_str_any(bucket, &["duration"]).unwrap_or(""),
        get_str_any(bucket, &["modelFamily", "model_family", "family"]).unwrap_or(""),
        get_str_any(bucket, &["description"]).unwrap_or(""),
    )
}

/// Parses authoritative `RetrieveUserQuotaSummary` JSON containing `groups[].buckets[]`
/// (supports `response.groups`, `quotaSummary.groups`, snake_case, and flat bucket arrays).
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
        let primary_group_meta = format!(
            "{} {} {} {} {} {} {}",
            get_str_any(group, &["displayName", "display_name"]).unwrap_or(""),
            get_str_any(group, &["groupId", "group_id"]).unwrap_or(""),
            get_str_any(group, &["id"]).unwrap_or(""),
            get_str_any(group, &["name"]).unwrap_or(""),
            get_str_any(group, &["title"]).unwrap_or(""),
            get_str_any(group, &["modelFamily", "model_family"]).unwrap_or(""),
            get_str_any(group, &["family"]).unwrap_or(""),
        );
        let (group_gemini, group_third_party) = classify_family(&primary_group_meta);
        let secondary_group_meta = if !group_gemini && !group_third_party {
            collect_secondary_group_meta(group)
        } else {
            String::new()
        };

        let nested_buckets = BUCKET_ARRAY_KEYS
            .iter()
            .find_map(|k| group.get(*k).and_then(Value::as_array));

        let bucket_refs: Vec<&Value> = match nested_buckets {
            Some(buckets) => buckets.iter().collect(),
            None => vec![group],
        };

        for bucket in bucket_refs {
            let b_meta = bucket_meta_string(bucket);
            let (is_gemini, is_third_party) = if group_gemini || group_third_party {
                (group_gemini, group_third_party)
            } else {
                let b_cls = classify_family(&b_meta);
                if b_cls.0 || b_cls.1 {
                    b_cls
                } else {
                    classify_family(&secondary_group_meta)
                }
            };
            if !is_gemini && !is_third_party {
                continue;
            }

            let reset_ts = extract_reset_timestamp(bucket, now_utc);
            let remaining_pct = parse_remaining_percent(bucket, reset_ts);
            let is_weekly = classify_is_weekly(bucket, &b_meta, reset_ts, now_utc);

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
        source_label: SOURCE_LABEL_AUTHORITATIVE.to_string(),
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

    let configs = get_val_any(json, &["userStatus", "user_status"])
        .and_then(|u| get_val_any(u, &["cascadeModelConfigData", "cascade_model_config_data"]))
        .and_then(|c| get_val_any(c, &["clientModelConfigs", "client_model_configs"]))
        .and_then(Value::as_array)
        .or_else(|| {
            get_val_any(json, &["clientModelConfigs", "client_model_configs"])
                .and_then(Value::as_array)
        })
        .ok_or_else(|| ProbeError::Other("响应缺少 clientModelConfigs 字段".to_string()))?;

    let mut g5: PoolSlot = None;
    let mut gw: PoolSlot = None;
    let mut c5: PoolSlot = None;
    let mut cw: PoolSlot = None;

    for cfg in configs {
        let model_or_alias = get_val_any(cfg, &["modelOrAlias", "model_or_alias"]);
        let ident = format!(
            "{} {} {} {} {} {} {}",
            get_str_any(cfg, &["label"]).unwrap_or(""),
            get_str_any(cfg, &["displayName", "display_name"]).unwrap_or(""),
            get_str_any(cfg, &["model"]).unwrap_or(""),
            get_str_any(cfg, &["modelId", "model_id"]).unwrap_or(""),
            get_str_any(cfg, &["tagTitle", "tag_title"]).unwrap_or(""),
            model_or_alias
                .and_then(|m| get_str_any(m, &["model"]))
                .unwrap_or(""),
            model_or_alias
                .and_then(|m| get_str_any(m, &["alias"]))
                .unwrap_or(""),
        );
        let (is_gemini, is_third_party) = classify_family(&ident);
        if !is_gemini && !is_third_party {
            continue;
        }

        if let Some(buckets) = BUCKET_ARRAY_KEYS
            .iter()
            .find_map(|k| cfg.get(*k).and_then(Value::as_array))
        {
            for bucket in buckets {
                let b_meta = bucket_meta_string(bucket);
                let reset_ts = extract_reset_timestamp(bucket, now_utc);
                let rem = parse_remaining_percent(bucket, reset_ts);
                let is_weekly = classify_is_weekly(bucket, &b_meta, reset_ts, now_utc);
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

        if let Some(qi) = get_val_any(cfg, &["quotaInfo", "quota_info"]) {
            let reset_ts = extract_reset_timestamp(qi, now_utc);
            let remaining_pct = parse_remaining_percent(qi, reset_ts);
            let is_weekly = classify_is_weekly(qi, &ident, reset_ts, now_utc);
            let slot = match (is_gemini, is_weekly) {
                (true, false) => &mut g5,
                (true, true) => &mut gw,
                (false, false) => &mut c5,
                (false, true) => &mut cw,
            };
            merge_slot(slot, remaining_pct, reset_ts);
        }

        if let Some(wqi) = get_val_any(cfg, &["weeklyQuotaInfo", "weekly_quota_info"]) {
            let reset_ts = extract_reset_timestamp(wqi, now_utc);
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
        source_label: SOURCE_LABEL_COMPAT.to_string(),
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::tempdir;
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
                let mut buf = [0u8; 8192];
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
        assert_eq!(snap.source_label, SOURCE_LABEL_AUTHORITATIVE);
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
        assert_eq!(g5.state, PoolLifecycleState::ActiveCountdown);
        assert_eq!(gw.remaining_percent, 96.0);
        assert_eq!(gw.state, PoolLifecycleState::ActiveCountdown);
        assert_eq!(c5.remaining_percent, 100.0);
        assert_eq!(c5.resets_at_utc, None);
        assert_eq!(c5.state, PoolLifecycleState::FullStandby);
        assert_eq!(cw.state, PoolLifecycleState::FullStandby);
        handle.abort();
    }

    #[tokio::test]
    async fn parses_response_wrapped_retrieve_user_quota_summary_matching_real_agy_ui() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:38:00Z")
            .unwrap()
            .timestamp();
        let summary_body = r#"{
            "response": {
                "groups": [
                    {
                        "displayName": "Gemini Models",
                        "buckets": [
                            {
                                "displayName": "Gemini Weekly",
                                "window": "WEEKLY",
                                "remainingFraction": 0.95,
                                "resetTime": "2026-12-29T12:29:00Z"
                            },
                            {
                                "displayName": "Gemini 5-Hour",
                                "window": "FIVE_HOUR",
                                "remainingFraction": 0.81,
                                "resetTime": "2026-12-29T05:42:00Z"
                            }
                        ]
                    },
                    {
                        "displayName": "Claude and GPT models",
                        "buckets": [
                            {
                                "displayName": "3p Weekly",
                                "window": "WEEKLY",
                                "remainingFraction": 0.99,
                                "resetTime": "2027-01-04T07:38:00Z"
                            },
                            {
                                "displayName": "3p 5-Hour",
                                "window": "FIVE_HOUR",
                                "remainingFraction": 1.0,
                                "resetTime": "1970-01-01T00:00:00Z"
                            }
                        ]
                    }
                ]
            }
        }"#
        .to_string();

        let (port, handle) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 200, summary_body),
            (
                "GetUserStatus".into(),
                200,
                r#"{"userStatus":{"userTier":{"name":"Google AI Ultra"}}}"#.into(),
            ),
        ])
        .await;
        let ep = AntigravityEndpoint {
            pid: 10001,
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
        assert_eq!(snap.source_label, SOURCE_LABEL_AUTHORITATIVE);
        assert_eq!(snap.plan_badge.as_deref(), Some("GOOGLE AI ULTRA"));
        assert_eq!(snap.pools[0].pool_id, "gemini_5h");
        assert_eq!(snap.pools[0].remaining_percent, 81.0);
        assert_eq!(snap.pools[0].state, PoolLifecycleState::ActiveCountdown);
        assert_eq!(snap.pools[1].pool_id, "gemini_weekly");
        assert_eq!(snap.pools[1].remaining_percent, 95.0);
        assert_eq!(snap.pools[1].state, PoolLifecycleState::ActiveCountdown);
        assert_eq!(snap.pools[2].pool_id, "claude_gpt_5h");
        assert_eq!(snap.pools[2].remaining_percent, 100.0);
        assert_eq!(snap.pools[2].resets_at_utc, None);
        assert_eq!(snap.pools[2].state, PoolLifecycleState::FullStandby);
        assert_eq!(snap.pools[3].pool_id, "claude_gpt_weekly");
        assert_eq!(snap.pools[3].remaining_percent, 99.0);
        assert_eq!(snap.pools[3].state, PoolLifecycleState::ActiveCountdown);
        handle.abort();
    }

    #[test]
    fn parses_quota_reset_timestamp_and_snake_case_fields() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:38:00Z")
            .unwrap()
            .timestamp();
        let json: Value = serde_json::from_str(
            r#"{
                "quota_summary": {
                    "groups": [
                        {
                            "display_name": "Gemini Models",
                            "quota_buckets": [
                                {
                                    "window_type": "QUOTA_WINDOW_WEEKLY",
                                    "remaining_fraction": 0.72,
                                    "quotaResetTimeStamp": { "seconds": "1798547340" }
                                },
                                {
                                    "window_type": "QUOTA_WINDOW_FIVE_HOUR",
                                    "remaining_fraction": "0.64",
                                    "reset_in_seconds": 7440
                                }
                            ]
                        },
                        {
                            "display_name": "Claude and GPT models",
                            "quota_buckets": [
                                {
                                    "window_type": "QUOTA_WINDOW_WEEKLY",
                                    "remaining_fraction": 0.91,
                                    "reset_time": "2027-01-04T07:38:00Z"
                                }
                            ]
                        }
                    ]
                }
            }"#,
        )
        .unwrap();

        let snap = parse_quota_summary_response(&json, now_utc).unwrap();
        assert_eq!(snap.source_label, SOURCE_LABEL_AUTHORITATIVE);
        assert_eq!(snap.pools[0].remaining_percent, 64.0);
        assert_eq!(snap.pools[0].resets_at_utc, Some(now_utc + 7440));
        assert_eq!(snap.pools[0].state, PoolLifecycleState::ActiveCountdown);
        assert_eq!(snap.pools[1].remaining_percent, 72.0);
        assert_eq!(snap.pools[1].resets_at_utc, Some(1_798_547_340));
        assert_eq!(snap.pools[3].remaining_percent, 91.0);
        assert_eq!(snap.pools[3].state, PoolLifecycleState::ActiveCountdown);
    }

    #[tokio::test]
    async fn prefers_authoritative_summary_candidate_over_fallback_only_candidate() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:38:00Z")
            .unwrap()
            .timestamp();
        let fallback_status = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {"label": "Gemini Flash", "quotaInfo": {"remainingFraction": 1.0}},
                        {"label": "Claude Sonnet", "quotaInfo": {"remainingFraction": 1.0}}
                    ]
                }
            }
        }"#
        .to_string();
        let authoritative_summary = r#"{
            "response": {
                "groups": [
                    {
                        "displayName": "Gemini Models",
                        "buckets": [
                            {"window": "WEEKLY", "remainingFraction": 0.95, "resetTime": "2026-12-29T12:29:00Z"},
                            {"window": "FIVE_HOUR", "remainingFraction": 0.81, "resetTime": "2026-12-29T05:42:00Z"}
                        ]
                    }
                ]
            }
        }"#
        .to_string();

        let (port1, h1) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 404, "{}".into()),
            ("GetUserStatus".into(), 200, fallback_status),
        ])
        .await;

        let hits2 = Arc::new(AtomicUsize::new(0));
        let hits2_bg = Arc::clone(&hits2);
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let h2 = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener2.accept().await else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let (status, body) = if first_line.contains("RetrieveUserQuotaSummary") {
                    hits2_bg.fetch_add(1, Ordering::SeqCst);
                    (200, authoritative_summary.as_str())
                } else {
                    (
                        200,
                        r#"{"userStatus":{"userTier":{"name":"Google AI Ultra"}}}"#,
                    )
                };
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let ep1 = AntigravityEndpoint {
            pid: 1111,
            port: port1,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("mock1".into()),
        };
        let ep2 = AntigravityEndpoint {
            pid: 2222,
            port: port2,
            use_tls: false,
            host_kind: PreferredHost::Ide,
            csrf_token: Zeroizing::new("mock2".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep1, ep2])),
        );

        let snap1 = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap1.source_label, SOURCE_LABEL_AUTHORITATIVE);
        assert_eq!(snap1.pools[0].remaining_percent, 81.0);
        assert_eq!(snap1.pools[1].remaining_percent, 95.0);
        assert_eq!(hits2.load(Ordering::SeqCst), 1);

        // Second probe should hit cached ep2 directly.
        let snap2 = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap2.pools[0].remaining_percent, 81.0);
        assert_eq!(hits2.load(Ordering::SeqCst), 2);

        h1.abort();
        h2.abort();
    }

    #[tokio::test]
    async fn retries_retrieve_quota_summary_with_metadata_body_when_empty_body_fails() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:38:00Z")
            .unwrap()
            .timestamp();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    continue;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let body_part = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let (status, resp_body) = if first_line.contains("RetrieveUserQuotaSummary") {
                    if body_part.contains("metadata") {
                        (
                            200,
                            r#"{"response":{"groups":[{"displayName":"Gemini Models","buckets":[{"window":"FIVE_HOUR","remainingFraction":0.81,"resetTime":"2026-12-29T05:42:00Z"}]}]}}"#,
                        )
                    } else {
                        (400, r#"{"error":"metadata required"}"#)
                    }
                } else {
                    (200, r#"{"userStatus":{"userTier":{"name":"Pro"}}}"#)
                };
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let ep = AntigravityEndpoint {
            pid: 3333,
            port,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("mock-csrf".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep])),
        );
        let snap = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap.source_label, SOURCE_LABEL_AUTHORITATIVE);
        assert_eq!(snap.pools[0].remaining_percent, 81.0);
        handle.abort();
    }

    #[tokio::test]
    async fn writes_zero_pii_structural_diag_log() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:38:00Z")
            .unwrap()
            .timestamp();
        let summary_body = r#"{
            "email": "private-user@example.com",
            "token": "super-secret-oauth-999",
            "response": {
                "groups": [
                    {
                        "displayName": "Gemini Models",
                        "buckets": [
                            {
                                "window": "FIVE_HOUR",
                                "remainingFraction": 0.81,
                                "resetTime": "2026-12-29T05:42:00Z"
                            }
                        ]
                    }
                ]
            }
        }"#
        .to_string();

        let (port, handle) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 200, summary_body),
            (
                "GetUserStatus".into(),
                200,
                r#"{"userStatus":{"email":"private-user@example.com"}}"#.into(),
            ),
        ])
        .await;
        let dir = tempdir().unwrap();
        let diag_path = dir.path().join("antigravity-diag.json");
        let ep = AntigravityEndpoint {
            pid: 4444,
            port,
            use_tls: false,
            host_kind: PreferredHost::DesktopApp,
            csrf_token: Zeroizing::new("csrf-secret-xyz".into()),
        };
        let provider = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![ep])),
        )
        .with_diag_log_path(diag_path.clone());

        let snap = provider.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap.pools[0].remaining_percent, 81.0);

        let raw = std::fs::read_to_string(&diag_path).unwrap();
        assert!(!raw.contains("private-user@example.com"));
        assert!(!raw.contains("super-secret-oauth-999"));
        assert!(!raw.contains("csrf-secret-xyz"));
        assert!(!raw.contains(&port.to_string()));
        let parsed: Value = serde_json::from_str(&raw).unwrap();
        let schema = &parsed["candidates"][0]["summary_schema"];
        assert_eq!(schema["email"], "<str>");
        assert_eq!(schema["token"], "<str>");
        assert!(schema["response"]["groups"].is_array());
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
        assert_eq!(snap.source_label, SOURCE_LABEL_COMPAT);
        assert_eq!(snap.pools[0].remaining_percent, 82.0);
        assert_eq!(snap.pools[1].remaining_percent, 96.0);
        assert_eq!(snap.pools[2].state, PoolLifecycleState::FullStandby);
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
        assert_eq!(snap.source_label, SOURCE_LABEL_COMPAT);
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

    #[test]
    fn discovers_endpoints_from_daemon_json_files_newest_first() {
        let dir = tempdir().unwrap();
        let older_path = dir.path().join("hub_1000.json");
        let newer_path = dir.path().join("hub_2000.json");
        let invalid_path = dir.path().join("bad_addr.json");

        std::fs::write(
            &older_path,
            r#"{"pid":101,"httpPort":41001,"csrfToken":"tok-old"}"#,
        )
        .unwrap();
        // Ensure newer file has a strictly later mtime even on coarse filesystems.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(
            &newer_path,
            r#"{"pid":202,"httpsPort":42002,"httpPort":42001,"csrfToken":"tok-new"}"#,
        )
        .unwrap();
        std::fs::write(
            &invalid_path,
            r#"{"pid":303,"address":"192.168.1.9:5000","csrfToken":"tok-nonlocal"}"#,
        )
        .unwrap();

        let eps = discover_from_daemon_dir(dir.path());
        assert_eq!(eps.len(), 3);
        assert_eq!(eps[0].pid, 202);
        assert_eq!(eps[0].port, 42002);
        assert!(eps[0].use_tls);
        assert_eq!(eps[0].host_kind, PreferredHost::DesktopApp);
        assert_eq!(eps[0].csrf_token.as_str(), "tok-new");

        assert_eq!(eps[1].port, 42001);
        assert!(!eps[1].use_tls);

        assert_eq!(eps[2].pid, 101);
        assert_eq!(eps[2].port, 41001);
        assert!(!eps[2].use_tls);
        assert_eq!(eps[2].csrf_token.as_str(), "tok-old");
    }

    #[test]
    fn extract_cmdline_ports_excludes_extension_server_port() {
        let cmdline = "language_server_windows_x64.exe --https_server_port=51001 --extension_server_port 51002 --port=51003 --csrf_token=abc";
        let netstat = [51001, 51002, 51004];
        let ports = extract_cmdline_ports(cmdline, &netstat);
        assert_eq!(ports, vec![(0, 51001), (1, 51003), (1, 51004)]);
    }

    #[tokio::test]
    async fn multi_candidate_ignores_403_on_auxiliary_port_when_working_candidate_exists() {
        let now_utc = DateTime::parse_from_rfc3339("2026-12-29T03:38:00Z")
            .unwrap()
            .timestamp();
        let fallback_status = r#"{
            "userStatus": {
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {"label": "Gemini Flash", "quotaInfo": {"remainingFraction": 1.0}},
                        {"label": "Claude Sonnet", "quotaInfo": {"remainingFraction": 1.0}}
                    ]
                }
            }
        }"#
        .to_string();
        let authoritative_summary = r#"{
            "response": {
                "groups": [
                    {
                        "displayName": "Gemini Models",
                        "buckets": [
                            {"window": "WEEKLY", "remainingFraction": 0.95, "resetTime": "2026-12-29T12:29:00Z"},
                            {"window": "FIVE_HOUR", "remainingFraction": 0.81, "resetTime": "2026-12-29T05:42:00Z"}
                        ]
                    }
                ]
            }
        }"#
        .to_string();

        let (p_fallback, h_fallback) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 404, "{}".into()),
            ("GetUserStatus".into(), 200, fallback_status),
        ])
        .await;
        let (p_forbidden, h_forbidden) = spawn_mock_router(vec![
            ("RetrieveUserQuotaSummary".into(), 403, "{}".into()),
            ("GetUserStatus".into(), 403, "{}".into()),
        ])
        .await;
        let (p_auth, h_auth) = spawn_mock_router(vec![
            (
                "RetrieveUserQuotaSummary".into(),
                200,
                authoritative_summary,
            ),
            (
                "GetUserStatus".into(),
                200,
                r#"{"userStatus":{"userTier":{"name":"Google AI Ultra"}}}"#.into(),
            ),
        ])
        .await;

        let make_ep = |pid, port, host_kind| AntigravityEndpoint {
            pid,
            port,
            use_tls: false,
            host_kind,
            csrf_token: Zeroizing::new("mock-tok".into()),
        };

        // Subcase A: fallback (200) -> auxiliary port (403) -> authoritative (200)
        let provider_a = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![
                make_ep(1, p_fallback, PreferredHost::Ide),
                make_ep(2, p_forbidden, PreferredHost::Ide),
                make_ep(3, p_auth, PreferredHost::DesktopApp),
            ])),
        );
        let snap_a = provider_a.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap_a.source_label, SOURCE_LABEL_AUTHORITATIVE);
        assert_eq!(snap_a.pools[0].remaining_percent, 81.0);
        assert_eq!(snap_a.pools[1].remaining_percent, 95.0);

        // Subcase B: fallback (200) -> auxiliary port (403) -> no authoritative endpoint
        let provider_b = AntigravityProvider::new(
            true,
            true,
            PreferredHost::Auto,
            Arc::new(StaticDiscoverer(vec![
                make_ep(1, p_fallback, PreferredHost::Ide),
                make_ep(2, p_forbidden, PreferredHost::Ide),
            ])),
        );
        let snap_b = provider_b.probe(&ProbeContext { now_utc }).await.unwrap();
        assert_eq!(snap_b.source_label, SOURCE_LABEL_COMPAT);

        h_fallback.abort();
        h_forbidden.abort();
        h_auth.abort();
    }
}
