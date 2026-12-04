use super::{CutoverApproval, Signed};
use crate::importer::{Error, Result};
use checklist_domain::identity::{PublicKey, identifier_valid};
use sqlx::PgConnection;

/// Public owner identities pinned by the offline operator before the cutover.
pub struct CutoverOwner {
    device: String,
    principal: String,
    signing: PublicKey,
    recovery: PublicKey,
}

impl CutoverOwner {
    pub fn new(device: String, principal: String, signing: &[u8], recovery: &[u8]) -> Result<Self> {
        if !identifier_valid(&device) || !identifier_valid(&principal) || signing == recovery {
            return Err(Error::Invalid("pinned cutover owner identity"));
        }
        Ok(Self {
            device,
            principal,
            signing: PublicKey::from_sec1(signing)
                .map_err(|_| Error::Invalid("owner signing key"))?,
            recovery: PublicKey::from_sec1(recovery)
                .map_err(|_| Error::Invalid("owner recovery key"))?,
        })
    }

    pub(super) async fn enroll(
        &self,
        db: &mut PgConnection,
        approval: &Signed<CutoverApproval>,
        verifier: &[u8],
    ) -> Result<()> {
        let signing = self.signing.as_bytes();
        let recovery = self.recovery.as_bytes();
        if approval.statement.owner_device != self.device
            || approval.statement.owner_generation != 1
            || signing == verifier
            || recovery == verifier
        {
            return Err(Error::Unproved(
                "pinned cutover owner device, generation or key separation",
            ));
        }
        approval.verify("owner-cutover-approval", signing)?;
        self.insert(db).await
    }

    async fn insert(&self, db: &mut PgConnection) -> Result<()> {
        let pristine: bool = sqlx::query_scalar(
            "SELECT NOT (EXISTS (SELECT FROM checklist.issuer_bindings)
                      OR EXISTS (SELECT FROM checklist.issuer_keys)
                      OR EXISTS (SELECT FROM checklist.identity_owner_state))",
        )
        .fetch_one(&mut *db)
        .await?;
        if !pristine {
            return Err(Error::Unproved("pristine cutover owner authority"));
        }
        sqlx::query(
            "INSERT INTO checklist.identity_owner_state(principal,recovery_public_key,initialized)
             VALUES($1,$2,true)",
        )
        .bind(&self.principal)
        .bind(self.recovery.as_bytes())
        .execute(&mut *db)
        .await?;
        sqlx::query(
            "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,public_key,created_at)
             VALUES($1,$2,'owner_device',1,$3,clock_timestamp())",
        ).bind(&self.device).bind(&self.principal).bind(self.signing.as_bytes()).execute(&mut *db).await?;
        sqlx::query(
            "INSERT INTO checklist.issuer_keys(issuer_id,generation,purpose,public_key,fingerprint)
             VALUES($1,1,'owner_signing',$2,$3)",
        )
        .bind(&self.device)
        .bind(self.signing.as_bytes())
        .bind(self.signing.fingerprint().as_bytes())
        .execute(db)
        .await?;
        Ok(())
    }
}
