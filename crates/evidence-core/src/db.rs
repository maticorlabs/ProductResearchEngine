//! SQLite storage. Queries are compile-time checked by `sqlx::query!`.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use sqlx::SqliteExecutor;
use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use sqlx::types::Json;
use tracing::instrument;
use uuid::Uuid;
use uuid::fmt::Hyphenated;

use crate::model::{
    BatchCommit, BatchOutcome, CompetitorMention, DeadLetter, EvidenceUnit, InsertOutcome,
    RawDocument, SourcePlatform, WillingnessToPay,
};

pub static MIGRATOR: Migrator = sqlx::migrate!();

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

pub type Result<T> = std::result::Result<T, DbError>;

/// Open (creating if needed) a file-backed database and apply pending migrations.
pub async fn connect(url: &str) -> Result<SqlitePool> {
    let options = SqliteConnectOptions::from_str(url)?
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new().connect_with(options).await?;
    MIGRATOR.run(&pool).await?;
    Ok(pool)
}

/// A fresh, migrated in-memory database. Every connection to `:memory:` is a
/// separate database, so the pool holds exactly one connection that never expires.
pub async fn connect_in_memory() -> Result<SqlitePool> {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(options)
        .await?;
    MIGRATOR.run(&pool).await?;
    Ok(pool)
}

