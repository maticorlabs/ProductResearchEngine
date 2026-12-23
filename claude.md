# Project: Evidence-First Product Research Engine (Rust)

## 0. What you are building, and what you are NOT building

You are building an **evidence-first product research engine** for a single vertical in the software industry. The vertical will be specified before implementation begins.

**You are NOT building** a general-purpose “daily AI research report” tool. Generic report generators are commoditized and have a trust problem: AI summaries without auditable sources are validation theater, not research.

**You ARE building** a system whose primary output is a **queryable evidence database** where every claim is traceable to a verbatim source, and whose secondary output is an **adversarial analysis layer** that actively tries to falsify opportunities, not just confirm them.

The core product principles are:

1. **Evidence-first, not conclusion-first.** Every output must cite at least two independent evidence units (source URL + verbatim quote) before any conclusion is stated. If the evidence is insufficient, the system must say so, not hallucinate confidence.
2. **Falsification is a feature.** For every clustered pain point, the system must run checks designed to kill the opportunity: existing solutions, workaround sufficiency, and signal decay. Confidence scores must be able to go down.
3. **Narrow before wide.** The first build targets one vertical. Generalization is a later concern. Optimize for signal-to-noise ratio, not source count.
4. **The Agent is an internal component, not the product.** The product is the evidence layer and the interview pipeline. The LLM’s role is extraction, classification, and clustering—not free-form report writing.

## 1. Core domain model: Evidence Units, not Reports

Design the entire system around the **Evidence Unit**. This is the atomic unit of the product.

An Evidence Unit MUST contain at minimum:

| Field | Type | Required | Notes |
|---|---|---|---|
| `id` | UUID | yes | |
| `source_url` | TEXT | yes | Canonical URL of the discussion |
| `source_platform` | ENUM | yes | `HackerNews`, `Reddit`, `GitHubIssue`, `ProductHunt`, `Other` |
| `source_timestamp` | TIMESTAMP | yes | When the original content was posted |
| `verbatim_quote` | TEXT | yes | The exact sentence(s) expressing pain, workaround, or budget signal |
| `pain_intensity` | SMALLINT (0–10) | yes | Model-scored, but always inspectable and overridable |
| `workaround_description` | TEXT | nullable | What the person is doing today to cope |
| `willingness_to_pay_signal` | BOOLEAN + TEXT | nullable | `true` if budget/paid-tool mention; include the quote |
| `competitor_mentions` | JSONB | nullable | Array of `{name, complaint}` |
| `cluster_id` | UUID | nullable | Assigned during clustering, not ingestion |
| `extraction_model` | TEXT | yes | Which model produced this unit (for auditability) |
| `created_at` | TIMESTAMP | yes | |

**Hard rule:** No downstream process may generate a “summary” or “insight” that is not backed by at least two Evidence Units from **different source platforms** (e.g., one HN thread and one Reddit thread, not two comments in the same thread).

## 2. Technology stack (Rust)

Use the following crates. Do not substitute without explicit discussion.

### Async runtime and scheduling
- **`tokio`** (full features) — runtime for all async work.
- **`apalis` + `apalis-cron`** — background job framework with durability, retries, and cron scheduling. This is the correct choice because each daily research run is a durable unit of work that must survive crashes and retry on failure. `tokio-cron-scheduler` is acceptable only for non-durable auxiliary tasks (e.g., cache refresh), not for the main ingestion pipeline[reference:0].

### HTTP fetching and parsing
- **`reqwest`** (with `rustls-tls`, `gzip`, `brotli`) — HTTP transport layer. Reuse a single client per worker group for connection pooling[reference:1].
- **`scraper`** — HTML parsing. Use this for all static targets.
- **`headless_chrome`** — **only as a selective fallback** for JavaScript-rendered pages. Do not make headless browsing the default path. Start with plain HTTP, escalate only when the target data is absent from server HTML[reference:2].

### Data processing
- **`polars`** (lazy feature) — DataFrame operations for clustering prep, deduplication, and time-series analysis of signal volume. Polars is the recommended choice for mid-sized analytical workloads in Rust[reference:3].
- **`serde` + `serde_json`** — serialization for all boundaries (API payloads, evidence units, model outputs).

### LLM access
- **`genai`** (v0.4+) — single ergonomic API across Gemini, Groq, and Ollama. This crate natively supports all three providers you need and provides a normalized chat interface. Use it instead of writing separate clients[reference:4].
- **`rig`** (optional, only if agentic orchestration becomes necessary) — a higher-level LLM application framework with agent workflows, RAG, and structured extraction. Start **without** Rig. Add it only if the multi-step extraction/clustering pipeline becomes too complex to manage with `genai` alone. Rig is powerful but introduces churn; `genai` is sufficient for the MVP[reference:5].

