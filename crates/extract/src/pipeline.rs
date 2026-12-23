//! Stage 2 orchestration: raw thread → items → batches → model → validation →
//! one atomic commit per batch.
//!
//! Failure handling:
//! - model call or unparseable output: the batch is dead-lettered with its full
//!   input, and its items are NOT marked done, so the next run retries them;
//! - a unit that fails validation: dead-lettered with the source text and the
//!   unit JSON; its item is marked done (the model did answer);
//! - an optional field that fails verification (willingness-to-pay quote): the
//!   field is nulled, the unit kept, and the problem dead-lettered.
//! Database errors abort the run: they are systemic, not per-item.

use std::collections::HashSet;

use chrono::Utc;
use evidence_core::db::{self, DbError};
use evidence_core::{
    BatchOutcome, DeadLetter, FailureKind, ItemOutcome, ProcessedItem, RawDocument,
};
use sqlx::SqlitePool;
use tracing::{Instrument, info, info_span, instrument, warn};
use uuid::Uuid;

use llm::ChatModel;

use crate::prompt::{system_prompt, user_prompt};
use crate::thread::{Item, parse_hn_thread};
use crate::validate::validate_output;

#[derive(Debug, Clone)]
pub struct ExtractConfig {
    /// What counts as relevant pain (see `prompt::scope_for`).
    pub scope: String,
    /// Items shorter than this (in characters) are not sent to the model.
    pub min_item_chars: usize,
    pub batch_max_items: usize,
    /// Keeps a batch inside a small local model's context window. Items longer
    /// than this are skipped and counted rather than silently truncated.
    pub batch_max_chars: usize,
    /// Stop after this many model calls (for trial runs).
    pub max_batches: Option<usize>,
}

impl Default for ExtractConfig {
    fn default() -> Self {
        Self {
            scope: crate::prompt::scope_for("unset"),
            min_item_chars: 80,
            batch_max_items: 8,
            batch_max_chars: 5000,
            max_batches: None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExtractReport {
    pub documents: usize,
    pub unparseable_documents: usize,
    pub items_considered: usize,
    pub items_already_done: usize,
    pub items_too_short: usize,
    pub items_too_long: usize,
    pub batches: usize,
    pub failed_batches: usize,
    pub units_inserted: usize,
    pub units_duplicate: usize,
    /// Units discarded entirely; each has a dead letter.
    pub rejected: usize,
    /// Units kept with an unverifiable optional field nulled; each has a dead letter.
    pub fields_dropped: usize,
}

/// Run Stage 2 over the newest snapshot of each raw document (or one `source_url`).
#[instrument(name = "extract", skip_all, fields(model = model.name()))]
pub async fn extract<M: ChatModel>(
    pool: &SqlitePool,
    model: &M,
    config: &ExtractConfig,
    source_url: Option<&str>,
) -> Result<ExtractReport, DbError> {
    let mut report = ExtractReport::default();
    let done = db::processed_items(pool, model.name()).await?;
    let system = system_prompt();

    'documents: for doc in db::latest_raw_documents(pool, source_url).await? {
        report.documents += 1;
        let thread = match parse_hn_thread(&doc.raw_body) {
            Ok(thread) => thread,
            Err(error) => {
                warn!(source_url = %doc.source_url, %error, "raw document is not a parseable thread");
                report.unparseable_documents += 1;
                continue;
            }
        };

        let pending = select_items(&thread.items, &done, config, &mut report);
        for batch in make_batches(&pending, config) {
            if config.max_batches.is_some_and(|max| report.batches >= max) {
                info!("max_batches reached; stopping");
                break 'documents;
            }
            report.batches += 1;
            let span = info_span!("batch", source_url = %doc.source_url, items = batch.len());
            run_batch(pool, model, &system, config, &doc, &batch, &mut report)
                .instrument(span)
                .await?;
        }
    }

    info!(?report, "extract finished");
    Ok(report)
}

fn select_items<'a>(
    items: &'a [Item],
    done: &HashSet<String>,
    config: &ExtractConfig,
    report: &mut ExtractReport,
) -> Vec<&'a Item> {
    let mut pending = Vec::new();
    for item in items {
        report.items_considered += 1;
        let chars = item.text.chars().count();
        if done.contains(&item.permalink()) {
            report.items_already_done += 1;
        } else if chars < config.min_item_chars {
            report.items_too_short += 1;
        } else if chars > config.batch_max_chars {
            warn!(item = %item.permalink(), chars, "item longer than batch_max_chars; skipped");
            report.items_too_long += 1;
        } else {
            pending.push(item);
        }
    }
    pending
}

