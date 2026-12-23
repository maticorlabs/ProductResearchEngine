//! HTTP fetching with per-domain rate limiting and exponential-backoff retry,
//! built as a tower stack: `Retry → Buffer → RateLimit → HttpService`.
//!
//! `RateLimit` sits inside `Retry`, so retries are rate-limited too. `Buffer`
//! makes the stack cloneable, which `Retry` needs. Every domain gets its own
//! stack; all stacks share one `reqwest::Client` for connection pooling.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, RETRY_AFTER};
use tower::buffer::Buffer;
use tower::limit::RateLimit;
use tower::limit::rate::Rate;
use tower::retry::{Policy, Retry};
use tower::{BoxError, Service, ServiceExt};
use tracing::{Instrument, debug, info_span, warn};

#[derive(Debug, Clone)]
pub struct FetchConfig {
    /// Requests per second per domain, evenly spaced.
    pub requests_per_second: f64,
    /// Retries after the first attempt.
    pub max_retries: u32,
    /// First backoff delay; doubles each retry.
    pub base_delay: Duration,
    pub max_delay: Duration,
    /// Upper bound on a server-supplied `Retry-After`.
    pub max_retry_after: Duration,
    pub timeout: Duration,
    pub user_agent: String,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            requests_per_second: 1.0,
            max_retries: 4,
            base_delay: Duration::from_millis(500),
            max_delay: Duration::from_secs(30),
            max_retry_after: Duration::from_secs(60),
            timeout: Duration::from_secs(30),
            user_agent: concat!("research-engine/", env!("CARGO_PKG_VERSION")).to_owned(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub url: Url,
    /// 1-based attempt number, for logs.
    pub attempt: u32,
}

#[derive(Debug, Clone)]
pub struct FetchResponse {
    pub url: Url,
    pub status: u16,
    pub content_type: Option<String>,
    pub body: String,
}

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("HTTP {code} from {url}")]
    Status {
        url: String,
        code: u16,
        retry_after: Option<Duration>,
    },
    #[error("request to {url} failed")]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("invalid url {url:?}")]
    InvalidUrl { url: String },
    #[error(transparent)]
    Middleware(BoxError),
}

impl FetchError {
    /// Transient failures worth retrying: timeouts, connection and body-read
    /// errors, 429 and 5xx. Other 4xx responses will not change on retry.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Status { code, .. } => *code == 429 || (500..600).contains(code),
            Self::Transport { source, .. } => {
                source.is_timeout() || source.is_connect() || source.is_body()
            }
            Self::InvalidUrl { .. } | Self::Middleware(_) => false,
        }
    }

    fn from_box(err: BoxError) -> Self {
        match err.downcast::<FetchError>() {
            Ok(fetch) => *fetch,
            Err(other) => Self::Middleware(other),
        }
    }
}

/// Innermost service: one HTTP GET, no retries, no rate limiting.
#[derive(Clone)]
pub struct HttpService {
    client: reqwest::Client,
}

type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

impl Service<FetchRequest> for HttpService {
    type Response = FetchResponse;
    type Error = FetchError;
    type Future = BoxFuture<Result<FetchResponse, FetchError>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: FetchRequest) -> Self::Future {
        let client = self.client.clone();
        let span = info_span!("fetch", url = %req.url, attempt = req.attempt);
        Box::pin(
            async move {
                let started = Instant::now();
                let url_text = req.url.to_string();
                let transport = |source| FetchError::Transport {
                    url: url_text.clone(),
                    source,
                };

                let response = client.get(req.url).send().await.map_err(transport)?;
                let status = response.status();
                let url = response.url().clone();
                let header = |name| {
                    response
                        .headers()
                        .get(name)
                        .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
                        .map(str::to_owned)
                };
                let content_type = header(CONTENT_TYPE);
                let retry_after = header(RETRY_AFTER)
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(Duration::from_secs);

                if !status.is_success() {
                    debug!(status = status.as_u16(), latency_ms = started.elapsed().as_millis() as u64, "non-success response");
                    return Err(FetchError::Status {
                        url: url.to_string(),
                        code: status.as_u16(),
                        retry_after,
                    });
                }

                let body = response.text().await.map_err(transport)?;
                debug!(
                    status = status.as_u16(),
                    bytes = body.len(),
                    latency_ms = started.elapsed().as_millis() as u64,
                    "fetched"
                );
                Ok(FetchResponse {
                    url,
                    status: status.as_u16(),
                    content_type,
                    body,
                })
            }
            .instrument(span),
        )
    }
}

