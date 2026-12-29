pub mod antigravity;
pub mod codex;
pub mod cursor;

pub use antigravity::{
    parse_antigravity_response, parse_quota_summary_response, AntigravityEndpoint,
    AntigravityEndpointDiscoverer, AntigravityProvider, SystemAntigravityDiscoverer,
};
pub use codex::{
    parse_codex_rate_limits, parse_codex_session_tail, CodexAnchorExecutor, CodexProvider,
};
pub use cursor::CursorProvider;

use async_trait::async_trait;
use quota_core::{ProviderId, ProviderSnapshot};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

pub const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub supports_auto_anchor: bool,
    pub supports_local_log_replay: bool,
    pub supports_loopback_ipc: bool,
}

#[derive(Debug, Clone)]
pub struct ProbeContext {
    pub now_utc: i64,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProbeError {
    #[error("Provider probe disabled by user configuration")]
    Disabled,
    #[error("Client is offline or not running: {0}")]
    ClientOffline(String),
    #[error("Authentication expired (401/403)")]
    AuthExpired,
    #[error("Rate limited by endpoint")]
    RateLimited,
    #[error("Probe timed out")]
    Timeout,
    #[error("Probe failed: {0}")]
    Other(String),
}

impl ProbeError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::ClientOffline(_) => "client_offline",
            Self::AuthExpired => "auth_expired",
            Self::RateLimited => "rate_limited",
            Self::Timeout => "timeout",
            Self::Other(_) => "other",
        }
    }
}

#[async_trait]
pub trait QuotaProvider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn display_name(&self) -> &'static str;
    fn capabilities(&self) -> ProviderCapabilities;
    async fn probe(&self, ctx: &ProbeContext) -> Result<ProviderSnapshot, ProbeError>;
}

/// Plugin registry managing isolated per-provider probes with strict per-source timeouts.
#[derive(Default)]
pub struct ProviderRegistry {
    providers: Vec<Arc<dyn QuotaProvider>>,
}

impl ProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, provider: Arc<dyn QuotaProvider>) {
        self.providers.push(provider);
    }

    pub fn providers(&self) -> &[Arc<dyn QuotaProvider>] {
        &self.providers
    }

    pub async fn probe_all(
        &self,
        now_utc: i64,
        timeout: Duration,
    ) -> HashMap<ProviderId, Result<ProviderSnapshot, ProbeError>> {
        let mut handles = Vec::with_capacity(self.providers.len());
        for provider in &self.providers {
            let p = Arc::clone(provider);
            let ctx = ProbeContext { now_utc };
            handles.push(tokio::spawn(async move {
                let id = p.id();
                let res = match tokio::time::timeout(timeout, p.probe(&ctx)).await {
                    Ok(inner) => inner,
                    Err(_) => Err(ProbeError::Timeout),
                };
                (id, res)
            }));
        }

        let mut results = HashMap::with_capacity(handles.len());
        for handle in handles {
            if let Ok((id, res)) = handle.await {
                results.insert(id, res);
            }
        }
        results
    }
}
