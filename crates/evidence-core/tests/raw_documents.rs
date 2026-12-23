//! Stage 1 storage: raw documents are kept verbatim and never duplicated.

use chrono::Utc;
use evidence_core::db::{self, DbError};
use evidence_core::{InsertOutcome, RawDocument, SourcePlatform};
use uuid::Uuid;

fn doc(body: &str) -> RawDocument {
    RawDocument {
        id: Uuid::new_v4(),
        source_url: "https://news.ycombinator.com/item?id=8863".to_owned(),
        fetch_url: "https://hn.algolia.com/api/v1/items/8863".to_owned(),
        source_platform: SourcePlatform::HackerNews,
        fetched_at: Utc::now(),
        http_status: 200,
        content_type: Some("application/json".to_owned()),
        raw_body: body.to_owned(),
    }
}

#[tokio::test]
async fn identical_body_is_not_stored_twice() {
    let pool = db::connect_in_memory().await.unwrap();

    assert_eq!(
        db::insert_raw_document(&pool, &doc(r#"{"id":8863}"#)).await.unwrap(),
        InsertOutcome::Inserted
    );
    // A later fetch of the same thread with the same body: new id, new timestamp.
    assert_eq!(
        db::insert_raw_document(&pool, &doc(r#"{"id":8863}"#)).await.unwrap(),
        InsertOutcome::Unchanged
    );
    assert_eq!(db::count_raw_documents(&pool).await.unwrap(), 1);
}

#[tokio::test]
async fn changed_body_is_a_new_snapshot() {
    let pool = db::connect_in_memory().await.unwrap();

    db::insert_raw_document(&pool, &doc(r#"{"id":8863,"children":[]}"#)).await.unwrap();
    assert_eq!(
        db::insert_raw_document(&pool, &doc(r#"{"id":8863,"children":[{"id":1}]}"#))
            .await
            .unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(db::count_raw_documents(&pool).await.unwrap(), 2);
}

#[tokio::test]
async fn empty_body_is_rejected() {
    let pool = db::connect_in_memory().await.unwrap();
    let err = db::insert_raw_document(&pool, &doc("")).await.unwrap_err();
    assert!(matches!(err, DbError::Sqlx(sqlx::Error::Database(_))), "got {err:?}");
}