/// Exponential backoff: `base_delay × 2^n`, capped at `max_delay`, or the
/// server's `Retry-After` (capped at `max_retry_after`) when it sends one.
/// `Retry` clones the policy per request, so `retries` counts per request.
#[derive(Debug, Clone)]
pub struct BackoffPolicy {
    max_retries: u32,
    base_delay: Duration,
    max_delay: Duration,
    max_retry_after: Duration,
    retries: u32,
}

impl BackoffPolicy {
    pub fn new(config: &FetchConfig) -> Self {
        Self {
            max_retries: config.max_retries,
            base_delay: config.base_delay,
            max_delay: config.max_delay,
            max_retry_after: config.max_retry_after,
            retries: 0,
        }
    }

    fn backoff(&self) -> Duration {
        self.base_delay
            .saturating_mul(2u32.saturating_pow(self.retries))
            .min(self.max_delay)
    }
}

impl Policy<FetchRequest, FetchResponse, BoxError> for BackoffPolicy {
    type Future = tokio::time::Sleep;

    fn retry(
        &mut self,
        req: &mut FetchRequest,
        result: &mut Result<FetchResponse, BoxError>,
    ) -> Option<Self::Future> {
        let err = result.as_ref().err()?.downcast_ref::<FetchError>()?;
        if !err.is_retryable() || self.retries >= self.max_retries {
            return None;
        }
        let delay = match err {
            FetchError::Status {
                retry_after: Some(after),
                ..
            } => (*after).min(self.max_retry_after),
            _ => self.backoff(),
        };
        self.retries += 1;
        req.attempt += 1;
        warn!(url = %req.url, error = %err, next_attempt = req.attempt, delay_ms = delay.as_millis() as u64, "retrying");
        Some(tokio::time::sleep(delay))
    }

    fn clone_request(&mut self, req: &FetchRequest) -> Option<FetchRequest> {
        Some(req.clone())
    }
}

type RateLimitedFuture = <RateLimit<HttpService> as Service<FetchRequest>>::Future;
type DomainStack = Retry<BackoffPolicy, Buffer<FetchRequest, RateLimitedFuture>>;

/// Shared fetcher. Create one per worker group and reuse it.
pub struct Fetcher {
    client: reqwest::Client,
    config: FetchConfig,
    stacks: Mutex<HashMap<String, DomainStack>>,
}

impl Fetcher {
    pub fn new(config: FetchConfig) -> Result<Self, FetchError> {
        let client = reqwest::Client::builder()
            .user_agent(&config.user_agent)
            .timeout(config.timeout)
            .build()
            .map_err(|source| FetchError::Transport {
                url: String::new(),
                source,
            })?;
        Ok(Self {
            client,
            config,
            stacks: Mutex::new(HashMap::new()),
        })
    }

    /// GET `url` through the domain's rate limiter, retrying transient failures.
    pub async fn fetch(&self, url: &str) -> Result<FetchResponse, FetchError> {
        let parsed = Url::parse(url).map_err(|_| FetchError::InvalidUrl { url: url.to_owned() })?;
        let domain = match (parsed.host_str(), parsed.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            (None, _) => return Err(FetchError::InvalidUrl { url: url.to_owned() }),
        };

        let mut stack = self.stack_for(&domain);
        stack
            .ready()
            .await
            .map_err(FetchError::from_box)?
            .call(FetchRequest {
                url: parsed,
                attempt: 1,
            })
            .await
            .map_err(FetchError::from_box)
    }

    /// Must be called inside a tokio runtime: `Buffer` spawns a worker task.
    fn stack_for(&self, domain: &str) -> DomainStack {
        let mut stacks = self.stacks.lock().expect("fetcher stack map poisoned");
        stacks
            .entry(domain.to_owned())
            .or_insert_with(|| {
                let spacing = Duration::from_secs_f64(1.0 / self.config.requests_per_second);
                let http = HttpService {
                    client: self.client.clone(),
                };
                let limited = RateLimit::new(http, Rate::new(1, spacing));
                Retry::new(BackoffPolicy::new(&self.config), Buffer::new(limited, 64))
            })
            .clone()
    }
}
