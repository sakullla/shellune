//! HTTP transport setup on `ureq 3.5.2` (rustls + platform-verifier + socks-proxy)
//! and non-loopback `http://` risk guard enforcement (R5).

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use shellune_core::{
    AiProtocol, AiProviderConfig, AiProviderProblem, SecretString, check_ai_base_url,
    is_ai_loopback_host,
};
use ureq::http;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport,
};

use crate::error::{AiError, redact_secret};

/// Default TCP + TLS connect timeout.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Default timeout waiting for the response status line and headers.
pub const DEFAULT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);

/// Default idle timeout between consecutive bytes/chunks of a streaming response.
pub const DEFAULT_IDLE_READ_TIMEOUT: Duration = Duration::from_secs(120);

/// Default connect, response header, and read timeout used by
/// [`crate::AiClient::test_connection`].
pub const DEFAULT_TEST_CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum socket read slice before re-checking the cancellation flag.
///
/// On Windows, `TcpStream::shutdown(Shutdown::Both)` does not reliably wake a
/// thread already blocked in `recv()` when the peer stays silent. Slicing each
/// transport read ensures in-flight header and streaming reads observe
/// cancellation promptly on every platform without shortening the real timeout.
const CANCEL_READ_SLICE: Duration = Duration::from_millis(50);

/// Anthropic Messages API version header value.
pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";

/// Timeouts applied to each streaming LLM HTTP request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiTimeouts {
    /// Maximum time to establish TCP + TLS connection.
    pub connect: Duration,
    /// Maximum time to wait for response headers after sending the request.
    pub response_headers: Duration,
    /// Maximum idle time waiting for the next chunk while streaming.
    pub idle_read: Duration,
}

impl Default for AiTimeouts {
    fn default() -> Self {
        Self {
            connect: DEFAULT_CONNECT_TIMEOUT,
            response_headers: DEFAULT_RESPONSE_TIMEOUT,
            idle_read: DEFAULT_IDLE_READ_TIMEOUT,
        }
    }
}

/// Validates `provider` (including the non-loopback `http://` risk guard) and
/// resolves the full chat/messages endpoint URL for its protocol.
///
/// # Errors
///
/// Returns [`AiError::InsecureHttpNotConfirmed`] when `provider` targets a
/// non-loopback `http://` host without explicit confirmation, or
/// [`AiError::InvalidConfig`] on any other configuration defect.
pub fn resolve_endpoint_url(provider: &AiProviderConfig) -> Result<String, AiError> {
    provider.validate().map_err(|problem| match problem {
        AiProviderProblem::InsecureHttpNotConfirmed { host } => {
            AiError::InsecureHttpNotConfirmed { host }
        }
        other => AiError::InvalidConfig {
            reason: other.to_string(),
        },
    })?;

    let base = provider.base_url().trim().trim_end_matches('/');
    let url = match provider.protocol() {
        AiProtocol::OpenAiCompatible => {
            if base.ends_with("/chat/completions") {
                base.to_owned()
            } else {
                format!("{base}/chat/completions")
            }
        }
        AiProtocol::OpenAiResponses => {
            if base.ends_with("/responses") {
                base.to_owned()
            } else {
                format!("{base}/responses")
            }
        }
        AiProtocol::Anthropic => {
            if base.ends_with("/messages") {
                base.to_owned()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/v1/messages")
            }
        }
    };
    Ok(url)
}

/// Validates `base_url` (including the non-loopback `http://` risk guard) and
/// resolves the models listing endpoint URL (`GET .../models`) for `protocol`.
///
/// Unlike [`resolve_endpoint_url`], this does not require a model id to be filled
/// in yet, so the settings form can discover models before selecting one.
///
/// # Errors
///
/// Returns [`AiError::InsecureHttpNotConfirmed`] when `base_url` targets a
/// non-loopback `http://` host without explicit confirmation, or
/// [`AiError::InvalidConfig`] when `base_url` is malformed.
pub fn resolve_models_url(
    protocol: AiProtocol,
    base_url: &str,
    allow_insecure_http: bool,
) -> Result<String, AiError> {
    check_ai_base_url(base_url, allow_insecure_http).map_err(|problem| match problem {
        AiProviderProblem::InsecureHttpNotConfirmed { host } => {
            AiError::InsecureHttpNotConfirmed { host }
        }
        other => AiError::InvalidConfig {
            reason: other.to_string(),
        },
    })?;
    let mut base = base_url.trim().trim_end_matches('/');
    for suffix in ["/chat/completions", "/responses", "/messages", "/models"] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            base = stripped.trim_end_matches('/');
            break;
        }
    }
    let url = match protocol {
        AiProtocol::OpenAiCompatible | AiProtocol::OpenAiResponses => format!("{base}/models"),
        AiProtocol::Anthropic => {
            if base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1/models")
            }
        }
    };
    Ok(url)
}

