//! Model access shared by every pipeline stage. Stages depend only on the
//! `ChatModel` / `Embedder` traits, so tests can use fakes and providers can be
//! swapped by model name: a bare name like `qwen2.5:7b` resolves to local
//! Ollama, `groq::<model>` to Groq, `gemini-*` to Gemini (API keys from env).

use std::future::Future;
use std::time::{Duration, Instant};

use genai::Client;
use genai::chat::{ChatMessage, ChatOptions, ChatRequest, JsonSpec};
use serde_json::Value;
use tracing::{Instrument, info, info_span, warn};

/// Sentence CLAUDE.md §7 requires in every prompt that calls an LLM.
pub const NULL_NOT_GUESS: &str = "If the evidence is insufficient to fill a required field, return `null` for that field—do not guess.";

/// Some models wrap JSON in a Markdown code fence; that wrapper is not content.
pub fn strip_code_fence(output: &str) -> &str {
    let trimmed = output.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model call failed after {attempts} attempt(s): {message}")]
    Call { attempts: u32, message: String },
    #[error("model returned no text")]
    Empty,
    #[error("embedding model returned {got} vectors for {expected} inputs")]
    EmbeddingCount { expected: usize, got: usize },
}

pub trait ChatModel: Send + Sync {
    /// Recorded with every output this model produces, for auditability.
    fn name(&self) -> &str;

    fn complete(
        &self,
        system: &str,
        user: &str,
    ) -> impl Future<Output = Result<String, ModelError>> + Send;
}

pub trait Embedder: Send + Sync {
    fn name(&self) -> &str;

    /// One vector per input, in input order.
    fn embed(&self, texts: &[String]) -> impl Future<Output = Result<Vec<Vec<f32>>, ModelError>> + Send;
}

const MAX_ATTEMPTS: u32 = 3;
const BASE_DELAY: Duration = Duration::from_secs(2);

fn new_client() -> Result<Client, ModelError> {
    Client::new().map_err(|e| ModelError::Call {
        attempts: 0,
        message: format!("creating genai client: {e}"),
    })
}

/// Run `call` up to `MAX_ATTEMPTS` times with exponential backoff.
async fn with_retry<T, F, Fut>(mut call: F) -> Result<T, ModelError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, genai::Error>>,
{
    let mut last_error = String::new();
    for attempt in 1..=MAX_ATTEMPTS {
        match call().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                last_error = error.to_string();
                if attempt < MAX_ATTEMPTS {
                    let delay = BASE_DELAY * 2u32.pow(attempt - 1);
                    warn!(attempt, error = %last_error, delay_ms = delay.as_millis() as u64, "model call failed, retrying");
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }
    Err(ModelError::Call {
        attempts: MAX_ATTEMPTS,
        message: last_error,
    })
}

/// Chat completion constrained to a JSON schema (structured output where the
/// provider supports it). Callers still validate the answer in Rust.
pub struct GenaiChat {
    client: Client,
    model: String,
    options: ChatOptions,
}

impl GenaiChat {
    pub fn new(model: impl Into<String>, schema_name: &str, schema: Value) -> Result<Self, ModelError> {
        Ok(Self {
            client: new_client()?,
            model: model.into(),
            options: ChatOptions::default()
                .with_temperature(0.0)
                .with_response_format(JsonSpec::new(schema_name, schema)),
        })
    }
}

impl ChatModel for GenaiChat {
    fn name(&self) -> &str {
        &self.model
    }

    async fn complete(&self, system: &str, user: &str) -> Result<String, ModelError> {
        let request = ChatRequest::new(vec![ChatMessage::system(system), ChatMessage::user(user)]);
        let span = info_span!("llm_call", model = %self.model, prompt_chars = system.len() + user.len());
        async {
            let started = Instant::now();
            let response = with_retry(|| {
                self.client
                    .exec_chat(&self.model, request.clone(), Some(&self.options))
            })
            .await?;
            let text = response.into_first_text().ok_or(ModelError::Empty)?;
            info!(latency_ms = started.elapsed().as_millis() as u64, output_chars = text.len(), "model answered");
            Ok(text)
        }
        .instrument(span)
        .await
    }
}

pub struct GenaiEmbedder {
    client: Client,
    model: String,
}

impl GenaiEmbedder {
    pub fn new(model: impl Into<String>) -> Result<Self, ModelError> {
        Ok(Self {
            client: new_client()?,
            model: model.into(),
        })
    }
}

impl Embedder for GenaiEmbedder {
    fn name(&self) -> &str {
        &self.model
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let span = info_span!("embed", model = %self.model, inputs = texts.len());
        async {
            let started = Instant::now();
            let response = with_retry(|| self.client.embed_batch(&self.model, texts.to_vec(), None)).await?;
            let vectors: Vec<Vec<f32>> = response.vectors().into_iter().cloned().collect();
            if vectors.len() != texts.len() {
                return Err(ModelError::EmbeddingCount {
                    expected: texts.len(),
                    got: vectors.len(),
                });
            }
            info!(latency_ms = started.elapsed().as_millis() as u64, "embedded");
            Ok(vectors)
        }
        .instrument(span)
        .await
    }
}
