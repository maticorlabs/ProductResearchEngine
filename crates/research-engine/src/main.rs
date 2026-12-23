mod config;

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use ingest::Fetcher;
use ingest::hackernews::HackerNews;
use sqlx::SqlitePool;
use tracing::info;
use tracing_subscriber::EnvFilter;

const DEFAULT_DATABASE_URL: &str = "sqlite:data/dev.db";
const USAGE: &str = "usage:
  research-engine                      apply migrations only
  research-engine ingest  [--config <path>]
  research-engine extract [--config <path>] [--source-url <url>] [--max-batches <n>]
  research-engine cluster [--config <path>]";

enum Command {
    /// Open the database and apply migrations.
    Migrate,
    /// Stage 1: fetch Hacker News threads and store them verbatim.
    Ingest { config: PathBuf },
    /// Stage 2: raw threads → validated Evidence Units.
    Extract {
        config: PathBuf,
        source_url: Option<String>,
        max_batches: Option<usize>,
    },
    /// Stage 3: Evidence Units → pain clusters (two-source rule).
    Cluster { config: PathBuf },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let command = parse_args(std::env::args().skip(1))?;

    let url = std::env::var("DATABASE_URL").unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_owned());
    ensure_parent_dir(&url)?;
    let pool = evidence_core::db::connect(&url)
        .await
        .with_context(|| format!("opening database {url}"))?;
    info!(%url, "database ready, migrations applied");

    let result = match command {
        Command::Migrate => Ok(()),
        Command::Ingest { config } => run_ingest(&pool, &config).await,
        Command::Extract {
            config,
            source_url,
            max_batches,
        } => run_extract(&pool, &config, source_url.as_deref(), max_batches).await,
        Command::Cluster { config } => run_cluster(&pool, &config).await,
    };
    pool.close().await;
    result
}

fn parse_args(mut args: impl Iterator<Item = String>) -> anyhow::Result<Command> {
    let Some(name) = args.next() else {
        return Ok(Command::Migrate);
    };
    if !matches!(name.as_str(), "ingest" | "extract" | "cluster") {
        bail!("unknown command {name:?}\n{USAGE}");
    }

    let mut config = PathBuf::from(config::DEFAULT_CONFIG_PATH);
    let mut source_url = None;
    let mut max_batches = None;
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match (name.as_str(), arg.as_str()) {
            (_, "--config") => config = value()?.into(),
            ("extract", "--source-url") => source_url = Some(value()?),
            ("extract", "--max-batches") => {
                max_batches = Some(value()?.parse().context("--max-batches must be a number")?);
            }
            _ => bail!("unknown argument {arg:?} for {name}\n{USAGE}"),
        }
    }

    Ok(match name.as_str() {
        "ingest" => Command::Ingest { config },
        "cluster" => Command::Cluster { config },
        _ => Command::Extract {
            config,
            source_url,
            max_batches,
        },
    })
}

async fn run_cluster(pool: &SqlitePool, config_path: &Path) -> anyhow::Result<()> {
    let config = config::load(config_path)?;
    let c = &config.cluster;
    info!(
        embedding_model = %c.embedding_model,
        synthesis_model = %c.synthesis_model,
        min_pain = c.min_pain,
        threshold = c.similarity_threshold,
        "starting cluster"
    );

    let embedder = llm::GenaiEmbedder::new(&c.embedding_model)?;
    let chat = cluster::synthesis_model(&c.synthesis_model)?;
    let r = cluster::cluster(pool, &embedder, &chat, &c.to_cluster_config()).await?;

    println!(
        "cluster ({} / {}): embedded {}, eligible {}, assigned to existing {}, new clusters {}, \
         sufficient {}, insufficient {}, synthesized {}, synthesis refused {}, synthesis failed {}",
        c.embedding_model,
        c.synthesis_model,
        r.embedded,
        r.eligible,
        r.assigned_existing,
        r.new_clusters,
        r.sufficient,
        r.insufficient,
        r.synthesized,
        r.synthesis_rejected,
        r.synthesis_failed,
    );
    Ok(())
}

async fn run_extract(
    pool: &SqlitePool,
    config_path: &Path,
    source_url: Option<&str>,
    max_batches: Option<usize>,
) -> anyhow::Result<()> {
    let config = config::load(config_path)?;
    let settings = config.extract.to_extract_config(&config.vertical, max_batches);
    info!(vertical = %config.vertical, model = %config.extract.model, scope = %settings.scope, "starting extract");

    let model = extract::extraction_model(&config.extract.model)?;
    let r = extract::extract(pool, &model, &settings, source_url).await?;

    println!(
        "extract ({}): documents {}, items {} (already done {}, too short {}, too long {}), \
         batches {} (failed {}), units inserted {}, duplicate {}, rejected {}, fields dropped {}",
        config.extract.model,
        r.documents,
        r.items_considered,
        r.items_already_done,
        r.items_too_short,
        r.items_too_long,
        r.batches,
        r.failed_batches,
        r.units_inserted,
        r.units_duplicate,
        r.rejected,
        r.fields_dropped,
    );
    Ok(())
}

async fn run_ingest(pool: &SqlitePool, config_path: &Path) -> anyhow::Result<()> {
    let config = config::load(config_path)?;
    info!(vertical = %config.vertical, config = %config_path.display(), "starting ingest");

    let fetcher = Fetcher::new(config.fetch.to_fetch_config())?;
    let report = HackerNews::new(&fetcher).ingest(pool, &config.hackernews).await;

    println!(
        "hackernews: discovered {}, inserted {}, unchanged {}, failed {}",
        report.discovered, report.inserted, report.unchanged, report.failed
    );
    Ok(())
}

/// SQLite creates the database file on demand but not its directory.
fn ensure_parent_dir(url: &str) -> anyhow::Result<()> {
    let path = url
        .trim_start_matches("sqlite://")
        .trim_start_matches("sqlite:");
    if path.starts_with(":memory:") {
        return Ok(());
    }
    if let Some(parent) = Path::new(path).parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    Ok(())
}
