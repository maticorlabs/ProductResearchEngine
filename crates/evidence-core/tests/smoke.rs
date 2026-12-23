//! Session 1 smoke tests: schema exists, Evidence Units round-trip, and the
//! database rejects out-of-range data.

use chrono::{TimeZone, Utc};
use evidence_core::db::{self, DbError};
use evidence_core::{CompetitorMention, EvidenceUnit, SourcePlatform, WillingnessToPay};
use uuid::Uuid;

fn minimal_unit() -> EvidenceUnit {
    EvidenceUnit {
        id: Uuid::new_v4(),
        source_url: "https://news.ycombinator.com/item?id=1".to_owned(),
        source_platform: SourcePlatform::HackerNews,
        source_timestamp: Utc.with_ymd_and_hms(2026, 3, 14, 9, 26, 53).unwrap(),
        verbatim_quote: "Every release I spend a full day reconciling changelogs by hand.".to_owned(),
        pain_intensity: 7,
        workaround_description: None,
        willingness_to_pay: None,
        competitor_mentions: None,
        cluster_id: None,
        extraction_model: "test-fixture".to_owned(),
        created_at: Utc::now(),
    }
}

#[tokio::test]
async fn full_evidence_unit_round_trips() {
    let pool = db::connect_in_memory().await.unwrap();

    // cluster_id is a foreign key, so the cluster must exist first.
    let cluster_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO clusters (id, cross_source_status, created_at) VALUES (?, 'sufficient', ?)",
    )
    .bind(cluster_id.hyphenated())
    .bind(Utc::now())
    .execute(&pool)
    .await
    .unwrap();

    let unit = EvidenceUnit {
        source_platform: SourcePlatform::Reddit,
        source_url: "https://www.reddit.com/r/devops/comments/abc123/".to_owned(),
        workaround_description: Some("A cron job and a shared spreadsheet".to_owned()),
        willingness_to_pay: Some(WillingnessToPay {
            signal: true,
            quote: Some("I'd happily pay $50/month to never do this again.".to_owned()),
        }),
        competitor_mentions: Some(vec![
            CompetitorMention {
                name: "ToolA".to_owned(),
                complaint: Some("too expensive for a small team".to_owned()),
            },
            CompetitorMention {
                name: "ToolB".to_owned(),
                complaint: None,
            },
        ]),
        cluster_id: Some(cluster_id),
        ..minimal_unit()
    };

    db::insert_evidence_unit(&pool, &unit).await.unwrap();
    let fetched = db::get_evidence_unit(&pool, unit.id).await.unwrap();
    assert_eq!(fetched, Some(unit));
}

#[tokio::test]
async fn minimal_evidence_unit_round_trips() {
    let pool = db::connect_in_memory().await.unwrap();
    let unit = minimal_unit();

    db::insert_evidence_unit(&pool, &unit).await.unwrap();
    assert_eq!(db::get_evidence_unit(&pool, unit.id).await.unwrap(), Some(unit));
    assert_eq!(db::get_evidence_unit(&pool, Uuid::new_v4()).await.unwrap(), None);
}

#[tokio::test]
async fn out_of_range_pain_intensity_is_rejected() {
    let pool = db::connect_in_memory().await.unwrap();
    let unit = EvidenceUnit {
        pain_intensity: 11,
        ..minimal_unit()
    };

    let err = db::insert_evidence_unit(&pool, &unit).await.unwrap_err();
    assert!(
        matches!(&err, DbError::Sqlx(sqlx::Error::Database(e)) if e.message().contains("CHECK")),
        "expected a CHECK constraint violation, got {err:?}"
    );
}

#[tokio::test]
async fn schema_has_expected_tables_and_indexes() {
    let pool = db::connect_in_memory().await.unwrap();
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type IN ('table', 'index') AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();

    for expected in [
        "clusters",
        "evidence_units",
        "opportunity_assessments",
        "idx_evidence_source_platform",
        "idx_evidence_pain_intensity",
        "idx_evidence_cluster_id",
        "idx_assessments_cluster_id",
    ] {
        assert!(names.iter().any(|n| n == expected), "missing {expected}; found {names:?}");
    }
}
