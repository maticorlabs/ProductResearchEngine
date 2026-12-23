//! The vertical config file (`config/vertical.toml`).

use std::path::Path;

use anyhow::{Context, ensure};
use cluster::ClusterConfig;
use extract::ExtractConfig;
use ingest::FetchConfig;
use ingest::hackernews::HackerNewsConfig;
use serde::Deserialize;

pub const DEFAULT_CONFIG_PATH: &str = "config/vertical.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub vertical: String,
    #[serde(default)]
    pub hackernews: HackerNewsConfig,
    #[serde(default)]
    pub extract: ExtractSettings,
    #[serde(default)]
    pub cluster: ClusterSettings,
    #[serde(default)]
    pub fetch: FetchSettings,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtractSettings {
    pub model: String,
    pub min_item_chars: usize,
    pub batch_max_items: usize,
    pub batch_max_chars: usize,
}

impl Default for ExtractSettings {
    fn default() -> Self {
        let defaults = ExtractConfig::default();
        Self {
            model: "qwen2.5:7b".to_owned(),
            min_item_chars: defaults.min_item_chars,
            batch_max_items: defaults.batch_max_items,
            batch_max_chars: defaults.batch_max_chars,
        }
    }
}

impl ExtractSettings {
    pub fn to_extract_config(&self, vertical: &str, max_batches: Option<usize>) -> ExtractConfig {
        ExtractConfig {
            scope: extract::prompt::scope_for(vertical),
            min_item_chars: self.min_item_chars,
            batch_max_items: self.batch_max_items,
            batch_max_chars: self.batch_max_chars,
            max_batches,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ClusterSettings {
    pub embedding_model: String,
    pub embedding_prefix: String,
    pub synthesis_model: String,
    pub min_pain: i16,
    pub similarity_threshold: f32,
}

impl Default for ClusterSettings {
    fn default() -> Self {
        let defaults = ClusterConfig::default();
        Self {
            embedding_model: "nomic-embed-text".to_owned(),
            embedding_prefix: defaults.embedding_prefix,
            synthesis_model: "qwen2.5:7b".to_owned(),
            min_pain: defaults.min_pain,
            similarity_threshold: defaults.similarity_threshold,
        }
    }
}

impl ClusterSettings {
    pub fn to_cluster_config(&self) -> ClusterConfig {
        ClusterConfig {
            embedding_prefix: self.embedding_prefix.clone(),
            min_pain: self.min_pain,
            similarity_threshold: self.similarity_threshold,
            ..ClusterConfig::default()
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FetchSettings {
    pub requests_per_second: f64,
    pub max_retries: u32,
}

impl Default for FetchSettings {
    fn default() -> Self {
        let defaults = FetchConfig::default();
        Self {
            requests_per_second: defaults.requests_per_second,
            max_retries: defaults.max_retries,
        }
    }
}

impl FetchSettings {
    pub fn to_fetch_config(&self) -> FetchConfig {
        FetchConfig {
            requests_per_second: self.requests_per_second,
            max_retries: self.max_retries,
            ..FetchConfig::default()
        }
    }
}

pub fn load(path: &Path) -> anyhow::Result<Config> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("reading config {}", path.display()))?;
    let config: Config =
        toml::from_str(&text).with_context(|| format!("parsing config {}", path.display()))?;
    ensure!(
        config.fetch.requests_per_second > 0.0 && config.fetch.requests_per_second.is_finite(),
        "fetch.requests_per_second must be a positive number"
    );
    ensure!(
        config.extract.batch_max_items > 0 && config.extract.batch_max_chars > 0,
        "extract.batch_max_items and extract.batch_max_chars must be positive"
    );
    ensure!(!config.extract.model.trim().is_empty(), "extract.model must be set");
    ensure!(
        (0..=10).contains(&config.cluster.min_pain),
        "cluster.min_pain must be between 0 and 10"
    );
    ensure!(
        config.cluster.similarity_threshold > 0.0 && config.cluster.similarity_threshold <= 1.0,
        "cluster.similarity_threshold must be in (0, 1]"
    );
    Ok(config)
}
