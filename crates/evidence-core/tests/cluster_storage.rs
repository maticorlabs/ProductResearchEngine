//! Stage 3 storage: embeddings, assignments, status, synthesis guard.

use std::collections::HashMap;

use chrono::Utc;
use evidence_core::cluster_store as store;
use evidence_core::db;
use evidence_core::{Cluster, CrossSourceStatus, EvidenceUnit, SourcePlatform};
use sqlx::SqlitePool;
use uuid::Uuid;

const EMBED: &str = "test-embed";

fn unit(platform: SourcePlatform, quote: &str, pain: i16) -> EvidenceUnit {
    EvidenceUnit {
        id: Uuid::new_v4(),
        source_url: format!("https://example.com/{}", Uuid::new_v4()),
        source_platform: platform,
        source_timestamp: Utc::now(),
        verbatim_quote: quote.to_owned(),
        pain_intensity: pain,
        workaround_description: None,
        willingness_to_pay: None,
        competitor_mentions: None,
        cluster_id: None,
        extraction_model: "test".to_owned(),
        created_at: Utc::now(),
    }
}

fn new_cluster(status: CrossSourceStatus) -> Cluster {
    Cluster {
        id: Uuid::new_v4(),
        name: None,
        synthesis: None,
        cross_source_status: status,
        embedding_model: Some(EMBED.to_owned()),
        synthesis_model: None,
        cited_evidence_ids: Vec::new(),
        created_at: Utc::now(),
        updated_at: None,
    }
}

async fn pool_with(units: &[EvidenceUnit]) -> SqlitePool {
    let pool = db::connect_in_memory().await.unwrap();
    for u in units {
        db::insert_evidence_unit(&pool, u).await.unwrap();
    }
    pool
}

#[test]
fn vectors_round_trip_through_bytes() {
    let v = vec![0.5f32, -1.25, 3.0e-7, f32::MAX];
    assert_eq!(store::decode_vector(&store::encode_vector(&v)), v);
}

#[tokio::test]
async fn embeddings_are_stored_once_and_only_for_eligible_units() {
    let high = unit(SourcePlatform::HackerNews, "Deploys take an hour.", 7);
    let low = unit(SourcePlatform::HackerNews, "Mildly annoying.", 3);
    let pool = pool_with(&[high.clone(), low]).await;

    let missing = store::units_missing_embedding(&pool, EMBED, 6).await.unwrap();
    assert_eq!(missing, vec![(high.id, high.verbatim_quote.clone())]);

    let vectors = vec![(high.id, vec![1.0, 0.0, 0.0])];
    store::insert_embeddings(&pool, EMBED, &vectors).await.unwrap();
    store::insert_embeddings(&pool, EMBED, &vectors).await.unwrap(); // idempotent

    assert!(store::units_missing_embedding(&pool, EMBED, 6).await.unwrap().is_empty());
    assert_eq!(store::units_missing_embedding(&pool, "other-embed", 6).await.unwrap().len(), 1);

    let embedded = store::embedded_units(&pool, EMBED, 6).await.unwrap();
    assert_eq!(embedded.len(), 1);
    assert_eq!(embedded[0].vector, vec![1.0, 0.0, 0.0]);
    assert_eq!(embedded[0].cluster_id, None);
}

#[tokio::test]
async fn assignments_never_move_an_already_clustered_unit() {
    let a = unit(SourcePlatform::HackerNews, "Quote A", 7);
    let pool = pool_with(&[a.clone()]).await;
    let first = new_cluster(CrossSourceStatus::InsufficientCrossSourceEvidence);
    let second = new_cluster(CrossSourceStatus::InsufficientCrossSourceEvidence);

    store::commit_assignments(&pool, &[first.clone(), second.clone()], &[(a.id, first.id)], &HashMap::new())
        .await
        .unwrap();
    store::commit_assignments(&pool, &[], &[(a.id, second.id)], &HashMap::new())
        .await
        .unwrap();

    let members = store::cluster_members(&pool, first.id).await.unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].evidence_id, a.id);
    assert!(store::cluster_members(&pool, second.id).await.unwrap().is_empty());
}

#[tokio::test]
async fn synthesis_is_only_stored_on_sufficient_clusters() {
    let pool = pool_with(&[]).await;
    let insufficient = new_cluster(CrossSourceStatus::InsufficientCrossSourceEvidence);
    let sufficient = new_cluster(CrossSourceStatus::Sufficient);
    store::commit_assignments(&pool, &[insufficient.clone(), sufficient.clone()], &[], &HashMap::new())
        .await
        .unwrap();

    assert_eq!(store::clusters_needing_synthesis(&pool, EMBED).await.unwrap(), vec![sufficient.id]);

    let cited = [Uuid::new_v4(), Uuid::new_v4()];
    for id in [insufficient.id, sufficient.id] {
        store::set_cluster_synthesis(&pool, id, "Slow deploys", "Teams lose hours.", &cited, "test-chat")
            .await
            .unwrap();
    }

    let stored = store::get_cluster(&pool, sufficient.id).await.unwrap().unwrap();
    assert_eq!(stored.name.as_deref(), Some("Slow deploys"));
    assert_eq!(stored.cited_evidence_ids, cited);
    assert_eq!(stored.synthesis_model.as_deref(), Some("test-chat"));

    // The guard in SQL refuses to attach a conclusion to an insufficient cluster.
    let refused = store::get_cluster(&pool, insufficient.id).await.unwrap().unwrap();
    assert_eq!(refused.name, None);
    assert_eq!(refused.synthesis, None);
    assert!(store::clusters_needing_synthesis(&pool, EMBED).await.unwrap().is_empty());
}

#[tokio::test]
async fn status_updates_are_applied() {
    let pool = pool_with(&[]).await;
    let c = new_cluster(CrossSourceStatus::InsufficientCrossSourceEvidence);
    store::commit_assignments(&pool, &[c.clone()], &[], &HashMap::new()).await.unwrap();

    let statuses = HashMap::from([(c.id, CrossSourceStatus::Sufficient)]);
    store::commit_assignments(&pool, &[], &[], &statuses).await.unwrap();

    let stored = store::get_cluster(&pool, c.id).await.unwrap().unwrap();
    assert_eq!(stored.cross_source_status, CrossSourceStatus::Sufficient);
    assert!(stored.updated_at.is_some());
}
