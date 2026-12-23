//! Storage for Stage 3: embeddings, cluster membership, cluster status and synthesis.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sqlx::SqlitePool;
use sqlx::types::Json;
use tracing::instrument;
use uuid::Uuid;
use uuid::fmt::Hyphenated;

use crate::db::Result;
use crate::model::{Cluster, ClusterMember, CrossSourceStatus, SourcePlatform};

pub fn encode_vector(vector: &[f32]) -> Vec<u8> {
    vector.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

/// Eligible units (pain >= `min_pain`) with no embedding for `model` yet.
pub async fn units_missing_embedding(
    pool: &SqlitePool,
    model: &str,
    min_pain: i16,
) -> Result<Vec<(Uuid, String)>> {
    let rows = sqlx::query!(
        r#"
        SELECT e.id AS "id!: Hyphenated", e.verbatim_quote AS "verbatim_quote!"
        FROM evidence_units e
        WHERE e.pain_intensity >= ?1
          AND NOT EXISTS (
              SELECT 1 FROM evidence_embeddings x
              WHERE x.evidence_id = e.id AND x.embedding_model = ?2
          )
        ORDER BY e.created_at, e.id
        "#,
        min_pain,
        model,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|r| (r.id.into_uuid(), r.verbatim_quote)).collect())
}