/// Greedy packing by item count and total characters, preserving thread order.
fn make_batches<'a>(items: &[&'a Item], config: &ExtractConfig) -> Vec<Vec<&'a Item>> {
    let mut batches = Vec::new();
    let mut current: Vec<&Item> = Vec::new();
    let mut chars = 0;
    for item in items {
        let len = item.text.chars().count();
        if !current.is_empty()
            && (current.len() >= config.batch_max_items || chars + len > config.batch_max_chars)
        {
            batches.push(std::mem::take(&mut current));
            chars = 0;
        }
        chars += len;
        current.push(item);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

async fn run_batch<M: ChatModel>(
    pool: &SqlitePool,
    model: &M,
    system: &str,
    config: &ExtractConfig,
    doc: &RawDocument,
    batch: &[&Item],
    report: &mut ExtractReport,
) -> Result<(), DbError> {
    let user = user_prompt(&config.scope, batch);
    let dead_letter = |kind, error: String, raw_input: String, model_output, source_url| DeadLetter {
        id: Uuid::new_v4(),
        raw_document_id: doc.id,
        source_url,
        extraction_model: model.name().to_owned(),
        failure_kind: kind,
        error,
        raw_input,
        model_output,
        created_at: Utc::now(),
    };

    let output = match model.complete(system, &user).await {
        Ok(output) => output,
        Err(error) => {
            warn!(%error, "model call failed; batch dead-lettered, items will be retried");
            report.failed_batches += 1;
            let letter = dead_letter(FailureKind::ModelCall, error.to_string(), user, None, None);
            return db::insert_dead_letter(pool, &letter).await;
        }
    };

    let validated = match validate_output(&output, batch, doc.source_platform, model.name()) {
        Ok(validated) => validated,
        Err(error) => {
            warn!(%error, "unparseable model output; batch dead-lettered, items will be retried");
            report.failed_batches += 1;
            let letter = dead_letter(
                FailureKind::UnparseableOutput,
                error.to_string(),
                user,
                Some(output),
                None,
            );
            return db::insert_dead_letter(pool, &letter).await;
        }
    };

    let has_unit: HashSet<String> = validated.units.iter().map(|u| u.source_url.clone()).collect();
    let rejected_ids: HashSet<u64> = validated.rejections.iter().filter_map(|r| r.item_id).collect();
    let items = batch
        .iter()
        .map(|item| ProcessedItem {
            source_url: item.permalink(),
            raw_document_id: doc.id,
            outcome: if has_unit.contains(&item.permalink()) {
                ItemOutcome::Units
            } else if rejected_ids.contains(&item.id) {
                ItemOutcome::Rejected
            } else {
                ItemOutcome::NoEvidence
            },
        })
        .collect();

    let rejected = validated.rejections.len();
    let fields_dropped = validated.dropped_fields.len();
    let dead_letters = validated
        .rejections
        .iter()
        .chain(&validated.dropped_fields)
        .map(|rejection| {
            let item = rejection
                .item_id
                .and_then(|id| batch.iter().find(|i| i.id == id));
            dead_letter(
                FailureKind::InvalidUnit,
                rejection.reason.clone(),
                item.map_or_else(|| user.clone(), |i| i.text.clone()),
                Some(rejection.unit_json.clone()),
                item.map(|i| i.permalink()),
            )
        })
        .collect();

    let outcome = BatchOutcome {
        extraction_model: model.name().to_owned(),
        units: validated.units,
        items,
        dead_letters,
    };
    let commit = db::commit_extraction_batch(pool, &outcome).await?;

    report.units_inserted += commit.inserted;
    report.units_duplicate += commit.duplicate;
    report.rejected += rejected;
    report.fields_dropped += fields_dropped;
    info!(
        inserted = commit.inserted,
        duplicate = commit.duplicate,
        rejected,
        fields_dropped,
        "batch committed"
    );
    Ok(())
}
