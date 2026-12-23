//! Hacker News via the Algolia API. `items/{id}` returns a whole thread (story
//! plus every nested comment) in one request, and it is stored verbatim.
//! Listing endpoints (front page, search) are read only to collect thread IDs.

use std::collections::HashSet;

use chrono::Utc;
use evidence_core::db;
use evidence_core::{InsertOutcome, RawDocument, SourcePlatform};
use reqwest::Url;
use serde::Deserialize;
use sqlx::SqlitePool;
use tracing::{info, instrument, warn};
use uuid::Uuid;

use crate::fetch::{FetchError, Fetcher};

pub const ALGOLIA_BASE_URL: &str = "https://hn.algolia.com/api/v1/";

/// Which Hacker News threads to ingest. Lives in the vertical config file.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HackerNewsConfig {
    pub front_page: bool,
    pub front_page_limit: u32,
    /// Skip discovered stories with fewer comments than this; explicit
    /// `thread_ids` are always fetched.
    pub min_comments: u32,
    pub thread_ids: Vec<u64>,
    pub search_queries: Vec<String>,
    pub search_limit: u32,
}

impl Default for HackerNewsConfig {
    fn default() -> Self {
        Self {
            front_page: true,
            front_page_limit: 30,
            min_comments: 10,
            thread_ids: Vec::new(),
            search_queries: Vec::new(),
            search_limit: 20,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IngestReport {
    pub discovered: usize,
    pub inserted: usize,
    pub unchanged: usize,
    pub failed: usize,
}

pub fn canonical_url(id: u64) -> String {
    format!("https://news.ycombinator.com/item?id={id}")
}

pub struct HackerNews<'a> {
    fetcher: &'a Fetcher,
    base_url: Url,
}

impl<'a> HackerNews<'a> {
    pub fn new(fetcher: &'a Fetcher) -> Self {
        Self::with_base_url(fetcher, Url::parse(ALGOLIA_BASE_URL).expect("valid constant"))
    }

    /// For tests: point at a mock server. `base_url` must end with `/`.
    pub fn with_base_url(fetcher: &'a Fetcher, base_url: Url) -> Self {
        Self { fetcher, base_url }
    }

    /// Discover thread IDs, fetch each thread, and store it verbatim.
    /// A failed listing or thread is logged and counted; the run continues.
    #[instrument(name = "ingest", skip_all, fields(platform = "HackerNews"))]
    pub async fn ingest(&self, pool: &SqlitePool, config: &HackerNewsConfig) -> IngestReport {
        let mut report = IngestReport::default();
        let ids = self.discover(config, &mut report).await;
        report.discovered = ids.len();

        for id in ids {
            let doc = match self.fetch_thread(id).await {
                Ok(doc) => doc,
                Err(error) => {
                    warn!(thread_id = id, %error, "thread fetch failed");
                    report.failed += 1;
                    continue;
                }
            };
            match db::insert_raw_document(pool, &doc).await {
                Ok(InsertOutcome::Inserted) => report.inserted += 1,
                Ok(InsertOutcome::Unchanged) => report.unchanged += 1,
                Err(error) => {
                    warn!(thread_id = id, %error, "storing thread failed");
                    report.failed += 1;
                }
            }
        }

        info!(
            discovered = report.discovered,
            inserted = report.inserted,
            unchanged = report.unchanged,
            failed = report.failed,
            "ingest finished"
        );
        report
    }

    /// Fetch one thread as an unparsed raw document.
    pub async fn fetch_thread(&self, id: u64) -> Result<RawDocument, FetchError> {
        let url = self.endpoint(&format!("items/{id}"));
        let response = self.fetcher.fetch(url.as_str()).await?;
        Ok(RawDocument {
            id: Uuid::new_v4(),
            source_url: canonical_url(id),
            fetch_url: response.url.to_string(),
            source_platform: SourcePlatform::HackerNews,
            fetched_at: Utc::now(),
            http_status: response.status,
            content_type: response.content_type,
            raw_body: response.body,
        })
    }

    /// Thread IDs in a stable order: explicit IDs first, then front page, then searches.
    async fn discover(&self, config: &HackerNewsConfig, report: &mut IngestReport) -> Vec<u64> {
        let mut seen = HashSet::new();
        let mut ids: Vec<u64> = config
            .thread_ids
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect();

        let mut listings = Vec::new();
        if config.front_page {
            let mut url = self.endpoint("search");
            url.query_pairs_mut()
                .append_pair("tags", "front_page")
                .append_pair("hitsPerPage", &config.front_page_limit.to_string());
            listings.push(url);
        }
        for query in &config.search_queries {
            let mut url = self.endpoint("search_by_date");
            url.query_pairs_mut()
                .append_pair("query", query)
                .append_pair("tags", "story")
                .append_pair("hitsPerPage", &config.search_limit.to_string());
            listings.push(url);
        }

        for url in listings {
            match self.listing_ids(&url, config.min_comments).await {
                Ok(found) => ids.extend(found.into_iter().filter(|id| seen.insert(*id))),
                Err(error) => {
                    warn!(%url, %error, "listing fetch failed");
                    report.failed += 1;
                }
            }
        }
        ids
    }

    async fn listing_ids(&self, url: &Url, min_comments: u32) -> Result<Vec<u64>, ListingError> {
        #[derive(Deserialize)]
        struct Page {
            hits: Vec<Hit>,
        }
        #[derive(Deserialize)]
        struct Hit {
            #[serde(rename = "objectID")]
            object_id: String,
            num_comments: Option<u32>,
        }

        let response = self.fetcher.fetch(url.as_str()).await?;
        let page: Page = serde_json::from_str(&response.body)?;
        Ok(page
            .hits
            .into_iter()
            .filter(|hit| hit.num_comments.unwrap_or(0) >= min_comments)
            .filter_map(|hit| hit.object_id.parse().ok())
            .collect())
    }

    fn endpoint(&self, path: &str) -> Url {
        self.base_url.join(path).expect("relative API path")
    }
}

#[derive(Debug, thiserror::Error)]
enum ListingError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("unexpected listing format: {0}")]
    Format(#[from] serde_json::Error),
}
