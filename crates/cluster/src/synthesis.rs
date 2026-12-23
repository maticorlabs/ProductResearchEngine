//! Cluster naming and synthesis. Only ever called for clusters Rust has
//! already marked `sufficient`; the model's answer is then re-checked here
//! before anything is stored (CLAUDE.md §4 Session 4).

use std::collections::{HashMap, HashSet};

use evidence_core::{ClusterMember, SourcePlatform};
use llm::{NULL_NOT_GUESS, strip_code_fence};
use serde_json::Value;
use uuid::Uuid;

pub const SYNTHESIS_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["name", "synthesis", "cited_evidence_ids"],
  "properties": {
    "name": { "type": ["string", "null"] },
    "synthesis": { "type": ["string", "null"] },
    "cited_evidence_ids": { "type": "array", "items": { "type": "string" } }
  }
}"#;

const MAX_NAME_CHARS: usize = 120;

pub fn system_prompt() -> String {
    format!(
        r#"You name and summarize a cluster of user-pain evidence for product research. Each piece of evidence is a verbatim quote from a public discussion, tagged with its evidence_id and source platform.

Rules:
- State only what the quotes themselves show. No product ideas, market sizing, recommendations, or speculation.
- A conclusion is allowed only if it is supported by at least two quotes from DIFFERENT platforms. Cite every quote you rely on in cited_evidence_ids, copying the evidence_id exactly. Cite at least one quote from each of at least two different platforms.
- name: at most 8 words naming the shared pain (a problem, not a solution).
- synthesis: 1-3 sentences describing the shared pain as the quotes express it.
- If the quotes do not share a common pain that is supported on two different platforms, return null for name and synthesis and an empty cited_evidence_ids.

{NULL_NOT_GUESS}

Respond with a single JSON object and nothing else.

JSON schema of the response:
{SYNTHESIS_SCHEMA}"#
    )
}

pub fn user_prompt(members: &[ClusterMember]) -> String {
    let mut prompt = String::from("Evidence in this cluster:\n");
    for m in members {
        prompt.push_str(&format!(
            "\n[evidence_id={}] ({:?})\n\"{}\"\n",
            m.evidence_id, m.source_platform, m.verbatim_quote
        ));
    }
    prompt
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synthesis {
    pub name: String,
    pub synthesis: String,
    pub cited_evidence_ids: Vec<Uuid>,
}

/// Re-check the model's answer against the cluster's actual members.
/// `Err` carries the reason it was refused.
pub fn validate_synthesis(output: &str, members: &[ClusterMember]) -> Result<Synthesis, String> {
    let value: Value = serde_json::from_str(strip_code_fence(output))
        .map_err(|e| format!("output is not valid JSON: {e}"))?;

    let text = |field: &str| {
        value
            .get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (Some(name), Some(synthesis)) = (text("name"), text("synthesis")) else {
        return Err("model returned no name or synthesis (declined or insufficient)".to_owned());
    };
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("name longer than {MAX_NAME_CHARS} characters"));
    }

    let platform_of: HashMap<Uuid, SourcePlatform> =
        members.iter().map(|m| (m.evidence_id, m.source_platform)).collect();
    let raw_cited = value
        .get("cited_evidence_ids")
        .and_then(Value::as_array)
        .ok_or("cited_evidence_ids missing or not an array")?;

    let mut cited = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_cited {
        let id = raw
            .as_str()
            .and_then(|s| Uuid::parse_str(s.trim()).ok())
            .ok_or_else(|| format!("cited id {raw} is not a UUID"))?;
        if !platform_of.contains_key(&id) {
            return Err(format!("cited id {id} is not a member of this cluster"));
        }
        if seen.insert(id) {
            cited.push(id);
        }
    }
    if cited.len() < 2 {
        return Err("fewer than two distinct evidence units cited".to_owned());
    }
    let platforms: HashSet<SourcePlatform> = cited.iter().map(|id| platform_of[id]).collect();
    if platforms.len() < 2 {
        return Err("cited evidence comes from only one platform".to_owned());
    }

    Ok(Synthesis {
        name,
        synthesis,
        cited_evidence_ids: cited,
    })
}
