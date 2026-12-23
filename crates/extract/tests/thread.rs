use chrono::{TimeZone, Utc};
use extract::thread::{html_to_text, parse_hn_thread};

const FIXTURE: &str = include_str!("fixtures/hn_thread.json");

#[test]
fn flattens_thread_depth_first_and_skips_deleted() {
    let thread = parse_hn_thread(FIXTURE).unwrap();

    assert_eq!(thread.story_id, 100);
    assert_eq!(thread.title.as_deref(), Some("Ask HN: How do you manage release notes?"));
    let ids: Vec<u64> = thread.items.iter().map(|i| i.id).collect();
    // 100 = story text; 103 is deleted but its reply 104 is kept.
    assert_eq!(ids, [100, 101, 102, 104, 105]);
}

#[test]
fn keeps_item_metadata() {
    let thread = parse_hn_thread(FIXTURE).unwrap();
    let bob = thread.items.iter().find(|i| i.id == 102).unwrap();

    assert_eq!(bob.author.as_deref(), Some("bob"));
    assert_eq!(bob.created_at, Utc.with_ymd_and_hms(2026, 3, 1, 13, 0, 0).unwrap());
    assert_eq!(bob.permalink(), "https://news.ycombinator.com/item?id=102");
    assert_eq!(bob.text, "Same here. I'd happily pay $50/month for something that just works with GitHub.");
}

#[test]
fn renders_html_as_plain_text() {
    assert_eq!(
        html_to_text("We spend a day.<p>We tried ToolA but it&#x27;s too expensive."),
        "We spend a day.\n\nWe tried ToolA but it's too expensive."
    );
    assert_eq!(
        html_to_text(r#"<i>Honestly</i> our <a href="https:&#x2F;&#x2F;x.com">wiki page</a> works &amp; fine."#),
        "Honestly our wiki page works & fine."
    );
    assert_eq!(html_to_text("line one<br>line two"), "line one\nline two");
    assert_eq!(html_to_text("<p><p><p>"), "");
}

#[test]
fn rejects_non_thread_json() {
    assert!(parse_hn_thread(r#"{"hits":[]}"#).is_err());
}
