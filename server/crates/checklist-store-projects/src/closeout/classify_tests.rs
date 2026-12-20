use super::*;

fn session(id: &str) -> SessionRow {
    SessionRow {
        session_id: id.into(),
        provider: "codex".into(),
        machine_id: Some("m1".into()),
        native_conversation_id: Some(format!("conv-{id}")),
        native_subagent_id: None,
        ended: false,
        closure_confirmed: false,
        is_owner: false,
        is_orchestrator: false,
    }
}

#[test]
fn classifies_verified_ticket_only_and_subagent_sessions() {
    let mut sub = session("sub-1");
    sub.native_subagent_id = Some("agent-1".into());
    let acts = BTreeMap::from([("sub-1".into(), (false, false, false, true, false))]);
    let (spec, unc, excl, _) = classify_sessions(&[session("solo-1"), sub], &acts);
    assert_eq!((spec.len(), unc.len(), excl), (2, 0, 0));
    assert_eq!(spec[0]["verification"], "verified_ticket_only");
    assert_eq!(spec[1]["native_subagent_id"], "agent-1");
}

#[test]
fn excludes_owner_orchestrator_live_claim_and_open_ticket_sessions() {
    let (mut owner, mut ui, mut orch, mut closed) = (
        session("own-1"),
        session("own-2"),
        session("orch-1"),
        session("closed-1"),
    );
    (owner.provider, ui.is_owner, orch.is_orchestrator) = ("owner".into(), true, true);
    (closed.ended, closed.closure_confirmed) = (true, true);
    let acts = BTreeMap::from([
        ("live-1".into(), (false, false, false, true, true)),
        ("open-1".into(), (false, true, false, false, false)),
    ]);
    let rows = [
        owner,
        ui,
        orch,
        session("live-1"),
        session("open-1"),
        closed,
    ];
    let (spec, unc, excl, reasons) = classify_sessions(&rows, &acts);
    assert_eq!((spec.len(), unc.len(), excl), (0, 0, 6));
    assert_eq!(reasons["owner_conversation"], 2);
    assert_eq!(reasons["shared_orchestrator"], 1);
    assert_eq!(reasons["other_live_claim"], 1);
    assert_eq!(reasons["other_open_ticket"], 1);
    assert_eq!(reasons["already_closed"], 1);
}

#[test]
fn marks_missing_conv_unconfirmed_end_and_shared_parent_as_uncertain() {
    let (mut no_conv, mut ended) = (session("u-1"), session("u-2"));
    (no_conv.native_conversation_id, ended.ended) = (None, true);
    let acts = BTreeMap::from([("u-3".into(), (false, false, false, true, false))]);
    let (spec, unc, excl, _) = classify_sessions(&[no_conv, ended, session("u-3")], &acts);
    assert_eq!((spec.len(), unc.len(), excl), (0, 3, 0));
    assert_eq!(unc[0]["reason"], "missing_native_conversation_id");
    assert_eq!(unc[1]["reason"], "ended_without_confirmed_native_closure");
    assert_eq!(
        unc[2]["reason"],
        "shared_parent_conversation_with_subagents"
    );
}

#[test]
fn supported_actions_reflect_done_vs_canceled_and_empty_state() {
    assert!(build_actions(("p1", "t1"), true, [false; 5]).is_empty());
    let done = build_actions(("p1", "t1"), true, [true; 5]);
    assert_eq!(done.len(), 5);
    assert_eq!((done[1]["action"].as_str(), done[1]["tool"].as_str()), (Some("settle_upload_receipts"), Some("task_context")));
    assert_eq!(done[2]["arguments"]["event_kind"], "completion");
    assert_eq!(done[4]["automatic_host_deletion"], false);
    let canceled = build_actions(("p1", "t1"), false, [false, false, true, false, false]);
    assert_eq!(canceled.len(), 1);
    assert_eq!(canceled[0]["arguments"]["event_kind"], "blocker_change");
}

#[test]
fn failed_host_archive_never_undoes_verdict_or_implies_process_stopped() {
    let m1 = "[closeout] host_archive: failed to archive conv-1";
    let d2 = json!({"closeout_step":{"step":"host_archive","outcome":"succeeded"}});
    let rows = vec![
        (
            "m1".into(),
            m1.into(),
            json!({}),
            "2026-12-17T00:00:00Z".into(),
        ),
        (
            "m2".into(),
            "Host archive succeeded".into(),
            d2,
            "2026-12-17T00:01:00Z".into(),
        ),
    ];
    let res: Vec<Value> = rows.into_iter().map(project_note).collect();
    assert_eq!(res.len(), 2);
    assert_eq!(
        (
            &res[0]["step"],
            &res[0]["outcome"],
            &res[0]["host_archive_failed"]
        ),
        (&json!("host_archive"), &json!("failed"), &json!(true))
    );
    assert_eq!(
        (&res[1]["outcome"], &res[1]["host_archive_failed"]),
        (&json!("succeeded"), &json!(false))
    );
    for item in &res {
        assert_eq!(
            (
                &item["undoes_verdict"],
                &item["implies_native_process_stopped"]
            ),
            (&json!(false), &json!(false))
        );
    }
}
