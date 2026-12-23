//! Validate model output into Evidence Units. Nothing the model says is stored
//! until it passes these checks; anything that fails becomes a `Rejection`.
//!
//! The only normalization applied is whitespace collapsing (HTML rendering
//! collapses whitespace too, so a browser find on the permalink still matches).
//! Quotes are never repaired: a quote that is not an exact substring of its
//! comment is rejected.

use std::collections::HashMap;

use chrono::Utc;
use evidence_core::{CompetitorMention, EvidenceUnit, SourcePlatform, WillingnessToPay};
use serde_json::Value;
use uuid::Uuid;

use crate::thread::Item;

#[derive(Debug, thiserror::Error)]
pub enum OutputError {
    #[error("model output is not valid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("model output has no top-level \"evidence\" array")]
    Shape,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// The item the unit claimed to come from, if it named a known one.
    pub item_id: Option<u64>,
    pub reason: String,
    /// The offending unit exactly as the model produced it.
    pub unit_json: String,
}

#[derive(Debug, Default)]
pub struct Validated {
    pub units: Vec<EvidenceUnit>,
    /// Units discarded entirely (e.g. a non-verbatim `verbatim_quote`).
    pub rejections: Vec<Rejection>,
    /// Units kept, but with an optional field set to null because it failed
    /// verification (e.g. a willingness-to-pay quote from another comment).
    pub dropped_fields: Vec<Rejection>,
}

/// Collapse every whitespace run to one space and trim.
pub fn normalize_ws(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Validate one batch's output against the items that were sent.
pub fn validate_output(
    output: &str,
    items: &[&Item],
    platform: SourcePlatform,
    extraction_model: &str,
) -> Result<Validated, OutputError> {
    let parsed: Value = serde_json::from_str(strip_code_fence(output))?;
    let units = parsed
        .get("evidence")
        .and_then(Value::as_array)
        .ok_or(OutputError::Shape)?;

    let by_id: HashMap<u64, &Item> = items.iter().map(|i| (i.id, *i)).collect();
    let mut validated = Validated::default();
    for raw in units {
        match validate_unit(raw, &by_id, platform, extraction_model) {
            Ok((unit, dropped)) => {
                if let Some(reason) = dropped {
                    validated.dropped_fields.push(Rejection {
                        item_id: unit_item_id(raw),
                        reason,
                        unit_json: raw.to_string(),
                    });
                }
                validated.units.push(unit);
            }
            Err((item_id, reason)) => validated.rejections.push(Rejection {
                item_id,
                reason,
                unit_json: raw.to_string(),
            }),
        }
    }
    Ok(validated)
}

type UnitError = (Option<u64>, String);

fn unit_item_id(raw: &Value) -> Option<u64> {
    match raw.get("comment_id") {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

/// On success, also returns the reason an optional field was dropped, if any.
fn validate_unit(
    raw: &Value,
    items: &HashMap<u64, &Item>,
    platform: SourcePlatform,
    extraction_model: &str,
) -> Result<(EvidenceUnit, Option<String>), UnitError> {
    let fail = |id: Option<u64>, reason: &str| Err((id, reason.to_owned()));
    let Some(obj) = raw.as_object() else {
        return fail(None, "unit is not a JSON object");
    };

    // comment_id: integer, or a string of digits from weaker models.
    let Some(comment_id) = unit_item_id(raw) else {
        return fail(None, "comment_id missing or not an integer");
    };
    let Some(item) = items.get(&comment_id) else {
        return fail(None, &format!("comment_id {comment_id} was not in this batch"));
    };
    let id = Some(comment_id);
    let source_text = normalize_ws(&item.text);

    let quote = match obj.get("verbatim_quote") {
        Some(Value::String(s)) => normalize_ws(s),
        _ => String::new(),
    };
    if quote.is_empty() {
        return fail(id, "verbatim_quote is missing or empty");
    }
    if !source_text.contains(&quote) {
        return fail(id, "verbatim_quote is not an exact substring of the comment");
    }

    let pain = obj.get("pain_intensity").and_then(Value::as_i64);
    let Some(pain) = pain.filter(|p| (0..=10).contains(p)) else {
        return fail(id, "pain_intensity missing, not an integer, or outside 0-10");
    };

    // willingness_to_pay is optional supporting evidence. If it cannot be
    // verified it is set to null and reported; the verified pain quote is kept.
    let (willingness_to_pay, dropped) = match obj.get("willingness_to_pay") {
        None | Some(Value::Null) => (None, None),
        Some(Value::Object(wtp)) => match wtp.get("signal").and_then(Value::as_bool) {
            Some(false) => (None, None),
            Some(true) => {
                let wtp_quote = wtp.get("quote").and_then(Value::as_str).map(normalize_ws);
                match wtp_quote.filter(|q| !q.is_empty()) {
                    Some(q) if source_text.contains(&q) => (
                        Some(WillingnessToPay {
                            signal: true,
                            quote: Some(q),
                        }),
                        None,
                    ),
                    Some(_) => (None, Some("willingness_to_pay dropped (unit kept): quote is not an exact substring of the comment")),
                    None => (None, Some("willingness_to_pay dropped (unit kept): signal is true but there is no quote")),
                }
            }
            None => (None, Some("willingness_to_pay dropped (unit kept): signal missing or not a boolean")),
        },
        Some(_) => (None, Some("willingness_to_pay dropped (unit kept): not an object or null")),
    };

    let competitor_mentions = match obj.get("competitor_mentions") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) => {
            let mut mentions = Vec::new();
            for entry in list {
                let name = entry.get("name").and_then(Value::as_str).map(str::trim);
                // A mention without a name carries no information; skip it.
                let Some(name) = name.filter(|n| !n.is_empty()) else { continue };
                mentions.push(CompetitorMention {
                    name: name.to_owned(),
                    complaint: non_empty(entry.get("complaint")),
                });
            }
            (!mentions.is_empty()).then_some(mentions)
        }
        Some(_) => return fail(id, "competitor_mentions is not an array or null"),
    };

    let unit = EvidenceUnit {
        id: Uuid::new_v4(),
        source_url: item.permalink(),
        source_platform: platform,
        source_timestamp: item.created_at,
        verbatim_quote: quote,
        pain_intensity: pain as i16,
        workaround_description: non_empty(obj.get("workaround_description")),
        willingness_to_pay,
        competitor_mentions,
        cluster_id: None,
        extraction_model: extraction_model.to_owned(),
        created_at: Utc::now(),
    };
    Ok((unit, dropped.map(str::to_owned)))
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Some models wrap JSON in a Markdown code fence; that wrapper is not content.
fn strip_code_fence(output: &str) -> &str {
    let trimmed = output.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    rest.strip_suffix("```").unwrap_or(rest).trim()
}
