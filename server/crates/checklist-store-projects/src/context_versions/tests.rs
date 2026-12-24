use super::*;

const KEY: [u8; 32] = [7; 32];
const NOW: i64 = 1_765_800_000;

fn scope(binding: &Value, now: i64) -> VersionScope<'_> {
    VersionScope {
        binding,
        key: &KEY,
        now,
    }
}

fn ticket<'a>(kind: &'a str, tags: &'a [Value]) -> TicketScope<'a> {
    TicketScope {
        project: "project",
        kind,
        tags,
    }
}

fn context() -> Value {
    json!({"id":"project","brief":"A long brief","pinned_decisions":[{"id":"pin","body":"Rule"}],
        "policy":{"required_gates":["review"]},"brief_revision":2})
}

fn read(binding: &Value, now: i64, kind: &str, known: Option<&Value>) -> Value {
    let mut value = context();
    apply(&scope(binding, now), &ticket(kind, &[]), &mut value, known).unwrap();
    value
}

#[test]
fn a_cold_read_carries_every_block_and_its_version() {
    let binding = json!(["store", "caller", 1]);
    let cold = read(&binding, NOW, "work", None);
    for (name, field) in BLOCKS {
        assert_eq!(cold[field], context()[field], "{field}");
        assert!(cold["context_versions"][name].is_string());
    }
    assert!(cold.get("unchanged").is_none());
    let again = read(&binding, NOW + 60, "work", None);
    assert_eq!(
        again["context_versions"], cold["context_versions"],
        "stable in its window"
    );
}

#[test]
fn a_warm_read_omits_current_blocks_and_names_them() {
    let binding = json!(["store", "caller", 1]);
    let versions = read(&binding, NOW, "work", None)["context_versions"].clone();
    let warm = read(&binding, NOW + 7_200, "work", Some(&versions));
    assert_eq!(
        warm["unchanged"],
        json!(["brief", "pinned_decisions", "policy"])
    );
    for (_, field) in BLOCKS {
        assert!(warm.get(field).is_none(), "{field}");
    }
    assert_eq!(warm["brief_revision"], 2);
    let partial = json!({"pins":versions["pins"]});
    let some = read(&binding, NOW, "work", Some(&partial));
    assert_eq!(some["unchanged"], json!(["pinned_decisions"]));
    assert_eq!(some["brief"], "A long brief");
}

#[test]
fn versions_from_another_scope_kind_or_content_or_expired_are_not_reused() {
    let binding = json!(["store", "caller", 1]);
    let versions = read(&binding, NOW, "work", None)["context_versions"].clone();
    let sent_again = |value: &Value| value["unchanged"] == json!([]);
    for other in [
        json!(["store", "caller", 2]),
        json!(["restored", "caller", 1]),
    ] {
        assert!(sent_again(&read(&other, NOW, "work", Some(&versions))));
    }
    assert!(sent_again(&read(&binding, NOW, "bug", Some(&versions))));
    let mut changed = context();
    changed["brief"] = json!("A new brief");
    let tags = [json!("tag")];
    apply(
        &scope(&binding, NOW),
        &ticket("work", &tags),
        &mut changed,
        Some(&versions),
    )
    .unwrap();
    assert_eq!(
        changed["unchanged"],
        json!([]),
        "tags changed the applicability"
    );
    let expired = read(
        &binding,
        NOW + 86_400 + WINDOW_SECONDS,
        "work",
        Some(&versions),
    );
    assert!(sent_again(&expired));
    let forged = json!({"brief":"not-a-version","pins":"","policy":versions["brief"]});
    assert!(sent_again(&read(&binding, NOW, "work", Some(&forged))));
}

#[test]
fn malformed_versions_are_refused() {
    let binding = json!([]);
    for bad in [
        json!("brief"),
        json!({"rules":"x"}),
        json!({"brief":1}),
        json!({"brief":"x".repeat(201)}),
    ] {
        let mut value = context();
        let refused = apply(
            &scope(&binding, NOW),
            &ticket("work", &[]),
            &mut value,
            Some(&bad),
        );
        assert!(
            matches!(refused, Err(Fault::Rule("INVALID_INPUT", _))),
            "{bad}"
        );
        assert!(matches!(
            validate_known(Some(&bad)),
            Err(Fault::Rule("INVALID_INPUT", _))
        ));
    }
    assert!(validate_known(None).is_ok());
    assert!(validate_known(Some(&json!({}))).is_ok());
}

#[test]
fn canonical_tag_order_reuses_versions_across_reads() {
    let binding = json!(["store", "caller", 1]);
    let tags_ab = [json!("tag-a"), json!("tag-b")];
    let tags_ba = [json!("tag-b"), json!("tag-a")];
    let mut first = context();
    apply(
        &scope(&binding, NOW),
        &ticket("work", &tags_ab),
        &mut first,
        None,
    )
    .unwrap();
    let mut second = context();
    apply(
        &scope(&binding, NOW),
        &ticket("work", &tags_ba),
        &mut second,
        Some(&first["context_versions"]),
    )
    .unwrap();
    assert_eq!(
        second["unchanged"],
        json!(["brief", "pinned_decisions", "policy"])
    );
}
