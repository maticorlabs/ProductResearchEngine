//! Stage 3 (cluster): Evidence Units → pain clusters.
//!
//! Embeddings group units by meaning; Rust decides whether a cluster has
//! evidence from two platforms; only then may a model name it, and its answer
//! is re-checked before it is stored.

pub mod pipeline;
pub mod similarity;
pub mod sufficiency;
pub mod synthesis;

pub use pipeline::{ClusterConfig, ClusterError, ClusterReport, cluster};

/// A genai chat model constrained to the synthesis output schema.
pub fn synthesis_model(model: &str) -> Result<llm::GenaiChat, llm::ModelError> {
    let schema = serde_json::from_str(synthesis::SYNTHESIS_SCHEMA).expect("SYNTHESIS_SCHEMA is valid JSON");
    llm::GenaiChat::new(model, "cluster_synthesis", schema)
}