/// Insert a validated unit. The same `(source_url, verbatim_quote)` is stored
/// once; a repeat returns `Unchanged`.
#[instrument(skip_all, fields(evidence_id = %unit.id, source_platform = ?unit.source_platform, extraction_model = %unit.extraction_model))]
pub async fn insert_evidence_unit<'e>(
    executor: impl SqliteExecutor<'e>,
    unit: &EvidenceUnit,
) -> Result<InsertOutcome> {
    let id = unit.id.hyphenated();
    let cluster_id = unit.cluster_id.map(|c| c.hyphenated());
    let wtp_signal = unit.willingness_to_pay.as_ref().map(|w| w.signal);
    let wtp_quote = unit
        .willingness_to_pay
        .as_ref()
        .and_then(|w| w.quote.as_deref());
    let competitor_mentions = unit.competitor_mentions.as_ref().map(Json);

    let result = sqlx::query!(
        r#"
        INSERT INTO evidence_units (
            id, source_url, source_platform, source_timestamp, verbatim_quote,
            pain_intensity, workaround_description, wtp_signal, wtp_quote,
            competitor_mentions, cluster_id, extraction_model, created_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT (source_url, verbatim_quote) DO NOTHING
        "#,
        id,
        unit.source_url,
        unit.source_platform,
        unit.source_timestamp,
        unit.verbatim_quote,
        unit.pain_intensity,
        unit.workaround_description,
        wtp_signal,
        wtp_quote,
        competitor_mentions,
        cluster_id,
        unit.extraction_model,
        unit.created_at,
    )
    .execute(executor)
    .await?;
    Ok(outcome(result.rows_affected()))
}

fn outcome(rows_affected: u64) -> InsertOutcome {
    if rows_affected == 0 {
        InsertOutcome::Unchanged
    } else {
        InsertOutcome::Inserted
    }
}

/// Store a failed extraction with its input and error.
pub async fn insert_dead_letter<'e>(
    executor: impl SqliteExecutor<'e>,
    letter: &DeadLetter,
) -> Result<()> {
    let id = letter.id.hyphenated();
    let raw_document_id = letter.raw_document_id.hyphenated();
    sqlx::query!(
        r#"
        INSERT INTO extraction_dead_letters (
            id, raw_document_id, source_url, extraction_model, failure_kind,
            error, raw_input, model_output, created_at
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
        "#,
        id,
        raw_document_id,
        letter.source_url,
        letter.extraction_model,
        letter.failure_kind,
        letter.error,
        letter.raw_input,
        letter.model_output,
        letter.created_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Write a batch's units, progress-ledger rows and unit-level dead letters in
/// one transaction, so a crash never leaves a batch half-recorded.
#[instrument(skip_all, fields(extraction_model = %batch.extraction_model, units = batch.units.len(), items = batch.items.len()))]
pub async fn commit_extraction_batch(pool: &SqlitePool, batch: &BatchOutcome) -> Result<BatchCommit> {
    let mut tx = pool.begin().await?;
    let mut commit = BatchCommit::default();
    let mut inserted_per_item: HashMap<&str, i64> = HashMap::new();

    for unit in &batch.units {
        match insert_evidence_unit(&mut *tx, unit).await? {
            InsertOutcome::Inserted => {
                commit.inserted += 1;
                *inserted_per_item.entry(unit.source_url.as_str()).or_default() += 1;
            }
            InsertOutcome::Unchanged => commit.duplicate += 1,
        }
    }

    let processed_at = Utc::now();
    for item in &batch.items {
        let raw_document_id = item.raw_document_id.hyphenated();
        let units_inserted = inserted_per_item
            .get(item.source_url.as_str())
            .copied()
            .unwrap_or(0);
        sqlx::query!(
            r#"
            INSERT INTO extracted_items (
                source_url, extraction_model, raw_document_id, outcome, units_inserted, processed_at
            ) VALUES (?, ?, ?, ?, ?, ?)
            ON CONFLICT (source_url, extraction_model) DO NOTHING
            "#,
            item.source_url,
            batch.extraction_model,
            raw_document_id,
            item.outcome,
            units_inserted,
            processed_at,
        )
        .execute(&mut *tx)
        .await?;
    }

    for letter in &batch.dead_letters {
        insert_dead_letter(&mut *tx, letter).await?;
    }

    tx.commit().await?;
    Ok(commit)
}

/// Source URLs of items this model has already processed.
pub async fn processed_items(pool: &SqlitePool, extraction_model: &str) -> Result<HashSet<String>> {
    let rows = sqlx::query_scalar!(
        "SELECT source_url FROM extracted_items WHERE extraction_model = ?",
        extraction_model,
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The newest snapshot of each raw document, optionally for one `source_url`.
pub async fn latest_raw_documents(
    pool: &SqlitePool,
    source_url: Option<&str>,
) -> Result<Vec<RawDocument>> {
    let rows = sqlx::query!(
        r#"
        SELECT
            r.id               AS "id!: Hyphenated",
            r.source_url       AS "source_url!",
            r.fetch_url        AS "fetch_url!",
            r.source_platform  AS "source_platform!: SourcePlatform",
            r.fetched_at       AS "fetched_at!: DateTime<Utc>",
            r.http_status      AS "http_status!: u16",
            r.content_type     AS "content_type?",
            r.raw_body         AS "raw_body!"
        FROM raw_documents r
        WHERE r.fetched_at = (
                SELECT MAX(fetched_at) FROM raw_documents WHERE source_url = r.source_url
              )
          AND (?1 IS NULL OR r.source_url = ?1)
        ORDER BY r.source_url
        "#,
        source_url,
    )
    .fetch_all(pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| RawDocument {
            id: r.id.into_uuid(),
            source_url: r.source_url,
            fetch_url: r.fetch_url,
            source_platform: r.source_platform,
            fetched_at: r.fetched_at,
            http_status: r.http_status,
            content_type: r.content_type,
            raw_body: r.raw_body,
        })
        .collect())
}

#[instrument(skip(pool))]
pub async fn get_evidence_unit(pool: &SqlitePool, id: Uuid) -> Result<Option<EvidenceUnit>> {
    let id = id.hyphenated();
    let row = sqlx::query_as!(
        EvidenceRow,
        r#"
        SELECT
            id                     AS "id!: Hyphenated",
            source_url             AS "source_url!",
            source_platform        AS "source_platform!: SourcePlatform",
            source_timestamp       AS "source_timestamp!: DateTime<Utc>",
            verbatim_quote         AS "verbatim_quote!",
            pain_intensity         AS "pain_intensity!: i16",
            workaround_description AS "workaround_description?",
            wtp_signal             AS "wtp_signal?: bool",
            wtp_quote              AS "wtp_quote?",
            competitor_mentions    AS "competitor_mentions?: Json<Vec<CompetitorMention>>",
            cluster_id             AS "cluster_id?: Hyphenated",
            extraction_model       AS "extraction_model!",
            created_at             AS "created_at!: DateTime<Utc>"
        FROM evidence_units
        WHERE id = ?
        "#,
        id,
    )
    .fetch_optional(pool)
    .await?;
    Ok(row.map(EvidenceUnit::from))
}

/// Store a fetched document verbatim. A body identical to one already stored for
/// the same `source_url` is skipped, so re-running ingest never duplicates rows.
#[instrument(skip_all, fields(source_url = %doc.source_url, bytes = doc.raw_body.len()))]
pub async fn insert_raw_document(pool: &SqlitePool, doc: &RawDocument) -> Result<InsertOutcome> {
    use sha2::{Digest, Sha256};

    let id = doc.id.hyphenated();
    let body_sha256 = hex::encode(Sha256::digest(doc.raw_body.as_bytes()));

    let result = sqlx::query!(
        r#"
        INSERT INTO raw_documents (
            id, source_url, fetch_url, source_platform, fetched_at,
            http_status, content_type, raw_body, body_sha256
        ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
        ON CONFLICT (source_url, body_sha256) DO NOTHING
        "#,
        id,
        doc.source_url,
        doc.fetch_url,
        doc.source_platform,
        doc.fetched_at,
        doc.http_status,
        doc.content_type,
        doc.raw_body,
        body_sha256,
    )
    .execute(pool)
    .await?;

    Ok(outcome(result.rows_affected()))
}

pub async fn count_raw_documents(pool: &SqlitePool) -> Result<i64> {
    let count = sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!: i64" FROM raw_documents"#)
        .fetch_one(pool)
        .await?;
    Ok(count)
}

/// Flat column layout of `evidence_units`.
struct EvidenceRow {
    id: Hyphenated,
    source_url: String,
    source_platform: SourcePlatform,
    source_timestamp: DateTime<Utc>,
    verbatim_quote: String,
    pain_intensity: i16,
    workaround_description: Option<String>,
    wtp_signal: Option<bool>,
    wtp_quote: Option<String>,
    competitor_mentions: Option<Json<Vec<CompetitorMention>>>,
    cluster_id: Option<Hyphenated>,
    extraction_model: String,
    created_at: DateTime<Utc>,
}

impl From<EvidenceRow> for EvidenceUnit {
    fn from(row: EvidenceRow) -> Self {
        Self {
            id: row.id.into_uuid(),
            source_url: row.source_url,
            source_platform: row.source_platform,
            source_timestamp: row.source_timestamp,
            verbatim_quote: row.verbatim_quote,
            pain_intensity: row.pain_intensity,
            workaround_description: row.workaround_description,
            willingness_to_pay: row.wtp_signal.map(|signal| WillingnessToPay {
                signal,
                quote: row.wtp_quote,
            }),
            competitor_mentions: row.competitor_mentions.map(|Json(m)| m),
            cluster_id: row.cluster_id.map(Hyphenated::into_uuid),
            extraction_model: row.extraction_model,
            created_at: row.created_at,
        }
    }
}
