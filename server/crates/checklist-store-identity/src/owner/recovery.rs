use super::*;

impl CredentialsStore {
    // Recover only the ID after authenticating the original device and proving
    // that its exact command is already durable. This never authorizes projection.
    pub async fn owner_recovery_error(
        &self,
        access: &str,
        id: CommandId,
        project: Option<&str>,
        intent: Option<(&str, &CommandDigest)>,
        error: AuthError,
    ) -> AuthError {
        if matches!(
            error,
            AuthError::Store(Error::ReceiptUnavailable { .. } | Error::ResultExpired)
        ) {
            return error;
        }
        let canonical = id.to_string();
        let proved = async {
            let (mut tx, state) = self.primary.begin(Lane::Snapshot).await?;
            let subject = self
                .check_access(&mut tx, access, Audience::Owner, state.authority_epoch)
                .await?;
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM checklist.commands c
                 WHERE c.principal=$1 AND c.command_id=$2 AND c.project_id IS NOT DISTINCT FROM $3
                   AND ($4::text IS NULL OR (c.method=$4 AND c.digest=$5))
                   AND $6=(SELECT p.device_id FROM checklist.owner_proofs p
                           WHERE p.principal=c.principal AND p.command_id=$7 AND p.incarnation=$8
                           ORDER BY p.admitted_at LIMIT 1))",
            )
            .bind(&subject.principal)
            .bind(&canonical)
            .bind(project)
            .bind(intent.map(|(method, _)| method))
            .bind(intent.map(|(_, digest)| digest.bytes()))
            .bind(&subject.id)
            .bind(id.as_uuid())
            .bind(self.primary.identity().incarnation)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok::<_, AuthError>(found)
        };
        if matches!(proved.await, Ok(true)) {
            Error::receipt_unavailable(&canonical, error.into()).into()
        } else {
            error
        }
    }
}
