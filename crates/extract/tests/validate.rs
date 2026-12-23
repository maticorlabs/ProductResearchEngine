//! The verbatim rule and schema checks on model output.

use evidence_core::SourcePlatform;
use extract::prompt::{NULL_NOT_GUESS, OUTPUT_SCHEMA, system_prompt, user_prompt};
use extract::thread::{Item, parse_hn_thread};
use extract::validate::{OutputError, validate_output};
use serde_json::json;

const FIXTURE: &str = include_str!("fixtures/hn_thread.json");
const MODEL: &str = "test-model";

fn items() -> Vec<Item> {
    parse_hn_thread(FIXTURE).unwrap().items
}

fn run(units: serde_json::Value) -> extract::validate::Validated {
    let items = items();
    let refs: Vec<&Item> = items.iter().collect();
    let output = json!({ "evidence": units }).to_string();
    validate_output(&output, &refs, SourcePlatform::HackerNews, MODEL).unwrap()
}

fn good_unit() -> serde_json::Value {
    json!({
        "comment_id": 101,
        "verbatim_quote": "We spend a full day every release reconciling changelogs by hand.",
        "pain_intensity": 7,
        "workaround_description": "A shell script and a shared spreadsheet",
        "willingness_to_pay": null,
        "competitor_mentions": [{"name": "ToolA", "complaint": "too expensive for a team of 5"}]
    })
}

#[test]
fn accepts_verbatim_unit_and_fills_provenance_from_the_thread() {
    let v = run(json!([good_unit()]));
    assert!(v.rejections.is_empty(), "{:?}", v.rejections);
    let unit = &v.units[0];

    assert_eq!(unit.source_url, "https://news.ycombinator.com/item?id=101");
    assert_eq!(unit.source_platform, SourcePlatform::HackerNews);
    assert_eq!(unit.source_timestamp.to_rfc3339(), "2026-03-01T12:30:00+00:00");
    assert_eq!(unit.extraction_model, MODEL);
    assert_eq!(unit.pain_intensity, 7);
    assert_eq!(unit.competitor_mentions.as_ref().unwrap()[0].name, "ToolA");
}

#[test]
fn rejects_paraphrased_quote() {
    let mut unit = good_unit();
    unit["verbatim_quote"] = json!("We spend an entire day each release reconciling changelogs manually.");
    let v = run(json!([unit]));
    assert!(v.units.is_empty());
    assert!(v.rejections[0].reason.contains("not an exact substring"));
    assert_eq!(v.rejections[0].item_id, Some(101));
}

#[test]
fn rejects_quote_from_a_different_comment() {
    let mut unit = good_unit();
    unit["comment_id"] = json!(102); // the quote belongs to 101
    let v = run(json!([unit]));
    assert!(v.units.is_empty());
    assert!(v.rejections[0].reason.contains("not an exact substring"));
}

#[test]
fn rejects_unknown_comment_id() {
    let mut unit = good_unit();
    unit["comment_id"] = json!(999);
    let v = run(json!([unit]));
    assert!(v.rejections[0].reason.contains("not in this batch"));
    assert_eq!(v.rejections[0].item_id, None);
}

#[test]
fn rejects_out_of_range_or_missing_pain() {
    for pain in [json!(11), json!(-1), json!(6.5), json!("7"), json!(null)] {
        let mut unit = good_unit();
        unit["pain_intensity"] = pain.clone();
        let v = run(json!([unit]));
        assert!(v.units.is_empty(), "pain {pain} should be rejected");
    }
}

#[test]
fn rejects_null_quote() {
    let mut unit = good_unit();
    unit["verbatim_quote"] = json!(null);
    let v = run(json!([unit]));
    assert!(v.rejections[0].reason.contains("missing or empty"));
}

#[test]
fn whitespace_differences_are_accepted_and_normalized() {
    let mut unit = good_unit();
    // Spans the <p> break in the source, with different whitespace.
    unit["verbatim_quote"] = json!("reconciling changelogs by hand.\nWe tried ToolA  but it's too expensive for a team of 5.");
    let v = run(json!([unit]));
    assert!(v.rejections.is_empty(), "{:?}", v.rejections);
    assert_eq!(
        v.units[0].verbatim_quote,
        "reconciling changelogs by hand. We tried ToolA but it's too expensive for a team of 5."
    );
}

#[test]
fn unverifiable_willingness_to_pay_is_nulled_but_unit_kept() {
    let base = json!({
        "comment_id": 102,
        "verbatim_quote": "I'd happily pay $50/month for something that just works with GitHub.",
        "pain_intensity": 6,
        "workaround_description": null,
        "competitor_mentions": null
    });

    let mut ok = base.clone();
    ok["willingness_to_pay"] = json!({"signal": true, "quote": "I'd happily pay $50/month for something that just works with GitHub."});
    let v = run(json!([ok]));
    assert!(v.units[0].willingness_to_pay.as_ref().unwrap().signal);

    assert!(v.dropped_fields.is_empty());

    let mut paraphrased = base.clone();
    paraphrased["willingness_to_pay"] = json!({"signal": true, "quote": "Would pay $50 a month."});
    let mut from_other_comment = good_unit(); // comment 101 ...
    from_other_comment["willingness_to_pay"] =
        json!({"signal": true, "quote": "I'd happily pay $50/month for something that just works with GitHub."}); // ... quote from 102
    let mut no_quote = base;
    no_quote["willingness_to_pay"] = json!({"signal": true, "quote": null});

    for unit in [paraphrased, from_other_comment, no_quote] {
        let v = run(json!([unit]));
        assert_eq!(v.units.len(), 1, "verified pain quote is kept");
        assert!(v.units[0].willingness_to_pay.is_none(), "unverified WTP is not stored");
        assert!(v.rejections.is_empty());
        assert_eq!(v.dropped_fields.len(), 1, "the dropped field is reported");
        assert!(v.dropped_fields[0].reason.starts_with("willingness_to_pay dropped"));
    }
}

#[test]
fn one_bad_unit_does_not_sink_the_batch() {
    let mut bad = good_unit();
    bad["verbatim_quote"] = json!("made up");
    let v = run(json!([good_unit(), bad]));
    assert_eq!(v.units.len(), 1);
    assert_eq!(v.rejections.len(), 1);
}

#[test]
fn empty_evidence_is_valid_and_garbage_is_not() {
    assert!(run(json!([])).units.is_empty());

    let items = items();
    let refs: Vec<&Item> = items.iter().collect();
    let fenced = "```json\n{\"evidence\": []}\n```";
    assert!(validate_output(fenced, &refs, SourcePlatform::HackerNews, MODEL).is_ok());
    assert!(matches!(
        validate_output("Sure! Here you go", &refs, SourcePlatform::HackerNews, MODEL),
        Err(OutputError::Json(_))
    ));
    assert!(matches!(
        validate_output(r#"{"units": []}"#, &refs, SourcePlatform::HackerNews, MODEL),
        Err(OutputError::Shape)
    ));
}

#[test]
fn prompt_carries_schema_and_null_instruction() {
    let system = system_prompt();
    assert!(system.contains(NULL_NOT_GUESS));
    assert!(system.contains(OUTPUT_SCHEMA));
    serde_json::from_str::<serde_json::Value>(OUTPUT_SCHEMA).expect("schema is valid JSON");

    let items = items();
    let refs: Vec<&Item> = items.iter().take(2).collect();
    let user = user_prompt("developer tools", &refs);
    assert!(user.contains("[comment_id=100]") && user.contains("[comment_id=101]"));
}