fn shared_tls_config() -> ureq::tls::TlsConfig {
    static TLS: OnceLock<ureq::tls::TlsConfig> = OnceLock::new();
    TLS.get_or_init(|| {
        ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build()
    })
    .clone()
}

/// Builds a per-request `ureq::Agent` configured with a cached rustls + system
/// certificate verifier, environment proxy (bypassing loopback and `NO_PROXY`),
/// zero redirects (to avoid leaking API keys or downgrading HTTPS to HTTP),
/// and streaming-friendly per-read idle timeouts.
pub(crate) fn agent_for(
    url: &str,
    timeouts: AiTimeouts,
    cancel: Arc<AtomicBool>,
) -> Result<ureq::Agent, AiError> {
    let uri: http::Uri = url.parse().map_err(|_| AiError::InvalidConfig {
        reason: format!("\"{url}\" is not a valid address"),
    })?;
    match uri.scheme_str() {
        Some("http" | "https") if uri.host().is_some_and(|host| !host.is_empty()) => {}
        _ => {
            return Err(AiError::InvalidConfig {
                reason: format!("\"{url}\" is not an http:// or https:// address"),
            });
        }
    }

    let proxy = proxy_for(url, &|name| std::env::var(name).ok())
        .map(|proxy_url| {
            ureq::Proxy::new(&proxy_url).map_err(|error| AiError::Network {
                reason: format!("the proxy from the environment is not usable: {error}"),
            })
        })
        .transpose()?;

    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(proxy)
        .user_agent(format!("Shellune/{}", env!("CARGO_PKG_VERSION")))
        .tls_config(shared_tls_config())
        .timeout_connect(Some(timeouts.connect))
        .timeout_recv_response(Some(timeouts.response_headers))
        .timeout_recv_body(None)
        .timeout_per_read(Some(timeouts.idle_read))
        .timeout_per_write(Some(timeouts.idle_read))
        .build();

    let agent = ureq::Agent::with_parts(
        config,
        CancellableConnector::new(cancel),
        DefaultResolver::default(),
    );

    Ok(agent)
}

fn cancelled_io_error() -> ureq::Error {
    ureq::Error::Io(io::Error::new(
        io::ErrorKind::Interrupted,
        "request cancelled",
    ))
}

#[derive(Debug)]
struct CancellableConnector {
    inner: DefaultConnector,
    cancel: Arc<AtomicBool>,
}

impl CancellableConnector {
    fn new(cancel: Arc<AtomicBool>) -> Self {
        Self {
            inner: DefaultConnector::new(),
            cancel,
        }
    }
}

impl Connector<()> for CancellableConnector {
    type Out = CancellableTransport;

    fn connect(
        &self,
        details: &ConnectionDetails,
        chained: Option<()>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(cancelled_io_error());
        }
        let Some(inner) = self.inner.connect(details, chained)? else {
            return Ok(None);
        };
        Ok(Some(CancellableTransport {
            inner,
            cancel: Arc::clone(&self.cancel),
        }))
    }
}

#[derive(Debug)]
struct CancellableTransport {
    inner: Box<dyn Transport>,
    cancel: Arc<AtomicBool>,
}

