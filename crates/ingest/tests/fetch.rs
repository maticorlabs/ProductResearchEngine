//! Offline tests for the fetch middleware against a local mock server.

use std::time::{Duration, Instant};

use ingest::{FetchConfig, FetchError, Fetcher};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fast_config() -> FetchConfig {
    FetchConfig {
        requests_per_second: 1000.0,
        base_delay: Duration::from_millis(5),
        max_delay: Duration::from_millis(20),
        ..FetchConfig::default()
    }
}

async fn request_count(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

#[tokio::test]
async fn retries_transient_errors_then_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/flaky"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let fetcher = Fetcher::new(fast_config()).unwrap();
    let response = fetcher.fetch(&format!("{}/flaky", server.uri())).await.unwrap();

    assert_eq!(response.status, 200);
    assert_eq!(response.body, "ok");
    assert_eq!(request_count(&server).await, 3);
}

#[tokio::test]
async fn does_not_retry_client_errors() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let fetcher = Fetcher::new(fast_config()).unwrap();
    let err = fetcher.fetch(&format!("{}/missing", server.uri())).await.unwrap_err();

    assert!(matches!(err, FetchError::Status { code: 404, .. }), "got {err:?}");
    assert_eq!(request_count(&server).await, 1);
}

#[tokio::test]
async fn gives_up_after_max_retries() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;

    let config = FetchConfig {
        max_retries: 3,
        ..fast_config()
    };
    let fetcher = Fetcher::new(config).unwrap();
    let err = fetcher.fetch(&format!("{}/down", server.uri())).await.unwrap_err();

    assert!(matches!(err, FetchError::Status { code: 503, .. }), "got {err:?}");
    assert_eq!(request_count(&server).await, 4, "1 attempt + 3 retries");
}

#[tokio::test]
async fn honors_retry_after_on_429() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let fetcher = Fetcher::new(fast_config()).unwrap();
    let started = Instant::now();
    fetcher.fetch(&format!("{}/limited", server.uri())).await.unwrap();

    assert!(started.elapsed() >= Duration::from_millis(950), "waited {:?}", started.elapsed());
    assert_eq!(request_count(&server).await, 2);
}

#[tokio::test]
async fn spaces_requests_to_the_same_domain() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let config = FetchConfig {
        requests_per_second: 5.0,
        ..fast_config()
    };
    let fetcher = Fetcher::new(config).unwrap();
    let started = Instant::now();
    for i in 0..3 {
        fetcher.fetch(&format!("{}/page/{i}", server.uri())).await.unwrap();
    }

    // 5 req/s = 200 ms spacing: the 2nd and 3rd requests each wait.
    assert!(started.elapsed() >= Duration::from_millis(380), "took {:?}", started.elapsed());
}
