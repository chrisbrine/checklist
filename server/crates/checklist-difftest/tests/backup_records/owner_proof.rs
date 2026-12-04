use super::*;

pub(crate) async fn owner_commands_refuse_invalid_proof_before_admission() {
    let digest = Digest::canonical(&json!({"fixture":"owner proof"})).unwrap();
    let cases = [
        (Method::Create, json!({})),
        (Method::Pin, json!({"backup_id":"missing","pinned":true})),
        (Method::PrunePreview, json!({})),
        (Method::Prune, json!({"preview_sha256":digest})),
        (Method::IncompletePreview, json!({})),
        (Method::IncompleteRetire, json!({"preview_sha256":digest})),
        (Method::RetentionSet, json!({"backup_keep_count":1})),
        (Method::RestorePreview, json!({"backup_id":"missing"})),
        (
            Method::RestoreCreate,
            json!({"backup_id":"missing","manifest_sha256":digest}),
        ),
    ];
    let methods: Vec<_> = cases.iter().map(|(method, _)| *method).collect();
    assert_eq!(methods, api::OWNER_COMMANDS);
    for (method, args) in cases {
        check_refusal(method, &args).await;
    }
}

async fn check_refusal(method: Method, args: &Value) {
    let f = Fixture::new().await;
    let service = BackupRecords::new(f.store.clone(), f.service.clone());
    let signed = sign_command(&f, method.name(), None, args).await;
    let before = mutation_state(&f).await;
    let mut invalid = sign_command(&f, method.name(), None, args).await.headers;
    invalid.challenge_id = Uuid::new_v4();
    for signature in [None, Some(&invalid)] {
        // docs/server/api.md:579–582 requires this refusal, without a receipt.
        error_code(
            api::submit(
                &service,
                &f.owner.access_token,
                None,
                method,
                args,
                Mutation {
                    signature,
                    ..signed.mutation()
                },
            )
            .await,
            "OWNER_PROOF_REFUSED",
        );
        assert_eq!(mutation_state(&f).await, before, "{}", method.name());
    }
}

async fn mutation_state(f: &Fixture) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_array(
            (SELECT count(*) FROM checklist.commands),
            (SELECT count(*) FROM checklist.owner_proofs),
            (SELECT count(*) FROM checklist.operations),
            (SELECT count(*) FROM checklist.worker_jobs),
            (SELECT count(*) FROM checklist.backup_generations),
            (SELECT backup_keep_count FROM checklist.installation WHERE singleton))",
    )
    .fetch_one(&f.pool)
    .await
    .expect("owner refusal must leave receipts and backup state unchanged")
}
