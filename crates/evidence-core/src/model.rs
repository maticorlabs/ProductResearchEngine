//! Core domain model. The Evidence Unit is the atomic unit of the product;
//! clusters and assessments only ever point back at evidence, never replace it.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Where a piece of evidence was found. Stored as TEXT using the variant name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, sqlx::Type)]
pub enum SourcePlatform {
    HackerNews,
    Reddit,
    GitHubIssue,
    ProductHunt,
    Other,
}

/// A budget or paid-tool mention. `quote` holds the verbatim text that shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WillingnessToPay {
    pub signal: bool,
    pub quote: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompetitorMention {
    pub name: String,
    pub complaint: Option<String>,
}

/// One verbatim, source-linked statement of pain, workaround, or budget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceUnit {
    pub id: Uuid,
    /// Canonical URL of the discussion.
    pub source_url: String,
    pub source_platform: SourcePlatform,
    /// When the original content was posted.
    pub source_timestamp: DateTime<Utc>,
    /// Exact text from the source. Never paraphrased.
    pub verbatim_quote: String,
    /// Model-scored 0–10; inspectable and overridable. The database enforces the range.
    pub pain_intensity: i16,
    pub workaround_description: Option<String>,
    pub willingness_to_pay: Option<WillingnessToPay>,
    pub competitor_mentions: Option<Vec<CompetitorMention>>,
    /// Assigned during clustering, never at ingestion.
    pub cluster_id: Option<Uuid>,
    /// Which model produced this unit, for auditability.
    pub extraction_model: String,
    pub created_at: DateTime<Utc>,
}

/// A verbatim response fetched by Stage 1 (ingest). Never parsed at ingest time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawDocument {
    pub id: Uuid,
    /// Canonical, human-clickable discussion URL.
    pub source_url: String,
    /// The URL actually requested (e.g. an API endpoint).
    pub fetch_url: String,
    pub source_platform: SourcePlatform,
    pub fetched_at: DateTime<Utc>,
    pub http_status: u16,
    pub content_type: Option<String>,
    pub raw_body: String,
}

/// Result of storing a raw document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted,
    /// Same `source_url` with a byte-identical body already stored.
    Unchanged,
}

/// Why an extraction failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum FailureKind {
    /// The model call itself failed (after retries).
    ModelCall,
    /// The model answered, but not with the required JSON shape.
    UnparseableOutput,
    /// One unit failed validation (e.g. a quote that is not verbatim).
    InvalidUnit,
}

/// A failed extraction, kept with its input for later inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadLetter {
    pub id: Uuid,
    pub raw_document_id: Uuid,
    /// Item permalink for unit-level failures; `None` when a whole batch failed.
    pub source_url: Option<String>,
    pub extraction_model: String,
    pub failure_kind: FailureKind,
    pub error: String,
    pub raw_input: String,
    pub model_output: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// What processing one item (comment or story) produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum ItemOutcome {
    Units,
    NoEvidence,
    Rejected,
}

/// A progress-ledger entry: this item was processed by this model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessedItem {
    pub source_url: String,
    pub raw_document_id: Uuid,
    pub outcome: ItemOutcome,
}

/// Everything one extraction batch produced, committed atomically.
#[derive(Debug, Clone, Default)]
pub struct BatchOutcome {
    pub extraction_model: String,
    pub units: Vec<EvidenceUnit>,
    pub items: Vec<ProcessedItem>,
    pub dead_letters: Vec<DeadLetter>,
}

/// Result of committing a batch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchCommit {
    pub inserted: usize,
    pub duplicate: usize,
}

/// Whether a cluster has evidence from at least two distinct source platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum CrossSourceStatus {
    Sufficient,
    InsufficientCrossSourceEvidence,
}

impl CrossSourceStatus {
    /// Confidence ceiling for a cluster with this status (CLAUDE.md §3, Stage 3).
    pub fn confidence_cap(self) -> f64 {
        match self {
            Self::Sufficient => 1.0,
            Self::InsufficientCrossSourceEvidence => 0.3,
        }
    }
}

/// A group of Evidence Units sharing a pain theme.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cluster {
    pub id: Uuid,
    /// Set by the synthesis model only when `cross_source_status` is `Sufficient`.
    pub name: Option<String>,
    pub synthesis: Option<String>,
    pub cross_source_status: CrossSourceStatus,
    /// Embedding space the cluster was built in.
    pub embedding_model: Option<String>,
    /// Which model wrote `name` / `synthesis`.
    pub synthesis_model: Option<String>,
    /// Members the synthesis cites; validated to span 2+ platforms.
    pub cited_evidence_ids: Vec<Uuid>,
    pub created_at: DateTime<Utc>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// What clustering and synthesis need to know about one member unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterMember {
    pub evidence_id: Uuid,
    pub source_platform: SourcePlatform,
    pub source_url: String,
    pub verbatim_quote: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    ExistingSolution,
    SufficientWorkaround,
    Decay,
}

/// One reason the opportunity might not be real, and how much confidence it cost.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisconfirmingSignal {
    pub kind: SignalKind,
    pub detail: String,
    /// Amount subtracted from 1.0. The score is the transparent sum of these.
    pub deduction: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum RecommendedNextStep {
    Interview,
    Discard,
}

/// Output of the falsification stage for one cluster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpportunityAssessment {
    pub id: Uuid,
    pub cluster_id: Uuid,
    /// 0.0–1.0, computed by deduction, never model-generated.
    pub confidence_score: f64,
    pub supporting_evidence_ids: Vec<Uuid>,
    pub disconfirming_signals: Vec<DisconfirmingSignal>,
    pub recommended_next_step: RecommendedNextStep,
    pub created_at: DateTime<Utc>,
}
