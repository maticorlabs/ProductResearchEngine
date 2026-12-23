//! Stage 3 orchestration: embed → assign → status → synthesis.
//!
//! Incremental: only unclustered units are placed, so cluster IDs stay stable
//! across runs. Sufficiency is decided in Rust from member platforms; the chat
//! model is called only for sufficient clusters without a conclusion, and its
//! answer is re-validated before storage.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use evidence_core::cluster_store as store;
use evidence_core::db::DbError;
use evidence_core::{Cluster, CrossSourceStatus, SourcePlatform};
use llm::{ChatModel, Embedder, ModelError};
use sqlx::SqlitePool;
use tracing::{info, instrument, warn};
use uuid::Uuid;

use crate::similarity::assign;
use crate::sufficiency::cross_source_status;
use crate::synthesis::{system_prompt, user_prompt, validate_synthesis};

#[derive(Debug, Clone)]
pub struct ClusterConfig {
    /// Task prefix for the embedding model (nomic-embed-text uses "clustering: ").
    pub embedding_prefix: String,
    /// Only units at or above this pain are clustered (CLAUDE.md §3: start at 6).
    pub min_pain: i16,
    pub similarity_threshold: f32,
    pub embed_batch_size: usize,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            embedding_prefix: "clustering: ".to_owned(),
            min_pain: 6,
            similarity_threshold: 0.75,
            embed_batch_size: 32,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ClusterReport {
    pub embedded: usize,
    /// Eligible units with an embedding in this space.
    pub eligible: usize,
    pub assigned_existing: usize,
    pub new_clusters: usize,
    /// Status counts over all clusters in this embedding space, after the run.
    pub sufficient: usize,
    pub insufficient: usize,
    pub synthesized: usize,
    pub synthesis_rejected: usize,
    pub synthesis_failed: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum ClusterError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("embedding failed: {0}")]
    Embed(#[from] ModelError),
}

#[instrument(name = "cluster", skip_all, fields(embedding_model = embedder.name(), synthesis_model = chat.name()))]
pub async fn cluster<E: Embedder, C: ChatModel>(
    pool: &SqlitePool,
    embedder: &E,
    chat: &C,
    config: &ClusterConfig,
) -> Result<ClusterReport, ClusterError> {
    let mut report = ClusterReport::default();
    let model = embedder.name();

    // 1. Embed eligible quotes that have no vector in this space yet.
    let missing = store::units_missing_embedding(pool, model, config.min_pain).await?;
    for chunk in missing.chunks(config.embed_batch_size.max(1)) {
        let texts: Vec<String> = chunk
            .iter()
            .map(|(_, quote)| format!("{}{quote}", config.embedding_prefix))
            .collect();
        let vectors = embedder.embed(&texts).await?;
        let rows: Vec<(Uuid, Vec<f32>)> = chunk.iter().map(|(id, _)| *id).zip(vectors).collect();
        store::insert_embeddings(pool, model, &rows).await?;
        report.embedded += rows.len();
    }

    // 2. Place unclustered units.
    let units = store::embedded_units(pool, model, config.min_pain).await?;
    report.eligible = units.len();

    let mut members: HashMap<Uuid, Vec<Vec<f32>>> = HashMap::new();
    let mut platforms: HashMap<Uuid, Vec<SourcePlatform>> = HashMap::new();
    let mut order: Vec<Uuid> = Vec::new();
    let mut unassigned = Vec::new();
    let platform_of: HashMap<Uuid, SourcePlatform> =
        units.iter().map(|u| (u.evidence_id, u.source_platform)).collect();
    for unit in units {
        match unit.cluster_id {
            Some(cluster_id) => {
                if !members.contains_key(&cluster_id) {
                    order.push(cluster_id);
                }
                members.entry(cluster_id).or_default().push(unit.vector);
                platforms.entry(cluster_id).or_default().push(unit.source_platform);
            }
            None => unassigned.push((unit.evidence_id, unit.vector)),
        }
    }
    let existing = order
        .iter()
        .map(|id| (*id, members.remove(id).unwrap_or_default()))
        .collect();

    let plan = assign(existing, &unassigned, config.similarity_threshold);
    report.assigned_existing = plan.assigned_existing;
    report.new_clusters = plan.new_clusters.len();

    // 3. Status for every touched cluster, decided from member platforms.
    let mut touched = HashSet::new();
    for (evidence_id, cluster_id) in &plan.assignments {
        platforms.entry(*cluster_id).or_default().push(platform_of[evidence_id]);
        touched.insert(*cluster_id);
    }
    let status_of = |id: &Uuid| cross_source_status(platforms.get(id).cloned().unwrap_or_default());

    if !plan.assignments.is_empty() {
        let now = Utc::now();
        let new_ids: HashSet<Uuid> = plan.new_clusters.iter().copied().collect();
        let new_clusters: Vec<Cluster> = plan
            .new_clusters
            .iter()
            .map(|id| Cluster {
                id: *id,
                name: None,
                synthesis: None,
                cross_source_status: status_of(id),
                embedding_model: Some(model.to_owned()),
                synthesis_model: None,
                cited_evidence_ids: Vec::new(),
                created_at: now,
                updated_at: Some(now),
            })
            .collect();
        let statuses = touched
            .iter()
            .filter(|id| !new_ids.contains(id))
            .map(|id| (*id, status_of(id)))
            .collect();
        store::commit_assignments(pool, &new_clusters, &plan.assignments, &statuses).await?;
    }

    for id in platforms.keys() {
        match status_of(id) {
            CrossSourceStatus::Sufficient => report.sufficient += 1,
            CrossSourceStatus::InsufficientCrossSourceEvidence => report.insufficient += 1,
        }
    }

    // 4. Conclusions, only for sufficient clusters, re-validated in Rust.
    let system = system_prompt();
    for cluster_id in store::clusters_needing_synthesis(pool, model).await? {
        let cluster_members = store::cluster_members(pool, cluster_id).await?;
        // Defense in depth: never trust the stored status alone.
        if cross_source_status(cluster_members.iter().map(|m| m.source_platform))
            != CrossSourceStatus::Sufficient
        {
            continue;
        }
        let output = match chat.complete(&system, &user_prompt(&cluster_members)).await {
            Ok(output) => output,
            Err(error) => {
                warn!(%cluster_id, %error, "synthesis call failed; will retry next run");
                report.synthesis_failed += 1;
                continue;
            }
        };
        match validate_synthesis(&output, &cluster_members) {
            Ok(s) => {
                store::set_cluster_synthesis(pool, cluster_id, &s.name, &s.synthesis, &s.cited_evidence_ids, chat.name())
                    .await?;
                info!(%cluster_id, name = %s.name, cited = s.cited_evidence_ids.len(), "cluster synthesized");
                report.synthesized += 1;
            }
            Err(reason) => {
                warn!(%cluster_id, %reason, output = %output, "synthesis refused; cluster stays unnamed");
                report.synthesis_rejected += 1;
            }
        }
    }

    info!(?report, "cluster finished");
    Ok(report)
}
