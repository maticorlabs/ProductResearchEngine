//! Stage 3 end-to-end with a fake embedder and fake chat model, plus a live
//! embedding test against local Ollama.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::Utc;
use cluster::{ClusterConfig, cluster};
use evidence_core::cluster_store as store;
use evidence_core::db;
use evidence_core::{CrossSourceStatus, EvidenceUnit, SourcePlatform};
use llm::{ChatModel, Embedder, GenaiEmbedder, ModelError, NULL_NOT_GUESS};
use serde_json::json;
use sqlx::SqlitePool;
use uuid::Uuid;

/// Looks up each text's vector by the quote it contains.
struct FakeEmbedder {
    vectors: HashMap<&'static str, Vec<f32>>,
    calls: AtomicUsize,
}

impl FakeEmbedder {
    fn new(vectors: &[(&'static str, [f32; 3])]) -> Self {
        Self {
            vectors: vectors.iter().map(|(q, v)| (*q, v.to_vec())).collect(),
            calls: AtomicUsize::new(0),
        }
    }
}

impl Embedder for FakeEmbedder {
    fn name(&self) -> &str {
        "fake-embed"
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, ModelError> {
        self.calls.fetch_add(texts.len(), Ordering::SeqCst);
        Ok(texts
            .iter()
            .map(|t| {
                assert!(t.starts_with("clustering: "), "prefix applied");
                self.vectors
                    .iter()
                    .find(|(q, _)| t.ends_with(*q))
                    .map(|(_, v)| v.clone())
                    .expect("vector for quote")
            })
            .collect())
    }
}

struct FakeChat {
    responses: Mutex<VecDeque<String>>,
    prompts: Mutex<Vec<(String, String)>>,
}

impl FakeChat {
    fn new(responses: Vec<String>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            prompts: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.prompts.lock().unwrap().len()
    }
}

impl ChatModel for FakeChat {
    fn name(&self) -> &str {
        "fake-chat"
    }

    async fn complete(&self, system: &str, user: &str) -> Result<String, ModelError> {
        self.prompts.lock().unwrap().push((system.to_owned(), user.to_owned()));
        Ok(self.responses.lock().unwrap().pop_front().unwrap_or_else(|| "{}".to_owned()))
    }
}

const SLOW_HN: &str = "Our deploys take over an hour every time.";
const SLOW_REDDIT: &str = "Every deploy eats an hour of my day.";
const SLOW_HN_2: &str = "Waiting an hour for deploys kills our momentum.";
const BILLING: &str = "Our invoices are wrong every single month.";
const MILD: &str = "Deploys are a bit slow sometimes.";

fn unit(platform: SourcePlatform, quote: &str, pain: i16) -> EvidenceUnit {
    EvidenceUnit {
        id: Uuid::new_v4(),
        source_url: format!("https://example.com/{}", Uuid::new_v4()),
        source_platform: platform,
        source_timestamp: Utc::now(),
        verbatim_quote: quote.to_owned(),
        pain_intensity: pain,
        workaround_description: None,
        willingness_to_pay: None,
        competitor_mentions: None,
        cluster_id: None,
        extraction_model: "test".to_owned(),
        created_at: Utc::now(),
    }
}

fn embedder() -> FakeEmbedder {
    FakeEmbedder::new(&[
        (SLOW_HN, [1.0, 0.0, 0.0]),
        (SLOW_REDDIT, [0.98, 0.1, 0.0]),
        (SLOW_HN_2, [0.97, 0.05, 0.05]),
        (BILLING, [0.0, 0.0, 1.0]),
        (MILD, [1.0, 0.0, 0.0]),
    ])
}

async fn pool_with(units: &[EvidenceUnit]) -> SqlitePool {
    let pool = db::connect_in_memory().await.unwrap();
    for u in units {
        db::insert_evidence_unit(&pool, u).await.unwrap();
    }
    pool
}

async fn cluster_of(pool: &SqlitePool, evidence_id: Uuid) -> Option<Uuid> {
    let id: Option<String> = sqlx::query_scalar("SELECT cluster_id FROM evidence_units WHERE id = ?")
        .bind(evidence_id.hyphenated())
        .fetch_one(pool)
        .await
        .unwrap();
    id.map(|s| Uuid::parse_str(&s).unwrap())
}

fn synthesis(name: &str, cited: &[Uuid]) -> String {
    json!({
        "name": name,
        "synthesis": "Teams lose an hour per deploy.",
        "cited_evidence_ids": cited.iter().map(|id| id.to_string()).collect::<Vec<_>>()
    })
    .to_string()
}

/// CLAUDE.md Session 4: different platforms → `sufficient`.
#[tokio::test]
async fn units_from_two_platforms_form_a_sufficient_cluster() {
    let hn = unit(SourcePlatform::HackerNews, SLOW_HN, 7);
    let reddit = unit(SourcePlatform::Reddit, SLOW_REDDIT, 8);
    let pool = pool_with(&[hn.clone(), reddit.clone()]).await;
    let chat = FakeChat::new(vec![synthesis("Slow deploys", &[hn.id, reddit.id])]);

    let report = cluster(&pool, &embedder(), &chat, &ClusterConfig::default()).await.unwrap();

    assert_eq!(report.new_clusters, 1);
    assert_eq!(report.sufficient, 1);
    assert_eq!(report.synthesized, 1);
    let id = cluster_of(&pool, hn.id).await.unwrap();
    assert_eq!(cluster_of(&pool, reddit.id).await, Some(id));

    let c = store::get_cluster(&pool, id).await.unwrap().unwrap();
    assert_eq!(c.cross_source_status, CrossSourceStatus::Sufficient);
    assert_eq!(c.name.as_deref(), Some("Slow deploys"));
    assert_eq!(c.synthesis_model.as_deref(), Some("fake-chat"));
    assert_eq!(c.cited_evidence_ids, vec![hn.id, reddit.id]);
    assert_eq!(c.embedding_model.as_deref(), Some("fake-embed"));

    let (system, user) = chat.prompts.lock().unwrap()[0].clone();
    assert!(system.contains(NULL_NOT_GUESS) && system.contains("DIFFERENT platforms"));
    assert!(user.contains(&format!("[evidence_id={}] (HackerNews)", hn.id)));
    assert!(user.contains(&format!("[evidence_id={}] (Reddit)", reddit.id)));
}

/// CLAUDE.md Session 4: same platform → `insufficient`, no conclusion, cap 0.3.
#[tokio::test]
async fn units_from_one_platform_form_an_insufficient_cluster() {
    let a = unit(SourcePlatform::HackerNews, SLOW_HN, 7);
    let b = unit(SourcePlatform::HackerNews, SLOW_HN_2, 9);
    let pool = pool_with(&[a.clone(), b.clone()]).await;
    let chat = FakeChat::new(Vec::new());

    let report = cluster(&pool, &embedder(), &chat, &ClusterConfig::default()).await.unwrap();

    assert_eq!(report.new_clusters, 1);
    assert_eq!(report.insufficient, 1);
    assert_eq!(chat.calls(), 0, "no model may state a conclusion for an insufficient cluster");
    let id = cluster_of(&pool, a.id).await.unwrap();
    assert_eq!(cluster_of(&pool, b.id).await, Some(id));
    let c = store::get_cluster(&pool, id).await.unwrap().unwrap();
    assert_eq!(c.cross_source_status, CrossSourceStatus::InsufficientCrossSourceEvidence);
    assert_eq!(c.name, None);
    assert_eq!(c.synthesis, None);
    assert_eq!(c.cross_source_status.confidence_cap(), 0.3);
}

#[tokio::test]
async fn unrelated_pain_splits_and_low_pain_is_ignored() {
    let deploy = unit(SourcePlatform::HackerNews, SLOW_HN, 7);
    let billing = unit(SourcePlatform::HackerNews, BILLING, 7);
    let mild = unit(SourcePlatform::Reddit, MILD, 5);
    let pool = pool_with(&[deploy.clone(), billing.clone(), mild.clone()]).await;
    let embed = embedder();

    let report = cluster(&pool, &embed, &FakeChat::new(Vec::new()), &ClusterConfig::default())
        .await
        .unwrap();

    assert_eq!(report.new_clusters, 2);
    assert_ne!(cluster_of(&pool, deploy.id).await, cluster_of(&pool, billing.id).await);
    assert_eq!(cluster_of(&pool, mild.id).await, None, "pain 5 is below min_pain");
    assert_eq!(embed.calls.load(Ordering::SeqCst), 2, "pain-5 unit is not embedded");
}

#[tokio::test]
async fn synthesis_that_breaks_the_two_source_rule_is_refused() {
    let hn = unit(SourcePlatform::HackerNews, SLOW_HN, 7);
    let hn2 = unit(SourcePlatform::HackerNews, SLOW_HN_2, 7);
    let reddit = unit(SourcePlatform::Reddit, SLOW_REDDIT, 8);
    let pool = pool_with(&[hn.clone(), hn2.clone(), reddit.clone()]).await;

    let bad_answers = vec![
        // Cites two units, but both from Hacker News.
        synthesis("Slow deploys", &[hn.id, hn2.id]),
        // Cites an id that is not in the cluster.
        synthesis("Slow deploys", &[hn.id, Uuid::new_v4()]),
        // Declines.
        json!({"name": null, "synthesis": null, "cited_evidence_ids": []}).to_string(),
        // Not JSON.
        "Here is a great name: Slow Deploys".to_owned(),
    ];
    for answer in bad_answers {
        // Fresh cluster each time: clear previous run's state.
        sqlx::query("UPDATE evidence_units SET cluster_id = NULL").execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM clusters").execute(&pool).await.unwrap();

        let report = cluster(&pool, &embedder(), &FakeChat::new(vec![answer.clone()]), &ClusterConfig::default())
            .await
            .unwrap();

        assert_eq!(report.sufficient, 1);
        assert_eq!(report.synthesis_rejected, 1, "should refuse: {answer}");
        let c = store::get_cluster(&pool, cluster_of(&pool, hn.id).await.unwrap()).await.unwrap().unwrap();
        assert_eq!(c.name, None);
        assert_eq!(c.synthesis, None);
    }
}

#[tokio::test]
async fn new_unit_joins_existing_cluster_and_can_make_it_sufficient() {
    let hn = unit(SourcePlatform::HackerNews, SLOW_HN, 7);
    let pool = pool_with(&[hn.clone()]).await;
    let first = cluster(&pool, &embedder(), &FakeChat::new(Vec::new()), &ClusterConfig::default())
        .await
        .unwrap();
    assert_eq!((first.new_clusters, first.insufficient), (1, 1));
    let id = cluster_of(&pool, hn.id).await.unwrap();

    // Next night a Reddit unit about the same pain arrives.
    let reddit = unit(SourcePlatform::Reddit, SLOW_REDDIT, 8);
    db::insert_evidence_unit(&pool, &reddit).await.unwrap();
    let chat = FakeChat::new(vec![synthesis("Slow deploys", &[hn.id, reddit.id])]);
    let second = cluster(&pool, &embedder(), &chat, &ClusterConfig::default()).await.unwrap();

    assert_eq!(second.assigned_existing, 1);
    assert_eq!(second.new_clusters, 0);
    assert_eq!(cluster_of(&pool, reddit.id).await, Some(id), "cluster id is stable");
    let c = store::get_cluster(&pool, id).await.unwrap().unwrap();
    assert_eq!(c.cross_source_status, CrossSourceStatus::Sufficient);
    assert_eq!(c.name.as_deref(), Some("Slow deploys"));
}

#[tokio::test]
async fn rerun_does_no_work() {
    let hn = unit(SourcePlatform::HackerNews, SLOW_HN, 7);
    let reddit = unit(SourcePlatform::Reddit, SLOW_REDDIT, 8);
    let pool = pool_with(&[hn.clone(), reddit.clone()]).await;
    cluster(&pool, &embedder(), &FakeChat::new(vec![synthesis("Slow deploys", &[hn.id, reddit.id])]), &ClusterConfig::default())
        .await
        .unwrap();

    let embed = embedder();
    let chat = FakeChat::new(Vec::new());
    let report = cluster(&pool, &embed, &chat, &ClusterConfig::default()).await.unwrap();

    assert_eq!(report.embedded, 0);
    assert_eq!(report.new_clusters + report.assigned_existing, 0);
    assert_eq!(embed.calls.load(Ordering::SeqCst), 0);
    assert_eq!(chat.calls(), 0);
    assert_eq!(report.sufficient, 1);
}

/// Real local embeddings. Needs Ollama with `nomic-embed-text` pulled.
#[tokio::test]
#[ignore = "live model: run with `cargo test -p cluster -- --ignored`"]
async fn live_nomic_embeddings_separate_topics() {
    let embedder = GenaiEmbedder::new("nomic-embed-text").unwrap();
    let texts: Vec<String> = [SLOW_HN, SLOW_REDDIT, BILLING]
        .iter()
        .map(|q| format!("clustering: {q}"))
        .collect();

    let v = embedder.embed(&texts).await.unwrap();

    assert_eq!(v.len(), 3);
    assert_eq!(v[0].len(), 768);
    let same = cluster::similarity::cosine(&v[0], &v[1]);
    let different = cluster::similarity::cosine(&v[0], &v[2]);
    println!("cosine same-topic {same:.3}, different-topic {different:.3}");
    assert!(same > different);
}
