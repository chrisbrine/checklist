#[path = "assembly/mod.rs"]
#[allow(
    dead_code,
    reason = "catalog and parity use different parts of the assembled fixture"
)]
mod assembly;
#[path = "identity/fixtures.rs"]
#[allow(
    dead_code,
    reason = "the shared enrollment fixture also supports other gates"
)]
mod identity_fixture;

mod parity {
    pub mod communication;
    pub mod media;
    pub mod projects;
    pub mod protected_copy;
    pub mod storage;
    pub mod streams;
    pub mod terminal_media;
    pub mod work;

    pub async fn assert_deliveries(
        server: &crate::assembly::Assembly,
        message: &str,
        state: &str,
        recipients: &[(&checklist_store::identity::Credentials, &str)],
    ) {
        let actual: Vec<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT recipient_session_id::text,recipient_generation::text,recipient_role,state
             FROM checklist.deliveries WHERE project_id=$1 AND message_id=$2
             ORDER BY recipient_session_id,recipient_generation,recipient_role,state",
        )
        .bind(crate::identity_fixture::PROJECT)
        .bind(message)
        .fetch_all(&server.db.pool)
        .await
        .unwrap();
        let mut expected: Vec<_> = recipients
            .iter()
            .map(|(recipient, role)| {
                (
                    recipient.issuer_id.clone(),
                    recipient.issuer_generation.clone(),
                    Some((*role).to_owned()),
                    state.to_owned(),
                )
            })
            .collect();
        expected.sort();
        assert_eq!(actual, expected, "exact deliveries for {message}");
    }
}
