//! Stage 2 storage: idempotent evidence, atomic batch commits, dead letters,
//! progress ledger, latest-snapshot selection.

use chrono::{Duration, Utc};
use evidence_core::db;
use evidence_core::{
    BatchCommit, BatchOutcome, DeadLetter, EvidenceUnit, FailureKind, InsertOutcome, ItemOutcome,
    ProcessedItem, RawDocument, SourcePlatform,
};
use sqlx::SqlitePool;
use uuid::Uuid;

const MODEL: &str = "test-model";
const THREAD: &str = "https://news.ycombinator.com/item?id=100";

async fn pool_with_raw_doc() -> (SqlitePool, RawDocument) {
    let pool = db::connect_in_memory().await.unwrap();
    let doc = raw_doc(r#"{"id":100,"children":[]}"#, Utc::now());
    db::insert_raw_document(&pool, &doc).await.unwrap();
    (pool, doc)
}

fn raw_doc(body: &str, fetched_at: chrono::DateTime<Utc>) -> RawDocument {
    RawDocument {
        id: Uuid::new_v4(),
        source_url: THREAD.to_owned(),
        fetch_url: "https://hn.algolia.com/api/v1/items/100".to_owned(),
        source_platform: SourcePlatform::HackerNews,
        fetched_at,
        http_status: 200,
        content_type: None,
        raw_body: body.to_owned(),
    }
}

fn unit(comment_id: u64, quote: &str) -> EvidenceUnit {
    EvidenceUnit {
        id: Uuid::new_v4(),
        source_url: format!("https://news.ycombinator.com/item?id={comment_id}"),
        source_platform: SourcePlatform::HackerNews,
        source_timestamp: Utc::now(),
        verbatim_quote: quote.to_owned(),
        pain_intensity: 7,
        workaround_description: None,
        willingness_to_pay: None,
        competitor_mentions: None,
        cluster_id: None,
        extraction_model: MODEL.to_owned(),
        created_at: Utc::now(),
    }
}

fn item(comment_id: u64, doc: &RawDocument, outcome: ItemOutcome) -> ProcessedItem {
    ProcessedItem {
        source_url: format!("https://news.ycombinator.com/item?id={comment_id}"),
        raw_document_id: doc.id,
        outcome,
    }
}

/// `table` is always one of this file's literal table names.
async fn count(pool: &SqlitePool, table: &'static str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn same_quote_from_same_source_is_stored_once() {
    let (pool, _) = pool_with_raw_doc().await;
    let first = unit(1, "Deploys take an hour.");
    let again = EvidenceUnit { id: Uuid::new_v4(), ..first.clone() };

    assert_eq!(db::insert_evidence_unit(&pool, &first).await.unwrap(), InsertOutcome::Inserted);
    assert_eq!(db::insert_evidence_unit(&pool, &again).await.unwrap(), InsertOutcome::Unchanged);
    assert_eq!(count(&pool, "evidence_units").await, 1);
}

#[tokio::test]
async fn batch_commit_records_units_ledger_and_dead_letters() {
    let (pool, doc) = pool_with_raw_doc().await;
    let batch = BatchOutcome {
        extraction_model: MODEL.to_owned(),
        units: vec![unit(1, "Deploys take an hour."), unit(1, "I rerun CI five times a day.")],
        items: vec![
            item(1, &doc, ItemOutcome::Units),
            item(2, &doc, ItemOutcome::NoEvidence),
            item(3, &doc, ItemOutcome::Rejected),
        ],
        dead_letters: vec![DeadLetter {
            id: Uuid::new_v4(),
            raw_document_id: doc.id,
            source_url: Some("https://news.ycombinator.com/item?id=3".to_owned()),
            extraction_model: MODEL.to_owned(),
            failure_kind: FailureKind::InvalidUnit,
            error: "quote is not verbatim".to_owned(),
            raw_input: "original comment text".to_owned(),
            model_output: Some(r#"{"verbatim_quote":"paraphrase"}"#.to_owned()),
            created_at: Utc::now(),
        }],
    };

    let commit = db::commit_extraction_batch(&pool, &batch).await.unwrap();
    assert_eq!(commit, BatchCommit { inserted: 2, duplicate: 0 });
    assert_eq!(count(&pool, "extraction_dead_letters").await, 1);

    let done = db::processed_items(&pool, MODEL).await.unwrap();
    assert_eq!(done.len(), 3);
    assert!(db::processed_items(&pool, "other-model").await.unwrap().is_empty());

    let per_item: i64 = sqlx::query_scalar(
        "SELECT units_inserted FROM extracted_items WHERE source_url LIKE '%id=1'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(per_item, 2);

    // Re-committing the same evidence (new ids) inserts nothing new.
    let replay = BatchOutcome {
        units: batch.units.iter().map(|u| EvidenceUnit { id: Uuid::new_v4(), ..u.clone() }).collect(),
        dead_letters: Vec::new(),
        ..batch.clone()
    };
    let commit = db::commit_extraction_batch(&pool, &replay).await.unwrap();
    assert_eq!(commit, BatchCommit { inserted: 0, duplicate: 2 });
    assert_eq!(count(&pool, "evidence_units").await, 2);
    assert_eq!(count(&pool, "extracted_items").await, 3);
}

#[tokio::test]
async fn failed_batch_commit_writes_nothing() {
    let (pool, doc) = pool_with_raw_doc().await;
    let batch = BatchOutcome {
        extraction_model: MODEL.to_owned(),
        // Second unit violates the pain range CHECK, so the whole batch must roll back.
        units: vec![
            unit(1, "Deploys take an hour."),
            EvidenceUnit { pain_intensity: 11, ..unit(2, "Out of range.") },
        ],
        items: vec![item(1, &doc, ItemOutcome::Units), item(2, &doc, ItemOutcome::Units)],
        dead_letters: Vec::new(),
    };

    assert!(db::commit_extraction_batch(&pool, &batch).await.is_err());
    assert_eq!(count(&pool, "evidence_units").await, 0);
    assert_eq!(count(&pool, "extracted_items").await, 0);
}

#[tokio::test]
async fn latest_raw_documents_returns_newest_snapshot_only() {
    let pool = db::connect_in_memory().await.unwrap();
    let old = raw_doc(r#"{"v":1}"#, Utc::now() - Duration::hours(1));
    let new = raw_doc(r#"{"v":2}"#, Utc::now());
    db::insert_raw_document(&pool, &old).await.unwrap();
    db::insert_raw_document(&pool, &new).await.unwrap();

    let all = db::latest_raw_documents(&pool, None).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].id, new.id);
    assert_eq!(all[0].raw_body, r#"{"v":2}"#);

    assert_eq!(db::latest_raw_documents(&pool, Some(THREAD)).await.unwrap().len(), 1);
    assert!(db::latest_raw_documents(&pool, Some("https://example.com/none")).await.unwrap().is_empty());
}
