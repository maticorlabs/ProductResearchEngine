//! Stage 2 end-to-end against a fake model, plus one live Ollama test.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::Utc;
use evidence_core::db;
use evidence_core::{RawDocument, SourcePlatform};
use extract::{ChatModel, ExtractConfig, ModelError, extract, extraction_model};
use serde_json::json;
use sqlx::SqlitePool;
use uuid::Uuid;

const FIXTURE: &str = include_str!("fixtures/hn_thread.json");
const THREAD_URL: &str = "https://news.ycombinator.com/item?id=100";

/// Returns queued responses in order; counts calls.
struct FakeModel {
    responses: Mutex<VecDeque<Result<String, ModelError>>>,
    calls: AtomicUsize,
}

impl FakeModel {
    fn new(responses: Vec<Result<String, ModelError>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ChatModel for FakeModel {
    fn name(&self) -> &str {
        "fake-model"
    }

    async fn complete(&self, _system: &str, _user: &str) -> Result<String, ModelError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Ok(r#"{"evidence": []}"#.to_owned()))
    }
}

fn good_output() -> String {
    json!({"evidence": [
        {
            "comment_id": 101,
            "verbatim_quote": "We spend a full day every release reconciling changelogs by hand.",
            "pain_intensity": 7,
            "workaround_description": "Shell script plus a shared spreadsheet",
            "willingness_to_pay": null,
            "competitor_mentions": [{"name": "ToolA", "complaint": "too expensive for a team of 5"}]
        },
        {
            "comment_id": 102,
            "verbatim_quote": "I'd happily pay $50/month for something that just works with GitHub.",
            "pain_intensity": 6,
            "workaround_description": null,
            "willingness_to_pay": {"signal": true, "quote": "I'd happily pay $50/month for something that just works with GitHub."},
            "competitor_mentions": null
        }
    ]})
    .to_string()
}

fn config() -> ExtractConfig {
    // All fixture items except "+1" are at least 20 chars; one batch holds them all.
    ExtractConfig {
        min_item_chars: 20,
        ..ExtractConfig::default()
    }
}

async fn pool_with_fixture() -> SqlitePool {
    let pool = db::connect_in_memory().await.unwrap();
    db::insert_raw_document(
        &pool,
        &RawDocument {
            id: Uuid::new_v4(),
            source_url: THREAD_URL.to_owned(),
            fetch_url: "https://hn.algolia.com/api/v1/items/100".to_owned(),
            source_platform: SourcePlatform::HackerNews,
            fetched_at: Utc::now(),
            http_status: 200,
            content_type: Some("application/json".to_owned()),
            raw_body: FIXTURE.to_owned(),
        },
    )
    .await
    .unwrap();
    pool
}

async fn scalar(pool: &SqlitePool, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
}

/// CLAUDE.md Session 3: a fixture thread yields at least one stored unit with a
/// non-empty verbatim quote.
#[tokio::test]
async fn fixture_thread_produces_validated_evidence() {
    let pool = pool_with_fixture().await;
    let model = FakeModel::new(vec![Ok(good_output())]);

    let report = extract(&pool, &model, &config(), None).await.unwrap();

    assert_eq!(report.batches, 1);
    assert_eq!(report.units_inserted, 2);
    assert_eq!(report.items_too_short, 1, "the \"+1\" comment");
    let quotes: Vec<String> = sqlx::query_scalar("SELECT verbatim_quote FROM evidence_units")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(!quotes.is_empty() && quotes.iter().all(|q| !q.is_empty()));

    let unit_url: String = sqlx::query_scalar(
        "SELECT source_url FROM evidence_units WHERE verbatim_quote LIKE 'We spend%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unit_url, "https://news.ycombinator.com/item?id=101");
    // Items 100, 101, 102, 104 processed; 105 too short.
    assert_eq!(scalar(&pool, "SELECT COUNT(*) FROM extracted_items").await, 4);
}

#[tokio::test]
async fn rerun_skips_processed_items_and_inserts_nothing() {
    let pool = pool_with_fixture().await;
    extract(&pool, &FakeModel::new(vec![Ok(good_output())]), &config(), None)
        .await
        .unwrap();

    let model = FakeModel::new(vec![Ok(good_output())]);
    let report = extract(&pool, &model, &config(), None).await.unwrap();

    assert_eq!(model.calls(), 0);
    assert_eq!(report.items_already_done, 4);
    assert_eq!(report.units_inserted, 0);
    assert_eq!(scalar(&pool, "SELECT COUNT(*) FROM evidence_units").await, 2);
}

#[tokio::test]
async fn model_failure_is_dead_lettered_and_retried_next_run() {
    let pool = pool_with_fixture().await;
    let failing = FakeModel::new(vec![Err(ModelError::Call {
        attempts: 3,
        message: "connection refused".to_owned(),
    })]);

    let report = extract(&pool, &failing, &config(), None).await.unwrap();
    assert_eq!(report.failed_batches, 1);

    let (kind, error, input): (String, String, String) = sqlx::query_as(
        "SELECT failure_kind, error, raw_input FROM extraction_dead_letters",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(kind, "model_call");
    assert!(error.contains("connection refused"));
    assert!(input.contains("[comment_id=101]"), "dead letter keeps the raw input");
    assert_eq!(scalar(&pool, "SELECT COUNT(*) FROM extracted_items").await, 0);

    // Next run retries the same items.
    let report = extract(&pool, &FakeModel::new(vec![Ok(good_output())]), &config(), None)
        .await
        .unwrap();
    assert_eq!(report.units_inserted, 2);
}

#[tokio::test]
async fn unparseable_output_is_dead_lettered_with_the_output() {
    let pool = pool_with_fixture().await;
    let model = FakeModel::new(vec![Ok("Sure! Here are the pain points: ...".to_owned())]);

    let report = extract(&pool, &model, &config(), None).await.unwrap();

    assert_eq!(report.failed_batches, 1);
    let (kind, output): (String, String) =
        sqlx::query_as("SELECT failure_kind, model_output FROM extraction_dead_letters")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kind, "unparseable_output");
    assert!(output.starts_with("Sure!"));
}

#[tokio::test]
async fn paraphrased_unit_is_dead_lettered_and_item_marked_rejected() {
    let pool = pool_with_fixture().await;
    let output = json!({"evidence": [{
        "comment_id": 104,
        "verbatim_quote": "Our wiki works fine and nobody complains.",
        "pain_intensity": 2,
        "workaround_description": "A wiki page",
        "willingness_to_pay": null,
        "competitor_mentions": null
    }]})
    .to_string();

    let report = extract(&pool, &FakeModel::new(vec![Ok(output)]), &config(), None)
        .await
        .unwrap();

    assert_eq!(report.rejected, 1);
    assert_eq!(report.units_inserted, 0);
    let (kind, url, input): (String, String, String) = sqlx::query_as(
        "SELECT failure_kind, source_url, raw_input FROM extraction_dead_letters",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(kind, "invalid_unit");
    assert_eq!(url, "https://news.ycombinator.com/item?id=104");
    assert!(input.contains("wiki page works fine"), "dead letter keeps the source text");
    let outcome: String = sqlx::query_scalar(
        "SELECT outcome FROM extracted_items WHERE source_url LIKE '%id=104'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(outcome, "rejected");
}

#[tokio::test]
async fn misattributed_wtp_keeps_unit_and_dead_letters_the_field() {
    let pool = pool_with_fixture().await;
    // What qwen2.5:7b actually did in the first live run: 102's pay sentence on 101's unit.
    let output = json!({"evidence": [{
        "comment_id": 101,
        "verbatim_quote": "We spend a full day every release reconciling changelogs by hand.",
        "pain_intensity": 8,
        "workaround_description": "A shell script plus a shared spreadsheet",
        "willingness_to_pay": {"signal": true, "quote": "I'd happily pay $50/month for something that just works with GitHub."},
        "competitor_mentions": null
    }]})
    .to_string();

    let report = extract(&pool, &FakeModel::new(vec![Ok(output)]), &config(), None)
        .await
        .unwrap();

    assert_eq!(report.units_inserted, 1);
    assert_eq!(report.fields_dropped, 1);
    assert_eq!(report.rejected, 0);
    assert_eq!(
        scalar(&pool, "SELECT COUNT(*) FROM evidence_units WHERE wtp_signal IS NULL").await,
        1
    );
    let error: String = sqlx::query_scalar("SELECT error FROM extraction_dead_letters")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(error.starts_with("willingness_to_pay dropped"));
}

#[tokio::test]
async fn max_batches_limits_model_calls() {
    let pool = pool_with_fixture().await;
    let model = FakeModel::new(Vec::new());
    let config = ExtractConfig {
        batch_max_items: 1,
        max_batches: Some(2),
        ..config()
    };

    let report = extract(&pool, &model, &config, None).await.unwrap();

    assert_eq!(model.calls(), 2);
    assert_eq!(report.batches, 2);
    assert_eq!(scalar(&pool, "SELECT COUNT(*) FROM extracted_items").await, 2);
}

/// Real local model. Needs Ollama running with `qwen2.5:7b` pulled.
#[tokio::test]
#[ignore = "live model: run with `cargo test -p extract -- --ignored`"]
async fn live_ollama_extracts_from_fixture() {
    let pool = pool_with_fixture().await;
    let model = extraction_model("qwen2.5:7b").unwrap();

    let report = extract(&pool, &model, &config(), None).await.unwrap();
    println!("{report:?}");

    let letters: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT failure_kind, error, model_output FROM extraction_dead_letters",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for letter in &letters {
        println!("dead letter: {letter:?}");
    }

    assert_eq!(report.failed_batches, 0, "model call or output format failed");
    assert!(report.units_inserted >= 1, "expected at least one validated unit");
}