### Web framework (API layer)
- **`axum`** — the HTTP API for querying evidence and clusters. Axum is the modern async-first choice with strong Tower ecosystem integration and good performance. Actix Web is also acceptable if raw throughput is the priority, but Axum is preferred for ergonomics and composability[reference:6].

### Database
- **`sqlx`** (SQLite, runtime-tokio-rustls) — async, compile-time-verified SQL. SQLite is sufficient for the single-vertical MVP and keeps the deployment simple. Use SQLx over an ORM because the evidence schema is explicit and the queries are analytical; compile-time checking catches schema drift early[reference:7].

### Observability
- **`tracing` + `tracing-subscriber`** — structured logging for every pipeline stage (fetch → extract → cluster → falsify). Every Evidence Unit should log its extraction model, latency, and source.
- **`metrics`** (optional) — if you need Prometheus-compatible metrics later.

## 3. Pipeline architecture (four stages, strict separation)

The pipeline must be built as four **separate, independently testable stages**. Do not collapse them into a single job.

### Stage 1: Ingest (fetch raw content)
- Input: a list of source targets (HN front page + specific threads, subreddit JSON endpoints, GitHub Issues via API, Product Hunt pages).
- Output: raw HTML/JSON blobs stored in SQLite with `(source_url, fetched_at, raw_body)`.
- Rules: rate-limit per domain; retry with exponential backoff; never parse in this stage. Headless browser is used **only** if the raw HTML lacks the target content after a static fetch.

### Stage 2: Extract (raw content → Evidence Units)
- Input: raw blobs from Stage 1.
- Output: validated Evidence Units (see domain model).
- Model routing: use **Groq or local Ollama** for this stage. The task is classification and structured extraction, not deep reasoning. This keeps cost and latency low. Use a strict JSON schema output. If the model cannot extract a `verbatim_quote`, discard the unit—do not allow paraphrase in this field.
- Hard rule: every Evidence Unit must pass schema validation before insertion. Failed units go to a dead-letter table, not silently dropped.

### Stage 3: Cluster (Evidence Units → Pain Clusters)
- Input: Evidence Units with `pain_intensity >= threshold` (start with 6/10).
- Output: Clusters, where each cluster is a set of Evidence Units sharing a semantic pain theme. Use embeddings (via `genai`’s embedding support) for semantic grouping, then **Gemini** for cross-source synthesis and cluster naming.
- **Critical constraint:** Gemini may only state a cluster conclusion if the cluster contains Evidence Units from at least two distinct `source_platform` values. If this condition is not met, the cluster is marked `insufficient_cross_source_evidence` and its confidence is capped at 0.3.

### Stage 4: Falsify (Cluster → Adversarial Report)
- Input: Clusters from Stage 3.
- Output: A structured **Opportunity Assessment** with a confidence score that can go down.
- Run three mandatory checks for every cluster:
  1. **Existing-solution check**: Query Product Hunt, G2, and GitHub for tools addressing the same pain. If mature solutions exist with positive reviews, deduct confidence and record the competitor.
  2. **Workaround-sufficiency check**: If Evidence Units describe a free/cheap workaround that users say “works fine,” deduct confidence. The pain may not be urgent enough to pay for.
  3. **Decay check**: Compare discussion volume for the cluster over the past 6 months (using `polars` time-series aggregation). If volume is flat or declining, deduct confidence.
- The output is a JSON object with: `cluster_id`, `confidence_score` (0.0–1.0), `supporting_evidence_ids`, `disconfirming_signals` (array), `recommended_next_step` (either `interview` or `discard`).

## 4. Build order for Claude Code

Follow this sequence strictly. Do not build the API or UI before Stage 2 is producing validated Evidence Units.

### Session 1: Skeleton + Domain Model + Database
1. Initialize a Cargo workspace with a binary crate (`research-engine`) and a library crate (`evidence-core`).
2. Define the `EvidenceUnit`, `Cluster`, and `OpportunityAssessment` structs with `serde` derives.
3. Set up SQLite migrations with `sqlx` for the three tables. Include indexes on `source_platform`, `pain_intensity`, and `cluster_id`.
4. Write a smoke test that inserts and retrieves an Evidence Unit.

**Verify by:** `cargo test` passes, and `sqlite3` shows the expected schema.

### Session 2: Ingest stage (one source, end-to-end)
1. Implement a fetcher for **Hacker News** only (the Firebase API or the Algolia search API). Do not add other sources yet.
2. Store raw responses in the ingest table.
3. Implement rate limiting and a retry wrapper with `tower` middleware.
4. Write an integration test that fetches a known HN thread and asserts the raw body is non-empty.

**Verify by:** running the ingest job manually produces rows in the raw table with no duplicates.

### Session 3: Extract stage (Groq/Ollama → Evidence Units)
1. Integrate `genai` with Groq (or Ollama if you want zero API cost during development).
2. Write a prompt that takes raw text and returns a JSON array of Evidence Units. Include a strict JSON schema in the prompt and validate the output in Rust.
3. Route failed extractions to a dead-letter table with the raw input and the model error.
4. Write a unit test with a fixture raw thread and assert that at least one Evidence Unit is produced with a non-empty `verbatim_quote`.

