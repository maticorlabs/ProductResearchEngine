//! Stage 1 (ingest): fetch raw content and store it verbatim. No parsing of
//! content happens here; that is Stage 2's job.

pub mod fetch;
pub mod hackernews;

pub use fetch::{FetchConfig, FetchError, FetchResponse, Fetcher};
