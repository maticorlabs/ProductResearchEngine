//! Stage 2 (extract): raw threads → validated Evidence Units.
//!
//! The model only judges (quote choice, pain score, workaround, budget,
//! competitors). Where and when something was said comes from the parsed
//! thread, and every quote is checked to be verbatim before it is stored.

pub mod pipeline;
pub mod prompt;
pub mod thread;
pub mod validate;

pub use llm::{ChatModel, GenaiChat, ModelError};
pub use pipeline::{ExtractConfig, ExtractReport, extract};

/// A genai chat model constrained to the extraction output schema.
pub fn extraction_model(model: &str) -> Result<GenaiChat, ModelError> {
    let schema = serde_json::from_str(prompt::OUTPUT_SCHEMA).expect("OUTPUT_SCHEMA is valid JSON");
    GenaiChat::new(model, "evidence", schema)
}