**Verify by:** running Stage 1 → Stage 2 on a single HN thread produces validated Evidence Units in SQLite.

### Session 4: Cluster stage (Gemini + cross-source constraint)
1. Add the embedding step using `genai`’s embedding support. Store embeddings in a separate table.
2. Implement a simple cosine-similarity clustering pass (no need for HDBSCAN yet; a threshold-based grouping is sufficient for the MVP).
3. Integrate Gemini for cluster naming and synthesis, with the **two-source constraint** enforced in the prompt and re-validated in Rust after the response.
4. Write a test with two Evidence Units from different platforms and assert that the cluster is marked `sufficient`, and a test with two units from the same platform and assert it is marked `insufficient`.

**Verify by:** the cluster table contains at least one cluster with `cross_source_status = 'sufficient'`.

### Session 5: Falsify stage (adversarial checks)
1. Implement the three checks as separate functions. For the existing-solution check, start with a GitHub search API query (do not attempt G2/Product Hunt scraping yet—use manual input for the MVP if needed).
2. The decay check uses `polars` to aggregate Evidence Unit counts per month for the cluster’s source URLs.
3. Assemble the `OpportunityAssessment` and store it. The confidence score must be computed as a transparent weighted deduction from 1.0, not a model-generated number.

**Verify by:** a cluster with a known competitor mention receives a lower confidence score than an equivalent cluster without one.

### Session 6: Minimal API + query layer
1. Expose `GET /evidence/{id}`, `GET /clusters`, and `GET /clusters/{id}/assessment` via `axum`.
2. Every response must include `supporting_evidence` with `source_url` and `verbatim_quote` inline. Do not return conclusions without evidence in the same response.
3. Write a request test that asserts the response contains at least one evidence quote when an assessment exists.

**Verify by:** `curl` returns a cluster with traceable evidence.

### Session 7: Scheduling
1. Wrap the Stage 1 → Stage 2 → Stage 3 → Stage 4 pipeline as a single `apalis` job.
2. Register a cron schedule for `0 0 0 * * *` (midnight, seconds-first) using `apalis-cron`.
3. Ensure the job is durable: if the process crashes mid-run, the job resumes or restarts cleanly without duplicate Evidence Units.

**Verify by:** killing the process mid-run and restarting produces no duplicate evidence rows (use an idempotency key on `(source_url, verbatim_quote_hash)`).

## 5. What to explicitly defer (do not build in v1)

- **Multi-vertical support.** Hard-code the vertical in a config file. Generalization is a v2 concern.
- **UI.** The API + `sqlite3` queries are sufficient for the first month. A UI is a distraction until the evidence quality is proven.
- **Multi-source expansion.** HN + one Reddit subreddit is enough for v1. Adding 20 sources before the extraction quality is calibrated is a trap.
- **Interview pipeline automation.** The v1 output should include a `recommended_next_step` of `interview`, but the outreach message generation and conversation tracking are v1.5 features.
- **Rig-based agentic orchestration.** Use `genai` for direct model calls. Add `rig` only if the pipeline becomes unmanageable without an agent runtime.

## 6. Definition of done for the MVP

The MVP is done when, for one vertical, a midnight run produces at least **three Opportunity Assessments** where:

1. Every assessment cites at least two Evidence Units from different platforms.
2. Every Evidence Unit contains a clickable `source_url` and a verbatim quote that can be verified by a human in under 30 seconds.
3. At least one assessment has a `confidence_score` below 0.5 due to a disconfirming signal (a competitor, a sufficient workaround, or decay).
4. The pipeline survives a mid-run crash without data corruption or duplicate evidence.

If the first run produces only high-confidence opportunities, the falsification layer is not working. The system should be **skeptical by default**.

## 7. Working agreement with Claude Code

- **Use Plan Mode for every non-trivial task.** Explore the relevant files, produce a plan, and wait for approval before writing code.
- **Every task prompt must include a verification step** (a test, a `cargo check`, or a manual command). Do not mark a task complete without evidence of verification.
- **Keep changes small and reviewable.** Prefer multiple small commits over one large diff. If a task requires more than 3 files of changes, break it down.
- **When correcting a mistake, after two failed attempts, stop and rewrite the prompt** with what was learned. Do not loop on the same error.
- **Never paraphrase in `verbatim_quote`.** If a model output cannot produce an exact quote, discard the unit. This is a hard rule.
- **Use `tracing` spans** around each pipeline stage so that a slow or failing stage is immediately visible in logs.
- **All prompts that call an LLM must include the JSON schema explicitly** and the instruction: “If the evidence is insufficient to fill a required field, return `null` for that field—do not guess.”