impl Transport for CancellableTransport {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(cancelled_io_error());
        }
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let effective = timeout.for_read();
        if effective.after.is_zero() {
            return Err(ureq::Error::Timeout(effective.reason));
        }

        let total_budget = if effective.after.is_not_happening() {
            None
        } else {
            Some(*effective.after)
        };
        let started = Instant::now();

        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(cancelled_io_error());
            }

            let slice = match total_budget {
                Some(budget) => {
                    let remaining = budget.saturating_sub(started.elapsed());
                    if remaining.is_zero() {
                        return Err(ureq::Error::Timeout(effective.reason));
                    }
                    remaining.min(CANCEL_READ_SLICE)
                }
                None => CANCEL_READ_SLICE,
            };

            let slice_timeout = NextTimeout {
                after: slice.into(),
                reason: effective.reason,
                per_read: Some(slice.into()),
                per_write: timeout.per_write,
            };

            match self.inner.await_input(slice_timeout) {
                Ok(progress) => return Ok(progress),
                Err(ureq::Error::Timeout(_)) => {
                    if self.cancel.load(Ordering::Acquire) {
                        return Err(cancelled_io_error());
                    }
                    if let Some(budget) = total_budget
                        && started.elapsed() >= budget
                    {
                        return Err(ureq::Error::Timeout(effective.reason));
                    }
                }
                Err(ureq::Error::Io(ref err))
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    if self.cancel.load(Ordering::Acquire) {
                        return Err(cancelled_io_error());
                    }
                    if let Some(budget) = total_budget
                        && started.elapsed() >= budget
                    {
                        return Err(ureq::Error::Timeout(effective.reason));
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn is_open(&mut self) -> bool {
        !self.cancel.load(Ordering::Acquire) && self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// Classifies a `ureq::Error` into a secret-safe [`AiError`].
pub(crate) fn classify_transport_error(
    error: ureq::Error,
    api_key: Option<&SecretString>,
) -> AiError {
    match error {
        ureq::Error::Timeout(_) => AiError::Timeout,
        ureq::Error::HostNotFound => AiError::Network {
            reason: "the server host name could not be resolved".to_owned(),
        },
        ureq::Error::BadUri(reason) => AiError::InvalidConfig {
            reason: redact_secret(&reason, api_key),
        },
        ureq::Error::InvalidProxyUrl => AiError::Network {
            reason: "the proxy from the environment is not a valid address".to_owned(),
        },
        other => AiError::Network {
            reason: redact_secret(&other.to_string(), api_key),
        },
    }
}

/// Resolves the proxy for `url` from environment variables (`HTTPS_PROXY` /
/// `HTTP_PROXY` / `ALL_PROXY`, upper or lower case), bypassing loopback hosts
/// and any host matched by `NO_PROXY`.
pub(crate) fn proxy_for(url: &str, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let lookup = |names: &[&str]| {
        names
            .iter()
            .filter_map(|name| env(name))
            .map(|value| value.trim().to_owned())
            .find(|value| !value.is_empty())
    };
    let uri: http::Uri = url.parse().ok()?;
    let host = uri.host()?.trim_start_matches('[').trim_end_matches(']');
    if is_ai_loopback_host(host) {
        return None;
    }
    if let Some(no_proxy) = lookup(&["NO_PROXY", "no_proxy"])
        && bypasses(&no_proxy, host)
    {
        return None;
    }
    let scheme_names: &[&str] = if uri.scheme_str() == Some("https") {
        &["HTTPS_PROXY", "https_proxy"]
    } else {
        &["HTTP_PROXY", "http_proxy"]
    };
    lookup(scheme_names).or_else(|| lookup(&["ALL_PROXY", "all_proxy"]))
}

fn bypasses(no_proxy: &str, host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    no_proxy
        .split([',', ' '])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            if entry == "*" {
                return true;
            }
            let entry = entry.to_ascii_lowercase();
            let entry = entry
                .rsplit_once(':')
                .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
                .map_or(entry.as_str(), |(name, _)| name);
            let domain = entry.trim_start_matches('.');
            host == domain || host.ends_with(&format!(".{domain}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn resolve_endpoint_urls_for_openai_and_anthropic() {
        let openai = AiProviderConfig::new(
            "OpenAI",
            AiProtocol::OpenAiCompatible,
            "https://api.openai.com/v1/",
            "gpt-4.1",
            false,
            true,
        )
        .expect("valid");
        assert_eq!(
            resolve_endpoint_url(&openai).expect("ok"),
            "https://api.openai.com/v1/chat/completions"
        );

        let openai_full = AiProviderConfig::new(
            "Custom",
            AiProtocol::OpenAiCompatible,
            "http://127.0.0.1:8080/chat/completions",
            "local-llm",
            false,
            false,
        )
        .expect("valid");
        assert_eq!(
            resolve_endpoint_url(&openai_full).expect("ok"),
            "http://127.0.0.1:8080/chat/completions"
        );

        let responses = AiProviderConfig::new(
            "OpenAI Responses",
            AiProtocol::OpenAiResponses,
            "https://api.openai.com/v1/",
            "gpt-4.1",
            false,
            true,
        )
        .expect("valid");
        assert_eq!(
            resolve_endpoint_url(&responses).expect("ok"),
            "https://api.openai.com/v1/responses"
        );

        let responses_full = AiProviderConfig::new(
            "OpenAI Responses Full",
            AiProtocol::OpenAiResponses,
            "https://api.openai.com/v1/responses",
            "gpt-4.1",
            false,
            true,
        )
        .expect("valid");
        assert_eq!(
            resolve_endpoint_url(&responses_full).expect("ok"),
            "https://api.openai.com/v1/responses"
        );

        let anthropic_root = AiProviderConfig::new(
            "Anthropic",
            AiProtocol::Anthropic,
            "https://api.anthropic.com",
            "claude-sonnet-4-20250514",
            false,
            true,
        )
        .expect("valid");
        assert_eq!(
            resolve_endpoint_url(&anthropic_root).expect("ok"),
            "https://api.anthropic.com/v1/messages"
        );

        let anthropic_v1 = AiProviderConfig::new(
            "Anthropic v1",
            AiProtocol::Anthropic,
            "https://api.anthropic.com/v1",
            "claude-sonnet-4-20250514",
            false,
            true,
        )
        .expect("valid");
        assert_eq!(
            resolve_endpoint_url(&anthropic_v1).expect("ok"),
            "https://api.anthropic.com/v1/messages"
        );
    }

    #[test]
    fn unconfirmed_non_loopback_http_provider_is_rejected_at_client_boundary() {
        // Simulate a tampered config deserialized directly from disk/JSON.
        let raw = r#"{
            "id": "6f1e6f4e-2a2b-4f4c-9e79-6c3a5b4f4d1e",
            "name": "LAN Gateway",
            "protocol": "openai_compatible",
            "base_url": "http://192.168.1.50:8080/v1",
            "model": "llama3",
            "allow_insecure_http": false
        }"#;
        let provider: AiProviderConfig = serde_json::from_str(raw).expect("decodes");
        assert_eq!(
            resolve_endpoint_url(&provider),
            Err(AiError::InsecureHttpNotConfirmed {
                host: "192.168.1.50".to_owned()
            })
        );
    }

    #[test]
    fn proxy_resolution_respects_loopback_and_no_proxy() {
        let env = env_of(&[
            ("HTTPS_PROXY", "http://secure:3128"),
            ("ALL_PROXY", "socks5://proxy:1080"),
        ]);
        assert_eq!(
            proxy_for("https://api.openai.com/v1/chat/completions", &env).as_deref(),
            Some("http://secure:3128")
        );
        assert_eq!(
            proxy_for("http://127.0.0.1:11434/v1/chat/completions", &env),
            None
        );
        assert_eq!(
            proxy_for("http://localhost:11434/v1/chat/completions", &env),
            None
        );
        assert_eq!(
            proxy_for("http://[::1]:11434/v1/chat/completions", &env),
            None
        );
        let no_proxy = env_of(&[
            ("HTTPS_PROXY", "http://secure:3128"),
            ("NO_PROXY", ".internal.corp,localhost"),
        ]);
        assert_eq!(
            proxy_for("https://llm.internal.corp/v1/chat/completions", &no_proxy),
            None
        );
    }

    #[derive(Debug)]
    struct SilentTimeoutTransport {
        buffers: ureq::unversioned::transport::LazyBuffers,
    }

    impl SilentTimeoutTransport {
        fn new() -> Self {
            Self {
                buffers: ureq::unversioned::transport::LazyBuffers::new(64, 64),
            }
        }
    }

    impl Transport for SilentTimeoutTransport {
        fn buffers(&mut self) -> &mut dyn Buffers {
            &mut self.buffers
        }

        fn transmit_output(
            &mut self,
            _amount: usize,
            _timeout: NextTimeout,
        ) -> Result<(), ureq::Error> {
            Ok(())
        }

        fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
            let effective = timeout.for_read();
            if let Some(wait) = effective.not_zero() {
                std::thread::sleep(*wait);
            }
            Err(ureq::Error::Timeout(effective.reason))
        }

        fn is_open(&mut self) -> bool {
            true
        }
    }

    #[test]
    fn cancellable_transport_aborts_stalled_read_without_socket_shutdown() {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(40));
            cancel_bg.store(true, Ordering::SeqCst);
        });

        let mut transport = CancellableTransport {
            inner: Box::new(SilentTimeoutTransport::new()),
            cancel,
        };
        let started = Instant::now();
        let err = transport
            .await_input(NextTimeout {
                after: Duration::from_secs(30).into(),
                reason: ureq::Timeout::RecvResponse,
                per_read: Some(Duration::from_secs(30).into()),
                per_write: None,
            })
            .expect_err("cancelled");
        stopper.join().expect("join");

        assert!(
            matches!(err, ureq::Error::Io(ref io_err) if io_err.kind() == io::ErrorKind::Interrupted),
            "expected Interrupted error, got {err:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "sliced cancel took too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn cancellable_transport_preserves_timeout_reason_when_not_cancelled() {
        let mut transport = CancellableTransport {
            inner: Box::new(SilentTimeoutTransport::new()),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let started = Instant::now();
        let err = transport
            .await_input(NextTimeout {
                after: Duration::from_millis(120).into(),
                reason: ureq::Timeout::RecvResponse,
                per_read: Some(Duration::from_secs(30).into()),
                per_write: None,
            })
            .expect_err("timed out");

        assert!(
            matches!(err, ureq::Error::Timeout(ureq::Timeout::RecvResponse)),
            "expected RecvResponse timeout, got {err:?}"
        );
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
