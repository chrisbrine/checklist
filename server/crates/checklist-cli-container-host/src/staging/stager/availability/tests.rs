use super::*;

#[test]
fn only_root_with_the_unit_capabilities_can_probe_git() {
    for (uid, caps) in [(1000, UNIT_CAPS), (0, 0), (0, UNIT_CAPS ^ (1 << 21))] {
        let status = format!("CapEff:\t{caps:x}\n");
        let error = check(uid, &status, || {
            panic!("Git probe requires the unit capabilities")
        });
        assert_eq!(error.unwrap_err().to_string(), "FILE_ACCESS_REQUIRED");
    }
    assert!(check(0, "", || Ok(())).is_err());
}

#[test]
fn the_landlock_and_git_probe_must_succeed() {
    let status = format!("CapEff:\t{UNIT_CAPS:x}\n");
    for reason in [
        "SOURCE_GIT_CONFINEMENT_UNAVAILABLE",
        "SOURCE_GIT_UNAVAILABLE",
    ] {
        assert_eq!(
            check(0, &status, || Err(refused(reason)))
                .unwrap_err()
                .to_string(),
            reason
        );
    }
    assert!(check(0, &status, || Ok(())).is_ok());
}
