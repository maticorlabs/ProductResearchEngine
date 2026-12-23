//! Extraction prompt. Per CLAUDE.md §7 it carries the explicit JSON schema and
//! the null-not-guess instruction.

use crate::thread::Item;

pub use llm::NULL_NOT_GUESS;

/// JSON schema of the model's answer. Also passed to the provider as the
/// structured-output format where supported; Rust validates regardless.
pub const OUTPUT_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "required": ["evidence"],
  "properties": {
    "evidence": {
      "type": "array",
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": ["comment_id", "verbatim_quote", "pain_intensity", "workaround_description", "willingness_to_pay", "competitor_mentions"],
        "properties": {
          "comment_id": { "type": "integer" },
          "verbatim_quote": { "type": ["string", "null"] },
          "pain_intensity": { "type": ["integer", "null"], "minimum": 0, "maximum": 10 },
          "workaround_description": { "type": ["string", "null"] },
          "willingness_to_pay": {
            "type": ["object", "null"],
            "additionalProperties": false,
            "required": ["signal", "quote"],
            "properties": {
              "signal": { "type": "boolean" },
              "quote": { "type": ["string", "null"] }
            }
          },
          "competitor_mentions": {
            "type": ["array", "null"],
            "items": {
              "type": "object",
              "additionalProperties": false,
              "required": ["name", "complaint"],
              "properties": {
                "name": { "type": "string" },
                "complaint": { "type": ["string", "null"] }
              }
            }
          }
        }
      }
    }
  }
}"#;

/// What the model should look for. "unset" means any software pain (Session 3 default).
pub fn scope_for(vertical: &str) -> String {
    let vertical = vertical.trim();
    if vertical.is_empty() || vertical.eq_ignore_ascii_case("unset") {
        "software products and developer tools (any category)".to_owned()
    } else {
        format!("software for this vertical: {vertical}")
    }
}

pub fn system_prompt() -> String {
    format!(
        r#"You extract evidence of real user pain from forum comments for product research.

For each comment, decide whether its author describes pain they (or their team) actually experience: lost time, cost, frustration, a broken or missing tool, a workaround, or willingness to pay. Opinions, jokes, hypotheticals, and pain about unrelated topics produce no evidence. One comment can produce zero, one, or several evidence objects.

Field rules:
- comment_id: the id shown in the comment's [comment_id=N] header.
- verbatim_quote: one or more consecutive sentences copied EXACTLY, character for character, from that comment. Do not fix typos, shorten with "...", merge sentences that are not adjacent, translate, or summarize. If you cannot quote exactly, do not output the object.
- pain_intensity: integer 0-10. 0-2 mild annoyance or hypothetical; 3-5 recurring friction; 6-8 significant time or money cost, or blocked work; 9-10 severe, business-critical, actively seeking or paying for a fix.
- workaround_description: a short description, in your own words, of what the author does today to cope; null if none is described.
- willingness_to_pay: only when THIS SAME comment (the one named by comment_id) mentions paying, a budget, a price, or a paid tool. Then signal is true and quote is the exact sentence copied character for character from this same comment. Never take it from another comment; if another comment mentions paying, give that comment its own evidence object. Otherwise null.
- competitor_mentions: named products or tools the author mentions, each with the author's complaint about it (null complaint if none); null if no product is named.

{NULL_NOT_GUESS}

Respond with a single JSON object and nothing else. If no comment contains evidence, respond with {{"evidence": []}}.

JSON schema of the response:
{OUTPUT_SCHEMA}"#
    )
}

pub fn user_prompt(scope: &str, items: &[&Item]) -> String {
    let mut prompt = format!("Scope: pain related to {scope}.\n\nComments:\n");
    for item in items {
        prompt.push_str(&format!("\n[comment_id={}]\n{}\n", item.id, item.text));
    }
    prompt
}