#[instrument(skip_all, fields(model, count = vectors.len()))]
pub async fn insert_embeddings(pool: &SqlitePool, model: &str, vectors: &[(Uuid, Vec<f32>)]) -> Result<()> {
    let mut tx = pool.begin().await?;
    let now = Utc::now();
    for (id, vector) in vectors {
        let id = id.hyphenated();
        let dimensions = vector.len() as i64;
        let blob = encode_vector(vector);
        sqlx::query!(
            r#"
            INSERT INTO evidence_embeddings (evidence_id, embedding_model, dimensions, vector, created_at)
            VALUES (?, ?, ?, ?, ?)
            ON CONFLICT (evidence_id, embedding_model) DO NOTHING
            "#,
            id,
            model,
            dimensions,
            blob,
            now,
        )
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// One eligible unit with its embedding and current cluster (if any).
#[derive(Debug, Clone)]
pub struct EmbeddedUnit {
    pub evidence_id: Uuid,
    pub source_platform: SourcePlatform,
    pub cluster_id: Option<Uuid>,
    pub vector: Vec<f32>,
}

/// Every eligible unit that has an embedding for `model`, in a stable order
/// (oldest first). Clustered units are only returned if their cluster was
/// built in the same embedding space.
pub async fn embedded_units(pool: &SqlitePool, model: &str, min_pain: i16) -> Result<Vec<EmbeddedUnit>> {
    let rows = sqlx::query!(
        r#"
        SELECT
            e.id              AS "id!: Hyphenated",
            e.source_platform AS "source_platform!: SourcePlatform",
            e.cluster_id      AS "cluster_id?: Hyphenated",
            x.vector          AS "vector!: Vec<u8>"
        FROM evidence_units e
        JOIN evidence_embeddings x ON x.evidence_id = e.id AND x.embedding_model = ?1
        LEFT JOIN clusters c ON c.id = e.cluster_id
        WHERE e.pain_intensity >= ?2
          AND (e.cluster_id IS NULL OR c.embedding_model = ?1)
        ORDER BY e.created_at, e.id
        "#,
        model,
        min_pain,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| EmbeddedUnit {
            evidence_id: r.id.into_uuid(),
            source_platform: r.source_platform,
            cluster_id: r.cluster_id.map(Hyphenated::into_uuid),
            vector: decode_vector(&r.vector),
        })
        .collect())
}

/// Write new clusters, assign units (only if still unclustered) and update
/// statuses, all in one transaction.
#[instrument(skip_all, fields(new_clusters = new_clusters.len(), assignments = assignments.len()))]
pub async fn commit_assignments(
    pool: &SqlitePool,
    new_clusters: &[Cluster],
    assignments: &[(Uuid, Uuid)],
    statuses: &HashMap<Uuid, CrossSourceStatus>,
) -> Result<()> {
    let mut tx = pool.begin().await?;
    let now = Utc::now();

    for cluster in new_clusters {
        let id = cluster.id.hyphenated();
        sqlx::query!(
            r#"
            INSERT INTO clusters (id, cross_source_status, embedding_model, created_at, updated_at)
            VALUES (?, ?, ?, ?, ?)
            "#,
            id,
            cluster.cross_source_status,
            cluster.embedding_model,
            cluster.created_at,
            now,
        )
        .execute(&mut *tx)
        .await?;
    }

    for (evidence_id, cluster_id) in assignments {
        let evidence_id = evidence_id.hyphenated();
        let cluster_id = cluster_id.hyphenated();
        sqlx::query!(
            "UPDATE evidence_units SET cluster_id = ? WHERE id = ? AND cluster_id IS NULL",
            cluster_id,
            evidence_id,
        )
        .execute(&mut *tx)
        .await?;
    }

    for (cluster_id, status) in statuses {
        let cluster_id = cluster_id.hyphenated();
        sqlx::query!(
            "UPDATE clusters SET cross_source_status = ?, updated_at = ? WHERE id = ?",
            status,
            now,
            cluster_id,
        )
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(())
}

/// Sufficient clusters in this embedding space that have no conclusion yet.
pub async fn clusters_needing_synthesis(pool: &SqlitePool, embedding_model: &str) -> Result<Vec<Uuid>> {
    let rows = sqlx::query_scalar!(
        r#"
        SELECT id AS "id!: Hyphenated" FROM clusters
        WHERE cross_source_status = 'sufficient' AND name IS NULL AND embedding_model = ?
        ORDER BY created_at
        "#,
        embedding_model,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(Hyphenated::into_uuid).collect())
}

pub async fn cluster_members(pool: &SqlitePool, cluster_id: Uuid) -> Result<Vec<ClusterMember>> {
    let cluster_id = cluster_id.hyphenated();
    let rows = sqlx::query!(
        r#"
        SELECT
            id              AS "id!: Hyphenated",
            source_platform AS "source_platform!: SourcePlatform",
            source_url      AS "source_url!",
            verbatim_quote  AS "verbatim_quote!"
        FROM evidence_units WHERE cluster_id = ?
        ORDER BY created_at, id
        "#,
        cluster_id,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| ClusterMember {
            evidence_id: r.id.into_uuid(),
            source_platform: r.source_platform,
            source_url: r.source_url,
            verbatim_quote: r.verbatim_quote,
        })
        .collect())
}

/// Store a validated synthesis. Only call after Rust has re-checked it.
pub async fn set_cluster_synthesis(
    pool: &SqlitePool,
    cluster_id: Uuid,
    name: &str,
    synthesis: &str,
    cited_evidence_ids: &[Uuid],
    synthesis_model: &str,
) -> Result<()> {
    let cluster_id = cluster_id.hyphenated();
    let cited = Json(cited_evidence_ids);
    let now = Utc::now();
    sqlx::query!(
        r#"
        UPDATE clusters
        SET name = ?, synthesis = ?, cited_evidence_ids = ?, synthesis_model = ?, updated_at = ?
        WHERE id = ? AND cross_source_status = 'sufficient'
        "#,
        name,
        synthesis,
        cited,
        synthesis_model,
        now,
        cluster_id,
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_cluster(pool: &SqlitePool, id: Uuid) -> Result<Option<Cluster>> {
    let id = id.hyphenated();
    let row = sqlx::query!(
        r#"
        SELECT
            id                  AS "id!: Hyphenated",
            name                AS "name?",
            synthesis           AS "synthesis?",
            cross_source_status AS "cross_source_status!: CrossSourceStatus",
            embedding_model     AS "embedding_model?",
            synthesis_model     AS "synthesis_model?",
            cited_evidence_ids  AS "cited_evidence_ids?: Json<Vec<Uuid>>",
            created_at          AS "created_at!: DateTime<Utc>",
            updated_at          AS "updated_at?: DateTime<Utc>"
        FROM clusters WHERE id = ?
        "#,
        id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| Cluster {
        id: r.id.into_uuid(),
        name: r.name,
        synthesis: r.synthesis,
        cross_source_status: r.cross_source_status,
        embedding_model: r.embedding_model,
        synthesis_model: r.synthesis_model,
        cited_evidence_ids: r.cited_evidence_ids.map(|Json(ids)| ids).unwrap_or_default(),
        created_at: r.created_at,
        updated_at: r.updated_at,
    }))
}
