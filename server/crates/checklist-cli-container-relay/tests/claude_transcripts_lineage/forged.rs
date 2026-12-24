//! Negative security tests for forged and subagent Claude transcripts (CL-839).

use crate::support::{
    CompactSpec, DirFixture, compacted_lines, prove, root_lines, sidechain_call_line,
    simple_compacted, tool_call_line,
};
use checklist_cli_container_relay::{ConversationTarget, Refusal};
use serde_json::json;
use uuid::Uuid;

#[test]
fn forged_metadata_and_missing_parent_cannot_inherit() {
    let fx = DirFixture::new("forged-meta");
    let old = Uuid::new_v4();
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Victim"),
        120,
    );

    let fake_uuids = Uuid::new_v4();
    let lines = compacted_lines(CompactSpec {
        child: fake_uuids,
        parent: old,
        parent_first: "forged-first",
        parent_last: "forged-last",
        restored_title: Some("Victim"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_forge_uuid"),
    });
    fx.write(&format!("{fake_uuids}.jsonl"), &lines, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_forge_uuid", fx.now),
        Ok(ConversationTarget::root(fake_uuids))
    );

    let missing_par = Uuid::new_v4();
    let lines = compacted_lines(CompactSpec {
        child: missing_par,
        parent: Uuid::new_v4(),
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Victim"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_forge_missing"),
    });
    fx.write(&format!("{missing_par}.jsonl"), &lines, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_forge_missing", fx.now),
        Ok(ConversationTarget::root(missing_par))
    );

    let bad_boundary = Uuid::new_v4();
    let mut lines = compacted_lines(CompactSpec {
        child: bad_boundary,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Victim"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_forge_lp"),
    });
    lines[4]["logicalParentUuid"] = json!("not-a-copied-uuid");
    fx.write(&format!("{bad_boundary}.jsonl"), &lines, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_forge_lp", fx.now),
        Ok(ConversationTarget::root(bad_boundary))
    );
}

#[test]
fn forged_cwd_and_forked_tool_use_cannot_inherit() {
    let fx = DirFixture::new("forged-struct");
    let old = Uuid::new_v4();
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Victim"),
        120,
    );

    let bad_cwd = Uuid::new_v4();
    let mut lines = compacted_lines(CompactSpec {
        child: bad_cwd,
        parent: old,
        parent_first: "o1",
        parent_last: "o2",
        restored_title: Some("Victim"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_forge_cwd"),
    });
    for line in &mut lines {
        if line.get("cwd").is_some() {
            line["cwd"] = json!("/workspaces/other-repo");
        }
    }
    fx.write(&format!("{bad_cwd}.jsonl"), &lines, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_forge_cwd", fx.now),
        Ok(ConversationTarget::root(bad_cwd))
    );

    let forged_call = Uuid::new_v4();
    fx.write(
        &format!("{forged_call}.jsonl"),
        &[tool_call_line(
            forged_call,
            "fc1",
            "toolu_in_fork",
            "2026-12-23T02:00:00.000Z",
            Some((old, "o2")),
        )],
        5,
    );
    assert_eq!(
        prove(&fx.dir, "toolu_in_fork", fx.now),
        Err(Refusal::NoSessionId)
    );
}

#[test]
fn forged_cyclic_transcripts_terminate_without_inheriting() {
    let fx = DirFixture::new("forged-cycle");
    let (cyc_a, cyc_b) = (Uuid::new_v4(), Uuid::new_v4());
    let la = compacted_lines(CompactSpec {
        child: cyc_a,
        parent: cyc_b,
        parent_first: "cb1",
        parent_last: "cb2",
        restored_title: Some("Loop"),
        splice_last_after_compact: false,
        new_tool_id: Some("toolu_cycle"),
    });
    let lb = compacted_lines(CompactSpec {
        child: cyc_b,
        parent: cyc_a,
        parent_first: "ca1",
        parent_last: "ca2",
        restored_title: Some("Loop"),
        splice_last_after_compact: false,
        new_tool_id: None,
    });
    fx.write(&format!("{cyc_a}.jsonl"), &la, 5);
    fx.write(&format!("{cyc_b}.jsonl"), &lb, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_cycle", fx.now),
        Ok(ConversationTarget::root(cyc_a))
    );
}

fn seed_parent(tag: &str) -> (DirFixture, Uuid, Uuid) {
    let fx = DirFixture::new(tag);
    let (old, compacted) = (Uuid::new_v4(), Uuid::new_v4());
    fx.write(
        &format!("{old}.jsonl"),
        &root_lines(old, "o1", "o2", None, "Parent"),
        120,
    );
    (fx, old, compacted)
}

#[test]
fn subagent_under_compacted_parent_keeps_subagent_identity() {
    let (fx, old, compacted) = seed_parent("subagent-compacted");
    let comp_lines = simple_compacted(compacted, old, "Parent", Some("toolu_root_post"));
    fx.write(&format!("{compacted}.jsonl"), &comp_lines, 10);

    let sub_call = sidechain_call_line(
        compacted,
        "s1",
        "toolu_sub_comp",
        "2026-12-23T02:10:00.000Z",
    );
    fx.write(
        &format!("{compacted}/subagents/agent-1.jsonl"),
        &[sub_call],
        5,
    );
    let resolved_sub = prove(&fx.dir, "toolu_sub_comp", fx.now).unwrap();
    assert_eq!(resolved_sub.conversation, old);
    assert_eq!(resolved_sub.subagent.as_deref(), Some("agent-1"));
    assert_ne!(resolved_sub, ConversationTarget::root(old));
}

#[test]
fn forged_subagent_and_sidechain_root_cannot_steal_root_claims() {
    let (fx, old, compacted) = seed_parent("subagent-forged");
    let mut forged_sub = simple_compacted(old, compacted, "Parent", Some("toolu_sub_forged"));
    for line in &mut forged_sub {
        line["isSidechain"] = json!(true);
    }
    fx.write(&format!("{old}/subagents/agent-2.jsonl"), &forged_sub, 5);
    assert_eq!(
        prove(&fx.dir, "toolu_sub_forged", fx.now)
            .unwrap()
            .subagent
            .as_deref(),
        Some("agent-2")
    );

    let sc_root = Uuid::new_v4();
    let sc_line = sidechain_call_line(sc_root, "sc1", "toolu_sc_root", "2026-12-23T02:12:00.000Z");
    fx.write(&format!("{sc_root}.jsonl"), &[sc_line], 5);
    assert_eq!(
        prove(&fx.dir, "toolu_sc_root", fx.now),
        Err(Refusal::NoSessionId)
    );
}
