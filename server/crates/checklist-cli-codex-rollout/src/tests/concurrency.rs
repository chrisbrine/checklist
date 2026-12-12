use super::*;

#[test]
fn unrelated_empty_or_vanished_rollout_does_not_fail_target_proof() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let empty_sibling = Uuid::new_v4();
    let vanished_sibling = Uuid::new_v4();

    let target_path = fixture.rollout_path(target);
    let empty_path = fixture.rollout_path(empty_sibling);
    let vanished_path = fixture.rollout_path(vanished_sibling);
    fs::write(&target_path, meta_line(target, "/workspaces/darklord")).unwrap();
    fs::write(&empty_path, "").unwrap();

    fixture.attach("10", &empty_path);
    fixture.attach("11", &vanished_path);
    fixture.attach("12", &target_path);

    assert_eq!(fixture.prove_default(target, "/workspaces/darklord"), Ok(()));
    assert_eq!(
        fixture.prove_default(empty_sibling, "/workspaces/darklord"),
        Err(Refusal::Unproven)
    );
    assert_eq!(
        fixture.prove_default(vanished_sibling, "/workspaces/darklord"),
        Err(Refusal::Unproven)
    );
}

#[test]
fn forged_target_id_under_unrelated_filename_still_refuses() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let forged = fixture.rollout_path(sibling);
    fs::write(&forged, meta_line(target, "/workspaces/darklord")).unwrap();
    fixture.attach("10", &forged);
    assert_eq!(
        fixture.prove_default(target, "/workspaces/darklord"),
        Err(Refusal::Unproven)
    );
}

#[test]
fn parallel_burst_appends_during_recheck_succeed_while_scope_change_refuses() {
    let fixture = Fixture::new();
    let target = Uuid::new_v4();
    let path = fixture.rollout_path(target);
    fs::write(&path, meta_line(target, "/workspaces/darklord")).unwrap();
    fixture.attach("10", &path);

    let opens = Cell::new(0usize);
    let ok = fixture.prove_with(target, "/workspaces/darklord", |p| {
        let count = opens.get();
        opens.set(count + 1);
        if (1..=5).contains(&count) {
            let mut file = OpenOptions::new().append(true).open(p)?;
            writeln!(file, "{{\"type\":\"event_msg\",\"payload\":{{\"n\":{count}}}}}")?;
        }
        File::open(p)
    });
    assert_eq!(ok, Ok(()));

    let opens = Cell::new(0usize);
    let mismatch = fixture.prove_with(target, "/workspaces/darklord", |p| {
        let count = opens.get();
        opens.set(count + 1);
        if (1..=4).contains(&count) {
            let mut file = OpenOptions::new().append(true).open(p)?;
            writeln!(file, "{{\"type\":\"event_msg\",\"payload\":{{\"n\":{count}}}}}")?;
        } else if count == 5 {
            let mut file = OpenOptions::new().append(true).open(p)?;
            file.write_all(turn_line("/workspaces/other").as_bytes())?;
        }
        File::open(p)
    });
    assert_eq!(mismatch, Err(Refusal::WorkspaceMismatch));
}
