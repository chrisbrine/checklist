use super::*;

fn binding(principal: &str, method: &str) -> PrivateBinding {
    PrivateBinding {
        project: None,
        grant: None,
        method: method.into(),
        principal: principal.into(),
        issuer: String::new(),
        kind: "setup".into(),
        generation: 0,
        epoch: 3,
    }
}

#[test]
fn only_the_schedule_principal_runs_a_setup_backup() {
    let policy =
        Policy::from_binding(&binding(service::SERVICE_BACKUP_PRINCIPAL, "backup_create"));
    assert!(matches!(
        policy.as_ref().map(PrivatePolicy::caller),
        Ok(Caller::Setup {
            principal: service::SERVICE_BACKUP_PRINCIPAL,
            authority_epoch: 3
        })
    ));
    for refused in [
        binding("service:other", "backup_create"),
        binding(service::SERVICE_BACKUP_PRINCIPAL, "restore_create"),
    ] {
        assert!(matches!(
            Policy::from_binding(&refused),
            Err(Error::Unauthorized)
        ));
    }
}
