# Product Research Engine

An evidence-first product research engine in Rust. It turns public discussions into a queryable database of customer pain points, where each claim traces back to a source URL and a verbatim quote.

> **Status: in development.** Ingestion, extraction and clustering are implemented. The falsification stage is specified in [claude.md](claude.md) but is not available as a command yet.

## Pipeline

1. **Ingest**: fetch Hacker News threads and store them verbatim
2. **Extract**: turn raw threads into validated Evidence Units using an LLM
3. **Cluster**: group Evidence Units into pain clusters under a two-source rule

## Quick start

Requires a recent stable Rust toolchain. Set the vertical and model options in `config/vertical.toml`.

```powershell
cargo run -p research-engine
cargo run -p research-engine -- ingest
cargo run -p research-engine -- extract
cargo run -p research-engine -- cluster
```

The first command only applies database migrations. The database defaults to `data/dev.db`; set `DATABASE_URL` to change it.

## Project layout

| Crate | Purpose |
|---|---|
| `evidence-core` | Evidence model and database |
| `ingest` | Source fetching |
| `extract` | Evidence extraction and validation |
| `cluster` | Pain-point clustering |
| `llm` | Model access |
| `research-engine` | Command-line application |

## Tests

```powershell
cargo test --workspace
```

## Tech stack

Rust, Tokio, SQLx, SQLite, Tracing
