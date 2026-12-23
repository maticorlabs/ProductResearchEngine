//! Hacker News source: offline discovery/dedup against a mock Algolia API,
//! plus one live test (`cargo test -p ingest -- --ignored`).

use std::time::Duration;

use evidence_core::db;
use ingest::hackernews::{HackerNews, HackerNewsConfig, IngestReport, canonical_url};
use ingest::{FetchConfig, Fetcher};
use reqwest::Url;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fast_fetcher() -> Fetcher {
    Fetcher::new(FetchConfig {
        requests_per_second: 1000.0,
        base_delay: Duration::from_millis(5),
        ..FetchConfig::default()
    })
    .unwrap()
}

#[tokio::test]
async fn discovers_filters_and_never_duplicates() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search"))
        .and(query_param("tags", "front_page"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            r#"{"hits":[
                {"objectID":"1","num_comments":50},
                {"objectID":"2","num_comments":3},
                {"objectID":"3","num_comments":null},
                {"objectID":"4","num_comments":12}
            ]}"#,
        ))
        .mount(&server)
        .await;
    for id in [1, 4, 9] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/items/{id}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/json")
                    .set_body_string(format!(r#"{{"id":{id},"children":[]}}"#)),
            )
            .mount(&server)
            .await;
    }

    let fetcher = fast_fetcher();
    let base = Url::parse(&format!("{}/api/v1/", server.uri())).unwrap();
    let hn = HackerNews::with_base_url(&fetcher, base);
    let pool = db::connect_in_memory().await.unwrap();
    let config = HackerNewsConfig {
        // 4 is both configured and on the front page: fetched once.
        thread_ids: vec![9, 4],
        ..HackerNewsConfig::default()
    };

    let first = hn.ingest(&pool, &config).await;
    assert_eq!(
        first,
        IngestReport { discovered: 3, inserted: 3, unchanged: 0, failed: 0 },
        "threads 9, 4, 1; 2 and 3 are below min_comments"
    );

    let second = hn.ingest(&pool, &config).await;
    assert_eq!(second, IngestReport { discovered: 3, inserted: 0, unchanged: 3, failed: 0 });
    assert_eq!(db::count_raw_documents(&pool).await.unwrap(), 3);
}

#[tokio::test]
async fn missing_thread_is_counted_not_fatal() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    let fetcher = fast_fetcher();
    let hn = HackerNews::with_base_url(&fetcher, Url::parse(&format!("{}/", server.uri())).unwrap());
    let pool = db::connect_in_memory().await.unwrap();
    let config = HackerNewsConfig {
        front_page: false,
        thread_ids: vec![42],
        ..HackerNewsConfig::default()
    };

    let report = hn.ingest(&pool, &config).await;
    assert_eq!(report, IngestReport { discovered: 1, inserted: 0, unchanged: 0, failed: 1 });
}

/// Hits the real Algolia API. Item 8863 is the 2007 Dropbox launch thread.
#[tokio::test]
#[ignore = "live network: run with `cargo test -p ingest -- --ignored`"]
async fn fetches_known_live_thread() {
    let fetcher = Fetcher::new(FetchConfig::default()).unwrap();
    let hn = HackerNews::new(&fetcher);

    let doc = hn.fetch_thread(8863).await.unwrap();

    assert_eq!(doc.http_status, 200);
    assert_eq!(doc.source_url, canonical_url(8863));
    assert!(!doc.raw_body.is_empty());
    assert!(doc.raw_body.contains("Dropbox"));

    let pool = db::connect_in_memory().await.unwrap();
    db::insert_raw_document(&pool, &doc).await.unwrap();
    assert_eq!(db::count_raw_documents(&pool).await.unwrap(), 1);
}
